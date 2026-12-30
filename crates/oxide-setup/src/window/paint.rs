//! Drawing with Direct2D and DirectWrite, which Windows has: in software, so that it is the
//! same on a computer without a graphics driver.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::{BOOL, HSTRING, Result, w};
use windows_numerics::Vector2;

use super::look::Type;

/// Left, top, width and height.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Area(pub f32, pub f32, pub f32, pub f32);

impl Area {
    pub fn inset(self, d: f32) -> Self {
        Self(self.0 + d, self.1 + d, self.2 - 2.0 * d, self.3 - 2.0 * d)
    }

    fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.0, top: self.1, right: self.0 + self.2, bottom: self.1 + self.3 }
    }
}

pub struct Painter {
    target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    family: HSTRING,
    brushes: RefCell<HashMap<u32, ID2D1SolidColorBrush>>,
}

fn color(rgb: u32) -> D2D1_COLOR_F {
    let c = |shift: u32| (rgb >> shift & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: c(16), g: c(8), b: c(0), a: 1.0 }
}

impl Painter {
    pub fn new() -> Result<Self> {
        // SAFETY: plain COM calls on objects that live as long as they are used.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = factory.CreateDCRenderTarget(&props)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            // The browser's own order (`oxide-gfx/src/text.rs`), as far as Windows has them.
            let mut fonts = None;
            write.GetSystemFontCollection(&mut fonts, false)?;
            let has = |name: &HSTRING| {
                let (mut i, mut there) = (0, BOOL(0));
                fonts.as_ref().is_some_and(|f| f.FindFamilyName(name, &mut i, &mut there).is_ok() && there.as_bool())
            };
            let names = ["Inter", "Inter Variable", "Segoe UI Variable Text", "Segoe UI Variable", "Segoe UI"].map(HSTRING::from);
            let family = names.into_iter().find(has).unwrap_or_else(|| HSTRING::from("Segoe UI"));
            Ok(Self { target, write, family, brushes: RefCell::default() })
        }
    }

    pub fn family(&self) -> &HSTRING {
        &self.family
    }

    fn layout(&self, text: &str, (size, line, weight): Type, scale: f32, width: f32, center: bool) -> Result<IDWriteTextLayout> {
        let text: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: as above.
        unsafe {
            let f = self.write.CreateTextFormat(
                &self.family,
                None,
                DWRITE_FONT_WEIGHT(weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size * scale,
                w!("en"),
            )?;
            f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line * scale, line * scale * 0.5 + size * scale * 0.36)?;
            if center {
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            }
            self.write.CreateTextLayout(&text, &f, width.max(1.0), 10_000.0)
        }
    }

    /// The width and height of `text`, in lines of at most `width`.
    pub fn measure(&self, text: &str, t: Type, scale: f32, width: f32) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: as above.
        match self.layout(text, t, scale, width, false).and_then(|l| unsafe { l.GetMetrics(&mut m) }) {
            Ok(()) => (m.widthIncludingTrailingWhitespace, m.height),
            Err(_) => (width, t.1 * scale),
        }
    }

    /// Paints into `area` of `dc`, whose corner is then at 0, 0.
    pub fn paint(&self, dc: HDC, area: &RECT, back: u32, f: impl FnOnce(&Canvas) -> Result<()>) -> Result<()> {
        // SAFETY: as above; what is begun is ended.
        unsafe {
            self.target.BindDC(dc, area)?;
            self.target.BeginDraw();
            self.target.Clear(Some(&color(back)));
            let done = f(&Canvas(self));
            let ended = self.target.EndDraw(None, None);
            if ended.is_err() {
                self.brushes.borrow_mut().clear();
            }
            done.and(ended)
        }
    }

    fn brush(&self, rgb: u32) -> Result<ID2D1SolidColorBrush> {
        if let Some(b) = self.brushes.borrow().get(&rgb) {
            return Ok(b.clone());
        }
        // SAFETY: as above.
        let b = unsafe { self.target.CreateSolidColorBrush(&color(rgb), None)? };
        self.brushes.borrow_mut().insert(rgb, b.clone());
        Ok(b)
    }
}

pub struct Canvas<'a>(&'a Painter);

impl Canvas<'_> {
    pub fn fill(&self, a: Area, rgb: u32, radius: f32) -> Result<()> {
        let r = D2D1_ROUNDED_RECT { rect: a.d2d(), radiusX: radius, radiusY: radius };
        // SAFETY: between the beginning and the end of a drawing.
        unsafe { self.0.target.FillRoundedRectangle(&r, &self.0.brush(rgb)?) };
        Ok(())
    }

    pub fn line(&self, a: Area, rgb: u32, radius: f32, width: f32) -> Result<()> {
        let r = D2D1_ROUNDED_RECT { rect: a.inset(width * 0.5).d2d(), radiusX: radius, radiusY: radius };
        // SAFETY: as above.
        unsafe { self.0.target.DrawRoundedRectangle(&r, &self.0.brush(rgb)?, width, None) };
        Ok(())
    }

    pub fn stroke(&self, from: (f32, f32), to: (f32, f32), rgb: u32, width: f32) -> Result<()> {
        let p = |(x, y)| Vector2 { X: x, Y: y };
        // SAFETY: as above.
        unsafe { self.0.target.DrawLine(p(from), p(to), &self.0.brush(rgb)?, width, None) };
        Ok(())
    }

    pub fn text(&self, s: &str, t: Type, scale: f32, a: Area, rgb: u32, center: bool) -> Result<()> {
        let layout = self.0.layout(s, t, scale, a.2, center)?;
        // SAFETY: as above.
        unsafe { self.0.target.DrawTextLayout(Vector2 { X: a.0, Y: a.1 }, &layout, &self.0.brush(rgb)?, D2D1_DRAW_TEXT_OPTIONS_CLIP) };
        Ok(())
    }
}
