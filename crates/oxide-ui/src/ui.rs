//! A small immediate-mode layer over [`Scene`]: hit testing, interaction states,
//! focus traversal and token-driven painting helpers.
//!
//! Hover resolves against the previous frame's topmost hit, so overlays registered later
//! in a frame (the command palette) shadow everything beneath them.

use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use oxide_css::transform::Affine;
use oxide_gfx::{Color, Cut, Point, Quad, Rect, Scene, TextItem, TextMetrics, TextStyle, TextSystem};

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
    /// Which press in a row it is: 1 to 3.
    pub clicks: u8,
    /// Wheel delta; positive scrolls content up (towards the end).
    pub scroll: f32,
    /// The same sideways (Shift and the wheel, tilting wheels, touchpads).
    pub scroll_x: f32,
    /// The other buttons that went down or up over the window (1: middle, 2: right).
    pub other_buttons: Vec<(u16, bool)>,
    /// Enter/Space on the keyboard-focused control.
    pub activate: bool,
    /// The keyboard's key for menus, on the focused control.
    pub menu: bool,
    /// Ctrl/Cmd held: links open in a new tab.
    pub modifier_new_tab: bool,
    /// Shift held (extends text selections).
    pub shift: bool,
    /// Ctrl/Cmd held.
    pub ctrl: bool,
    /// What was typed for the control that takes keys ([`UiState::editing`], [`UiState::arrows`]).
    pub keys: Vec<EditKey>,
}

/// Tells the second and the third press of a double or triple click from others.
#[derive(Debug, Default)]
pub struct DoubleClick(Option<(Instant, Point, u8)>);

impl DoubleClick {
    /// The left button went down at `at`: which press in a row that is, from 1 to 3.
    pub fn press(&mut self, now: Instant, at: Option<Point>) -> u8 {
        let Some(at) = at else {
            self.0 = None;
            return 1;
        };
        let near = |p: Point| (p.x - at.x).abs() <= 4.0 && (p.y - at.y).abs() <= 4.0;
        let before = self.0.filter(|(t, p, _)| now.saturating_duration_since(*t) < Duration::from_millis(400) && near(*p));
        // A fourth press begins anew.
        let n = before.map_or(1, |(.., n)| n % 3 + 1);
        self.0 = Some((now, at, n));
        n
    }
}

/// A key as a text field or a slider understands it. `word`: by whole words; `select`:
/// what it passes over is selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditKey {
    Insert(String),
    Backspace {
        word: bool,
    },
    Delete {
        word: bool,
    },
    Left {
        word: bool,
        select: bool,
    },
    Right {
        word: bool,
        select: bool,
    },
    Up {
        select: bool,
    },
    Down {
        select: bool,
    },
    /// `all`: of the whole text, not the line.
    Home {
        all: bool,
        select: bool,
    },
    End {
        all: bool,
        select: bool,
    },
    PageUp,
    PageDown,
    SelectAll,
    Copy,
    Cut,
    Undo,
    Enter {
        ctrl: bool,
    },
    Escape,
}

