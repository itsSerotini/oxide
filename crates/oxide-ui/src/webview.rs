//! Renders a loaded page: runs layout (cached per tab and viewport size), paints the
//! display list into the viewport frame with culling and clips, and handles link
//! hover and clicks.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::image::DecodedImage;
use oxide_core::page::Page;
use oxide_css::look::{Filtered, LineStyle};
use oxide_css::paint::ImageSource;
use oxide_css::style::{BgRepeat, BgSize, Cursor};
use oxide_css::transform::{Affine, Transform};
use oxide_css::values::LengthPercentage as LP;
use oxide_gfx::{Color, Cut, FontRole, Quad, Rect, TextStyle, TextSystem};
use oxide_gfx::{ImageDraw, PageFonts};
use oxide_html::NodeId;
use oxide_layout::boxes::Pictured;
use oxide_layout::display::{Fit, Glow, Layer, Radii, Xf};
use oxide_layout::geometry::{Placed, SpaceKind, bounds};
use oxide_layout::texts::{self, Order, Point, Span};
use oxide_layout::{DisplayList, FontSpec, FontWidths, LayoutStats, PaintItem, Scrolled, TextMeasurer};

use crate::shell::{Action, PageEvent};
use crate::ui::{Align, CursorKind, Shown, Ui, id};

/// Bridges layout's measurement API to the GPU text system, so pages are measured
/// with exactly the shaper that paints them.
pub struct PageMeasurer<'a> {
    pub text: &'a mut TextSystem,
    roles: HashMap<usize, FontRole>,
    /// The one asked for before: words that follow each other mostly have the same.
    last: Option<(usize, FontRole)>,
    baselines: HashMap<(u64, u64), f32>,
    /// `line-height: normal`, by the same names with 0 for the height.
    lines: HashMap<(u64, u64), f32>,
    /// The fonts that were measured, by where their family is, and the last of them.
    used: HashMap<(usize, u16, bool), Arc<Vec<String>>>,
    noted: (usize, u16, bool),
}

/// Most fonts of one page that its scripts are told the widths of.
const FONTS_TOLD: usize = 64;

impl<'a> PageMeasurer<'a> {
    pub fn new(text: &'a mut TextSystem) -> Self {
        let (roles, baselines, lines, used) = Default::default();
        Self { text, roles, last: None, baselines, lines, used, noted: (0, 0, false) }
    }

    fn note(&mut self, font: &FontSpec) {
        let key = (Arc::as_ptr(&font.family) as usize, font.weight, font.italic);
        if key != self.noted {
            self.noted = key;
            self.used.entry(key).or_insert_with(|| font.family.clone());
        }
    }

    /// Adds the fonts that were measured to those that are `known`.
    pub fn note_fonts(&mut self, known: &mut Arc<Vec<FontWidths>>) {
        const SIZE: f32 = 100.0;
        for ((_, weight, italic), family) in std::mem::take(&mut self.used) {
            let font = FontSpec { family, size: SIZE, line_height: SIZE, weight, italic, letter_spacing: 0.0, features: None };
            if known.len() >= FONTS_TOLD || known.iter().any(|k| k.is_of(&font)) {
                continue;
            }
            let baseline = (self.baseline(&font) - SIZE / 2.0) / SIZE;
            let style = self.style(&font);
            let lines = self.text.line_parts(&style);
            let widths = self.text.advances(&style, FontWidths::letters()).iter().map(|w| (w / SIZE * 1000.0).round() as u16).collect();
            Arc::make_mut(known).push(FontWidths { family: font.family, weight, italic, baseline, lines, widths });
        }
    }

    fn style(&mut self, f: &FontSpec) -> TextStyle {
        let key = Arc::as_ptr(&f.family) as usize;
        let role = match self.last {
            Some((k, r)) if k == key => r,
            _ => *self.roles.entry(key).or_insert_with(|| self.text.resolve_family(&f.family)),
        };
        self.last = Some((key, role));
        let features = f.features.as_ref().map_or(0, |f| self.text.features(f));
        font_style(f, role, features)
    }
}

fn font_style(f: &FontSpec, role: FontRole, features: u16) -> TextStyle {
    TextStyle {
        size: f.size.max(1.0),
        line_height: f.line_height.max(1.0),
        weight: f.weight,
        role,
        tracking: if f.size > 0.0 { f.letter_spacing / f.size } else { 0.0 },
        wrap: None,
        italic: f.italic,
        features,
    }
}

impl TextMeasurer for PageMeasurer<'_> {
    fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
        self.note(font);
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

    fn extent(&mut self, font: &FontSpec) -> (f32, f32) {
        let s = self.style(font);
        self.text.extent(&s)
    }

    fn normal_line(&mut self, font: &FontSpec) -> f32 {
        let key = (font.size.to_bits() as u64, Arc::as_ptr(&font.family) as u64 ^ (font.weight as u64) << 48 ^ (font.italic as u64) << 60);
        if let Some(l) = self.lines.get(&key) {
            return *l;
        }
        self.note(font);
        let s = self.style(font);
        let l = self.text.normal_line(&s);
        self.lines.insert(key, l);
        l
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
    /// Whether it is of the page as it is now.
    pub fn is_of(&self, page: &Arc<Page>) -> bool {
        Arc::ptr_eq(&self.page, page)
    }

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

    /// The page and its layout, if that is of the navigation `nav`.
    pub fn of(&self, nav: u64) -> Option<(Arc<Page>, Arc<DisplayList>)> {
        (self.nav == nav).then(|| (self.page.clone(), self.list.clone()))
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
    known: Vec<(TabId, Known)>,
    fonts: usize,
}

/// What is known of a page from its last layout.
#[derive(Default)]
struct Known {
    layouter: oxide_layout::Layouter,
    /// Works out what is in containers, whose size only a layout tells.
    restyler: oxide_css::Restyler,
    fonts: Arc<Vec<FontWidths>>,
    /// The page's own fonts it was laid out with ([`TextSystem::scope`]).
    scope: u32,
}

impl PageLayouter {
    /// Lays the page of `tab` out in a viewport, as its animations have it at `now`.
    pub fn lay_out(&mut self, tab: TabId, page: &Page, width: f32, height: f32, now: f64) -> (DisplayList, LayoutStats) {
        let coming = register_fonts(&mut self.text, page);
        if self.fonts != self.text.fonts_version() {
            self.fonts = self.text.fonts_version();
            self.known.clear();
        }
        let mut known = match self.known.iter().position(|k| k.0 == tab) {
            Some(i) => self.known.remove(i).1,
            None => Default::default(),
        };
        // The page may have got a font that was there for another, or lost one.
        if known.scope != self.text.scope() {
            known = Known { scope: self.text.scope(), ..Default::default() };
        }
        let mut out = lay_out_with(&mut known, &mut self.text, page, width, height, now);
        Arc::make_mut(&mut out.0.geometry).fonts_coming = coming;
        if self.known.len() == PAGES_KNOWN {
            self.known.remove(0);
        }
        self.known.push((tab, known));
        out
    }
}

/// Lays a page out in a viewport, as its animations have it at `now`.
pub fn lay_out(text: &mut TextSystem, page: &Page, width: f32, height: f32, now: f64) -> (DisplayList, LayoutStats) {
    let coming = register_fonts(text, page);
    let mut out = lay_out_with(&mut Default::default(), text, page, width, height, now);
    Arc::make_mut(&mut out.0.geometry).fonts_coming = coming;
    out
}

fn lay_out_with(known: &mut Known, text: &mut TextSystem, page: &Page, width: f32, height: f32, now: f64) -> (DisplayList, LayoutStats) {
    let mut m = PageMeasurer::new(text);
    let sizes = |of: Pictured<'_>| match of {
        Pictured::Node(n) if page.document.element(n).is_some_and(|e| &*e.name == "video") => page.players.size_of(n),
        Pictured::Node(n) => node_image(page, n).map(|(i, by)| (i.width / by, i.height / by)),
        Pictured::Url(u) => page.images.get(page.base.join(u).ok()?.as_str()).map(|i| (i.width, i.height)),
    };
    // Read first: a picture that comes meanwhile may not be in it.
    let pictures = page.images.version();
    let mut stats = LayoutStats::default();
    let Known { layouter, restyler, fonts, .. } = known;
    let mut lay_out = |styles: &Arc<oxide_css::Styles>| {
        let styles = page.animations.laid_out(&page.document, styles, now);
        let (list, s) = layouter.layout(&page.document, &styles, &page.form, width, height, &mut m, &sizes);
        stats = s;
        list
    };
    let (mut list, _) = oxide_layout::settled(restyler, &page.document, &page.styles, &mut lay_out);
    list.pictures = pictures;
    m.note_fonts(fonts);
    Arc::make_mut(&mut list.geometry).fonts = fonts.clone();
    (list, stats)
}

