//! Renders a loaded page: runs layout (cached per tab and viewport size), paints the
//! display list into the viewport frame with culling and clips, and handles link
//! hover and clicks.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::image::{DecodedImage, img_source};
use oxide_core::page::Page;
use oxide_css::paint::Transform;
use oxide_css::style::{BgSize, Cursor};
use oxide_css::values::LengthPercentage as LP;
use oxide_gfx::{Color, FontRole, Quad, Rect, TextStyle, TextSystem};
use oxide_gfx::{ImageDraw, PageFonts};
use oxide_html::NodeId;
use oxide_layout::display::{BgImage, Xf};
use oxide_layout::{DisplayList, FontSpec, LayoutStats, PaintItem, Scrolled, TextMeasurer};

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

/// A page laid out for one viewport size.
pub struct CachedLayout {
    /// The page snapshot it was laid out from (held, so its address can't be reused).
    page: Arc<Page>,
    /// The navigation it belongs to: a stale layout is only shown for the same one.
    nav: u64,
    width: f32,
    height: f32,
    /// The page's image-store version the layout used (intrinsic sizes).
    images: u64,
    /// The time its animations were at.
    at: f64,
    /// The fonts it was measured with, where the page names only a kind.
    fonts: Arc<PageFonts>,
    /// Which of the elements that animate were in view when it was last painted (`None`:
    /// it wasn't yet).
    in_view: Option<HashSet<NodeId>>,
    pub list: Arc<DisplayList>,
    pub stats: LayoutStats,
    pub time: Duration,
}

impl CachedLayout {
    fn new(job: &LayoutJob, (list, stats): (DisplayList, LayoutStats), time: Duration) -> Self {
        let LayoutJob { nav, page, width, height, images, at, fonts, .. } = job;
        tracing::debug!(
            url = %page.url,
            width,
            boxes = stats.boxes,
            items = stats.paint_items,
            height = list.height,
            ms = time.as_secs_f32() * 1000.0,
            "layout"
        );
        let (page, list, fonts) = (page.clone(), Arc::new(list), fonts.clone());
        CachedLayout { page, nav: *nav, width: *width, height: *height, images: *images, at: *at, fonts, in_view: None, list, stats, time }
    }

    fn matches(&self, job: &LayoutJob) -> bool {
        let LayoutJob { page, width, height, images, at: now, fonts, .. } = job;
        let (width, height, images, now) = (*width, *height, *images, *now);
        Arc::ptr_eq(&self.page, page)
            && self.fonts == *fonts
            && self.width == width
            && self.list.same_at_height(self.height, height)
            && self.images == images
            && !page.animations.moved_on(self.at, now, |n| self.shows(n))
    }

    fn shows(&self, n: NodeId) -> bool {
        self.in_view.as_ref().is_none_or(|v| v.contains(&n))
    }
}

struct LayoutJob {
    tab: TabId,
    nav: u64,
    page: Arc<Page>,
    width: f32,
    height: f32,
    images: u64,
    at: f64,
    fonts: Arc<PageFonts>,
}

/// What makes a job another one: the page, its size, its images and the usual fonts.
type JobKey = (usize, f32, f32, u64, Arc<PageFonts>);

impl LayoutJob {
    fn key(&self) -> JobKey {
        (Arc::as_ptr(&self.page) as usize, self.width, self.height, self.images, self.fonts.clone())
    }
}

/// Lays pages out on its own thread, so a large page never stalls the UI.
///
/// It measures text with its own [`TextSystem`]: the same fonts and shaper as the UI's,
/// so widths match what paints. Jobs are coalesced per tab (only the newest is laid
/// out); results come back through [`LayoutWorker::collect`] and a wake-up.
pub struct LayoutWorker {
    jobs: std::sync::mpsc::Sender<LayoutJob>,
    /// Finished jobs (`None`: laying the page out panicked).
    done: std::sync::mpsc::Receiver<(LayoutJob, Option<CachedLayout>)>,
    /// Pages that couldn't be laid out, for the window to give their tabs a crash page.
    failed: Vec<(TabId, u64)>,
    /// The job last sent per tab, so it isn't sent twice.
    inflight: HashMap<TabId, JobKey>,
}