impl Input {
    /// Clears per-frame edges, keeping position and button state.
    pub fn end_frame(&mut self) {
        self.mouse_moved = false;
        self.pressed = false;
        self.released = false;
        self.double_click = false;
        self.clicks = 0;
        self.menu = false;
        self.scroll = 0.0;
        self.scroll_x = 0.0;
        self.other_buttons.clear();
        self.activate = false;
        self.keys.clear();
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
    Grabbing,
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
    /// The text field that has the keyboard, as of the last frame.
    pub editing: Option<crate::text_field::Editing>,
    /// The control that wants arrow keys (a slider, a list), as of the last frame.
    pub arrows: Option<Id>,
    /// Where the control with the keyboard's focus is, whether it can be seen or not.
    pub focus_rect: Option<Rect>,
    pub fields: std::collections::HashMap<Id, crate::text_field::Field>,
    /// How high something was that is only known once it is drawn.
    pub heights: std::collections::HashMap<Id, f32>,
    /// Text for the clipboard.
    pub copied: Option<String>,
    /// The same for a secret, which leaves the clipboard again.
    pub copied_secret: Option<String>,
    /// What an input method is composing.
    pub preedit: String,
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

/// What is around a turned part.
struct Turning {
    to: Affine,
    shown: Option<Shown>,
    clip: Rect,
    cut: Cut,
    mouse: Option<Point>,
    layer: usize,
    under: Option<Vec<Rect>>,
}

/// What a part that is painted apart is seen through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    pub filter: oxide_gfx::Filter,
    pub opacity: f32,
    /// Behind it: how far, how blurred, and which colour. `only`: without it.
    pub shadow: Option<(f32, f32, f32, Color)>,
    pub only: bool,
    /// How it is mixed with what is behind it.
    pub mix: Option<oxide_gfx::Blend>,
}

/// What [`Ui::interrupt`] ended: the turned parts and what cut each off, and what cut off
/// inside of them.
type Interrupted = (Vec<(Affine, (Rect, Cut), Option<Shown>)>, (Rect, Cut));

/// The longest side in pixels of a turned part that is painted whole.
const MAX_TURNED: f32 = 4096.0;

/// The rectangle around what `m` makes of `r`.
pub fn mapped(m: &Affine, r: Rect) -> Rect {
    let [x0, y0, x1, y1] = m.bounds([r.x, r.y, r.right(), r.bottom()]);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

pub struct Ui<'a> {
    pub scene: &'a mut Scene,
    pub text: &'a mut TextSystem,
    pub theme: Theme,
    pub input: Input,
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
    /// The press of this frame doesn't take the keyboard from what has it.
    pub keeps_focus: bool,
    clip: Rect,
    /// The rounded box that cuts off too.
    cut: Cut,
    /// How much larger things are painted than they say.
    zoom: f32,
    /// The turned parts that are being drawn, outermost first.
    turns: Vec<Turning>,
    next_hot: Option<Id>,
    focus_order: Vec<Id>,
    drag_regions: Vec<Rect>,
    /// Set by widgets that need another frame (e.g. hover resolved late).
    pub wants_redraw: bool,
    /// The time pages' animations are at ([`oxide_css::animate::clock`]).
    pub clock: f64,
    /// Small things that move for ever are painted less often than the screen can show.
    pub calm: bool,
    /// Whether they move, and when they next do.
    animates: bool,
    wake: Option<f64>,
}

impl<'a> Ui<'a> {
    pub fn new(scene: &'a mut Scene, text: &'a mut TextSystem, theme: Theme, input: &Input, state: &'a mut UiState, now: Instant) -> Self {
        scene.clear();
        crate::gradient::begin_frame();
        crate::webview::begin_frame();
        (state.editing, state.arrows, state.focus_rect) = (None, None, None);
        let focus_order = std::mem::take(&mut state.focus_order);
        Ui {
            scene,
            text,
            theme,
            input: input.clone(),
            state,
            now,
            cursor: CursorKind::Default,
            scale: 1.0,
            layer: 0,
            under: None,
            covered: false,
            keeps_focus: false,
            clip: Rect::EVERYTHING,
            cut: Cut::NONE,
            zoom: 1.0,
            turns: Vec::new(),
            next_hot: None,
            focus_order: {
                let mut v = focus_order;
                v.clear();
                v
            },
            drag_regions: Vec::new(),
            wants_redraw: false,
            clock: oxide_css::animate::clock(),
            calm: true,
            animates: false,
            wake: None,
        }
    }

