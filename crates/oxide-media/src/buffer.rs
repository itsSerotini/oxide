//! A track's buffered coded frames, as MSE's coded frame processing keeps them: timestamp
//! offsets, append windows, overlap removal, `remove()`, buffered ranges and eviction.

use crate::mp4::{Micros, Sample};

/// Gaps smaller than this between frames still count as one buffered range (MSE leaves the
/// fudge to the implementation; Chrome uses about one frame duration).
const RANGE_TOLERANCE: Micros = 100_000;

#[derive(Debug, Default, Clone)]
pub struct TrackBuffer {
    /// In decode order (sorted by dts).
    samples: Vec<Sample>,
    bytes: usize,
    /// After a removal or abort, frames are dropped until the next keyframe.
    need_key: bool,
    pub video: bool,
}

/// `[start, end)` in microseconds, sorted and disjoint.
pub type Ranges = Vec<(Micros, Micros)>;

impl TrackBuffer {
    pub fn new(video: bool) -> Self {
        TrackBuffer { samples: Vec::new(), bytes: 0, need_key: true, video }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }

    /// The next append must start with a keyframe (`SourceBuffer.abort()`, a seek).
    pub fn require_key(&mut self) {
        self.need_key = true;
    }

    /// Adds coded frames: `offset` is `timestampOffset`, `window` the append window. Frames
    /// they overlap are replaced, and frames that depended on replaced ones are dropped.
    pub fn append(&mut self, frames: Vec<Sample>, offset: Micros, window: (Micros, Micros)) {
        let mut incoming = Vec::with_capacity(frames.len());
        for mut s in frames {
            s.pts = s.pts.saturating_add(offset);
            s.dts = s.dts.saturating_add(offset);
            let end = s.pts.saturating_add(s.duration.max(1));
            if s.pts < window.0 || end > window.1 {
                // Outside the window: dropped, and later frames need a new keyframe.
                self.need_key = true;
                continue;
            }
            if self.need_key {
                if !s.key {
                    continue;
                }
                self.need_key = false;
            }
            incoming.push(s);
        }
        if incoming.is_empty() {
            return;
        }
        let start = incoming.iter().map(|s| s.pts).min().unwrap_or(0);
        let end = incoming.iter().map(|s| s.pts + s.duration.max(1)).max().unwrap_or(0);
        self.remove_overlap(start, end);
        for s in incoming {
            self.bytes += s.data.len();
            let at = self.samples.partition_point(|x| x.dts <= s.dts);
            self.samples.insert(at, s);
        }
    }

    /// Removes frames presented in `[start, end)`, and frames that depend on them (up to the
    /// next keyframe).
    pub fn remove(&mut self, start: Micros, end: Micros) {
        self.remove_overlap(start, end);
    }

    fn remove_overlap(&mut self, start: Micros, end: Micros) {
        let mut dropping = false;
        let mut bytes = self.bytes;
        let video = self.video;
        self.samples.retain(|s| {
            let hit = s.pts >= start && s.pts < end;
            if s.key && !hit {
                dropping = false;
            }
            let remove = hit || (video && dropping);
            if hit {
                dropping = true;
            }
            if remove {
                bytes -= s.data.len();
            }
            !remove
        });
        self.bytes = bytes;
    }

    /// Frees memory by dropping whole GOPs that end before `before`, oldest first, until at
    /// most `budget` bytes remain. Returns whether the budget is met.
    pub fn evict_before(&mut self, before: Micros, budget: usize) -> bool {
        while self.bytes > budget {
            // The first GOP: from the first frame to the next keyframe.
            let next_key = self.samples.iter().skip(1).position(|s| s.key).map(|i| i + 1).unwrap_or(self.samples.len());
            if next_key == 0 {
                break;
            }
            let gop_end = self.samples[..next_key].iter().map(|s| s.pts + s.duration).max().unwrap_or(0);
            if gop_end > before {
                break;
            }
            for s in self.samples.drain(..next_key) {
                self.bytes -= s.data.len();
            }
        }
        self.bytes <= budget
    }

    /// Buffered time ranges, by presentation time.
    pub fn buffered(&self) -> Ranges {
        let mut iv: Vec<(Micros, Micros)> = self.samples.iter().map(|s| (s.pts, s.pts + s.duration.max(1))).collect();
        iv.sort_unstable();
        let mut out: Ranges = Vec::new();
        for (s, e) in iv {
            match out.last_mut() {
                Some(last) if s <= last.1 + RANGE_TOLERANCE => last.1 = last.1.max(e),
                _ => out.push((s, e)),
            }
        }
        out
    }

