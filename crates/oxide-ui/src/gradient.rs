//! CSS gradients, rasterised on the CPU into small textures and drawn through the image
//! pipeline. That handles every angle, radial shapes and repeating gradients without a
//! dedicated shader; gradients are smooth, so a texture smaller than the box (scaled up
//! with linear filtering) looks the same.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use oxide_css::color::Space;
use oxide_css::paint::{ColorStop, Gradient, GradientShape, RadialSize};
use oxide_css::values::{ColorValue, Rgba};

/// Largest texture side (logical px); larger boxes are scaled up from it.
const MAX_SIDE: u32 = 512;
/// How many pixels are worked out in a frame before the rest is done roughly: a page can
/// have any number of large gradients.
const FRAME_PIXELS: usize = 24 << 20;
const ROUGH_SIDE: u32 = 32;
/// Rasters kept for reuse across frames.
const CACHE_LIMIT: usize = 128;

/// Stop positions as fractions of the gradient length, filled in per CSS Images §3.5:
/// missing first/last are 0/1, missing ones in between are spread evenly, and no stop
/// is before the previous one.
fn stop_positions(stops: &[ColorStop], length: f32) -> Vec<f32> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops.iter().map(|s| s.position.map(|p| p.resolve(length) / length.max(1e-3))).collect();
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

/// The radii of the last ellipse (`0/0` for a middle on the edge is made harmless).
fn radii(circle: bool, size: &RadialSize, (cx, cy): (f32, f32), (w, h): (f32, f32)) -> (f32, f32) {
    let (l, r, t, b) = (cx.abs(), (w - cx).abs(), cy.abs(), (h - cy).abs());
    let far = (l.max(r), t.max(b));
    // A side is no nearer than the edge it is on, also from outside.
    let near = (l.min(r), t.min(b));
    let round = |r: f32| (r, r);
    let corner = |(x, y): (f32, f32)| x.hypot(y);
    // The ellipse to a corner has the shape of the one to the sides.
    let through = |(x, y): (f32, f32)| (x * std::f32::consts::SQRT_2, y * std::f32::consts::SQRT_2);
    let (rx, ry) = match (size, circle) {
        (RadialSize::ClosestSide, true) => round(near.0.min(near.1)),
        (RadialSize::ClosestSide, false) => near,
        (RadialSize::FarthestSide, true) => round(far.0.max(far.1)),
        (RadialSize::FarthestSide, false) => far,
        (RadialSize::ClosestCorner, true) => round(corner(near)),
        (RadialSize::ClosestCorner, false) => through(near),
        (RadialSize::FarthestCorner, true) => round(corner(far)),
        (RadialSize::FarthestCorner, false) => through(far),
        (RadialSize::Radii(x, y), _) => (x.resolve(w), y.resolve(h)),
    };
    (rx.max(1e-3), ry.max(1e-3))
}

/// How many stops one between two others is made of, where colours aren't mixed in sRGB.
const FINE: usize = 16;

/// The colours of `g`'s stops, premultiplied, and where they are. Between two that aren't
/// mixed in sRGB there are others.
fn stops(g: &Gradient, current: Rgba, length: f32) -> (Vec<[f32; 4]>, Vec<f32>) {
    let own = |c: ColorValue| if let ColorValue::Rgba(c) = c { c } else { current };
    let float = |c: Rgba| [c.r, c.g, c.b, c.a].map(|v| f32::from(v) / 255.0);
    let pre = |[r, g, b, a]: [f32; 4]| [r * a, g * a, b * a, a];
    let pos = stop_positions(&g.stops, length);
    let colors: Vec<[f32; 4]> = g.stops.iter().map(|s| float(own(s.color))).collect();
    if g.mix.space == Space::Srgb {
        return (colors.into_iter().map(pre).collect(), pos);
    }
    let mut out = (vec![pre(colors[0])], vec![pos[0]]);
    for i in 1..colors.len() {
        let (a, b, from, to) = (colors[i - 1], colors[i], pos[i - 1], pos[i]);
        for k in 1..=FINE {
            let t = k as f32 / FINE as f32;
            out.0.push(pre(if k == FINE { b } else { oxide_css::color::mixed(a, b, t, g.mix) }));
            out.1.push(from + (to - from) * t);
        }
    }
    out
}