impl LayoutWorker {
    pub fn spawn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (jobs, job_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("oxide-layout".into())
            .stack_size(oxide_css::style::STACK_SIZE)
            .spawn(move || {
                let mut layouter = PageLayouter::default();
                while let Ok(first) = job_rx.recv() {
                    // Only the newest job per tab matters.
                    let mut latest: Vec<LayoutJob> = Vec::new();
                    for job in std::iter::once(first).chain(job_rx.try_iter()) {
                        latest.retain(|j| j.tab != job.tab);
                        latest.push(job);
                    }
                    for job in latest {
                        let lay_out = || {
                            let t = Instant::now();
                            layouter.text.set_page_fonts(&job.fonts);
                            let out = layouter.lay_out(job.tab, &job.page, job.width, job.height, job.at);
                            CachedLayout::new(&job, out, t.elapsed())
                        };
                        let cached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(lay_out)).ok();
                        if cached.is_none() {
                            // Nothing says what state the panic left it in.
                            layouter = PageLayouter::default();
                        }
                        if done_tx.send((job, cached)).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            })
            .expect("spawning the layout thread");
        Self { jobs, done, failed: Vec::new(), inflight: HashMap::new() }
    }

    /// Moves finished layouts into `cache`. Returns whether any arrived.
    pub fn collect(&mut self, cache: &mut HashMap<TabId, CachedLayout>) -> bool {
        let mut any = false;
        for (job, cached) in self.done.try_iter() {
            any = true;
            if self.inflight.get(&job.tab) == Some(&job.key()) {
                self.inflight.remove(&job.tab);
            }
            match cached {
                Some(mut cached) => {
                    // About the same is in view.
                    cached.in_view = cache.remove(&job.tab).filter(|c| Arc::ptr_eq(&c.page, &job.page)).and_then(|c| c.in_view);
                    cache.insert(job.tab, cached);
                }
                None => self.failed.push((job.tab, job.nav)),
            }
        }
        any
    }

    /// Tabs whose page couldn't be laid out since the last call, with its navigation.
    pub fn take_failed(&mut self) -> Vec<(TabId, u64)> {
        std::mem::take(&mut self.failed)
    }

    /// Whether a layout is being computed (the UI keeps redrawing until it lands).
    pub fn busy(&self) -> bool {
        !self.inflight.is_empty()
    }

    fn request(&mut self, job: LayoutJob) {
        let key = job.key();
        if self.inflight.get(&job.tab) != Some(&key) {
            self.inflight.insert(job.tab, key);
            let _ = self.jobs.send(job);
        }
    }
}

/// How many pages a [`PageLayouter`] remembers.
const PAGES_KNOWN: usize = 6;

/// Lays pages out as they change, reusing what is still true.
#[derive(Default)]
pub struct PageLayouter {
    text: TextSystem,
    /// The pages laid out last, the newest at the end, and the fonts they were measured with.
    known: Vec<(TabId, oxide_layout::Layouter)>,
    fonts: usize,
}

impl PageLayouter {
    /// Lays the page of `tab` out in a viewport, as its animations have it at `now`.
    pub fn lay_out(&mut self, tab: TabId, page: &Page, width: f32, height: f32, now: f64) -> (DisplayList, LayoutStats) {
        register_fonts(&mut self.text, page);
        if self.fonts != self.text.fonts_version() {
            self.fonts = self.text.fonts_version();
            self.known.clear();
        }
        let mut layouter = match self.known.iter().position(|k| k.0 == tab) {
            Some(i) => self.known.remove(i).1,
            None => Default::default(),
        };
        let out = lay_out_with(&mut layouter, &mut self.text, page, width, height, now);
        if self.known.len() == PAGES_KNOWN {
            self.known.remove(0);
        }
        self.known.push((tab, layouter));
        out
    }
}

/// Lays a page out in a viewport, as its animations have it at `now`.
pub fn lay_out(text: &mut TextSystem, page: &Page, width: f32, height: f32, now: f64) -> (DisplayList, LayoutStats) {
    register_fonts(text, page);
    lay_out_with(&mut Default::default(), text, page, width, height, now)
}

fn lay_out_with(
    layouter: &mut oxide_layout::Layouter,
    text: &mut TextSystem,
    page: &Page,
    width: f32,
    height: f32,
    now: f64,
) -> (DisplayList, LayoutStats) {
    let styles = page.animations.laid_out(&page.document, &page.styles, now);
    let mut m = PageMeasurer::new(text);
    let sizes = |n: NodeId| match page.document.element(n).is_some_and(|e| &*e.name == "video") {
        // Not `node_image`: that advances the video to the current picture.
        true => page.players.size_of(n),
        false => node_image(page, n).map(|i| (i.width, i.height)),
    };
    layouter.layout(&page.document, &styles, &page.form, width, height, &mut m, &sizes)
}

/// Adds `page`'s web fonts to `text` (once each).
pub fn register_fonts(text: &mut TextSystem, page: &Page) {
    for f in page.fonts.all() {
        text.add_font(&f.family, f.data.clone());
    }
}

/// What a layout depends on besides the page snapshot: decoded images (intrinsic
/// sizes) and web fonts (metrics).
fn resources_version(page: &Page) -> u64 {
    page.images.version() ^ (page.fonts.version() << 40)
}

/// The layout to paint for `page` in a viewport of this size.
///
/// With a worker, a missing or outdated layout is requested in the background and the
/// last one for the same navigation is returned meanwhile (`None` until a new page's
/// first layout lands). Without one (tests), layout runs here.
#[allow(clippy::too_many_arguments)]
pub fn layout_for(
    cache: &mut HashMap<TabId, CachedLayout>,
    worker: Option<&mut LayoutWorker>,
    tab: TabId,
    nav: u64,
    page: &Arc<Page>,
    width: f32,
    height: f32,
    text: &mut TextSystem,
    now: f64,
) -> Option<Arc<DisplayList>> {
    let width = width.floor();
    let images = resources_version(page);
    let job = LayoutJob { tab, nav, page: page.clone(), width, height, images, at: now, fonts: text.page_fonts().clone() };
    let Some(worker) = worker else {
        if !cache.get(&tab).is_some_and(|c| c.matches(&job)) {
            let t = Instant::now();
            let out = lay_out(text, page, width, height, now);
            cache.insert(tab, CachedLayout::new(&job, out, t.elapsed()));
        }
        return cache.get(&tab).map(|c| c.list.clone());
    };
    worker.collect(cache);
    if let Some(c) = cache.get(&tab)
        && c.matches(&job)
    {
        return Some(c.list.clone());
    }
    worker.request(job);
    cache.get(&tab).filter(|c| c.nav == nav).map(|c| c.list.clone())
}

/// Has frames painted while something in a page that was just painted needs another layout
/// to move on, or when it next will.
pub fn keep_moving(ui: &mut Ui, cache: &mut HashMap<TabId, CachedLayout>, tab: TabId, page: &Page, frame: Rect, s: &Scrolled<'_>) {
    if page.animations.is_empty() {
        return;
    }
    let Some(c) = cache.get_mut(&tab) else { return };
    let g = &c.list.geometry;
    let placed = g.place(s);
    let moving: HashSet<NodeId> = page.animations.targets().map(|t| t.node).collect();
    let v = ui.clip().intersect(&frame);
    let view = oxide_layout::Rect::new(v.x, v.y, v.w, v.h);
    let mut shown = HashSet::new();
    // (Generated content goes by its element. What something else moves counts as in view.)
    let effects = &c.list.effects;
    for r in g.hits.iter().chain(&g.boxes).chain(&g.inlines).filter(|r| moving.contains(&r.node)) {
        let shift = r.space.map_or((0.0, 0.0), |i| placed[i as usize].shift);
        let on_screen = r.rect.translate(frame.x + shift.0, frame.y + shift.1 - s.page.1);
        if !effects.is_empty() || r.rect.w <= 0.0 || r.rect.h <= 0.0 || on_screen.intersects(&view) {
            shown.insert(r.node);
        }
    }
    let next = page.animations.next_layout(ui.clock, |n| shown.contains(&n));
    c.in_view = Some(shown);
    ui.animate_at(next);
}

fn color(c: oxide_css::values::Rgba) -> Color {
    Color::rgba(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, c.a as f32 / 255.0)
}

/// An `<iframe>` box met while painting: its frame's page is drawn there afterwards.
pub struct Embed {
    pub node: NodeId,
    /// The iframe's content box on screen.
    pub rect: Rect,
    /// The clip in effect where it was painted.
    pub clip: Rect,
    /// The first of the layers left free for it: what the page paints later is above.
    pub layer: usize,
    /// Where the page around it starts on screen (its origin, scrolled).
    pub page: (f32, f32),
}

/// What moves and fades part of a page while it is painted.
struct Moving {
    /// Where it puts a place on the page that scrolling moved by `from`.
    place: Xf,
    from: (f32, f32),
    opacity: f32,
    first_space: usize,
    /// How far scrolling moved what is being painted in it.
    inside: (f32, f32),
}

impl Moving {
    /// Where it puts what scrolling has moved by `shift`.
    fn at(&self, shift: (f32, f32)) -> Xf {
        self.place.after(&Xf { tx: shift.0 - self.from.0, ty: shift.1 - self.from.1, ..Xf::IDENTITY })
    }
}

/// Layers left free for a frame's page.
const EMBED_LAYERS: usize = 6;

/// A position in a page's text: a text item of the display list and a char offset.
type TextPos = (usize, usize);

/// Text the user selects in a page with the pointer (outside text fields, which the
/// page itself handles), and the press or drag in progress.
#[derive(Debug, Default, Clone)]
pub struct TextSelection {
    /// The display list the positions index (`None`: nothing selected).
    list: Option<usize>,
    /// The runs of text the selection starts and ends in, to find it in the next list.
    runs: [String; 2],
    anchor: TextPos,
    focus: TextPos,
    /// Where the primary button went down, and the text field it went down in.
    press: Option<(oxide_gfx::Point, Option<NodeId>)>,
    /// The element it went down on, and whether that is in a link.
    pressed: Option<NodeId>,
    pressed_link: bool,
    /// The pointer moved since the press.
    dragged: bool,
}

impl TextSelection {
    fn range(&self, list: &DisplayList) -> Option<(TextPos, TextPos)> {
        (self.list == Some(list as *const DisplayList as usize) && self.anchor != self.focus)
            .then(|| if self.anchor <= self.focus { (self.anchor, self.focus) } else { (self.focus, self.anchor) })
    }

