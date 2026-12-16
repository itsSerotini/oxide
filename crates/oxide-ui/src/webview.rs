//! Renders a loaded page: runs layout (cached per tab and viewport width), paints the
//! display list into the viewport frame with culling and clips, and handles link
//! hover and clicks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::page::Page;
use oxide_core::TabId;
use oxide_gfx::{Color, FontRole, Quad, Rect, TextStyle, TextSystem};
use oxide_core::image::{DecodedImage, img_source};
use oxide_css::style::{BgSize, Cursor};
use oxide_gfx::ImageDraw;
use oxide_html::NodeId;
use oxide_layout::display::BgImage;
use oxide_layout::{DisplayList, FontSpec, LayoutStats, PaintItem, TextMeasurer};

use crate::shell::{Action, PageEvent};
use crate::ui::{Align, CursorKind, Ui, id};

/// Bridges layout's measurement API to the GPU text system, so pages are measured
/// with exactly the shaper that paints them.
pub struct PageMeasurer<'a> {
    pub text: &'a mut TextSystem,
    roles: HashMap<usize, FontRole>,
    baselines: HashMap<(u64, u64), f32>,
}

impl<'a> PageMeasurer<'a> {
    pub fn new(text: &'a mut TextSystem) -> Self {
        Self { text, roles: HashMap::new(), baselines: HashMap::new() }
    }

    fn style(&mut self, f: &FontSpec) -> TextStyle {
        let key = Arc::as_ptr(&f.family) as usize;
        let role = match self.roles.get(&key) {
            Some(r) => *r,
            None => {
                let r = self.text.resolve_family(&f.family);
                self.roles.insert(key, r);
                r
            }
        };
        font_style(f, role)
    }
}

fn font_style(f: &FontSpec, role: FontRole) -> TextStyle {
    TextStyle {
        size: f.size.max(1.0),
        line_height: f.line_height.max(1.0),
        weight: f.weight,
        role,
        tracking: if f.size > 0.0 { f.letter_spacing / f.size } else { 0.0 },
        wrap: None,
        italic: f.italic,
    }
}

impl TextMeasurer for PageMeasurer<'_> {
    fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
        let s = self.style(font);
        self.text.measure_width(&s, text).width
    }

    fn baseline(&mut self, font: &FontSpec) -> f32 {
        let s = self.style(font);
        let key = (
            (s.size.to_bits() as u64) << 32 | s.line_height.to_bits() as u64,
            Arc::as_ptr(&font.family) as u64 ^ (s.weight as u64) << 48 ^ (s.italic as u64) << 60,
        );
        if let Some(b) = self.baselines.get(&key) {
            return *b;
        }
        let b = self.text.measure_width(&s, "x").baseline;
        self.baselines.insert(key, b);
        b
    }
}

/// A page laid out for one viewport width.
pub struct CachedLayout {
    page: usize,
    width: f32,
    /// The page's image-store version the layout used (intrinsic sizes).
    images: u64,
    pub list: Arc<DisplayList>,
    pub stats: LayoutStats,
    pub time: Duration,
}

/// Lays out `page` for `width`, reusing the previous result when nothing changed.
pub fn layout_for(cache: &mut HashMap<TabId, CachedLayout>, tab: TabId, page: &Arc<Page>, width: f32, height: f32, text: &mut TextSystem) -> Arc<DisplayList> {
    let key = Arc::as_ptr(page) as usize;
    let width = width.floor();
    let images = page.images.version();
    if let Some(c) = cache.get(&tab)
        && c.page == key && c.width == width && c.images == images {
            return c.list.clone();
        }
    let t = Instant::now();
    let mut m = PageMeasurer::new(text);
    let sizes = |n: NodeId| node_image(page, n).map(|i| (i.width, i.height));
    let (list, stats) = oxide_layout::layout_document_with(&page.document, &page.styles, &page.form, width, height, &mut m, &sizes);
    let time = t.elapsed();
    tracing::info!(
        url = %page.url,
        width,
        boxes = stats.boxes,
        items = stats.paint_items,
        height = list.height,
        ms = time.as_secs_f32() * 1000.0,
        "layout"
    );
    let list = Arc::new(list);
    cache.insert(tab, CachedLayout { page: key, width, images, list: list.clone(), stats, time });
    list
}

fn color(c: oxide_css::values::Rgba) -> Color {
    Color::rgba(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, c.a as f32 / 255.0)
}