/// The text that follows is `page`'s: with its web fonts, and no other page's. True if more
/// of them are on their way.
pub fn register_fonts(text: &mut TextSystem, page: &Page) -> bool {
    let coming = page.fonts.are_coming();
    text.use_fonts(page.fonts.all().iter().map(|f| oxide_gfx::WebFace {
        family: f.face.family.clone(),
        data: f.data.clone(),
        weight: f.face.weight,
        italic: f.face.italic,
        ranges: f.face.ranges.as_slice().into(),
    }));
    coming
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

/// Up to this size (px), what moves for ever is a dot or a spinner, not a picture of its own.
const LITTLE: f32 = 96.0;
/// Seconds between two frames of a little thing that only changes its looks, and of one that
/// moves.
const PULSE: f64 = 1.0 / 30.0;
const SPIN: f64 = 1.0 / 60.0;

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
    let mut shown: HashMap<NodeId, f64> = HashMap::new();
    // (Generated content goes by its element. What something else moves counts as in view.)
    let effects = &c.list.effects;
    for r in g.hits.iter().chain(&g.boxes).chain(&g.inlines).filter(|r| moving.contains(&r.node)) {
        let at = r.space.map_or(Placed::UNMOVED, |i| placed[i as usize]);
        let on_screen = at.bounds(r.rect).translate(frame.x - s.page.0, frame.y - s.page.1);
        if !effects.is_empty() || r.rect.w <= 0.0 || r.rect.h <= 0.0 || on_screen.intersects(&view) {
            let little = ui.calm && effects.is_empty() && r.rect.w <= LITTLE && r.rect.h <= LITTLE;
            let step = if little { PULSE } else { 0.0 };
            shown.entry(r.node).and_modify(|s| *s = s.min(step)).or_insert(step);
        }
    }
    let next = page.animations.next_layout(ui.clock, |n| shown.get(&n).copied());
    c.in_view = Some(shown.into_keys().collect());
    ui.animate_at(next);
}

pub(crate) fn color(c: oxide_css::values::Rgba) -> Color {
    Color::rgba(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, c.a as f32 / 255.0)
}

/// An `<iframe>` box met while painting: its frame's page is drawn there afterwards.
pub struct Embed {
    pub node: NodeId,
    /// The iframe's content box on screen.
    pub rect: Rect,
    /// The clip in effect where it was painted.
    pub clip: Rect,
    pub cut: Cut,
    /// The first of the layers left free for it: what the page paints later is above.
    pub layer: usize,
    /// Where the page around it starts on screen (its origin, scrolled).
    pub page: (f32, f32),
    /// It is in something turned: `rect` and `clip` are places in there, and this says
    /// where those are on screen, and what cuts that off.
    pub turn: Option<(Affine, (Rect, Cut))>,
}

/// What painting goes back to after a turned part of a page.
struct Around {
    range: (f32, f32),
    origin: Option<(f32, f32)>,
    seek: Option<oxide_gfx::Point>,
    effect: Option<Moving>,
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

/// What a press chooses, and a drag that follows it goes by.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Unit {
    #[default]
    Char,
    Word,
    Paragraph,
}

/// Text that is selected in a page (outside text fields, which the page itself handles):
/// by the user with the pointer, or by a script. And the press or drag in progress.
#[derive(Debug, Default, Clone)]
pub struct TextSelection {
    /// The document it is in: another one has nothing selected.
    nav: u64,
    /// Where it starts and where the user went from there (the same: just a place).
    ends: Option<(Point, Point)>,
    /// The page doesn't know yet.
    news: bool,
    /// What the press chose, which stays selected, and what was before it.
    unit: Unit,
    start: Option<(Point, Point)>,
    before: Option<(Point, Point)>,
    /// The order of the texts in the document (by address and revision) they are in.
    order: Option<((usize, u64), Arc<Order>)>,
    /// Where the primary button went down, and the text field it went down in.
    press: Option<(oxide_gfx::Point, Option<NodeId>)>,
    /// The element it went down on, and whether that is in a link.
    pressed: Option<NodeId>,
    pressed_link: bool,
    /// The pointer moved since the press.
    dragged: bool,
}

impl TextSelection {
    /// The selection of the document that load `nav` brought.
    pub fn of_page(&mut self, nav: u64) -> &mut Self {
        if self.nav != nav {
            *self = Self { nav, ..Self::default() };
        }
        self
    }

    /// What is selected, and the order of the texts it counts on.
    fn span(&self) -> Option<(Span, &Arc<Order>)> {
        let ((a, b), (_, order)) = (self.ends?, self.order.as_ref()?);
        Some((order.between(a, b)?, order))
    }

    /// Learns the order of the texts in `doc`, if it matters.
    fn read(&mut self, doc: &Arc<oxide_html::Document>) {
        let key = (Arc::as_ptr(doc) as usize, doc.revision);
        if self.ends.is_some() && self.order.as_ref().is_none_or(|o| o.0 != key) {
            self.order = Some((key, Arc::new(Order::new(doc))));
        }
    }

    /// The selected text as the page shows it.
    pub fn text(&self, list: &DisplayList, page: &Page) -> Option<String> {
        let (span, order) = self.span()?;
        Some(span.text(list, order, &|n| selectable(page, n))).filter(|t| !t.is_empty())
    }

    /// Selects what a script of the page does (`None`: nothing).
    pub fn set(&mut self, ends: Option<(Point, Point)>) {
        (self.ends, self.news, self.start) = (ends, false, None);
    }

    fn put(&mut self, ends: Option<(Point, Point)>) {
        self.news |= self.ends != ends;
        self.ends = ends;
    }

    /// Nothing is selected.
    pub fn clear(&mut self) {
        self.put(None);
        (self.start, self.before) = (None, None);
    }

    /// The page handles the press itself: what was selected before it stays.
    pub fn press_taken(&mut self) {
        if self.start.take().is_some() {
            (self.ends, self.news) = (self.before, false);
        }
    }

    /// The place `at` in the text, and what is chosen there.
    fn chosen(unit: Unit, list: &DisplayList, at: TextPos) -> Option<(Point, Point)> {
        let whole = match unit {
            Unit::Char => None,
            Unit::Word => texts::word_at(list, at.0, at.1),
            Unit::Paragraph => texts::paragraph_at(list, at.0),
        };
        whole.or_else(|| texts::point(list, at.0, at.1).map(|p| (p, p)))
    }

    /// The button went down at `at`: `clicks` in a row.
    fn press_at(&mut self, list: &DisplayList, at: TextPos, clicks: u8, extend: bool) {
        self.unit = match clicks {
            2 => Unit::Word,
            3.. => Unit::Paragraph,
            _ => Unit::Char,
        };
        let Some(new) = Self::chosen(self.unit, list, at) else { return self.clear() };
        self.before = self.ends;
        match self.ends.filter(|_| extend && self.unit == Unit::Char) {
            Some((anchor, _)) => {
                self.start = Some((anchor, anchor));
                self.put(Some((anchor, new.1)));
            }
            None => {
                self.start = Some(new);
                self.put(Some(new));
            }
        }
    }