    /// The selected text, in display order; runs on different lines are joined with
    /// line breaks.
    pub fn text(&self, list: &DisplayList) -> Option<String> {
        let ((i0, c0), (i1, c1)) = self.range(list)?;
        let mut out = String::new();
        let mut last_y: Option<f32> = None;
        for (i, item) in list.items.iter().enumerate().take(i1 + 1).skip(i0) {
            let PaintItem::Text { text, y, font, .. } = item else { continue };
            let from = if i == i0 { c0 } else { 0 };
            let to = if i == i1 { c1 } else { text.chars().count() };
            if let Some(ly) = last_y
                && (y - ly).abs() > font.line_height * 0.5
            {
                out.push('\n');
            }
            out.extend(text.chars().skip(from).take(to.saturating_sub(from)));
            last_y = Some(*y);
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn clear(&mut self) {
        self.list = None;
    }

    /// Goes on in the next layout of the page, if the text is still where it was in it.
    fn carry_to(&mut self, list: &DisplayList) {
        let text = |at: TextPos| if let Some(PaintItem::Text { text, .. }) = list.items.get(at.0) { Some(text) } else { None };
        let same = self.list.is_some() && text(self.anchor) == Some(&self.runs[0]) && text(self.focus) == Some(&self.runs[1]);
        self.list = same.then_some(list as *const DisplayList as usize);
    }

    fn note_runs(&mut self, list: &DisplayList) {
        for (at, run) in [self.anchor, self.focus].into_iter().zip(&mut self.runs) {
            if let Some(PaintItem::Text { text, .. }) = list.items.get(at.0) {
                run.clone_from(text);
            }
        }
    }
}

/// The char boundary in `text` nearest to `dx` from its start.
fn char_at(ui: &mut Ui, style: &TextStyle, text: &str, dx: f32) -> usize {
    let mut best = (0usize, dx.abs());
    let mut prefix = String::new();
    for (i, c) in text.chars().enumerate() {
        prefix.push(c);
        let d = (ui.text.measure_width(style, &prefix).width - dx).abs();
        if d < best.1 {
            best = (i + 1, d);
        }
    }
    best.0
}

/// Like [`paint`], but if that panics the page's tab is noted in `failed` and nothing more
/// of it is painted.
#[allow(clippy::too_many_arguments)]
pub fn paint_safely(
    ui: &mut Ui,
    (tab, nav): (TabId, u64),
    page: &Page,
    list: &DisplayList,
    frame: Rect,
    s: &Scrolled<'_>,
    actions: &mut Vec<Action>,
    embeds: &mut Vec<Embed>,
    selection: &mut TextSelection,
    failed: &mut Vec<(TabId, u64)>,
) -> f32 {
    let clip = ui.clip();
    let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        paint(&mut *ui, tab, page, list, frame, s, &mut *actions, &mut *embeds, &mut *selection)
    }));
    painted.unwrap_or_else(|_| {
        ui.restore_clip(clip);
        embeds.clear();
        failed.push((tab, nav));
        frame.h
    })
}