/// Paints the display list into `frame`, scrolled by `scroll`. Returns the content height.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    ui: &mut Ui,
    tab: TabId,
    page: &Page,
    list: &DisplayList,
    frame: Rect,
    scroll: f32,
    actions: &mut Vec<Action>,
) -> f32 {
    let canvas = list.background.map_or(Color::WHITE, color);
    ui.fill(frame, Color::rgba(canvas.r, canvas.g, canvas.b, 1.0), 0.0);

    let (top, bottom) = (scroll, scroll + frame.h);
    let to_screen = |x: f32, y: f32| (frame.x + x, frame.y + y - scroll);
    let mut clips: Vec<Rect> = Vec::new();
    let mut roles: HashMap<usize, FontRole> = HashMap::new();
    for item in &list.items {
        if let Some((y0, y1)) = item.y_range()
            && (y1 < top || y0 > bottom) {
                continue;
            }
        match item {
            PaintItem::Rect { rect, color: c, radius } => {
                let (x, y) = to_screen(rect.x, rect.y);
                ui.fill(Rect::new(x, y, rect.w, rect.h), color(*c), *radius);
            }
            PaintItem::Border { rect, paint } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                let [t, rt, b, l] = paint.widths;
                let uniform = paint.widths.iter().all(|w| *w == t) && paint.colors.iter().all(|c| *c == paint.colors[0]);
                if uniform && paint.radius > 0.0 {
                    ui.quad(Quad::rect(r, Color::TRANSPARENT).radius(paint.radius).border(t, color(paint.colors[0])));
                } else {
                    let edges = [
                        (Rect::new(r.x, r.y, r.w, t), paint.colors[0]),
                        (Rect::new(r.right() - rt, r.y, rt, r.h), paint.colors[1]),
                        (Rect::new(r.x, r.bottom() - b, r.w, b), paint.colors[2]),
                        (Rect::new(r.x, r.y, l, r.h), paint.colors[3]),
                    ];
                    for (er, c) in edges {
                        if er.w > 0.0 && er.h > 0.0 && c.a > 0 {
                            ui.fill(er, color(c), 0.0);
                        }
                    }
                }
            }
            PaintItem::Text { x, y, text, font, color: c, .. } => {
                let key = Arc::as_ptr(&font.family) as usize;
                let role = *roles.entry(key).or_insert_with(|| ui.text.resolve_family(&font.family));
                let style = font_style(font, role);
                let (sx, sy) = to_screen(*x, *y);
                ui.text_at(&style, text, sx, sy, color(*c));
            }
            PaintItem::Placeholder { rect } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.12)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.25)));
            }
            PaintItem::Image { rect, node } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                match node_image(page, *node) {
                    Some(img) => ui.image(draw(&img, r, [0.0, 0.0, 1.0, 1.0], 0.0, None)),
                    // Still loading (or broken): a quiet placeholder of the right size.
                    None if r.w >= 8.0 && r.h >= 8.0 => {
                        ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.08)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.2)))
                    }
                    None => {}
                }
            }
            PaintItem::BackgroundImage { rect, image } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                if let Some(img) = page.base.join(&image.url).ok().and_then(|u| page.images.get(u.as_str())) {
                    paint_background(ui, &img, r, image);
                }
            }
            PaintItem::PushClip(rect) => {
                let (x, y) = to_screen(rect.x, rect.y);
                clips.push(ui.push_clip(Rect::new(x, y, rect.w, rect.h)));
            }
            PaintItem::PopClip => {
                if let Some(prev) = clips.pop() {
                    ui.restore_clip(prev);
                }
            }
        }
    }
    while let Some(prev) = clips.pop() {
        ui.restore_clip(prev);
    }

    // Links: pointer cursor, status pill with the target, click to follow.
    let resp = ui.interact(id(("page", tab)), frame, false);
    let hovered_link = ui
        .input
        .mouse
        .filter(|m| frame.contains(*m) && resp.hovered)
        .and_then(|m| list.link_at(m.x - frame.x, m.y - frame.y + scroll));
    let mut link_url = None;
    if let Some(node) = hovered_link {
        ui.cursor = CursorKind::Pointer;
        let href = page.document.element(node).and_then(|e| e.attr("href")).unwrap_or("");
        if let Ok(url) = page.url.join(href.trim()) {
            status_pill(ui, frame, url.as_str());
            link_url = Some(url.to_string());
        }
    }
    // The element under the pointer drives :hover, the cursor and DOM pointer events.
    let pointer = ui.input.mouse.filter(|m| frame.contains(*m) && resp.hovered).map(|m| list.hit_at(m.x - frame.x, m.y - frame.y + scroll));
    if let Some(node) = pointer {
        actions.push(Action::PageInput { tab, event: PageEvent::Hover(node) });
        if resp.press_started {
            actions.push(Action::PageInput { tab, event: PageEvent::Down(node) });
        }
        if ui.input.released {
            actions.push(Action::PageInput { tab, event: PageEvent::Up(node) });
        }
        match node.and_then(|n| page.styles.get(n)).map(|s| s.cursor) {
            Some(Cursor::Pointer) => ui.cursor = CursorKind::Pointer,
            Some(Cursor::Text) => ui.cursor = CursorKind::Text,
            Some(Cursor::EwResize | Cursor::ColResize) => ui.cursor = CursorKind::ResizeEw,
            Some(Cursor::Default) if hovered_link.is_none() => ui.cursor = CursorKind::Default,
            _ => {}
        }
    }
    // Clicks go to the element under the pointer; scripts get the first say.
    if resp.clicked
        && let Some(m) = ui.input.mouse
    {
        let target = list.hit_at(m.x - frame.x, m.y - frame.y + scroll);
        actions.push(Action::PageClick { tab, node: target, link: link_url, new_tab: ui.input.modifier_new_tab });
    }
    list.height
}

