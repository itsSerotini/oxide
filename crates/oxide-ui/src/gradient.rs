//! CSS gradients, rasterised on the CPU into small textures and drawn through the image
//! pipeline. That handles every angle, radial shapes and repeating gradients without a
//! dedicated shader; gradients are smooth, so a texture smaller than the box (scaled up
//! with linear filtering) looks the same.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use oxide_css::paint::GradientShape;
use oxide_css::values::Rgba;
use oxide_layout::display::GradientPaint;

/// Largest texture side (logical px); larger boxes are scaled up from it.
const MAX_SIDE: u32 = 512;
/// Rasters kept for reuse across frames.
const CACHE_LIMIT: usize = 128;

/// Stop positions as fractions of the gradient length, filled in per CSS Images §3.5:
/// missing first/last are 0/1, missing ones in between are spread evenly, and no stop
/// is before the previous one.
fn stop_positions(stops: &[(Rgba, Option<oxide_css::values::LengthPercentage>)], length: f32) -> Vec<f32> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops.iter().map(|(_, p)| p.map(|p| p.resolve(length) / length.max(1e-3))).collect();
    if pos[0].is_none() {
        pos[0] = Some(0.0);
    }
    if pos[n - 1].is_none() {
        pos[n - 1] = Some(1.0);
    }
    let mut last = f32::MIN;
    for p in pos.iter_mut().flatten() {
        *p = p.max(last);
        last = *p;
    }
    let mut i = 0;
    while i < n {
        if pos[i].is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let end = (i..n).find(|&j| pos[j].is_some()).unwrap_or(n - 1);
        let (a, b) = (pos[start].unwrap_or(0.0), pos[end].unwrap_or(1.0));
        for (k, p) in pos.iter_mut().enumerate().take(end).skip(i) {
            *p = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
        }
        i = end;
    }
    pos.into_iter().map(|p| p.unwrap_or(0.0)).collect()
}

/// Premultiplied colour at `t` along the stops.
fn sample(colors: &[[f32; 4]], pos: &[f32], mut t: f32, repeating: bool) -> [f32; 4] {
    let (first, last) = (pos[0], pos[pos.len() - 1]);
    if repeating && last - first > 1e-4 {
        t = first + (t - first).rem_euclid(last - first);
    }
    if t <= first {
        return colors[0];
    }
    // Positions never go down. There can be thousands of stops, for every pixel.
    let i = pos.partition_point(|p| *p < t).max(1);
    if i >= pos.len() {
        return colors[colors.len() - 1];
    }
    let span = pos[i] - pos[i - 1];
    let f = if span > 1e-6 { (t - pos[i - 1]) / span } else { 1.0 };
    let (a, b) = (colors[i - 1], colors[i]);
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
}