/// Paints the display list into `frame`, scrolled as `s` says. Returns the content height.
/// `<iframe>` boxes are not painted here but listed in `embeds`. `selection` is the
/// page's pointer text selection (painted here, and updated by presses and drags).
#[allow(clippy::too_many_arguments)]
pub fn paint(
    ui: &mut Ui,
    tab: TabId,
    page: &Page,
    list: &DisplayList,
    frame: Rect,
    s: &Scrolled<'_>,
    actions: &mut Vec<Action>,
    embeds: &mut Vec<Embed>,
    selection: &mut TextSelection,
) -> f32 {
    let canvas = list.background.map_or(Color::WHITE, color);
    ui.fill(frame, Color::rgba(canvas.r, canvas.g, canvas.b, 1.0), 0.0);
    let resp = ui.interact(id(("page", tab)), frame, false);
    let list_key = list as *const DisplayList as usize;
    if selection.list.is_some_and(|l| l != list_key) {
        // A new layout: positions in the old one may mean nothing now.
        selection.carry_to(list);
    }
    // Where to look for a text position: the pointer while pressing or dragging in text.
    let pressing = resp.press_started && ui.input.mouse.is_some_and(|m| frame.contains(m));
    let dragging = !pressing && ui.input.down && selection.press.is_some_and(|(_, field)| field.is_none());
    let seek = ui.input.mouse.filter(|_| pressing || (dragging && ui.input.mouse_moved));
    // Best text position found for `seek`: inside a run, then beside one on its row,
    // then the end of the last run above the pointer.
    let mut found: Option<(u8, TextPos)> = None;
    let sel_range = selection.range(list);
    let highlight = Color::rgba(0xD9 as f32 / 255.0, 0x6B as f32 / 255.0, 0x43 as f32 / 255.0, 0.33);

    let scroll = s.page.1;
    let (top, bottom) = (scroll, scroll + frame.h);
    // Where scrolling has put what is in each space, and how far what is being painted
    // moved for the one it is in.
    let placed = list.geometry.place(s);
    let moved = Cell::new((0.0f32, 0.0f32));
    // A place on the page is rounded a little first: what is left of it after scrolling is
    // then the same however far that was.
    let fine = |v: f32| (v * 64.0).round() / 64.0;
    let to_screen = |x: f32, y: f32| (frame.x + (fine(x) + moved.get().0), frame.y + (fine(y) + (moved.get().1 - scroll)));
    ui.scroller(id(("page", tab)), frame, (0.0, scroll));
    // Open spaces: the clip and the move around each, and which one to draw scrollbars
    // for, how opaque.
    type Bars = Option<(usize, f32)>;
    let mut open: Vec<(Rect, (f32, f32), Bars)> = Vec::new();
    // What moves or fades what is being painted, on top of scrolling, and what did before.
    let mut effect: Option<Moving> = None;
    let mut effects: Vec<(Option<Moving>, (f32, f32))> = Vec::new();
    let mut roles: HashMap<usize, FontRole> = HashMap::new();
    for (index, item) in list.items.iter().enumerate() {
        let own;
        let item = match (&effect, item) {
            (_, PaintItem::PushSpace { .. } | PaintItem::PopSpace | PaintItem::PushEffect(_) | PaintItem::PopEffect) | (None, _) => item,
            (Some(e), _) if e.opacity <= 0.0 => continue,
            (Some(e), _) => {
                // (Its place says how far it moved, too.)
                moved.set((0.0, 0.0));
                own = e.at(e.inside).shown(item, e.opacity);
                &own
            }
        };
        if let Some((y0, y1)) = item.y_range()
            && (y1 + moved.get().1 < top || y0 + moved.get().1 > bottom)
        {
            continue;
        }
        match item {
            PaintItem::Rect { rect, color: c, radius } => {
                let (x, y) = to_screen(rect.x, rect.y);
                if c.a > 0 {
                    ui.quad(Quad::rect(Rect::new(x, y, rect.w, rect.h), color(*c)).radii(*radius));
                }
            }
            PaintItem::Border { rect, paint } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                let [t, rt, b, l] = paint.widths;
                let uniform = paint.widths.iter().all(|w| *w == t) && paint.colors.iter().all(|c| *c == paint.colors[0]);
                if uniform && paint.radius.iter().any(|r| *r > 0.0) {
                    ui.quad(Quad::rect(r, Color::TRANSPARENT).radii(paint.radius).border(t, color(paint.colors[0])));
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
            PaintItem::Text { x, y, width, text, font, color: c, .. } => {
                let key = Arc::as_ptr(&font.family) as usize;
                let role = *roles.entry(key).or_insert_with(|| ui.text.resolve_family(&font.family));
                let style = font_style(font, role);
                let (sx, sy) = to_screen(*x, *y);
                // The selected part of the run, under its text.
                if let Some(((i0, c0), (i1, c1))) = sel_range
                    && (i0..=i1).contains(&index)
                {
                    let n = text.chars().count();
                    let from = if index == i0 { c0.min(n) } else { 0 };
                    let to = if index == i1 { c1.min(n) } else { n };
                    if from < to {
                        let mut w = |k: usize| {
                            if k == 0 { 0.0 } else { ui.text.measure_width(&style, &text.chars().take(k).collect::<String>()).width }
                        };
                        let (x0, x1) = (w(from), w(to));
                        ui.fill(Rect::new(sx + x0, sy, x1 - x0, font.line_height), highlight, 0.0);
                    }
                }
                if let Some(m) = seek {
                    let r = Rect::new(sx, sy, *width, font.line_height);
                    let n = text.chars().count();
                    let best = found.map_or(0, |(rank, _)| rank);
                    if r.contains(m) {
                        found = Some((3, (index, char_at(ui, &style, text, m.x - sx))));
                    } else if m.y >= r.y && m.y < r.bottom() && best <= 2 {
                        // Beside a run on the pointer's row: its end if the pointer is
                        // past it, its start for the row's first run.
                        if m.x >= r.right() {
                            found = Some((2, (index, n)));
                        } else if best < 2 {
                            found = Some((2, (index, 0)));
                        }
                    } else if r.bottom() <= m.y && best <= 1 {
                        found = Some((1, (index, n)));
                    }
                }
                ui.text_at(&style, text, sx, sy, color(*c));
            }
            PaintItem::Placeholder { rect } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.12)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.25)));
            }
            PaintItem::Image { rect, node, opacity } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                let draw =
                    |img: &DecodedImage, rect: Rect| ImageDraw { opacity: *opacity, ..draw(img, rect, [0.0, 0.0, 1.0, 1.0], 0.0, None) };
                if page.document.element(*node).is_some_and(|e| &*e.name == "iframe") {
                    // Its page isn't laid out again while something scales it.
                    let r = if let PaintItem::Image { rect, .. } = &list.items[index] { Rect::new(x, y, rect.w, rect.h) } else { r };
                    let layer = ui.layer() + 1;
                    embeds.push(Embed { node: *node, rect: r, clip: ui.clip(), layer, page: (frame.x, frame.y - scroll) });
                    ui.begin_page(layer + EMBED_LAYERS);
                    continue;
                }
                if page.document.element(*node).is_some_and(|e| &*e.name == "video") {
                    // The picture due now, letterboxed (`object-fit: contain`, the default).
                    if let Some(img) = page.players.frame_for(*node) {
                        let s = (r.w / img.width).min(r.h / img.height);
                        let (w, h) = (img.width * s, img.height * s);
                        let fit = Rect::new(r.x + (r.w - w) * 0.5, r.y + (r.h - h) * 0.5, w, h);
                        ui.image(draw(&img, fit));
                    }
                    if page.players.animating() {
                        ui.wants_redraw = true;
                    }
                    continue;
                }
                match node_image(page, *node) {
                    Some(img) if page.document.element(*node).is_some_and(|e| &*e.name == "svg") => {
                        let (dx, dy, w, h) = oxide_core::svg::fit(&page.document, *node, (img.width, img.height), (r.w, r.h));
                        let prev = ui.push_clip(r);
                        ui.image(draw(&img, Rect::new(r.x + dx, r.y + dy, w, h)));
                        ui.restore_clip(prev);
                    }
                    Some(img) => ui.image(draw(&img, r)),
                    // An SVG with nothing to draw draws nothing.
                    None if page.document.element(*node).is_some_and(|e| &*e.name == "svg") => {}
                    // Still loading (or broken): a quiet placeholder of the right size.
                    None if r.w >= 8.0 && r.h >= 8.0 => {
                        ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.08)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.2)))
                    }
                    None => {}
                }
            }
            PaintItem::BackgroundImage { rect, image, opacity } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                if let Some(img) = page.base.join(&image.url).ok().and_then(|u| page.images.get(u.as_str())) {
                    paint_background(ui, &img, r, image, *opacity);
                }
            }
            PaintItem::Shadow { rect, radius, blur, color: c, around: (inner, corners) } => {
                let (ix, iy) = to_screen(inner.x, inner.y);
                let inner = Rect::new(ix, iy, inner.w, inner.h);
                let (x, y) = to_screen(rect.x, rect.y);
                ui.quad(
                    Quad::shadow(Rect::new(x, y, rect.w, rect.h), 0.0, blur.max(0.5), color(*c)).radii(*radius).except(inner, *corners),
                );
            }
            PaintItem::Gradient { rect, paint, opacity } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let (id, pixels, (tw, th)) = crate::gradient::texture(paint, rect.w, rect.h);
                ui.image(ImageDraw {
                    id,
                    version: 0,
                    width: tw,
                    height: th,
                    pixels,
                    rect: Rect::new(x, y, rect.w, rect.h),
                    uv: [0.0, 0.0, 1.0, 1.0],
                    clip: Rect::EVERYTHING,
                    radius: paint.radius[0],
                    opacity: *opacity,
                    mask: None,
                });
            }
            PaintItem::PushSpace { space, own } => {
                let (sp, p) = (&list.geometry.spaces[*space], placed[*space]);
                let (around, before) = (ui.clip(), effect.as_ref().map_or(moved.get(), |e| e.inside));
                match &mut effect {
                    Some(e) => {
                        // (What is around the effect has cut it off, and stays where it is.)
                        if sp.clips() && *space >= e.first_space {
                            let at = sp.parent.map_or((0.0, 0.0), |i| placed[i].shift);
                            moved.set((0.0, 0.0));
                            let r = e.at(at).rect(sp.clip);
                            let (x, y) = to_screen(r.x, r.y);
                            ui.push_clip(Rect::new(x, y, r.w, r.h));
                        }
                        e.inside = p.shift;
                    }
                    None => {
                        if sp.clips() {
                            ui.push_clip(Rect::new(frame.x + p.seen.x, frame.y + (p.seen.y - scroll), p.seen.w, p.seen.h));
                        }
                        if let (Some(node), Some(_)) = (sp.scroller(), own) {
                            let (x, y) = sp.offset(s);
                            ui.scroller(id(("scroller", tab, node)), Rect::EVERYTHING, (x * sp.scale.0, y * sp.scale.1));
                        }
                    }
                }
                let bars = own.filter(|o| *o > 0.0 && (sp.user_scrolls().0 || sp.user_scrolls().1));
                open.push((around, before, bars.map(|o| (*space, o))));
                moved.set(p.shift);
            }
            PaintItem::PopSpace => {
                let Some((around, before, bars)) = open.pop() else { continue };
                moved.set(before);
                let (mut place, mut fade) = (Xf::IDENTITY, 1.0);
                if let Some(e) = &mut effect {
                    e.inside = before;
                    moved.set((0.0, 0.0));
                    (place, fade) = (e.at(before), e.opacity);
                }
                if let Some((i, opacity)) = bars {
                    let sp = &list.geometry.spaces[i];
                    let r = place.rect(sp.clip);
                    let (x, y) = to_screen(r.x, r.y);
                    scrollbars(ui, sp, sp.offset(s), Rect::new(x, y, r.w, r.h), opacity * fade);
                }
                ui.restore_clip(around);
            }
            PaintItem::PushEffect(i) => {
                let e = &list.effects[*i];
                let shift = effect.as_ref().map_or(moved.get(), |e| e.inside);
                let own = e.space.map_or((0.0, 0.0), |i| placed[i].shift);
                // Its styles now, or as they were when the page was laid out.
                let base = page.animations.base(e.of.target, &page.styles);
                let now = base.map(|b| page.animations.shown(e.of.target, b, ui.clock));
                let around = effect.as_ref().map_or(Xf { tx: own.0, ty: own.1, ..Xf::IDENTITY }, |a| a.at(own));
                let place = |t: Option<(Transform, (LP, LP))>| match t.filter(|_| e.of.moves) {
                    Some((t, origin)) => around.after(&e.placed(&t, origin)),
                    None => around,
                };
                let next = page.animations.next_frame(e.of.target, ui.clock);
                if next.is_some() {
                    // Nothing has to be painted for what stays out of view.
                    let v = ui.clip().intersect(&frame);
                    let view = oxide_layout::Rect::new(v.x, v.y, v.w, v.h);
                    let b = e.bounds;
                    let seen = |t: Transform| {
                        let r = place(now.map(|n| (t, n.origin))).rect(b);
                        r.translate(frame.x, frame.y - scroll).intersects(&view)
                    };
                    let mut places = base.map(|b| page.animations.places(e.of.target, b)).unwrap_or_default();
                    places.extend(now.map(|n| n.transform));
                    // (On its way between two places it may cross the view.)
                    let on_way = || {
                        let all = places.iter().map(|t| place(now.map(|n| (*t, n.origin))).rect(b));
                        all.reduce(|a, b| a.union(&b)).is_some_and(|r| r.translate(frame.x, frame.y - scroll).intersects(&view))
                    };
                    if !e.of.moves || places.iter().any(|t| seen(*t)) || on_way() {
                        ui.animate_at(next);
                    }
                }
                let opacity = if e.of.fades { now.map_or(1.0, |n| n.opacity) } else { 1.0 };
                let opacity = opacity * effect.as_ref().map_or(1.0, |e| e.opacity);
                let new = Moving {
                    place: place(now.map(|n| (n.transform, n.origin))),
                    from: own,
                    opacity,
                    first_space: e.first_space,
                    inside: own,
                };
                effects.push((effect.replace(new), shift));
            }
            PaintItem::PopEffect => {
                let Some((around, shift)) = effects.pop() else { continue };
                effect = around;
                if let Some(e) = &mut effect {
                    e.inside = shift;
                }
                moved.set(shift);
            }
        }
    }
    if let Some((around, ..)) = open.first() {
        ui.restore_clip(*around);
    }

    // While a press lasts, the page gets the pointer wherever it goes.
    let held = !pressing && selection.press.is_some();
    let over = |m: &oxide_gfx::Point| frame.contains(*m) && resp.hovered;
    // Links: pointer cursor, status pill with the target, click to follow.
    let hovered_link = ui
        .input
        .mouse
        .filter(|m| frame.contains(*m) && resp.hovered)
        .and_then(|m| list.link_at_scrolled(m.x - frame.x, m.y - frame.y + scroll, s));
    let mut link_url = None;
    if let Some(node) = hovered_link {
        ui.cursor = CursorKind::Pointer;
        let href = page.document.element(node).and_then(|e| e.attr("href")).unwrap_or("");
        let base = if page.url.scheme() == "about" { &page.base } else { &page.url };
        if let Ok(url) = base.join(href.trim()) {
            status_pill(ui, frame, url.as_str());
            link_url = Some(url.to_string());
        }
    }
    // The element under the pointer drives :hover, the cursor and DOM pointer events.
    let pointer = ui
        .input
        .mouse
        .filter(|m| over(m) || held)
        .map(|m| if frame.contains(m) { list.hit_at_scrolled(m.x - frame.x, m.y - frame.y + scroll, s) } else { None });
    if let Some(m) = ui.input.mouse.filter(|m| over(m) || held) {
        actions.push(Action::PageInput { tab, event: PageEvent::Pointer(m.x - frame.x, m.y - frame.y) });
    }
    if let Some(node) = pointer {
        actions.push(Action::PageInput { tab, event: PageEvent::Hover(node) });
        if resp.press_started {
            actions.push(Action::PageInput { tab, event: PageEvent::Down(node, 0) });
            selection.pressed = node;
            selection.pressed_link = hovered_link.is_some();
        }
        if ui.input.released && (held || pressing) {
            actions.push(Action::PageInput { tab, event: PageEvent::Up(node, 0) });
        }
        for &(button, down) in &ui.input.other_buttons {
            let event = if down { PageEvent::Down(node, button) } else { PageEvent::Up(node, button) };
            actions.push(Action::PageInput { tab, event });
            // The middle button opens links in a new tab.
            if button == 1
                && !down
                && let Some(url) = &link_url
            {
                actions.push(Action::Navigate { tab, url: url.clone(), new_tab: true });
            }
        }
        match node.and_then(|n| page.styles.get(n)).map(|s| s.cursor) {
            Some(Cursor::Pointer) => ui.cursor = CursorKind::Pointer,
            Some(Cursor::Text) => ui.cursor = CursorKind::Text,
            Some(Cursor::EwResize | Cursor::ColResize) => ui.cursor = CursorKind::ResizeEw,
            Some(Cursor::Default) if hovered_link.is_none() => ui.cursor = CursorKind::Default,
            _ => {}
        }
    }
    // Pressing starts a selection: a caret (and a selection the page keeps) in a text
    // field, or a text selection the browser keeps elsewhere. Dragging extends it.
    if pressing && let Some(m) = ui.input.mouse {
        let (px, py) = (m.x - frame.x, m.y - frame.y + scroll);
        let field = pointer.flatten().filter(|&n| list.field(n).is_some());
        selection.press = Some((m, field));
        selection.dragged = false;
        selection.clear();
        match field {
            Some(n) => {
                if let Some(c) = list.caret_at(n, px, py, s) {
                    actions.push(Action::PageInput { tab, event: PageEvent::Caret(n, c, ui.input.shift) });
                }
            }
            None => {
                if let Some((_, pos)) = found {
                    selection.list = Some(list_key);
                    selection.anchor = pos;
                    selection.focus = pos;
                    selection.note_runs(list);
                }
            }
        }
    } else if ui.input.down
        && let (Some((start, field)), Some(m)) = (selection.press, ui.input.mouse)
        && ui.input.mouse_moved
    {
        if (m.x - start.x).abs() + (m.y - start.y).abs() > 4.0 {
            selection.dragged = true;
        }
        if selection.dragged {
            match field {
                Some(n) => {
                    if let Some(c) = list.caret_at(n, m.x - frame.x, m.y - frame.y + scroll, s) {
                        actions.push(Action::PageInput { tab, event: PageEvent::Caret(n, c, true) });
                    }
                }
                None => {
                    if let Some((_, pos)) = found
                        && selection.list == Some(list_key)
                    {
                        selection.focus = pos;
                        selection.note_runs(list);
                    }
                }
            }
        }
    }
    let dragged = selection.dragged;
    if ui.input.released && selection.press.is_some() {
        selection.press = None;
        if selection.anchor == selection.focus {
            selection.clear();
        }
    }
    // A click goes to the innermost element that both the press and the release were in;
    // scripts get the first say. Dragging a link isn't following it.
    if resp.clicked
        && !(dragged && selection.pressed_link)
        && let Some(m) = ui.input.mouse
    {
        let target = list.hit_at_scrolled(m.x - frame.x, m.y - frame.y + scroll, s);
        let doc = &page.document;
        let known = |n: &NodeId| n.index() < doc.len();
        let up = |n: NodeId| std::iter::successors(Some(n).filter(known), |&n| doc.node(n).parent.or_else(|| doc.shadow_host(n)));
        let target = match (target, selection.pressed) {
            (Some(a), Some(b)) => up(a).find(|x| up(b).any(|y| y == *x)).filter(|n| doc.element(*n).is_some()),
            _ => None,
        };
        actions.push(Action::PageClick { tab, node: target, link: link_url, new_tab: ui.input.modifier_new_tab });
    }
    list.height
}