    /// The pointer went to `at` with the button down.
    fn drag_to(&mut self, list: &DisplayList, at: TextPos) {
        let (Some((from, to)), Some(new)) = (self.start, Self::chosen(self.unit, list, at)) else { return };
        let Some((_, order)) = &self.order else { return };
        // What the press chose stays, whichever way it goes.
        let ends = if order.cmp(new.0, from).is_lt() { (to, new.0) } else { (from, new.1) };
        self.put(Some(ends));
    }

    /// What the page is to know: the two ends, if they are news.
    fn take_news(&mut self) -> Option<Option<(Point, Point)>> {
        std::mem::take(&mut self.news).then_some(self.ends)
    }
}

/// Whether the user may select the text of a node (`user-select`).
fn selectable(page: &Page, text: NodeId) -> bool {
    let doc = &page.document;
    let parent = (text.index() < doc.len()).then(|| doc.node(text).parent).flatten();
    parent.is_none_or(|p| can_select(page, p))
}

fn can_select(page: &Page, element: NodeId) -> bool {
    page.styles.get(element).is_none_or(|s| s.user_select != oxide_css::style::UserSelect::None)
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

/// What was found in a page, and which hit the user is at.
#[derive(Clone, Copy)]
pub struct Hits<'a> {
    pub found: &'a texts::Found,
    pub current: Option<u32>,
}

/// Behind what was found, and behind the one the user is at.
const HIT: Color = Color::rgba(1.0, 0.82, 0.1, 0.45);
const HIT_NOW: Color = Color::rgba(1.0, 0.5, 0.05, 0.8);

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
    found: Option<Hits<'_>>,
    failed: &mut Vec<(TabId, u64)>,
) -> f32 {
    let (clip, cut, turns) = (ui.clip(), ui.cut(), ui.turns());
    let painted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        paint(&mut *ui, tab, page, list, frame, s, &mut *actions, &mut *embeds, &mut *selection, found)
    }));
    painted.unwrap_or_else(|_| {
        ui.interrupt(turns, |n| id(("failed", tab, n)));
        ui.restore_clip(clip);
        ui.set_cut(cut);
        embeds.clear();
        failed.push((tab, nav));
        frame.h
    })
}