/// The premultiplied colour of `g` at each point of a box of `w` × `h`.
pub fn colors(g: &Gradient, current: Rgba, w: f32, h: f32) -> impl Fn(f32, f32) -> [f32; 4] {
    let (w, h) = (w.max(1.0), h.max(1.0));
    // t(x, y) along the gradient and the length stop positions resolve against.
    let (length, t_at): (f32, Box<dyn Fn(f32, f32) -> f32>) = match &g.shape {
        GradientShape::Linear { angle } => {
            let (s, c) = angle.to_radians().sin_cos();
            let len = (w * s).abs() + (h * c).abs();
            let (cx, cy) = (w / 2.0, h / 2.0);
            (len, Box::new(move |x, y| ((x - cx) * s - (y - cy) * c) / len.max(1e-3) + 0.5))
        }
        GradientShape::Radial { circle, size, center } => {
            let (cx, cy) = (center.0.resolve(w), center.1.resolve(h));
            let (rx, ry) = radii(*circle, size, (cx, cy), (w, h));
            (rx, Box::new(move |x, y| ((x - cx) / rx).hypot((y - cy) / ry)))
        }
        GradientShape::Conic { from, center } => {
            let (cx, cy, from) = (center.0.resolve(w), center.1.resolve(h), from / 360.0);
            (1.0, Box::new(move |x, y| ((x - cx).atan2(cy - y) / std::f32::consts::TAU - from).rem_euclid(1.0)))
        }
    };
    let ((colors, pos), repeating) = (stops(g, current, length), g.repeating);
    move |x, y| sample(&colors, &pos, t_at(x, y), repeating)
}