/// Thin scrollbar thumbs along a scroll container's edges (`screen`: its padding box).
fn scrollbars(ui: &mut Ui, s: &oxide_layout::geometry::Space, at: (f32, f32), screen: Rect, opacity: f32) {
    if screen.w <= 0.0 || screen.h <= 0.0 {
        return;
    }
    let tk = ui.theme.tokens;
    let track = screen.inset(2.0);
    // A thumb's start and length for a view of `view` px that can scroll `max` further.
    let thumb = |view: f32, max: f32, at: f32, track: f32| {
        let len = (view / (view + max) * track).max(tk.space.s6).min(track);
        (at / max * (track - len), len)
    };
    let color = Color::rgba(0.0, 0.0, 0.0, 0.35 * opacity);
    let user = s.user_scrolls();
    // Its own px can be larger or smaller on the page.
    let max = (s.max.0 * s.scale.0, s.max.1 * s.scale.1);
    if user.1 && max.1 > 0.5 {
        let (y, h) = thumb(screen.h, max.1, at.1 * s.scale.1, track.h);
        ui.fill(Rect::new(track.right() - 4.0, track.y + y, 4.0, h), color, tk.radius.full);
    }
    if user.0 && max.0 > 0.5 {
        let (x, w) = thumb(screen.w, max.0, at.0 * s.scale.0, track.w);
        ui.fill(Rect::new(track.x + x, track.bottom() - 4.0, w, 4.0), color, tk.radius.full);
    }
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
    if page.document.element(n).is_some_and(|e| &*e.name == "canvas") {
        return page.images.get(&oxide_core::image::canvas_key(n));
    }
    if page.document.element(n).is_some_and(|e| &*e.name == "svg") {
        return page.images.get(&oxide_core::svg::key(n));
    }
    let url = img_source(&page.document, n, &page.base)?;
    page.images.get(url.as_str())
}