/// Rasterises `g` for a box of `w` × `h` (CSS px) into premultiplied RGBA8 at the
/// given texture size.
pub fn rasterize(g: &GradientPaint, w: f32, h: f32, tw: u32, th: u32) -> Vec<u8> {
    let (w, h) = (w.max(1.0), h.max(1.0));
    let colors: Vec<[f32; 4]> = g
        .stops
        .iter()
        .map(|(c, _)| {
            let a = c.a as f32 / 255.0;
            [c.r as f32 / 255.0 * a, c.g as f32 / 255.0 * a, c.b as f32 / 255.0 * a, a]
        })
        .collect();
    // t(x, y) along the gradient and the length stop positions resolve against.
    let (length, t_at): (f32, Box<dyn Fn(f32, f32) -> f32>) = match &g.shape {
        GradientShape::Linear { angle } => {
            let (s, c) = angle.to_radians().sin_cos();
            let len = (w * s).abs() + (h * c).abs();
            let (cx, cy) = (w / 2.0, h / 2.0);
            (len, Box::new(move |x, y| ((x - cx) * s - (y - cy) * c) / len.max(1e-3) + 0.5))
        }
        GradientShape::Radial { circle, center } => {
            let (cx, cy) = (center.0.resolve(w), center.1.resolve(h));
            let (dx, dy) = (cx.max(w - cx), cy.max(h - cy));
            if *circle {
                let r = (dx * dx + dy * dy).sqrt().max(1e-3);
                (r, Box::new(move |x, y| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / r))
            } else {
                // The farthest-corner ellipse keeps the farthest side's aspect ratio.
                let (rx, ry) = ((dx * std::f32::consts::SQRT_2).max(1e-3), (dy * std::f32::consts::SQRT_2).max(1e-3));
                (rx, Box::new(move |x, y| (((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2)).sqrt()))
            }
        }
    };
    let pos = stop_positions(&g.stops, length);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for j in 0..th {
        let y = (j as f32 + 0.5) / th as f32 * h;
        for i in 0..tw {
            let x = (i as f32 + 0.5) / tw as f32 * w;
            let c = sample(&colors, &pos, t_at(x, y), g.repeating);
            let o = ((j * tw + i) * 4) as usize;
            for k in 0..4 {
                out[o + k] = (c[k].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }
    out
}

struct Cached {
    pixels: Arc<[u8]>,
    size: (u32, u32),
    used: u64,
}

thread_local! {
    static CACHE: RefCell<(HashMap<u64, Cached>, u64)> = RefCell::new((HashMap::new(), 0));
}

/// A cached raster of `g` for a `w` × `h` box: (texture id, pixels, texture size).
pub fn texture(g: &GradientPaint, w: f32, h: f32) -> (u64, Arc<[u8]>, (u32, u32)) {
    let side = |v: f32| (v.ceil().max(1.0) as u32).min(MAX_SIDE);
    let size = (side(w), side(h));
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{g:?}").hash(&mut hasher);
    (w.to_bits(), h.to_bits()).hash(&mut hasher);
    // High bit set: never collides with decoded image ids.
    let id = hasher.finish() | (1 << 63);
    CACHE.with_borrow_mut(|(map, clock)| {
        *clock += 1;
        let now = *clock;
        if let Some(c) = map.get_mut(&id) {
            c.used = now;
            return (id, c.pixels.clone(), c.size);
        }
        if map.len() >= CACHE_LIMIT
            && let Some(&old) = map.iter().min_by_key(|(_, c)| c.used).map(|(k, _)| k)
        {
            map.remove(&old);
        }
        let pixels: Arc<[u8]> = Arc::from(rasterize(g, w, h, size.0, size.1));
        map.insert(id, Cached { pixels: pixels.clone(), size, used: now });
        (id, pixels, size)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::values::LengthPercentage as LP;

    fn paint(shape: GradientShape, stops: Vec<(Rgba, Option<LP>)>, repeating: bool) -> GradientPaint {
        GradientPaint { shape, stops, repeating, radius: [0.0; 4] }
    }

    fn px(img: &[u8], tw: u32, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * tw + x) * 4) as usize;
        [img[o], img[o + 1], img[o + 2], img[o + 3]]
    }

    #[test]
    fn linear_gradients_run_along_their_angle() {
        let (red, blue) = (Rgba::rgb(0xff0000), Rgba::rgb(0x0000ff));
        let down = paint(GradientShape::Linear { angle: 180.0 }, vec![(red, None), (blue, None)], false);
        let img = rasterize(&down, 10.0, 100.0, 10, 100);
        assert!(px(&img, 10, 5, 0)[0] > 240, "red at the top");
        assert!(px(&img, 10, 5, 99)[2] > 240, "blue at the bottom");
        let mid = px(&img, 10, 5, 50);
        assert!((100..160).contains(&mid[0]) && (100..160).contains(&mid[2]), "{mid:?}");
        let right = paint(GradientShape::Linear { angle: 90.0 }, vec![(red, None), (blue, None)], false);
        let img = rasterize(&right, 100.0, 10.0, 100, 10);
        assert!(px(&img, 100, 0, 5)[0] > 240 && px(&img, 100, 99, 5)[2] > 240);
    }

    #[test]
    fn stops_fill_in_and_repeat() {
        let p = stop_positions(&[(Rgba::BLACK, None), (Rgba::BLACK, None), (Rgba::BLACK, Some(LP::px(50.0))), (Rgba::BLACK, None)], 100.0);
        assert_eq!(p, vec![0.0, 0.25, 0.5, 1.0]);
        let back = stop_positions(&[(Rgba::BLACK, Some(LP::px(60.0))), (Rgba::BLACK, Some(LP::px(20.0)))], 100.0);
        assert_eq!(back, vec![0.6, 0.6], "a stop never goes backwards");
        let (black, white) = (Rgba::BLACK, Rgba::rgb(0xffffff));
        let stripes = paint(
            GradientShape::Linear { angle: 90.0 },
            vec![(black, Some(LP::ZERO)), (black, Some(LP::px(10.0))), (white, Some(LP::px(10.0))), (white, Some(LP::px(20.0)))],
            true,
        );
        let img = rasterize(&stripes, 100.0, 1.0, 100, 1);
        assert_eq!(px(&img, 100, 5, 0)[0], 0);
        assert_eq!(px(&img, 100, 15, 0)[0], 255);
        assert_eq!(px(&img, 100, 25, 0)[0], 0, "the pattern repeats");
    }

    #[test]
    fn radial_gradients_spread_from_the_centre() {
        let g = paint(
            GradientShape::Radial { circle: true, center: (LP { px: 0.0, percent: 50.0 }, LP { px: 0.0, percent: 50.0 }) },
            vec![(Rgba::rgb(0xffffff), None), (Rgba::BLACK, None)],
            false,
        );
        let img = rasterize(&g, 100.0, 100.0, 100, 100);
        assert!(px(&img, 100, 50, 50)[0] > 240, "white in the middle");
        assert!(px(&img, 100, 0, 0)[0] < 15, "black in the corners");
        let (_, a, _) = texture(&g, 100.0, 100.0);
        let (_, b, _) = texture(&g, 100.0, 100.0);
        assert!(Arc::ptr_eq(&a, &b), "rasters are cached");
    }
}
