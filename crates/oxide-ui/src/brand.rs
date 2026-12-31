//! Oxide's brand assets (`assets/icon/`): the window/app icon and the mark drawn on
//! internal pages. Chrome icons stay in [`crate::icons`]; these SVGs are only for brand
//! surfaces. `Favicon` is the small-size cut for 24 px and below; `Mark` is for larger
//! sizes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use oxide_core::image::{DecodedImage, own_svg};
use oxide_gfx::{ImageDraw, Rect};

use crate::ui::Ui;

const ICON_SVG: &[u8] = include_bytes!("../../../assets/icon/oxide-icon.svg");
const MARK_SVG: &[u8] = include_bytes!("../../../assets/icon/oxide-mark.svg");
const FAVICON_SVG: &[u8] = include_bytes!("../../../assets/icon/oxide-favicon.svg");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Brand {
    /// The full app icon (titanium chassis plus mark).
    Icon,
    /// The copper mark alone.
    Mark,
    /// The mark recut for 16–24 px.
    Favicon,
}

impl Brand {
    fn svg(self) -> &'static [u8] {
        match self {
            Brand::Icon => ICON_SVG,
            Brand::Mark => MARK_SVG,
            Brand::Favicon => FAVICON_SVG,
        }
    }

    /// The right glyph for a logical size: the favicon cut at 24 px and below.
    pub fn mark_for(size: f32) -> Brand {
        if size <= 24.0 { Brand::Favicon } else { Brand::Mark }
    }
}

type RasterCache = HashMap<(Brand, u32), Option<Arc<DecodedImage>>>;

thread_local! {
    static CACHE: RefCell<RasterCache> = RefCell::new(HashMap::new());
}

/// The asset rasterised with its longer side `px` pixels, cached per thread.
pub fn raster(brand: Brand, px: u32) -> Option<Arc<DecodedImage>> {
    CACHE.with(|c| c.borrow_mut().entry((brand, px)).or_insert_with(|| own_svg(brand.svg(), px).map(Arc::new)).clone())
}

/// Draws `brand` fitted into `rect` (aspect preserved, centred).
pub fn draw(ui: &mut Ui, brand: Brand, rect: Rect, opacity: f32) {
    // Rasterise at ≥3× the logical size (covers high-DPI displays), bucketed to powers of
    // two so resizing doesn't re-rasterise every frame.
    let px = ((rect.w.max(rect.h) * 3.0).ceil() as u32).next_power_of_two().clamp(32, 1024);
    let Some(img) = raster(brand, px) else { return };
    let aspect = img.width / img.height;
    let (w, h) = if rect.w / rect.h > aspect { (rect.h * aspect, rect.h) } else { (rect.w, rect.w / aspect) };
    let dst = Rect::new(rect.x + (rect.w - w) * 0.5, rect.y + (rect.h - h) * 0.5, w, h);
    ui.image(ImageDraw {
        id: img.id,
        version: img.version,
        width: img.raster_width,
        height: img.raster_height,
        pixels: img.pixels.clone(),
        rect: dst,
        uv: [0.0, 0.0, 1.0, 1.0],
        clip: Rect::EVERYTHING,
        round: dst,
        radii: [0.0; 4],
        cut: oxide_gfx::Cut::NONE,
        opacity,
        mask: None,
        filter: None,
        turn: None,
        behind: None,
    });
}

/// The window and taskbar icon (straight-alpha RGBA, as winit expects).
pub fn window_icon() -> Option<winit::window::Icon> {
    let img = own_svg(ICON_SVG, 256)?;
    let mut rgba = img.pixels.to_vec();
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    winit::window::Icon::from_rgba(rgba, img.raster_width, img.raster_height).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_assets_rasterise() {
        for b in [Brand::Icon, Brand::Mark, Brand::Favicon] {
            let img = raster(b, 64).expect("asset parses");
            assert_eq!(img.raster_width.max(img.raster_height), 64);
            // Something opaque was drawn (the copper mark).
            assert!(img.pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "{b:?} is empty");
        }
        assert!(window_icon().is_some());
    }
}