fn draw(img: &DecodedImage, rect: Rect, uv: [f32; 4], radius: f32, mask: Option<Color>) -> ImageDraw {
    ImageDraw {
        id: img.id,
        version: img.version,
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
fn paint_background(ui: &mut Ui, img: &DecodedImage, area: Rect, layer: &BgImage, opacity: f32) {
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
    let (x0, x1, u0, u1) =
        if layer.repeat.0 { (area.x, area.right(), (area.x - ox) / tw, (area.right() - ox) / tw) } else { (ox, ox + tw, 0.0, 1.0) };
    let (y0, y1, v0, v1) =
        if layer.repeat.1 { (area.y, area.bottom(), (area.y - oy) / th, (area.bottom() - oy) / th) } else { (oy, oy + th, 0.0, 1.0) };
    let dest = Rect::new(x0, y0, x1 - x0, y1 - y0);
    let prev = ui.push_clip(area);
    let mask = layer.mask.map(color);
    let radius = if layer.repeat == (true, true) { layer.radius[0] } else { 0.0 };
    ui.image(ImageDraw { opacity, ..draw(img, dest, [u0, v0, u1, v1], radius, mask) });
    ui.restore_clip(prev);
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    fn page(html: &str) -> Arc<Page> {
        let url = oxide_net::Url::parse(&format!("data:text/html,{html}")).unwrap();
        Arc::new(oxide_core::page::load_blocking(url, oxide_css::media::MediaContext::default()).unwrap())
    }

    /// Calls `layout_for` until it returns a layout that isn't `stale` (or times out).
    fn settle(
        cache: &mut HashMap<TabId, CachedLayout>,
        worker: &mut LayoutWorker,
        text: &mut TextSystem,
        page: &Arc<Page>,
        width: f32,
        stale: Option<&Arc<DisplayList>>,
    ) -> Arc<DisplayList> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(l) = layout_for(cache, Some(worker), TabId(1), 7, page, width, 600.0, text, 0.0)
                && stale.is_none_or(|s| !Arc::ptr_eq(s, &l))
            {
                return l;
            }
            assert!(Instant::now() < deadline, "the layout never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn layouts_arrive_from_the_worker_and_stale_ones_fill_in() {
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = wakes.clone();
        let mut worker = LayoutWorker::spawn(Arc::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let mut cache = HashMap::new();
        let mut text = TextSystem::new();
        let p = page("<p>hello world</p>");
        assert!(layout_for(&mut cache, Some(&mut worker), TabId(1), 7, &p, 800.0, 600.0, &mut text, 0.0).is_none(), "nothing yet");
        let first = settle(&mut cache, &mut worker, &mut text, &p, 800.0, None);
        assert_eq!(first.width, 800.0);
        assert!(wakes.load(std::sync::atomic::Ordering::SeqCst) >= 1, "the UI was woken");
        // A resize: the old layout is shown until the new one lands.
        let meanwhile = layout_for(&mut cache, Some(&mut worker), TabId(1), 7, &p, 400.0, 600.0, &mut text, 0.0).unwrap();
        assert!(Arc::ptr_eq(&meanwhile, &first) || meanwhile.width == 400.0);
        let resized = settle(&mut cache, &mut worker, &mut text, &p, 400.0, Some(&first));
        assert_eq!(resized.width, 400.0);
        // Another navigation never sees this one's layout.
        assert!(layout_for(&mut cache, Some(&mut worker), TabId(1), 8, &page("<p>next</p>"), 400.0, 600.0, &mut text, 0.0).is_none());
    }
}

#[cfg(test)]
mod height_tests {
    use super::*;

    /// Lays a page out in a window 600 px high, then in another. Returns both layouts.
    fn resized(html: &str, height: f32) -> [Arc<DisplayList>; 2] {
        let url = oxide_net::Url::parse(&format!("data:text/html,<!doctype html><body style='margin:0'>{html}")).unwrap();
        let page = Arc::new(oxide_core::page::load_blocking(url, oxide_css::media::MediaContext::default()).unwrap());
        let (mut cache, mut text) = (HashMap::new(), TextSystem::new());
        [600.0, height].map(|h| layout_for(&mut cache, None, TabId(1), 1, &page, 800.0, h, &mut text, 0.0).unwrap())
    }

    fn bottom_of_last_box(list: &DisplayList) -> f32 {
        list.geometry.hits.iter().map(|b| b.rect.y + b.rect.h).fold(0.0, f32::max)
    }

    #[test]
    fn what_depends_on_the_height_follows_it() {
        let bar = "<p>x</p><div style='position:fixed;bottom:0;height:30px;width:100px'>bar</div>";
        let [_, lower] = resized(bar, 400.0);
        assert_eq!(bottom_of_last_box(&lower), 400.0, "a bar at the bottom");
        let full = "<style>html,body{height:100%25}</style><div style='height:100%25;width:9px'></div>";
        let [_, lower] = resized(full, 400.0);
        assert_eq!((bottom_of_last_box(&lower), lower.height), (400.0, 400.0), "percentages of the window");
        let [_, higher] = resized("<p>short</p>", 900.0);
        assert_eq!(higher.height, 900.0, "a page fills the window");
    }

    #[test]
    fn a_height_that_doesnt_matter_lays_nothing_out() {
        // (Something fixed at the top doesn't need the height either.)
        let page = "<div style='position:fixed;top:0'>bar</div><div style='height:3000px'>long</div>";
        for height in [400.0, 900.0] {
            let [before, after] = resized(page, height);
            assert!(Arc::ptr_eq(&before, &after));
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn selected_text_spans_runs_and_lines() {
        let font = FontSpec::from_style(&oxide_css::style::ComputedStyle::initial());
        let run = |x: f32, y: f32, t: &str| PaintItem::Text {
            x,
            y,
            width: 50.0,
            text: t.into(),
            font: font.clone(),
            color: oxide_css::values::Rgba::BLACK,
            baseline: 12.0,
        };
        let list = DisplayList {
            items: vec![run(0.0, 0.0, "Hello "), run(40.0, 0.0, "brave"), PaintItem::PopSpace, run(0.0, 30.0, "new world")],
            ..Default::default()
        };
        let mut sel =
            TextSelection { list: Some(&list as *const DisplayList as usize), anchor: (3, 3), focus: (0, 2), ..Default::default() };
        assert_eq!(sel.text(&list).as_deref(), Some("llo brave\nnew"), "backwards selections read forwards");
        sel.focus = sel.anchor;
        assert_eq!(sel.text(&list), None, "a collapsed selection is nothing");
        sel.focus = (0, 2);
        sel.clear();
        assert_eq!(sel.text(&list), None);
    }
}