    /// Where decoding must start to present `t`: the index of the last keyframe (in decode
    /// order) presented at or before `t`, else the first keyframe after it.
    pub fn seek_index(&self, t: Micros) -> Option<usize> {
        let mut best = None;
        for (i, s) in self.samples.iter().enumerate() {
            if s.key {
                if s.pts <= t {
                    best = Some(i);
                } else {
                    return best.or(Some(i));
                }
            }
        }
        best
    }

    /// The first frame decoded after the frame with decode time `dts`.
    pub fn next_after(&self, dts: Micros) -> Option<&Sample> {
        let i = self.samples.partition_point(|s| s.dts <= dts);
        self.samples.get(i)
    }

    pub fn get(&self, i: usize) -> Option<&Sample> {
        self.samples.get(i)
    }

    /// The end of the range containing `t` (where playback would stall).
    pub fn buffered_end_from(&self, t: Micros) -> Option<Micros> {
        self.buffered().into_iter().find(|&(s, e)| s <= t + RANGE_TOLERANCE && t < e).map(|(_, e)| e)
    }
}

/// The intersection of several tracks' ranges (MSE: a SourceBuffer's or the media
/// element's `buffered`).
pub fn intersect(a: &Ranges, b: &Ranges) -> Ranges {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let s = a[i].0.max(b[j].0);
        let e = a[i].1.min(b[j].1);
        if s < e {
            out.push((s, e));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn frame(pts: Micros, key: bool) -> Sample {
        Sample { track: 1, dts: pts, pts, duration: 40_000, key, data: Arc::from(vec![0u8; 10]), config: 0 }
    }

    fn gop(start: Micros, n: usize) -> Vec<Sample> {
        (0..n).map(|i| frame(start + i as Micros * 40_000, i == 0)).collect()
    }

    const ALL: (Micros, Micros) = (Micros::MIN, Micros::MAX);

    #[test]
    fn buffered_ranges_merge_and_split() {
        let mut b = TrackBuffer::new(true);
        b.append(gop(0, 25), 0, ALL);
        b.append(gop(2_000_000, 25), 0, ALL);
        assert_eq!(b.buffered(), vec![(0, 1_000_000), (2_000_000, 3_000_000)]);
        b.append(gop(1_000_000, 25), 0, ALL);
        assert_eq!(b.buffered(), vec![(0, 3_000_000)]);
        assert_eq!(b.bytes(), 750);
    }

    #[test]
    fn needs_a_keyframe_first_and_applies_offsets_and_windows() {
        let mut b = TrackBuffer::new(true);
        let mut g = gop(0, 10);
        g.remove(0);
        b.append(g, 0, ALL);
        assert!(b.is_empty(), "frames before the first keyframe are dropped");
        b.append(gop(0, 10), 5_000_000, ALL);
        assert_eq!(b.buffered(), vec![(5_000_000, 5_400_000)]);
        let mut c = TrackBuffer::new(false);
        // Audio: every frame is a keyframe.
        c.append((0..10).map(|i| frame(i * 40_000, true)).collect(), 0, (80_000, 200_000));
        assert_eq!(c.buffered(), vec![(80_000, 200_000)]);
    }

    #[test]
    fn overlapping_appends_replace_and_drop_dependents() {
        let mut b = TrackBuffer::new(true);
        b.append(gop(0, 50), 0, ALL); // one GOP, 0–2 s
        // A new GOP over 0.4–0.8 s: replaces those frames, and the rest of the old GOP,
        // which depended on them, goes too.
        b.append(gop(400_000, 10), 0, ALL);
        assert_eq!(b.buffered(), vec![(0, 800_000)]);
        b.remove(0, 400_000);
        assert_eq!(b.buffered(), vec![(400_000, 800_000)]);
    }

    #[test]
    fn seeking_and_eviction() {
        let mut b = TrackBuffer::new(true);
        for g in 0..5 {
            b.append(gop(g * 1_000_000, 25), 0, ALL);
        }
        assert_eq!(b.seek_index(2_500_000), Some(50));
        assert_eq!(b.seek_index(-1), Some(0));
        assert_eq!(b.next_after(b.get(50).unwrap().dts).unwrap().pts, 2_040_000);
        assert!(b.evict_before(2_100_000, 800));
        assert_eq!(b.buffered(), vec![(2_000_000, 5_000_000)]);
        assert!(!b.evict_before(2_100_000, 100), "the GOP being played is kept");
        assert_eq!(b.buffered_end_from(3_000_000), Some(5_000_000));
    }

    #[test]
    fn intersections() {
        assert_eq!(intersect(&vec![(0, 10), (20, 30)], &vec![(5, 25)]), vec![(5, 10), (20, 25)]);
        assert!(intersect(&vec![(0, 10)], &vec![]).is_empty());
    }
}
