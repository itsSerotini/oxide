//! A small immediate-mode layer over [`Scene`]: hit testing, interaction states,
//! focus traversal and token-driven painting helpers.
//!
//! Hover resolves against the previous frame's topmost hit, so overlays registered later
//! in a frame (the command palette) shadow everything beneath them.

use std::hash::{Hash, Hasher};
use std::time::Instant;

use oxide_gfx::{Color, Point, Quad, Rect, Scene, TextItem, TextMetrics, TextStyle, TextSystem};

use crate::icons::{self, Icon};
use crate::motion::Animations;
use crate::tokens::Theme;

pub type Id = u64;

/// Stable id from any hashable key.
pub fn id(key: impl Hash) -> Id {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

const HOVER: u64 = 0x9e37_79b9_7f4a_7c15;
const PRESS: u64 = 0xc2b2_ae3d_27d4_eb4f;

/// Input gathered since the last frame, in logical pixels.
#[derive(Debug, Default, Clone)]
pub struct Input {
    pub mouse: Option<Point>,
    pub mouse_moved: bool,
    pub down: bool,
    pub pressed: bool,
    pub released: bool,
    pub double_click: bool,
    /// Wheel delta; positive scrolls content up (towards the end).
    pub scroll: f32,
    /// The same sideways (Shift and the wheel, tilting wheels, touchpads).
    pub scroll_x: f32,
    /// The other buttons that went down or up over the window (1: middle, 2: right).
    pub other_buttons: Vec<(u16, bool)>,
    /// Enter/Space on the keyboard-focused control.
    pub activate: bool,
    /// Ctrl/Cmd held: links open in a new tab.
    pub modifier_new_tab: bool,
    /// Shift held (extends text selections).
    pub shift: bool,
}

impl Input {
    /// Clears per-frame edges, keeping position and button state.
    pub fn end_frame(&mut self) {
        self.mouse_moved = false;
        self.pressed = false;
        self.released = false;
        self.double_click = false;
        self.scroll = 0.0;
        self.scroll_x = 0.0;
        self.other_buttons.clear();
        self.activate = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Default,
    Text,
    ResizeEw,
    ResizeNs,
    Pointer,
}

/// Interaction state that survives between frames.
#[derive(Debug, Default)]
pub struct UiState {
    pub hot: Option<Id>,
    pub active: Option<Id>,
    pub focus: Option<Id>,
    pub focus_visible: bool,
    pub focus_order: Vec<Id>,
    pub anim: Animations,
}

impl UiState {
    /// Moves keyboard focus through last frame's focusable controls.
    pub fn cycle_focus(&mut self, backwards: bool) {
        let n = self.focus_order.len();
        if n == 0 {
            return;
        }
        let cur = self.focus.and_then(|f| self.focus_order.iter().position(|&x| x == f));
        let next = match (cur, backwards) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.focus = Some(self.focus_order[next]);
        self.focus_visible = true;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Response {
    pub hovered: bool,
    /// Held down with the pointer still over it.
    pub pressed: bool,
    /// Pointer went down on it this frame.
    pub press_started: bool,
    /// Released over it, or activated from the keyboard.
    pub clicked: bool,
    pub focused: bool,
    /// Animated 0..1 hover amount.
    pub hover_t: f32,
    /// Animated 0..1 press amount.
    pub press_t: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

/// Layers a frame's pages may use.
pub const PAGE_LAYERS: usize = 64;

pub struct Ui<'a> {
    pub scene: &'a mut Scene,
    pub text: &'a mut TextSystem,
    pub theme: Theme,
    pub input: &'a Input,
    pub state: &'a mut UiState,
    pub now: Instant,
    pub cursor: CursorKind,
    /// Screen pixels per px.
    pub scale: f32,
    layer: usize,
    /// In a page: the text on this layer. A layer's text is above its boxes, so a box
    /// that covers some goes on the next one.
    under: Option<Vec<Rect>>,
    /// The pointer is over something above what is being drawn: nothing reacts to it.
    pub covered: bool,
    clip: Rect,
    next_hot: Option<Id>,
    focus_order: Vec<Id>,
    drag_regions: Vec<Rect>,
    /// Set by widgets that need another frame (e.g. hover resolved late).
    pub wants_redraw: bool,
    /// The time pages' animations are at ([`oxide_css::animate::clock`]).
    pub clock: f64,
    /// Whether they move, and when they next do.
    animates: bool,
    wake: Option<f64>,
}

impl<'a> Ui<'a> {
    pub fn new(
        scene: &'a mut Scene,
        text: &'a mut TextSystem,
        theme: Theme,
        input: &'a Input,
        state: &'a mut UiState,
        now: Instant,
    ) -> Self {
        scene.clear();
        let focus_order = std::mem::take(&mut state.focus_order);
        Ui {
            scene,
            text,
            theme,
            input,
            state,
            now,
            cursor: CursorKind::Default,
            scale: 1.0,
            layer: 0,
            under: None,
            covered: false,
            clip: Rect::EVERYTHING,
            next_hot: None,
            focus_order: {
                let mut v = focus_order;
                v.clear();
                v
            },
            drag_regions: Vec::new(),
            wants_redraw: false,
            clock: oxide_css::animate::clock(),
            animates: false,
            wake: None,
        }
    }

    /// Commits this frame's hit testing. Returns true if another frame is needed.
    pub fn finish(mut self) -> UiOutcome {
        let hot_changed = self.state.hot != self.next_hot;
        self.state.hot = self.next_hot;
        if self.input.released || !self.input.down {
            self.state.active = None;
        }
        if let Some(f) = self.state.focus
            && !self.focus_order.contains(&f)
        {
            self.state.focus = None;
        }
        self.state.focus_order = std::mem::take(&mut self.focus_order);
        let animating = self.state.anim.take_active();
        let over_drag = self.input.mouse.is_some_and(|m| self.drag_regions.iter().any(|r| r.contains(m)));
        UiOutcome {
            redraw: hot_changed || animating || self.wants_redraw,
            animates: self.animates,
            wake: self.wake.map(|at| self.now + std::time::Duration::from_secs_f64((at - self.clock).clamp(0.0, 1e6))),
            animating,
            cursor: self.cursor,
            in_drag_region: over_drag && self.state.hot.is_none(),
        }
    }

    /// Something in a page looks different at `at`, on the page's clock (`None`: never):
    /// a frame is painted then.
    pub fn animate_at(&mut self, at: Option<f64>) {
        match at {
            Some(at) if at <= self.clock => self.animates = true,
            Some(at) => self.wake = Some(self.wake.map_or(at, |w| w.min(at))),
            None => {}
        }
    }

    // ---- layout state -------------------------------------------------------------------

    pub fn set_layer(&mut self, layer: usize) {
        self.layer = layer;
    }

    /// From here on things are drawn in order: what comes later covers earlier text too.
    pub fn begin_page(&mut self, layer: usize) {
        self.layer = layer.min(PAGE_LAYERS - 1);
        self.under = Some(Vec::new());
    }

    pub fn end_page(&mut self) {
        self.under = None;
    }

    pub fn layer(&self) -> usize {
        self.layer
    }

    /// Something opaque is about to cover `r`.
    fn cover(&mut self, r: Rect) {
        if let Some(under) = &mut self.under
            && self.layer + 1 < PAGE_LAYERS
            && under.iter().any(|t| t.x < r.right() && r.x < t.right() && t.y < r.bottom() && r.y < t.bottom())
        {
            under.clear();
            self.layer += 1;
        }
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    /// Narrows the clip; returns the previous one for [`Ui::restore_clip`].
    pub fn push_clip(&mut self, r: Rect) -> Rect {
        let prev = self.clip;
        self.clip = self.clip.intersect(&r);
        prev
    }

    pub fn restore_clip(&mut self, prev: Rect) {
        self.clip = prev;
    }

    /// Marks empty chrome that should move the window when dragged.
    pub fn drag_region(&mut self, r: Rect) {
        self.drag_regions.push(r.intersect(&self.clip));
    }

    pub fn animate(&mut self, key: Id, target: f32, duration: f32) -> f32 {
        let curve = self.theme.tokens.motion.curve;
        self.state.anim.value(key, target, duration, curve, self.now)
    }

    // ---- interaction --------------------------------------------------------------------

    pub fn interact(&mut self, id: Id, rect: Rect, focusable: bool) -> Response {
        let r = rect.intersect(&self.clip);
        let over = !self.covered && self.input.mouse.is_some_and(|m| r.contains(m));
        if over {
            self.next_hot = Some(id);
        }
        let hovered = over && self.state.hot == Some(id);
        let mut press_started = false;
        if hovered && self.input.pressed {
            self.state.active = Some(id);
            self.state.focus_visible = false;
            press_started = true;
        }
        let held = self.state.active == Some(id);
        let mut clicked = held && hovered && self.input.released;
        if focusable {
            self.focus_order.push(id);
        }
        let focused = self.state.focus == Some(id) && self.state.focus_visible;
        if focused && self.input.activate {
            clicked = true;
        }
        let fast = self.theme.tokens.motion.fast;
        let hover_t = self.animate(id ^ HOVER, if hovered || focused { 1.0 } else { 0.0 }, fast);
        let press_t = self.animate(id ^ PRESS, if held && hovered { 1.0 } else { 0.0 }, fast);
        Response { hovered, pressed: held && hovered, press_started, clicked, focused, hover_t, press_t }
    }

    /// The content of `area` is scrolled `at` far: most of the last picture of it can stay.
    pub fn scroller(&mut self, id: Id, area: Rect, at: (f32, f32)) {
        let area = area.intersect(&self.clip);
        if area.w > 0.0 && area.h > 0.0 {
            self.scene.scrollers.push(oxide_gfx::Scroller { id, area, at });
        }
    }

    /// Swallows pointer input over `rect` without drawing (blocks what is underneath).
    pub fn block(&mut self, id: Id, rect: Rect) -> Response {
        self.interact(id, rect, false)
    }

    // ---- painting -----------------------------------------------------------------------

    pub fn quad(&mut self, q: Quad) {
        let q = q.clip(self.clip);
        if self.under.is_some()
            && let Some(r) = q.covers()
        {
            self.cover(r);
        }
        self.scene.layer(self.layer).under.push(q);
    }

    /// Painted after this layer's text (fade masks).
    pub fn quad_over(&mut self, q: Quad) {
        let clip = self.clip;
        self.scene.layer(self.layer).over.push(q.clip(clip));
    }

    /// Queues an image after the quads drawn so far on this layer, clipped to the
    /// current clip.
    pub fn image(&mut self, mut d: oxide_gfx::ImageDraw) {
        d.clip = self.clip.intersect(&d.clip);
        if d.clip.w <= 0.0 || d.clip.h <= 0.0 {
            return;
        }
        self.cover(d.rect.intersect(&d.clip));
        let layer = self.scene.layer(self.layer);
        let mark = layer.under.len();
        layer.images.push((mark, d));
    }

    pub fn fill(&mut self, r: Rect, color: Color, radius: f32) {
        if color.a > 0.0 && r.w > 0.0 && r.h > 0.0 {
            self.quad(Quad::rect(r, color).radius(radius));
        }
    }

    pub fn panel(&mut self, r: Rect, fill: Color, radius: f32, border: Color) {
        self.quad(Quad::rect(r, fill).radius(radius).border(self.theme.tokens.size.hairline, border));
    }

    pub fn hairline_h(&mut self, x: f32, y: f32, w: f32, color: Color) {
        let h = self.theme.tokens.size.hairline;
        self.fill(Rect::new(x, y, w, h), color, 0.0);
    }

    pub fn hairline_v(&mut self, x: f32, y: f32, h: f32, color: Color) {
        let w = self.theme.tokens.size.hairline;
        self.fill(Rect::new(x, y, w, h), color, 0.0);
    }

    /// 2px accent ring outside `r`, for keyboard focus.
    pub fn focus_ring(&mut self, r: Rect, radius: f32) {
        let w = self.theme.tokens.size.focus_ring;
        let accent = self.theme.p().accent;
        self.quad(Quad::rect(r.inset(-w), Color::TRANSPARENT).radius(radius + w).border(w, accent));
    }

    pub fn measure(&mut self, style: &TextStyle, s: &str) -> TextMetrics {
        self.text.measure(style, s)
    }

    /// Text with its line box's top-left at (x, y).
    pub fn text_at(&mut self, style: &TextStyle, s: &str, x: f32, y: f32, color: Color) -> TextMetrics {
        if s.is_empty() || color.a <= 0.0 {
            return TextMetrics::default();
        }
        let (key, m) = self.text.layout(style, s);
        let clip = self.clip;
        if let Some(under) = &mut self.under {
            // The glyphs, without the space between lines (neighbours' boxes reach into it).
            let r = Rect::new(x, y + m.height * 0.2, m.width, m.height * 0.6).intersect(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                under.push(r);
            }
        }
        self.scene.layer(self.layer).text.push(TextItem { key, x, y, clip, color });
        m
    }

    /// Single-line text vertically centred in `r`. Text wider than `r` is clipped and faded
    /// out over `fade_bg` (the colour behind it) instead of being cut mid-glyph.
    pub fn label(&mut self, style: &TextStyle, s: &str, r: Rect, color: Color, align: Align, fade_bg: Option<Color>) -> TextMetrics {
        if s.is_empty() || r.w <= 0.0 {
            return TextMetrics::default();
        }
        let m = self.text.measure(style, s);
        let y = r.y + ((r.h - style.line_height) * 0.5).round();
        let x = match align {
            Align::Start => r.x,
            Align::Center => r.x + ((r.w - m.width) * 0.5).round(),
            Align::End => r.right() - m.width,
        };
        let overflow = m.width > r.w + 0.5;
        let x = if overflow { r.x } else { x };
        let prev = self.push_clip(r);
        self.text_at(style, s, x, y, color);
        if overflow && let Some(bg) = fade_bg {
            let f = self.theme.tokens.size.fade_mask.min(r.w);
            let mask = Rect::new(r.right() - f, r.y, f, r.h);
            self.quad_over(Quad::rect(mask, bg.with_alpha(0.0)).gradient_h(bg));
        }
        self.restore_clip(prev);
        m
    }

    /// Draws `icon` centred in `r` at `opacity`, flattened over `bg` so strokes stay uniform.
    pub fn icon(&mut self, icon: Icon, r: Rect, color: Color, opacity: f32, bg: Color) {
        let t = &self.theme.tokens.icon;
        let size = if icon.is_caption() { t.size * 0.75 } else { r.w.min(r.h).min(t.size) };
        let box_ = Rect::new((r.x + (r.w - size) * 0.5).round(), (r.y + (r.h - size) * 0.5).round(), size, size);
        let stroke = if icon.is_caption() { 1.0 } else { t.stroke * (size / t.size).max(0.75) };
        let c = if bg.a >= 0.99 { bg.over(color.fade(opacity)) } else { color.fade(opacity) };
        let clip = self.clip;
        icons::draw(&mut self.scene.layer(self.layer).under, icon, box_, stroke, c, clip);
    }

    /// The standard square icon button: quiet at rest, +4% fill on hover, 0.98 when pressed.
    pub fn icon_button(&mut self, key: Id, icon: Icon, r: Rect, bg: Color, enabled: bool) -> Response {
        let resp = if enabled { self.interact(key, r, true) } else { Response::default() };
        let tk = self.theme.tokens;
        let rr = r.scale_center(1.0 - (1.0 - tk.state.pressed_scale) * resp.press_t);
        let hover_fill = self.theme.interactive_fill(bg, 1.0, resp.press_t);
        let fill = bg.with_alpha(0.0).mix(hover_fill, resp.hover_t);
        self.fill(rr, fill, tk.radius.sm);
        let under = bg.mix(hover_fill, resp.hover_t);
        let opacity = if !enabled {
            tk.state.dimmed * tk.icon.rest_opacity
        } else {
            tk.icon.rest_opacity + (tk.icon.hover_opacity - tk.icon.rest_opacity) * resp.hover_t
        };
        let fg = self.theme.p().text_primary;
        self.icon(icon, rr, fg, opacity, under);
        if resp.focused {
            self.focus_ring(r, tk.radius.sm);
        }
        resp
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UiOutcome {
    pub redraw: bool,
    /// Something in a page moves: there is another frame to paint, if anyone sees it.
    pub animates: bool,
    /// When something in a page next does.
    pub wake: Option<Instant>,
    pub animating: bool,
    pub cursor: CursorKind,
    /// Pointer is over empty chrome that drags the window.
    pub in_drag_region: bool,
}
