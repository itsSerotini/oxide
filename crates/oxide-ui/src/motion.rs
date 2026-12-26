//! Easing and retargetable animations.

use std::collections::HashMap;
use std::time::Instant;

/// A CSS `cubic-bezier()` timing function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl CubicBezier {
    /// `cubic-bezier(0.2, 0.0, 0.0, 1.0)`: fast start, long settle. The only curve Oxide uses.
    pub const EASE_OUT_EXPO_LIKE: CubicBezier = CubicBezier { x1: 0.2, y1: 0.0, x2: 0.0, y2: 1.0 };

    fn sample(a1: f32, a2: f32, t: f32) -> f32 {
        // B(t) for P0 = 0, P3 = 1.
        let u = 1.0 - t;
        3.0 * u * u * t * a1 + 3.0 * u * t * t * a2 + t * t * t
    }

    fn sample_dx(&self, t: f32) -> f32 {
        let u = 1.0 - t;
        3.0 * u * u * self.x1 + 6.0 * u * t * (self.x2 - self.x1) + 3.0 * t * t * (1.0 - self.x2)
    }

    /// Progress (y) at elapsed fraction `x`.
    pub fn eval(&self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        if x == 0.0 || x == 1.0 {
            return x;
        }
        // Newton–Raphson, falling back to bisection where the slope flattens.
        let mut t = x;
        for _ in 0..8 {
            let err = Self::sample(self.x1, self.x2, t) - x;
            if err.abs() < 1e-5 {
                return Self::sample(self.y1, self.y2, t);
            }
            let d = self.sample_dx(t);
            if d.abs() < 1e-6 {
                break;
            }
            t = (t - err / d).clamp(0.0, 1.0);
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..32 {
            let v = Self::sample(self.x1, self.x2, t);
            if (v - x).abs() < 1e-5 {
                break;
            }
            if v < x {
                lo = t;
            } else {
                hi = t;
            }
            t = 0.5 * (lo + hi);
        }
        Self::sample(self.y1, self.y2, t)
    }
}

#[derive(Debug, Clone, Copy)]
struct Track {
    from: f32,
    to: f32,
    start: Instant,
    duration: f32,
}

/// Per-id animated values. Asking for a new target retargets from the current value, so
/// interrupted transitions never jump.
#[derive(Debug, Default)]
pub struct Animations {
    tracks: HashMap<u64, Track>,
    active: bool,
}

impl Animations {
    /// Returns the current value for `id`, animating towards `target` over `duration` seconds.
    pub fn value(&mut self, id: u64, target: f32, duration: f32, curve: CubicBezier, now: Instant) -> f32 {
        let track = self.tracks.entry(id).or_insert(Track { from: target, to: target, start: now, duration });
        let current = Self::at(track, curve, now);
        if duration <= 0.0 {
            // At once, also if it is on its way there.
            *track = Track { from: target, to: target, start: now, duration };
        } else if track.to != target {
            *track = Track { from: current, to: target, start: now, duration };
        }
        let v = Self::at(track, curve, now);
        if v != track.to {
            self.active = true;
        }
        v
    }

    /// Jumps `id` straight to `value`.
    pub fn set(&mut self, id: u64, value: f32, now: Instant) {
        self.tracks.insert(id, Track { from: value, to: value, start: now, duration: 0.0 });
    }

    fn at(t: &Track, curve: CubicBezier, now: Instant) -> f32 {
        if t.duration <= 0.0 {
            return t.to;
        }
        let x = now.saturating_duration_since(t.start).as_secs_f32() / t.duration;
        if x >= 1.0 {
            return t.to;
        }
        t.from + (t.to - t.from) * curve.eval(x)
    }

    /// True if any value read this frame is still moving. Resets for the next frame.
    pub fn take_active(&mut self) -> bool {
        std::mem::take(&mut self.active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_endpoints_and_shape() {
        let c = CubicBezier::EASE_OUT_EXPO_LIKE;
        assert_eq!(c.eval(0.0), 0.0);
        assert_eq!(c.eval(1.0), 1.0);
        // Ease-out: well past halfway at the midpoint, monotonic.
        assert!(c.eval(0.5) > 0.8);
        let mut prev = 0.0;
        for i in 1..=100 {
            let v = c.eval(i as f32 / 100.0);
            assert!(v >= prev - 1e-4);
            prev = v;
        }
    }

    #[test]
    fn linear_curve_is_identity() {
        let c = CubicBezier { x1: 1.0 / 3.0, y1: 1.0 / 3.0, x2: 2.0 / 3.0, y2: 2.0 / 3.0 };
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((c.eval(x) - x).abs() < 1e-3);
        }
    }

    #[test]
    fn retargets_without_jumping() {
        let mut a = Animations::default();
        let c = CubicBezier::EASE_OUT_EXPO_LIKE;
        let t0 = Instant::now();
        assert_eq!(a.value(1, 0.0, 0.2, c, t0), 0.0);
        let v1 = a.value(1, 1.0, 0.2, c, t0);
        assert_eq!(v1, 0.0);
        let mid = t0 + std::time::Duration::from_millis(100);
        let v2 = a.value(1, 1.0, 0.2, c, mid);
        assert!(v2 > 0.5 && v2 < 1.0);
        // Reverse mid-flight: starts from v2.
        let v3 = a.value(1, 0.0, 0.2, c, mid);
        assert!((v3 - v2).abs() < 1e-4);
    }
}