/// Paints the display list into `frame`, scrolled as `s` says. Returns the content height.
/// `<iframe>` boxes are not painted here but listed in `embeds`. `selection` is the
/// page's text selection (painted here, and updated by presses and drags), `found` what the
/// user is looking for in the page.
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
    found_text: Option<Hits<'_>>,
) -> f32 {
    // What is behind a page that is shown dark is dark, too.
    let behind = if list.dark { oxide_css::color::DARK_CANVAS } else { 0xffffff };
    let behind = color(oxide_css::values::Rgba::rgb(behind));
    let canvas = list.background.map_or(behind, |c| over(color(c), behind));
    ui.fill(frame, canvas, 0.0);
    let resp = ui.interact(id(("page", tab)), frame, false);
    selection.read(&page.document);
    // Where to look for a text position: the pointer while pressing or dragging in text.
    let pressing = resp.press_started && ui.input.mouse.is_some_and(|m| frame.contains(m));
    let dragging = !pressing && ui.input.down && selection.press.is_some_and(|(_, field)| field.is_none());
    let mut seek = ui.input.mouse.filter(|_| pressing || (dragging && ui.input.mouse_moved));
    // Best text position found for `seek`: inside a run, then beside one on its row,
    // then the end of the last run above the pointer.
    let mut found: Option<(u8, TextPos)> = None;
    let selected = selection.span().map(|(span, order)| (span, order.clone()));
    let highlight = Color::rgba(0xD9 as f32 / 255.0, 0x6B as f32 / 255.0, 0x43 as f32 / 255.0, 0.33);

    let (scroll_x, scroll) = s.page;
    let mut range = (scroll, scroll + frame.h);
    // Where scrolling has put what is in each space, and how far what is being painted
    // moved for the one it is in.
    let placed = list.geometry.place(s);
    let moved = Cell::new((0.0f32, 0.0f32));
    // A place on the page is rounded a little first: what is left of it after scrolling is
    // then the same however far that was.
    let fine = |v: f32| (v * 64.0).round() / 64.0;
    // In something turned, places are among those in there, from this one on.
    let origin = Cell::new(None::<(f32, f32)>);
    let to_screen = |x: f32, y: f32| match origin.get() {
        None => (frame.x + (fine(x) + (moved.get().0 - scroll_x)), frame.y + (fine(y) + (moved.get().1 - scroll))),
        Some(o) => (fine(x) + (moved.get().0 - o.0), fine(y) + (moved.get().1 - o.1)),
    };
    // The same for what nothing has scrolled.
    let on_screen = || origin.get().map_or((frame.x - scroll_x, frame.y - scroll), |o| (-o.0, -o.1));
    ui.scroller(id(("page", tab)), frame, (scroll_x, scroll));
    // Open spaces: the clip and the move around each, and which one to draw scrollbars
    // for, how opaque.
    type Bars = Option<(usize, f32)>;
    type Open = ((Rect, Cut), (f32, f32), Bars, Option<Box<Around>>);
    let mut open: Vec<Open> = Vec::new();
    let turns = ui.turns();
    // How the painter turns boxes now, by the space they make; the boxes of the turned parts
    // that are open; and how many parts each is drawn in.
    let mut turning: HashMap<usize, Affine> = HashMap::new();
    let mut turned: Vec<Option<NodeId>> = Vec::new();
    let mut parts: HashMap<Option<NodeId>, u32> = HashMap::new();
    let mut key = |node: Option<NodeId>| {
        let part = parts.entry(node).or_default();
        *part += 1;
        id(("turn", tab, node.map(|n| n.0), *part))
    };
    // Something turned is out of view: how many spaces deep it is in there.
    let mut hidden = 0usize;
    // What moves or fades what is being painted, on top of scrolling, and what did before.
    let mut effect: Option<Moving> = None;
    let mut effects: Vec<(Option<Moving>, (f32, f32))> = Vec::new();
    let mut roles: HashMap<usize, FontRole> = HashMap::new();
    for (index, item) in list.items.iter().enumerate() {
        if hidden > 0 {
            match item {
                PaintItem::PushSpace { .. } => hidden += 1,
                PaintItem::PopSpace => hidden -= 1,
                _ => {}
            }
            continue;
        }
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
            && (y1 + moved.get().1 < range.0 || y0 + moved.get().1 > range.1)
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
                if paint.lines != [LineStyle::Solid; 4] {
                    crate::lines::border(ui, r, paint);
                    continue;
                }
                let [t, rt, b, l] = paint.widths;
                let uniform = paint.widths.iter().all(|w| *w == t) && paint.colors.iter().all(|c| *c == paint.colors[0]);
                let round = paint.radius.iter().any(|r| *r > 0.0);
                // Two sides that meet and don't look the same, or would show twice there.
                let meet = |(i, j): (usize, usize)| {
                    let (a, b) = (paint.colors[i], paint.colors[j]);
                    paint.widths[i] > 0.0 && paint.widths[j] > 0.0 && (a != b || a.a < 255) && (a.a > 0 || b.a > 0)
                };
                if uniform && round {
                    ui.quad(Quad::rect(r, Color::TRANSPARENT).radii(paint.radius).border(t, color(paint.colors[0])));
                } else if round || [(0, 1), (1, 2), (2, 3), (3, 0)].into_iter().any(meet) {
                    for (i, c) in paint.colors.iter().enumerate() {
                        if c.a > 0 && !paint.colors[..i].contains(c) {
                            ui.quad(Quad::sides(r, paint.radius, paint.widths, paint.colors.map(|o| o == *c), color(*c)));
                        }
                    }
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
            PaintItem::Text { x, y, width, text, font, color: c, source, baseline, look, .. } => {
                let key = Arc::as_ptr(&font.family) as usize;
                let role = *roles.entry(key).or_insert_with(|| ui.text.resolve_family(&font.family));
                let features = font.features.as_ref().map_or(0, |f| ui.text.features(f));
                let style = font_style(font, role, features);
                let (sx, sy) = to_screen(*x, *y);
                // Parts of the run are marked under its text.
                let mark = |ui: &mut Ui, chars: std::ops::Range<usize>, color: Color| {
                    let w = |ui: &mut Ui, k: usize| {
                        let end = text.char_indices().nth(k).map_or(text.len(), |(b, _)| b);
                        if k == 0 { 0.0 } else { ui.text.measure_width(&style, &text[..end]).width }
                    };
                    let (x0, x1) = (w(ui, chars.start), w(ui, chars.end));
                    ui.fill(Rect::new(sx + x0, sy, x1 - x0, font.line_height), color, 0.0);
                };
                if let Some((span, order)) = &selected
                    && let Some(chars) = span.of(item, order)
                    && source.as_ref().is_some_and(|s| selectable(page, s.node))
                {
                    mark(ui, chars, highlight);
                }
                if let Some(h) = &found_text {
                    // (There may be very many: each is measured from the one before, and only
                    // up to the end of what can be seen.)
                    let clip = ui.clip();
                    let short = text.len() <= 256;
                    let mut ends = text.char_indices().map(|(b, _)| b).chain([text.len()]).enumerate();
                    let (mut byte, mut x) = (0, 0.0);
                    let mut to = |ui: &mut Ui, char: usize| {
                        let b = ends.find(|(i, _)| *i == char).map_or(text.len(), |e| e.1);
                        x = match short {
                            _ if b <= byte => x,
                            true => ui.text.measure_width(&style, &text[..b]).width,
                            false => x + ui.text.measure_width(&style, &text[byte..b]).width,
                        };
                        byte = byte.max(b);
                        x
                    };
                    let mut last = (usize::MAX, 0.0);
                    for (n, chars) in h.found.within(item).filter(|(_, c)| !c.is_empty()) {
                        // (It can start where the last one ended.)
                        let x0 = if chars.start == last.0 { last.1 } else { to(ui, chars.start) };
                        if sx + x0 > clip.right() {
                            break;
                        }
                        let x1 = to(ui, chars.end);
                        last = (chars.end, x1);
                        if sx + x1 >= clip.x {
                            let color = if h.current == Some(n) { HIT_NOW } else { HIT };
                            ui.fill(Rect::new(sx + x0, sy, x1 - x0, font.line_height), color, 0.0);
                        }
                    }
                }
                if let Some(m) = seek
                    && source.as_ref().is_some_and(|s| selectable(page, s.node))
                {
                    let r = Rect::new(sx, sy, *width, font.line_height);
                    let n = text.chars().count();
                    let best = found.map_or(0, |(rank, _)| rank);
                    if r.contains(m) {
                        found = Some((3, (index, char_at(ui, &style, text, m.x - sx))));
                    } else if m.y >= r.y && m.y < r.bottom() && best <= 2 && origin.get().is_none() {
                        // Beside a run on the pointer's row: its end if the pointer is
                        // past it, its start for the row's first run.
                        if m.x >= r.right() {
                            found = Some((2, (index, n)));
                        } else if best < 2 {
                            found = Some((2, (index, 0)));
                        }
                    } else if r.bottom() <= m.y && best <= 1 && origin.get().is_none() {
                        found = Some((1, (index, n)));
                    }
                }
                if let Some(look) = look {
                    // The first is on top.
                    for (i, g) in look.shadows.iter().enumerate().rev() {
                        glow(ui, &style, text, (sx, sy), g, id(("glow", tab, index, i)));
                    }
                    if let Some((r, layer, opacity)) = &look.fill
                        && *opacity > 0.0
                    {
                        let (x, y) = to_screen(r.x, r.y);
                        let area = Rect::new(x, y, r.w, r.h);
                        let line = Rect::new(sx, sy + baseline - font.size, *width, font.size * 1.3);
                        text_in(ui, page, (&style, text, (sx, sy)), line, area, layer, *opacity);
                    }
                }
                if c.a > 0 {
                    ui.text_at(&style, text, sx, sy, color(*c));
                }
            }
            PaintItem::Placeholder { rect } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.12)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.25)));
            }
            PaintItem::Image { rect, node, opacity, fit, scale } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let r = Rect::new(x, y, rect.w, rect.h);
                if page.document.element(*node).is_some_and(|e| &*e.name == "iframe") {
                    // Its page isn't laid out again while something scales it.
                    let r = if let PaintItem::Image { rect, .. } = &list.items[index] { Rect::new(x, y, rect.w, rect.h) } else { r };
                    let (clip, cut) = (ui.clip(), ui.cut());
                    // (Those around the whole page are its embed's.)
                    let (open, inner) = ui.interrupt(turns, |n| key(turned[n]));
                    let turn = open.iter().map(|o| o.0).reduce(|a, b| a.after(&b)).map(|to| (to, open[0].1));
                    let around = open.first().map_or(inner, |o| o.1);
                    ui.restore_clip(around.0);
                    ui.set_cut(around.1);
                    let layer = ui.layer() + 1;
                    embeds.push(Embed { node: *node, rect: r, clip, cut, layer, page: (frame.x - scroll_x, frame.y - scroll), turn });
                    ui.begin_page(layer + EMBED_LAYERS);
                    ui.again((open, inner));
                    continue;
                }
                if page.document.element(*node).is_some_and(|e| &*e.name == "video") {
                    // The picture due now.
                    if let Some(img) = page.players.frame_for(*node) {
                        let at = place_in(fit, (img.width, img.height), r, *scale);
                        image(ui, &img, at, (r, fit.radius), *opacity);
                    }
                    if page.players.animating() {
                        ui.wants_redraw = true;
                    }
                    continue;
                }
                // (What nobody sees stands still.)
                let seen = !is_empty(r.intersect(&ui.clip()));
                match node_image(page, *node) {
                    Some(_) if !seen => {}
                    Some((img, _)) if page.document.element(*node).is_some_and(|e| &*e.name == "svg") => {
                        let (dx, dy, w, h) = oxide_core::svg::fit(&page.document, *node, (img.width, img.height), (r.w, r.h));
                        image(ui, &img, Rect::new(r.x + dx, r.y + dy, w, h), (r, fit.radius), *opacity);
                    }
                    Some((img, by)) => {
                        let at = place_in(fit, (img.width / by, img.height / by), r, *scale);
                        let shows = *opacity > 0.0 && !is_empty(at.intersect(&r).intersect(&ui.clip()));
                        // (One nobody sees isn't painted: the frame it stands at would take the
                        // place of the one that shows elsewhere on the page.)
                        if shows {
                            let shown = page.sources.shown(*node, &page.images);
                            let img = shown.and_then(|c| moving(ui, page, &c.key)).unwrap_or(img);
                            image(ui, &img, at, (r, fit.radius), *opacity);
                        }
                    }
                    // An SVG with nothing to draw draws nothing.
                    None if page.document.element(*node).is_some_and(|e| &*e.name == "svg") => {}
                    // Still loading (or broken): a quiet placeholder of the right size.
                    None if r.w >= 8.0 && r.h >= 8.0 => {
                        ui.quad(Quad::rect(r, Color::rgba(0.5, 0.5, 0.5, 0.08)).border(1.0, Color::rgba(0.5, 0.5, 0.5, 0.2)))
                    }
                    None => {}
                }
            }
            PaintItem::BackgroundImage { rect, radius, area, layer, opacity, scale } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let cut = Rect::new(x, y, rect.w, rect.h);
                let (x, y) = to_screen(area.x, area.y);
                let area = if layer.fixed && origin.get().is_none() { frame } else { Rect::new(x, y, area.w, area.h) };
                paint_background(ui, page, (cut, *radius), area, layer, *opacity, *scale);
            }
            PaintItem::Behind { rect, radius, filter: f, opacity } => {
                let (x, y) = to_screen(rect.x, rect.y);
                let fade = f.fade.map(|m| {
                    let [across, down, more] = m.line;
                    let line = [across * rect.w, down * rect.h, more + across * rect.x + down * rect.y];
                    oxide_gfx::Fade { line, stops: m.stops }
                });
                let filter = oxide_gfx::Filter { matrix: f.matrix, blur: f.blur, fade };
                ui.behind(Rect::new(x, y, rect.w, rect.h), *radius, filter, opacity * f.opacity);
            }
            PaintItem::Inset { rect, radius, blur, color: c, around: (inner, corners) } => {
                let (x, y) = to_screen(inner.x, inner.y);
                let inner = Rect::new(x, y, inner.w, inner.h);
                let (x, y) = to_screen(rect.x, rect.y);
                let hole = (Rect::new(x, y, rect.w, rect.h), *radius);
                ui.quad(Quad::inset(inner, *corners, hole, *blur, color(*c)));
            }
            PaintItem::Shadow { rect, radius, blur, color: c, around: (inner, corners) } => {
                let (ix, iy) = to_screen(inner.x, inner.y);
                let inner = Rect::new(ix, iy, inner.w, inner.h);
                let (x, y) = to_screen(rect.x, rect.y);
                ui.quad(
                    Quad::shadow(Rect::new(x, y, rect.w, rect.h), 0.0, blur.max(0.5), color(*c)).radii(*radius).except(inner, *corners),
                );
            }
            PaintItem::PushSpace { space, own } => {
                let (sp, p) = (&list.geometry.spaces[*space], placed[*space]);
                let (around, before) = ((ui.clip(), ui.cut()), effect.as_ref().map_or(moved.get(), |e| e.inside));
                if let SpaceKind::Turned { to } = &sp.kind {
                    let to = turning.get(space).copied().unwrap_or(*to);
                    let from = if sp.clip.w < 1e6 { (sp.clip.x.floor(), sp.clip.y.floor()) } else { (0.0, 0.0) };
                    let o = on_screen();
                    let outside = effect.as_ref().map_or(Affine::shift(before.0, before.1), |e| e.at(e.inside).affine());
                    let to = Affine::shift(o.0, o.1).after(&outside).after(&to).after(&Affine::shift(from.0, from.1));
                    let (back, c) = (to.undone(), Rect::new(sp.clip.x - from.0, sp.clip.y - from.1, sp.clip.w, sp.clip.h));
                    let Some(back) = back.filter(|_| !is_empty(crate::ui::mapped(&to, c).intersect(&around.0))) else {
                        hidden = 1;
                        continue;
                    };
                    let filter = list.filters.get(space);
                    ui.begin_apart(to, filter.map(|f| seen_through(f, from)));
                    if filter.is_some_and(|f| f.fade.is_some()) {
                        // (There is nothing outside of a mask.)
                        ui.push_clip(c);
                    }
                    turned.push(sp.node);
                    // Something small is drawn whole, wherever it is: its picture stays.
                    let small = c.w < 2000.0 && c.h < 2000.0;
                    let v = crate::ui::mapped(&back, around.0);
                    let new = if small { (f32::MIN, f32::MAX) } else { (v.y + from.1, v.bottom() + from.1) };
                    let opacity = effect.as_ref().map_or(1.0, |e| e.opacity);
                    let inner = (opacity < 1.0).then(|| Moving {
                        place: Xf::IDENTITY,
                        from: (0.0, 0.0),
                        opacity,
                        first_space: space + 1,
                        inside: (0.0, 0.0),
                    });
                    let was = Around {
                        range: std::mem::replace(&mut range, new),
                        origin: origin.replace(Some(from)),
                        seek: seek.take(),
                        effect: std::mem::replace(&mut effect, inner),
                    };
                    seek = was.seek.map(|m| back.point((m.x, m.y))).map(|(x, y)| oxide_gfx::Point::new(x, y));
                    moved.set((0.0, 0.0));
                    open.push((around, before, None, Some(Box::new(was))));
                    continue;
                }
                match &mut effect {
                    Some(e) => {
                        // (What is around the effect has cut it off, and stays where it is.)
                        if sp.clips() && *space >= e.first_space {
                            let at = sp.parent.map_or((0.0, 0.0), |i| placed[i].shift);
                            moved.set((0.0, 0.0));
                            let r = e.at(at).rect(sp.clip);
                            let (x, y) = to_screen(r.x, r.y);
                            let seen = Rect::new(x, y, r.w, r.h);
                            ui.push_clip(seen);
                            let k = e.at(at);
                            ui.push_cut(Cut { rect: seen, radii: sp.round.map(|r| r * k.sx.min(k.sy)) });
                        }
                        e.inside = p.shift;
                    }
                    None => {
                        if sp.clips() {
                            let seen = match origin.get() {
                                None => Rect::new(frame.x + (p.seen.x - scroll_x), frame.y + (p.seen.y - scroll), p.seen.w, p.seen.h),
                                Some(o) => Rect::new(p.seen.x - o.0, p.seen.y - o.1, p.seen.w, p.seen.h),
                            };
                            ui.push_clip(seen);
                            ui.push_cut(Cut { rect: seen, radii: sp.round });
                        }
                        if let (Some(node), Some(_)) = (sp.scroller(), own) {
                            let (x, y) = sp.offset(s);
                            ui.scroller(id(("scroller", tab, node)), Rect::EVERYTHING, (x * sp.scale.0, y * sp.scale.1));
                        }
                    }
                }
                let bars = own.filter(|o| *o > 0.0 && (sp.user_scrolls().0 || sp.user_scrolls().1));
                open.push((around, before, bars.map(|o| (*space, o)), None));
                moved.set(p.shift);
            }
            PaintItem::PopSpace => {
                let Some((around, before, bars, was)) = open.pop() else { continue };
                moved.set(before);
                if let Some(t) = was {
                    ui.end_turn(key(turned.pop().flatten()));
                    (range, seek, effect) = (t.range, t.seek, t.effect);
                    origin.set(t.origin);
                    if effect.is_some() {
                        moved.set((0.0, 0.0));
                    }
                    continue;
                }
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
                ui.restore_clip(around.0);
                ui.set_cut(around.1);
            }
            PaintItem::PushEffect(i) => {
                let e = &list.effects[*i];
                let shift = effect.as_ref().map_or(moved.get(), |e| e.inside);
                let own = e.space.map_or((0.0, 0.0), |i| placed[i].shift);
                // Its styles now, or as they were when the page was laid out.
                let base = page.animations.base(e.of.target, &page.styles);
                let now = base.map(|b| page.animations.shown(e.of.target, b, ui.clock));
                let around = effect.as_ref().map_or(Xf { tx: own.0, ty: own.1, ..Xf::IDENTITY }, |a| a.at(own));
                let place = |t: Option<(Transform, (LP, LP))>| match t.filter(|_| e.of.moves && e.turn.is_none()) {
                    Some((t, origin)) => around.after(&e.placed(&t, origin)),
                    None => around,
                };
                // Where all that is in it is then.
                let area = |t: Transform| {
                    let at = now.map(|n| (t, n.origin));
                    match (e.turn, at) {
                        (Some(_), Some((t, origin))) => bounds(&around.affine().after(&e.turned(&t, origin)), e.bounds),
                        _ => place(at).rect(e.bounds),
                    }
                };
                if let (Some(i), Some(n)) = (e.turn, now) {
                    turning.insert(i, e.turned(&n.transform, n.origin));
                }
                let next = page.animations.next_frame(e.of.target, ui.clock);
                if next.is_some() {
                    // Nothing has to be painted for what stays out of view.
                    let v = if origin.get().is_some() { ui.clip() } else { ui.clip().intersect(&frame) };
                    let view = oxide_layout::Rect::new(v.x, v.y, v.w, v.h);
                    let o = on_screen();
                    let seen = |t: Transform| area(t).translate(o.0, o.1).intersects(&view);
                    let mut places = base.map(|b| page.animations.places(e.of.target, b)).unwrap_or_default();
                    places.extend(now.map(|n| n.transform));
                    // (On its way between two places it may cross the view.)
                    let on_way = || {
                        let all = places.iter().map(|t| area(*t)).reduce(|a, b| a.union(&b));
                        // (Between two turns it is as far from what it turns about.)
                        let far = |r: oxide_layout::Rect| {
                            let d = if e.turn.is_some() { r.w.max(r.h) } else { 0.0 };
                            oxide_layout::Rect::new(r.x - d, r.y - d, r.w + 2.0 * d, r.h + 2.0 * d)
                        };
                        all.is_some_and(|r| far(r).translate(o.0, o.1).intersects(&view))
                    };
                    if !e.of.moves || places.iter().any(|t| seen(*t)) || on_way() {
                        let all = places.iter().map(|t| area(*t)).reduce(|a, b| a.union(&b)).unwrap_or(e.bounds);
                        let little = all.w <= LITTLE && all.h <= LITTLE;
                        let calm = ui.calm && little && page.animations.is_endless(e.of.target, ui.clock);
                        let step = if e.of.moves { SPIN } else { PULSE };
                        let then = calm.then(|| oxide_css::animate::calmly(ui.clock, step));
                        ui.animate_at(next.map(|n| then.map_or(n, |t| n.max(t))));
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
    ui.interrupt(turns, |n| key(turned[n]));
    if let Some((around, ..)) = open.first() {
        ui.restore_clip(around.0);
        ui.set_cut(around.1);
    }

    // While a press lasts, the page gets the pointer wherever it goes.
    let held = !pressing && selection.press.is_some();
    let over = |m: &oxide_gfx::Point| frame.contains(*m) && resp.hovered;
    // Links: pointer cursor, status pill with the target, click to follow.
    let hovered_link = ui
        .input
        .mouse
        .filter(|m| frame.contains(*m) && resp.hovered)
        .and_then(|m| list.link_at_scrolled(m.x - frame.x + scroll_x, m.y - frame.y + scroll, s));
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
        .map(|m| if frame.contains(m) { list.hit_at_scrolled(m.x - frame.x + scroll_x, m.y - frame.y + scroll, s) } else { None });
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
            Some(Cursor::EwResize | Cursor::ColResize | Cursor::EResize | Cursor::WResize) => ui.cursor = CursorKind::ResizeEw,
            Some(Cursor::NsResize | Cursor::RowResize | Cursor::NResize | Cursor::SResize) => ui.cursor = CursorKind::ResizeNs,
            Some(Cursor::Grabbing) => ui.cursor = CursorKind::Grabbing,
            Some(Cursor::Default) if hovered_link.is_none() => ui.cursor = CursorKind::Default,
            _ => {}
        }
    }
    // Pressing starts a selection: a caret (and a selection the page keeps) in a text
    // field, or a text selection the browser keeps elsewhere. Dragging extends it.
    if pressing && let Some(m) = ui.input.mouse {
        let (px, py) = (m.x - frame.x + scroll_x, m.y - frame.y + scroll);
        let field = pointer.flatten().filter(|&n| list.field(n).is_some());
        selection.press = Some((m, field));
        selection.dragged = false;
        // (Buttons and the like leave what is selected alone.)
        let apart = field.is_none() && pointer.flatten().is_some_and(|n| !can_select(page, n));
        match field {
            _ if apart => selection.start = None,
            Some(n) => {
                selection.clear();
                if let Some(c) = list.caret_at(n, px, py, s) {
                    actions.push(Action::PageInput { tab, event: PageEvent::Caret(n, c, ui.input.shift) });
                }
            }
            None => match found {
                // (Words are chosen in the text, not beside it.)
                Some((rank, pos)) => {
                    let clicks = if rank == 3 { ui.input.clicks } else { 1 };
                    selection.press_at(list, pos, clicks, ui.input.shift);
                }
                None => selection.clear(),
            },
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
                    if let Some(c) = list.caret_at(n, m.x - frame.x + scroll_x, m.y - frame.y + scroll, s) {
                        actions.push(Action::PageInput { tab, event: PageEvent::Caret(n, c, true) });
                    }
                }
                None => {
                    if let Some((_, pos)) = found {
                        selection.read(&page.document);
                        selection.drag_to(list, pos);
                    }
                }
            }
        }
    }
    let dragged = selection.dragged;
    if ui.input.released && selection.press.is_some() {
        selection.press = None;
    }
    if let Some(ends) = selection.take_news() {
        ui.wants_redraw = true;
        actions.push(Action::PageInput { tab, event: PageEvent::Select(ends) });
    }
    // A click goes to the innermost element that both the press and the release were in;
    // scripts get the first say. Dragging a link isn't following it.
    if resp.clicked
        && !(dragged && selection.pressed_link)
        && let Some(m) = ui.input.mouse
    {
        let target = list.hit_at_scrolled(m.x - frame.x + scroll_x, m.y - frame.y + scroll, s);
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

/// `from`: what is at its (0, 0).
fn seen_through(f: &Filtered, from: (f32, f32)) -> Shown {
    let fade = f.fade.map(|m| {
        let [x, y, more] = m.line;
        oxide_gfx::Fade { line: [x, y, more + from.0 * x + from.1 * y], stops: m.stops }
    });
    Shown {
        filter: oxide_gfx::Filter { matrix: f.matrix, blur: f.blur, fade },
        opacity: f.opacity,
        shadow: f.shadow.map(|(x, y, blur, c)| (x, y, blur, color(c))),
        only: false,
        mix: mix(f.blend),
    }
}

fn mix(how: oxide_css::look::Blend) -> Option<oxide_gfx::Blend> {
    use oxide_css::look::Blend as B;
    use oxide_gfx::Blend as G;
    Some(match how {
        B::Normal => return None,
        B::Multiply => G::Multiply,
        B::Screen => G::Screen,
        B::Overlay => G::Overlay,
        B::Darken => G::Darken,
        B::Lighten => G::Lighten,
        B::ColorDodge => G::ColorDodge,
        B::ColorBurn => G::ColorBurn,
        B::HardLight => G::HardLight,
        B::SoftLight => G::SoftLight,
        B::Difference => G::Difference,
        B::Exclusion => G::Exclusion,
        B::Hue => G::Hue,
        B::Saturation => G::Saturation,
        B::Color => G::Color,
        B::Luminosity => G::Luminosity,
        B::PlusLighter => G::PlusLighter,
    })
}

/// A shadow of text at (x, y).
fn glow(ui: &mut Ui, style: &oxide_gfx::TextStyle, text: &str, (x, y): (f32, f32), g: &Glow, key: u64) {
    let c = color(g.color);
    if g.blur < 0.5 {
        ui.text_at(style, text, x + g.x, y + g.y, c);
        return;
    }
    // (What isn't seen isn't painted.)
    let reach = g.blur * 1.5;
    let area = Rect::new(x + g.x - reach, y + g.y - reach, 1e4, style.line_height + 2.0 * reach);
    if is_empty(area.intersect(&ui.clip())) {
        return;
    }
    // Its blur is twice the standard deviation.
    let shadow = Some((g.x, g.y, g.blur / 2.0, c));
    let plain = oxide_gfx::Filter { matrix: oxide_gfx::Filter::PLAIN, blur: 0.0, fade: None };
    ui.begin_apart(Affine::IDENTITY, Some(Shown { filter: plain, opacity: 1.0, shadow, only: true, mix: None }));
    ui.text_at(style, text, x, y, Color::rgba(1.0, 1.0, 1.0, 1.0));
    ui.end_turn(key);
}

/// Most parts of a run of text that have colours of their own.
const TEXT_PARTS: f32 = 64.0;

/// Paints text in what a layer shows, which is placed in `area`: in strips of one colour.
fn text_in(
    ui: &mut Ui,
    page: &Page,
    (style, text, (x, y)): (&oxide_gfx::TextStyle, &str, (f32, f32)),
    line: Rect,
    area: Rect,
    layer: &Layer,
    opacity: f32,
) {
    // Across, or from the top down: where there is more change.
    let mut across = true;
    let at: Box<dyn Fn(f32, f32) -> [f32; 4]> = match &layer.image {
        ImageSource::Gradient(g) => {
            let size = match layer.size {
                BgSize::Explicit(w, h) => {
                    let of = |v: oxide_css::values::LengthPercentageAuto, all: f32| v.lp().map_or(all, |l| l.resolve(all).max(1.0));
                    (of(w, area.w), of(h, area.h))
                }
                _ => (area.w, area.h),
            };
            if let oxide_css::paint::GradientShape::Linear { angle } = g.shape {
                let (s, c) = angle.to_radians().sin_cos();
                across = line.w * s.abs() >= line.h * c.abs();
            }
            let start = (layer.position.0.resolve(area.w - size.0), layer.position.1.resolve(area.h - size.1));
            let colors = crate::gradient::colors(g, layer.current, size.0, size.1);
            Box::new(move |x, y| colors((x - start.0).rem_euclid(size.0), (y - start.1).rem_euclid(size.1)))
        }
        ImageSource::Url(url) => {
            let Some(img) = page.base.join(url).ok().and_then(|u| page.images.get(u.as_str())) else { return };
            let (w, h) = (img.raster_width.max(1), img.raster_height.max(1));
            let k = (area.w / w as f32).max(area.h / h as f32).max(1e-6);
            Box::new(move |x, y| {
                let px = |v: f32, side: u32| ((v / k).max(0.0) as u32).min(side - 1) as usize;
                let i = (px(y, h) * w as usize + px(x, w)) * 4;
                std::array::from_fn(|c| img.pixels.get(i + c).map_or(0.0, |v| f32::from(*v) / 255.0))
            })
        }
    };
    let seen = line.intersect(&ui.clip());
    if is_empty(seen) {
        return;
    }
    let all = if across { line.w } else { line.h };
    let step = (all / TEXT_PARTS).max(if across { 4.0 } else { 1.0 });
    // (Parts of one colour are painted at once.)
    let mut from = 0.0;
    let mut last: Option<[f32; 4]> = None;
    let part = |ui: &mut Ui, from: f32, to: f32, c: [f32; 4]| {
        // Glyphs may reach a little past their line.
        let (before, after) = (if from <= 0.0 { 50.0 } else { 0.0 }, if to >= all { 50.0 } else { 0.0 });
        let (from, to) = (from - before, to + after);
        let strip = if across {
            Rect::new(line.x + from, line.y - 50.0, to - from, line.h + 100.0)
        } else {
            Rect::new(line.x - 50.0, line.y + from, line.w + 100.0, to - from)
        };
        let clip = ui.push_clip(strip);
        let a = c[3].max(1e-3);
        if c[3] > 0.0 && !is_empty(ui.clip()) {
            ui.text_at(style, text, x, y, Color::rgba(c[0] / a, c[1] / a, c[2] / a, c[3] * opacity));
        }
        ui.restore_clip(clip);
    };
    let mut place = 0.0;
    while place < all {
        let middle = place + step / 2.0;
        let (px, py) = if across { (line.x + middle, line.y + line.h / 2.0) } else { (line.x + line.w / 2.0, line.y + middle) };
        let c = at(px - area.x, py - area.y);
        let close = |a: [f32; 4]| a.iter().zip(&c).all(|(a, b)| (a - b).abs() < 1.0 / 255.0);
        if let Some(l) = last.filter(|l| !close(*l)) {
            part(ui, from, place, l);
            (from, last) = (place, Some(c));
        } else if last.is_none() {
            last = Some(c);
        }
        place += step;
    }
    if let Some(l) = last {
        part(ui, from, all, l);
    }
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

/// The decoded image an `<img>`, a `<canvas>` or an `<svg>` shows, once it is there (of a
/// moving one, the first frame), and how many of its px go on one of the page's.
fn node_image(page: &Page, n: NodeId) -> Option<(Arc<DecodedImage>, f32)> {
    match &*page.document.element(n)?.name {
        "canvas" => Some((page.images.get(&oxide_core::image::canvas_key(n))?, 1.0)),
        "svg" => Some((page.images.get(&oxide_core::svg::key(n))?, 1.0)),
        _ => {
            let c = page.sources.shown(n, &page.images)?;
            Some((page.images.get(&c.key)?, c.density))
        }
    }
}

fn is_empty(r: Rect) -> bool {
    !(r.w > 0.0 && r.h > 0.0)
}

/// What the image `key` shows now. If it moves, there is another frame when that changes.
fn moving(ui: &mut Ui, page: &Page, key: &str) -> Option<Arc<DecodedImage>> {
    let (img, due) = page.images.show(key, ui.clock, page.media.reduced_motion)?;
    ui.animate_at(due);
    Some(img)
}

/// `c` in front of `behind`, which is opaque.
fn over(c: Color, behind: Color) -> Color {
    let mix = |a: f32, b: f32| a * c.a + b * (1.0 - c.a);
    Color::rgba(mix(c.r, behind.r), mix(c.g, behind.g), mix(c.b, behind.b), 1.0)
}

fn draw(img: &DecodedImage, rect: Rect) -> ImageDraw {
    ImageDraw {
        id: img.id,
        version: img.version,
        width: img.raster_width,
        height: img.raster_height,
        pixels: img.pixels.clone(),
        rect,
        uv: [0.0, 0.0, 1.0, 1.0],
        clip: Rect::EVERYTHING,
        round: rect,
        radii: [0.0; 4],
        cut: Cut::NONE,
        opacity: 1.0,
        mask: None,
        filter: None,
        turn: None,
        behind: None,
    }
}

/// A length whose px are `scale` times as large.
fn scaled(l: LP, scale: f32) -> LP {
    LP { px: l.px * scale, ..l }
}

/// Where a picture of size `own` goes in the content box `r` (`object-fit`,
/// `object-position`).
fn place_in(fit: &Fit, own: (f32, f32), r: Rect, scale: (f32, f32)) -> Rect {
    let (w, h) = fit.fit.size((own.0 * scale.0, own.1 * scale.1), (r.w, r.h));
    let (x, y) = (scaled(fit.position.0, scale.0), scaled(fit.position.1, scale.1));
    Rect::new(r.x + x.resolve(r.w - w), r.y + y.resolve(r.h - h), w, h)
}

/// Paints a picture at `at`, as far as that is in the (rounded) box `cut`.
fn image(ui: &mut Ui, img: &DecodedImage, at: Rect, cut: (Rect, Radii), opacity: f32) {
    if !(at.w > 0.0 && at.h > 0.0) {
        return;
    }
    let sticks_out = at.x < cut.0.x || at.y < cut.0.y || at.right() > cut.0.right() || at.bottom() > cut.0.bottom();
    let before = sticks_out.then(|| ui.push_clip(cut.0));
    ui.image(ImageDraw { opacity, round: cut.0, radii: cut.1, ..draw(img, at) });
    if let Some(before) = before {
        ui.restore_clip(before);
    }
}

/// Tiles of one background that are drawn one by one: only those with room around them are.
const MAX_TILES: usize = 4096;
/// Such tiles in one frame.
const FRAME_TILES: usize = 16 * MAX_TILES;
/// Longest side of a tile: past it, places in it can't be told apart.
const MAX_TILE: f32 = 1e7;

thread_local! {
    static TILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Another frame begins.
pub fn begin_frame() {
    TILES.set(0);
}

/// Where a background's tiles are on one axis: each one's start and length, and the texture
/// coordinates there.
fn tiles(repeat: BgRepeat, (start, room): (f32, f32), tile: f32, at: LP, (from, to): (f32, f32)) -> Vec<(f32, f32, f32, f32)> {
    // Percentages position the tile's own point at the box's point.
    let first = start + at.resolve(room - tile);
    let fit = (room / tile + 1e-3).floor();
    match repeat {
        BgRepeat::No => vec![(first, tile, 0.0, 1.0)],
        BgRepeat::Space if fit < 2.0 => vec![(first, tile, 0.0, 1.0)],
        BgRepeat::Space => {
            let step = tile + (room - fit * tile).max(0.0) / (fit - 1.0);
            let n = ((from - start - tile) / step).ceil();
            if n.is_nan() || n.abs() >= 1e6 {
                return Vec::new();
            }
            let starts = (0..MAX_TILES).map(|i| start + (n + i as f32) * step);
            starts.take_while(|x| *x < to).map(|x| (x, tile, 0.0, 1.0)).collect()
        }
        BgRepeat::Repeat | BgRepeat::Round => {
            let first = if repeat == BgRepeat::Round { start } else { first };
            vec![(from, to - from, (from - first) / tile, (to - first) / tile)]
        }
    }
}

/// Paints a layer of a background, or a mask, placed in `area` and cut off at `cut` (CSS
/// Backgrounds §3.6–3.9). Tiles without room between them are one quad with repeating
/// texture coordinates.
fn paint_background(ui: &mut Ui, page: &Page, cut: (Rect, Radii), area: Rect, layer: &Layer, opacity: f32, scale: (f32, f32)) {
    let seen = cut.0.intersect(&ui.clip());
    if is_empty(seen) || is_empty(area) || opacity <= 0.0 {
        return;
    }
    // A gradient has no size of its own, and no shape.
    let (img, own) = match &layer.image {
        ImageSource::Url(url) => {
            let Some(img) = page.base.join(url).ok().and_then(|u| Some((page.images.get(u.as_str())?, u))) else { return };
            let own = (img.0.width.max(1.0) * scale.0, img.0.height.max(1.0) * scale.1);
            (Some(img), Some(own))
        }
        ImageSource::Gradient(_) => (None, None),
    };
    let covering = |k: fn(f32, f32) -> f32| match own {
        Some((w, h)) => {
            let k = k(area.w / w, area.h / h);
            (w * k, h * k)
        }
        None => (area.w, area.h),
    };
    let (mut tw, mut th) = match layer.size {
        BgSize::Auto | BgSize::Natural(_) if img.as_ref().is_some_and(|i| i.0.shape_only) => covering(f32::min),
        BgSize::Auto => own.unwrap_or((area.w, area.h)),
        BgSize::Natural(by) => own.map_or((area.w, area.h), |(w, h)| (w * by, h * by)),
        BgSize::Cover => covering(f32::max),
        BgSize::Contain => covering(f32::min),
        BgSize::Explicit(w, h) => {
            let w = w.lp().map(|w| scaled(w, scale.0).resolve(area.w));
            let h = h.lp().map(|h| scaled(h, scale.1).resolve(area.h));
            match (w, h, own) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some(own)) => (w, own.1 * w / own.0),
                (None, Some(h), Some(own)) => (own.0 * h / own.1, h),
                (w, h, own) => {
                    let own = own.unwrap_or((area.w, area.h));
                    (w.unwrap_or(own.0), h.unwrap_or(own.1))
                }
            }
        }
    };
    let shows = |w: f32, h: f32| w >= 0.5 && h >= 0.5;
    (tw, th) = (tw.min(MAX_TILE), th.min(MAX_TILE));
    if !shows(tw, th) {
        return;
    }
    // `round`: as many as nearly fit, a little larger or smaller. The other side follows,
    // unless something is said about it.
    let whole = |room: f32, tile: f32| room / (room / tile).round().max(1.0);
    let (before, follows) =
        ((tw, th), |of: fn(oxide_css::values::LengthPercentageAuto, oxide_css::values::LengthPercentageAuto) -> bool| match layer.size {
            BgSize::Auto | BgSize::Natural(_) => own.is_some(),
            BgSize::Explicit(w, h) => own.is_some() && of(w, h),
            _ => false,
        });
    if layer.repeat.0 == BgRepeat::Round {
        tw = whole(area.w, tw);
        if layer.repeat.1 != BgRepeat::Round && follows(|_, h| h.is_auto()) {
            th *= tw / before.0;
        }
    }
    if layer.repeat.1 == BgRepeat::Round {
        th = whole(area.h, before.1);
        if layer.repeat.0 != BgRepeat::Round && follows(|w, _| w.is_auto()) {
            tw *= th / before.1;
        }
    }
    (tw, th) = (tw.min(MAX_TILE), th.min(MAX_TILE));
    if !shows(tw, th) {
        return;
    }
    let position = (scaled(layer.position.0, scale.0), scaled(layer.position.1, scale.1));
    // (Only what is seen of it: there can be very many. Tiled in one piece it covers all of
    // the box, so that it stays the same while that scrolls.)
    let along = |r: BgRepeat, all: (f32, f32), seen: (f32, f32)| if r == BgRepeat::Space { seen } else { all };
    let (x, y) = layer.repeat;
    let columns = tiles(x, (area.x, area.w), tw, position.0, along(x, (cut.0.x, cut.0.right()), (seen.x, seen.right())));
    let rows = tiles(y, (area.y, area.h), th, position.1, along(y, (cut.0.y, cut.0.bottom()), (seen.y, seen.bottom())));
    let is_seen = |(x, w, ..): &(f32, f32, f32, f32), from: f32, to: f32| *x < to && x + w > from;
    if !columns.iter().any(|c| is_seen(c, seen.x, seen.right())) || !rows.iter().any(|r| is_seen(r, seen.y, seen.bottom())) {
        return;
    }
    let base = match (&img, &layer.image) {
        (Some((img, url)), _) => draw(&moving(ui, page, url.as_str()).unwrap_or_else(|| img.clone()), area),
        (None, ImageSource::Gradient(g)) => {
            let (id, pixels, (width, height)) = crate::gradient::texture(g, layer.current, tw, th);
            let (uv, clip) = ([0.0, 0.0, 1.0, 1.0], Rect::EVERYTHING);
            let mask = None;
            ImageDraw {
                id,
                cut: Cut::NONE,
                version: 0,
                width,
                height,
                pixels,
                rect: area,
                uv,
                clip,
                round: area,
                radii: [0.0; 4],
                opacity,
                mask,
                filter: None,
                turn: None,
                behind: None,
            }
        }
        _ => return,
    };
    let base = ImageDraw { round: cut.0, radii: cut.1, opacity, mask: layer.mask.map(color), ..base };
    let before = ui.push_clip(cut.0);
    let all = rows.iter().flat_map(|r| columns.iter().map(move |c| (c, r)));
    for ((x, w, u0, u1), (y, h, v0, v1)) in all.take(MAX_TILES.min(FRAME_TILES.saturating_sub(TILES.get()))) {
        TILES.set(TILES.get() + 1);
        ui.image(ImageDraw { rect: Rect::new(*x, *y, *w, *h), uv: [*u0, *v0, *u1, *v1], ..base.clone() });
    }
    ui.restore_clip(before);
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
mod font_tests {
    use super::*;

    #[test]
    fn scripts_measure_nearly_what_is_painted() {
        let mut text = TextSystem::new();
        let mut m = PageMeasurer::new(&mut text);
        let mut known = Arc::default();
        let text = "The quick brown fox (it is 12 years old) jumps over “the lazy dog”, and Åse agrees: why not?";
        for (family, weight) in [("sans-serif", 400), ("serif", 400), ("monospace", 400), ("sans-serif", 700), ("sans-serif", 400)] {
            let family = Arc::new(vec![family.to_string()]);
            let font = FontSpec { family, size: 16.0, line_height: 24.0, weight, italic: false, letter_spacing: 0.0, features: None };
            let (real, baseline) = (m.width(text, &font), m.baseline(&font));
            m.note_fonts(&mut known);
            let k = known.iter().find(|k| k.is_of(&font)).unwrap();
            let sum: f32 = text.chars().map(|c| k.width(c).unwrap_or(0.45) * 16.0).sum();
            assert!((sum / real - 1.0).abs() < 0.02, "{:?} {weight}: {sum} for {real}", font.family);
            assert!((12.0 + k.baseline * 16.0 - baseline).abs() < 1.0, "{} for {baseline}", 12.0 + k.baseline * 16.0);
        }
        assert_eq!(known.len(), 4, "each once");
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