/// The hovered link's URL, bottom-left of the viewport (as browsers do).
fn status_pill(ui: &mut Ui, frame: Rect, url: &str) {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let style = tk.type_.url;
    let w = (ui.measure(&style, url).width + tk.space.s4).min(frame.w * 0.6);
    let r = Rect::new(frame.x + tk.space.s2, frame.bottom() - tk.space.s8 - tk.space.s2, w.ceil(), tk.space.s8);
    ui.quad(Quad::shadow(r.translate(0.0, 2.0), tk.radius.md, 8.0, p.shadow.fade(0.5)));
    ui.panel(r, p.bg_elevated, tk.radius.md, p.border_strong);
    ui.label(&style, url, r.inset_xy(tk.space.s2, 0.0), p.text_secondary, Align::Start, Some(p.bg_elevated));
}

/// The decoded image an `<img>` element shows, once loaded.
fn node_image(page: &Page, n: NodeId) -> Option<Arc<DecodedImage>> {
    let url = img_source(&page.document, n, &page.base)?;
    page.images.get(url.as_str())
}

fn draw(img: &DecodedImage, rect: Rect, uv: [f32; 4], radius: f32, mask: Option<Color>) -> ImageDraw {
    ImageDraw {
        id: img.id,
        width: img.raster_width,
        height: img.raster_height,
        pixels: img.pixels.clone(),
        rect,
        uv,
        clip: Rect::EVERYTHING,
        radius,
        opacity: 1.0,
        mask,
    }
}

/// Tile size, position and repetition for a CSS background or mask layer (CSS
/// Backgrounds §3.6–3.9), drawn as one quad with repeating texture coordinates.
fn paint_background(ui: &mut Ui, img: &DecodedImage, area: Rect, layer: &BgImage) {
    let (iw, ih) = (img.width.max(1.0), img.height.max(1.0));
    let (tw, th) = match layer.size {
        BgSize::Auto => (iw, ih),
        BgSize::Cover => {
            let k = (area.w / iw).max(area.h / ih);
            (iw * k, ih * k)
        }
        BgSize::Contain => {
            let k = (area.w / iw).min(area.h / ih);
            (iw * k, ih * k)
        }
        BgSize::Explicit(w, h) => match (w.lp(), h.lp()) {
            (Some(w), Some(h)) => (w.resolve(area.w), h.resolve(area.h)),
            (Some(w), None) => {
                let w = w.resolve(area.w);
                (w, ih * w / iw)
            }
            (None, Some(h)) => {
                let h = h.resolve(area.h);
                (iw * h / ih, h)
            }
            (None, None) => (iw, ih),
        },
    };
    if tw < 0.5 || th < 0.5 {
        return;
    }
    // Percentages position the tile's own point at the box's point.
    let ox = area.x + layer.position.0.resolve(area.w - tw);
    let oy = area.y + layer.position.1.resolve(area.h - th);
    let (x0, x1, u0, u1) = if layer.repeat.0 {
        (area.x, area.right(), (area.x - ox) / tw, (area.right() - ox) / tw)
    } else {
        (ox, ox + tw, 0.0, 1.0)
    };
    let (y0, y1, v0, v1) = if layer.repeat.1 {
        (area.y, area.bottom(), (area.y - oy) / th, (area.bottom() - oy) / th)
    } else {
        (oy, oy + th, 0.0, 1.0)
    };
    let dest = Rect::new(x0, y0, x1 - x0, y1 - y0);
    let prev = ui.push_clip(area);
    let mask = layer.mask.map(color);
    ui.image(draw(img, dest, [u0, v0, u1, v1], if layer.repeat == (true, true) { layer.radius } else { 0.0 }, mask));
    ui.restore_clip(prev);
}