    /// Commits this frame's hit testing. Returns true if another frame is needed.
    pub fn finish(mut self) -> UiOutcome {
        let hot_changed = self.state.hot != self.next_hot;
        self.state.hot = self.next_hot;
        // A click anywhere else leaves a text field.
        if self.input.pressed && self.state.focus.is_some() && self.state.active != self.state.focus && !self.keeps_focus {
            self.state.focus = None;
            self.wants_redraw = true;
        }
        if self.input.released || !self.input.down {
            self.state.active = None;
        }
        if let Some(f) = self.state.focus
            && !self.focus_order.contains(&f)
        {
            self.state.focus = None;
        }
        // What is secret goes with the field it was typed in.
        self.state.fields.retain(|k, f| !f.is_secret() || self.focus_order.contains(k));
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

    /// A press in `r` before it was `ready` is for nothing there, whenever it is let go.
    pub fn settle(&mut self, r: Rect, ready: bool) {
        if !ready && self.input.pressed && self.input.mouse.is_some_and(|m| r.contains(m)) {
            self.state.active = None;
        }
    }

    // ---- layout state -------------------------------------------------------------------

    /// From here on everything is `zoom` times as large, and places are told and asked for
    /// as if it weren't. Returns what [`Ui::end_zoom`] wants.
    pub fn begin_zoom(&mut self, zoom: f32) -> (Rect, Option<Point>) {
        let before = (self.clip, self.input.mouse);
        self.zoom = zoom;
        self.clip = self.clip.zoomed(1.0 / zoom);
        self.input.mouse = self.input.mouse.map(|m| Point::new(m.x / zoom, m.y / zoom));
        before
    }

    pub fn end_zoom(&mut self, (clip, mouse): (Rect, Option<Point>)) {
        (self.zoom, self.clip, self.input.mouse) = (1.0, clip, mouse);
    }

    /// From here on things are drawn apart, and `to` says where on what is around them they
    /// are shown (and where the pointer is among them).
    pub fn begin_turn(&mut self, to: Affine) {
        self.begin_apart(to, None);
    }

    /// The same, and it is `shown` like this.
    pub fn begin_apart(&mut self, to: Affine, shown: Option<Shown>) {
        let around = Turning {
            to,
            shown,
            clip: self.clip,
            cut: self.cut,
            mouse: self.input.mouse,
            layer: self.layer,
            under: self.under.replace(Vec::new()),
        };
        self.turns.push(around);
        self.scene.begin_group();
        (self.layer, self.clip, self.cut) = (0, Rect::EVERYTHING, Cut::NONE);
        self.input.mouse = self.input.mouse.and_then(|m| to.undone().map(|u| u.point((m.x, m.y)))).map(|(x, y)| Point::new(x, y));
    }

    /// Shows what was drawn since. `key` is the same from frame to frame, and no other's.
    pub fn end_turn(&mut self, key: Id) {
        let Some(t) = self.turns.pop() else { return };
        let mut scene = self.scene.end_group();
        (self.clip, self.cut, self.input.mouse, self.layer, self.under) = (t.clip, t.cut, t.mouse, t.layer, t.under);
        let (z, largest) = (self.zoom, t.to.largest());
        let Some(mut r) = scene.reach(self.text).filter(|_| largest.is_finite() && largest > 0.0) else { return };
        let own_blur = t.shown.map_or(0.0, |s| s.filter.blur * z);
        let shadow = t.shown.and_then(|s| s.shadow).map(|(x, y, blur, c)| (x * z, y * z, blur * z, c));
        let most = shadow.map_or(own_blur, |s| if t.shown.is_some_and(|s| s.only) { s.2 } else { s.2.max(own_blur) });
        // (Blurs reach further than what is blurred.)
        r = r.inset(-(most * 2.5).ceil());
        // As sharp as it is shown. In steps: while something grows, its picture stays for a
        // while.
        let straight = (t.to.a == 0.0 && t.to.d == 0.0) || (t.to.b == 0.0 && t.to.c == 0.0);
        let by = match largest {
            l if (l - 1.0).abs() < 1e-3 => 1.0,
            l if straight => l,
            l => ((l.log2() * 4.0).ceil() / 4.0).exp2(),
        };
        // What is blurred needs few pixels, and is soon painted.
        let least = match shadow {
            Some(s) if t.shown.is_some_and(|s| s.only) => s.2,
            Some(s) => s.2.min(own_blur),
            None => own_blur,
        };
        let by = by * (2.0 / (least * self.scale * by).max(2.0));
        let px = self.scale * by;
        // Of something very large, only what can be seen.
        if r.w.max(r.h) * px > MAX_TURNED || r.w * r.h * px * px > MAX_TURNED * MAX_TURNED / 2.0 {
            let Some(back) = t.to.undone() else { return };
            let v = mapped(&back, self.clip).zoomed(z);
            let (x, y) = ((v.x / 256.0).floor() * 256.0, (v.y / 256.0).floor() * 256.0);
            r = r.intersect(&Rect::new(x, y, ((v.right() - x) / 256.0).ceil() * 256.0, ((v.bottom() - y) / 256.0).ceil() * 256.0));
        }
        // On whole pixels, with an empty one around it: that makes its edges smooth.
        let (x0, y0) = ((r.x * px).floor() - 1.0, (r.y * px).floor() - 1.0);
        let (x1, y1) = ((r.right() * px).ceil() + 1.0, (r.bottom() * px).ceil() + 1.0);
        let size = ((x1 - x0) / px, (y1 - y0) / px);
        let (x, y) = t.to.point((x0 / px / z, y0 / px / z));
        let turn = Some(oxide_gfx::Turn { m: [t.to.a, t.to.b, t.to.c, t.to.d], by });
        // A mask goes by shares of the picture.
        let fade = t.shown.and_then(|s| s.filter.fade).map(|m| {
            let [x, y, more] = m.line;
            let (w, h) = ((x1 - x0) / px / z, (y1 - y0) / px / z);
            oxide_gfx::Fade { line: [x * w, y * h, more + x * x0 / px / z + y * y0 / px / z], stops: m.stops }
        });
        let id = key | 1 << 63;
        let rect = Rect::new(x * z, y * z, size.0, size.1);
        let d = oxide_gfx::ImageDraw {
            id,
            version: 0,
            width: 0,
            height: 0,
            pixels: [].into(),
            rect,
            uv: [0.0, 0.0, 1.0, 1.0],
            clip: self.clip.zoomed(z),
            round: rect,
            radii: [0.0; 4],
            cut: self.cut.zoomed(z),
            opacity: t.shown.map_or(1.0, |s| s.opacity),
            mask: None,
            filter: t.shown.map(|s| oxide_gfx::Filter { blur: own_blur, fade, ..s.filter }),
            turn,
            behind: t.shown.and_then(|s| s.mix).map(oxide_gfx::Behind::Mixed),
        };
        let seen = d.bounds().intersect(&d.clip);
        if !(r.w > 0.0 && r.h > 0.0 && seen.w > 0.0 && seen.h > 0.0) {
            return;
        }
        scene.shift(-x0 / px, -y0 / px);
        self.cover(seen.zoomed(1.0 / z));
        let layer = self.scene.layer(self.layer);
        let mark = layer.under.len();
        if let Some((dx, dy, blur, c)) = shadow {
            let [a, b, c2, e] = [t.to.a, t.to.b, t.to.c, t.to.d];
            let rect = d.rect.translate(a * dx + c2 * dy, b * dx + e * dy);
            let filter = Some(oxide_gfx::Filter { matrix: oxide_gfx::Filter::PLAIN, blur, fade });
            layer.images.push((mark, oxide_gfx::ImageDraw { rect, round: rect, mask: Some(c), filter, behind: None, ..d.clone() }));
        }
        if !t.shown.is_some_and(|s| s.only) {
            layer.images.push((mark, d));
        }
        self.scene.groups.push(oxide_gfx::Group { id, scene, size, by });
    }

    /// How many turned parts are open.
    pub fn turns(&self) -> usize {
        self.turns.len()
    }

    /// Ends the turned parts since there were `n`, for something that goes between what
    /// they show so far and what is to come. `key` is asked for the innermost first, by how
    /// many are around it. Returns what [`Self::again`] wants.
    pub fn interrupt(&mut self, n: usize, mut key: impl FnMut(usize) -> Id) -> Interrupted {
        let clip = (self.clip, self.cut);
        let mut open = Vec::new();
        while let Some(t) = self.turns.get(n..).and_then(|t| t.last()) {
            open.push((t.to, (t.clip, t.cut), t.shown));
            self.end_turn(key(self.turns.len() - 1 - n));
        }
        open.reverse();
        (open, clip)
    }

    /// Goes on with what was interrupted.
    pub fn again(&mut self, (open, clip): Interrupted) {
        for (to, around, shown) in open {
            (self.clip, self.cut) = around;
            self.begin_apart(to, shown);
        }
        (self.clip, self.cut) = clip;
    }

    /// Where the turned parts put what is being drawn, if any is open.
    pub fn turned(&self) -> Option<Affine> {
        self.turns.iter().map(|t| t.to).reduce(|a, b| a.after(&b))
    }

    fn painted(&self, q: Quad) -> Quad {
        if self.zoom == 1.0 {
            q.clip(self.clip).cut(self.cut)
        } else {
            q.zoomed(self.zoom).clip(self.clip.zoomed(self.zoom)).cut(self.cut.zoomed(self.zoom))
        }
    }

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

    /// The rounded box that cuts off what is drawn (but text), besides the clip.
    pub fn cut(&self) -> Cut {
        self.cut
    }

    /// Cuts off at `cut` too; returns what [`Self::set_cut`] is to put back.
    pub fn push_cut(&mut self, cut: Cut) -> Cut {
        let before = self.cut;
        self.cut = cut.within(&before);
        before
    }

    pub fn set_cut(&mut self, cut: Cut) {
        self.cut = cut;
    }

    pub fn restore_clip(&mut self, prev: Rect) {
        self.clip = prev;
    }

    /// How many controls the keyboard can go to have been drawn so far.
    pub(crate) fn focusables(&self) -> usize {
        self.focus_order.len()
    }

    /// The `n`th of them.
    pub(crate) fn focusable(&self, n: usize) -> Option<Id> {
        self.focus_order.get(n).copied()
    }

    /// The keyboard goes only through what is drawn from here on.
    pub fn forget_focus_order(&mut self) {
        self.focus_order.clear();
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
        if focused {
            self.state.focus_rect = Some(rect);
        }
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
            let z = self.zoom;
            self.scene.scrollers.push(oxide_gfx::Scroller { id, area: area.zoomed(z), at: (at.0 * z, at.1 * z) });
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
        let q = self.painted(q);
        self.scene.layer(self.layer).under.push(q);
    }

    /// Painted after this layer's text (fade masks).
    pub fn quad_over(&mut self, q: Quad) {
        let q = self.painted(q);
        self.scene.layer(self.layer).over.push(q);
    }

    /// Queues an image after the quads drawn so far on this layer, clipped to the
    /// current clip.
    /// Shows what is in `rect` so far through a filter.
    pub fn behind(&mut self, rect: Rect, radii: [f32; 4], mut filter: oxide_gfx::Filter, opacity: f32) {
        filter.blur *= self.zoom;
        self.image(oxide_gfx::ImageDraw {
            id: 0,
            version: 0,
            width: 0,
            height: 0,
            pixels: [].into(),
            rect,
            uv: [0.0, 0.0, 1.0, 1.0],
            clip: Rect::EVERYTHING,
            round: rect,
            radii,
            cut: Cut::NONE,
            opacity,
            mask: None,
            filter: Some(filter),
            turn: None,
            behind: Some(oxide_gfx::Behind::Seen),
        });
    }

    pub fn image(&mut self, mut d: oxide_gfx::ImageDraw) {
        d.clip = self.clip.intersect(&d.clip);
        d.cut = self.cut;
        if d.clip.w <= 0.0 || d.clip.h <= 0.0 {
            return;
        }
        self.cover(d.rect.intersect(&d.clip));
        if self.zoom != 1.0 {
            (d.rect, d.clip, d.round) = (d.rect.zoomed(self.zoom), d.clip.zoomed(self.zoom), d.round.zoomed(self.zoom));
            d.radii = d.radii.map(|r| r * self.zoom);
            d.cut = d.cut.zoomed(self.zoom);
        }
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
        let z = self.zoom;
        let (key, m) = if z == 1.0 {
            self.text.layout(style, s)
        } else {
            let large = TextStyle { size: style.size * z, line_height: style.line_height * z, wrap: style.wrap.map(|w| w * z), ..*style };
            let (key, m) = self.text.layout(&large, s);
            (key, m.scaled(1.0 / z))
        };
        let clip = self.clip;
        if let Some(under) = &mut self.under {
            // The glyphs, without the space between lines (neighbours' boxes reach into it).
            let r = Rect::new(x, y + m.height * 0.2, m.width, m.height * 0.6).intersect(&clip);
            if r.w > 0.0 && r.h > 0.0 {
                under.push(r);
            }
        }
        let item = TextItem { key, x: x * z, y: y * z, clip: if z == 1.0 { clip } else { clip.zoomed(z) }, color };
        self.scene.layer(self.layer).text.push(item);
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
        let (clip, z) = (self.clip.zoomed(self.zoom), self.zoom);
        icons::draw(&mut self.scene.layer(self.layer).under, icon, box_.zoomed(z), stroke * z, c, clip);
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