/// Rasterises `g` for a box of `w` × `h` (CSS px) into premultiplied RGBA8 at the
/// given texture size.
pub fn rasterize(g: &Gradient, current: Rgba, w: f32, h: f32, tw: u32, th: u32) -> Vec<u8> {
    let (w, h) = (w.max(1.0), h.max(1.0));
    let color_at = colors(g, current, w, h);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for j in 0..th {
        let y = (j as f32 + 0.5) / th as f32 * h;
        for i in 0..tw {
            let x = (i as f32 + 0.5) / tw as f32 * w;
            let c = color_at(x, y);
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
    static SPENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Another frame begins.
pub fn begin_frame() {
    SPENT.set(0);
}

/// A cached raster of `g` for a `w` × `h` box: (texture id, pixels, texture size).
pub fn texture(g: &Gradient, current: Rgba, w: f32, h: f32) -> (u64, Arc<[u8]>, (u32, u32)) {
    let sized = |most: u32| [w, h].map(|v| (v.ceil().max(1.0) as u32).min(most));
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{g:?} {current:?}").hash(&mut hasher);
    (w.to_bits(), h.to_bits()).hash(&mut hasher);
    // High bit set: never collides with decoded image ids.
    let fine = hasher.finish() | (1 << 63);
    ROUGH_SIDE.hash(&mut hasher);
    let rough = hasher.finish() | (1 << 63);
    CACHE.with_borrow_mut(|(map, clock)| {
        // (A rough one only for as long as there is no time for more.)
        let (id, most) = if map.contains_key(&fine) || SPENT.get() <= FRAME_PIXELS { (fine, MAX_SIDE) } else { (rough, ROUGH_SIDE) };
        let size: (u32, u32) = sized(most).into();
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
        let pixels: Arc<[u8]> = Arc::from(rasterize(g, current, w, h, size.0, size.1));
        SPENT.set(SPENT.get().saturating_add((size.0 * size.1) as usize));
        map.insert(id, Cached { pixels: pixels.clone(), size, used: now });
        (id, pixels, size)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxide_css::paint::MixIn;
    use oxide_css::values::LengthPercentage as LP;

    fn stop((c, position): (Rgba, Option<LP>)) -> ColorStop {
        ColorStop { color: ColorValue::Rgba(c), position }
    }

    fn paint(shape: GradientShape, stops: Vec<(Rgba, Option<LP>)>, repeating: bool) -> Gradient {
        Gradient { shape, stops: stops.into_iter().map(stop).collect(), repeating, mix: MixIn::default() }
    }

    fn rasterize(g: &Gradient, w: f32, h: f32, tw: u32, th: u32) -> Vec<u8> {
        super::rasterize(g, Rgba::BLACK, w, h, tw, th)
    }

    fn stop_positions(stops: &[(Rgba, Option<LP>)], length: f32) -> Vec<f32> {
        super::stop_positions(&stops.iter().copied().map(stop).collect::<Vec<_>>(), length)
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
            GradientShape::Radial {
                circle: true,
                size: Default::default(),
                center: (LP { px: 0.0, percent: 50.0 }, LP { px: 0.0, percent: 50.0 }),
            },
            vec![(Rgba::rgb(0xffffff), None), (Rgba::BLACK, None)],
            false,
        );
        let img = rasterize(&g, 100.0, 100.0, 100, 100);
        assert!(px(&img, 100, 50, 50)[0] > 240, "white in the middle");
        assert!(px(&img, 100, 0, 0)[0] < 15, "black in the corners");
        let (_, a, _) = texture(&g, Rgba::BLACK, 100.0, 100.0);
        let (_, b, _) = texture(&g, Rgba::BLACK, 100.0, 100.0);
        assert!(Arc::ptr_eq(&a, &b), "rasters are cached");
    }

    #[test]
    fn conic_gradients_go_around() {
        let half = LP { px: 0.0, percent: 50.0 };
        let (red, blue) = (Rgba::rgb(0xff0000), Rgba::rgb(0x0000ff));
        let quarter = Some(LP { px: 0.0, percent: 25.0 });
        let pie = GradientShape::Conic { from: 0.0, center: (half, half) };
        let g = paint(pie, vec![(red, None), (red, quarter), (blue, quarter), (blue, None)], false);
        let img = rasterize(&g, 100.0, 100.0, 100, 100);
        assert_eq!(px(&img, 100, 80, 20), [255, 0, 0, 255], "the first quarter is on the top right");
        for (x, y) in [(80, 80), (20, 80), (20, 20)] {
            assert_eq!(px(&img, 100, x, y), [0, 0, 255, 255]);
        }
    }

    #[test]
    fn colours_are_mixed_where_told() {
        let across = |mix| Gradient {
            mix,
            ..paint(GradientShape::Linear { angle: 90.0 }, vec![(Rgba::rgb(0xffff00), None), (Rgba::rgb(0x0000ff), None)], false)
        };
        let middle = |space, way| px(&rasterize(&across(MixIn { space, way }), 101.0, 1.0, 101, 1), 101, 50, 0);
        assert!(middle(Space::Srgb, "shorter")[..3].iter().all(|v| (125..=130).contains(v)));
        let (light, lab) = (middle(Space::Linear, "shorter"), middle(Space::Oklab, "shorter"));
        let (long, down) = (middle(Space::Oklch, "increasing"), middle(Space::Oklch, "decreasing"));
        assert!(light[0] > 180, "{light:?}");
        assert!(lab[1] > lab[0] && lab[2] > 160, "{lab:?}");
        assert!(long[1] > 160 && long[0] < 60, "through green: {long:?}");
        assert_eq!(long, middle(Space::Oklch, "shorter"));
        assert!(down[0] > 180 && down[1] < 140, "through red: {down:?}");
        assert_eq!(down, middle(Space::Oklch, "longer"));
    }

    #[test]
    fn radial_sizes() {
        // From (20, 30) in 100 x 200.
        let at = |circle, size| {
            let r = radii(circle, &size, (20.0, 30.0), (100.0, 200.0));
            (r.0.round(), r.1.round())
        };
        assert_eq!((at(true, RadialSize::ClosestSide), at(false, RadialSize::ClosestSide)), ((20.0, 20.0), (20.0, 30.0)));
        assert_eq!((at(true, RadialSize::FarthestSide), at(false, RadialSize::FarthestSide)), ((170.0, 170.0), (80.0, 170.0)));
        assert_eq!((at(true, RadialSize::ClosestCorner), at(false, RadialSize::ClosestCorner)), ((36.0, 36.0), (28.0, 42.0)));
        assert_eq!((at(true, RadialSize::FarthestCorner), at(false, RadialSize::FarthestCorner)), ((188.0, 188.0), (113.0, 240.0)));
        assert_eq!(at(false, RadialSize::Radii(LP::px(7.0), LP { px: 0.0, percent: 50.0 })), (7.0, 100.0));
        assert_eq!(radii(true, &RadialSize::ClosestSide, (0.0, 0.0), (1.0, 1.0)), (1e-3, 1e-3));
    }

    #[test]
    fn any_number_of_large_gradients_is_soon_done() {
        begin_frame();
        let t = std::time::Instant::now();
        for i in 0..4000 {
            let g = paint(GradientShape::Linear { angle: 3.0 }, vec![(Rgba::BLACK, None), (Rgba::rgb(i), None)], false);
            texture(&g, Rgba::BLACK, 3000.0, 2000.0);
        }
        assert!(SPENT.get() < FRAME_PIXELS + (5 << 20) && t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
        begin_frame();
    }
}
