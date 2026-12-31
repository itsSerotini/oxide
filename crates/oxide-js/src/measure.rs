//! Layouts a script forces by measuring.
//!
//! The browser lays pages out, some time after a change, and geometry APIs answer from
//! its last layout. That is wrong for a script that restyles a box and measures it at
//! once: YouTube narrows its sidebar and then sizes its player to the space left, and
//! which size it read depended on whether a layout had come in between.
//!
//! So a box that was restyled since (itself, or something it is inside of), and every
//! box after the viewport changed, is laid out here before it is measured, by the same cascade and layout. Only text is measured
//! more simply: the page's fonts are in the browser. Its layout replaces this one soon.
//!
//! An element made since the last layout (or measured before the first one) is laid out
//! when it is measured too, and so is
//! one whose content changed when its scroll size is (`list.scrollTop = list.scrollHeight`
//! after adding a line), or any after a script changed the rules of a stylesheet (Twitch
//! adds the rules for a tag while making it, then measures it). They get less of the time: pages that build themselves measure
//! many new elements, most of which nobody will see at that size.
//!
//! So is one that something changed inside of, or that a change elsewhere may have moved, the
//! latter with little of the time.
//!
//! Not covered: boxes sized by a custom property set on themselves. They keep the last
//! layout's answer, as does nearly everything once the page has spent its share of time.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_html::{Document, NodeId};
use oxide_layout::{FontSpec, FontWidths, Layouter, TextMeasurer};

use crate::geometry::Laid;
use crate::natives::State;

/// Time a page may spend on forced layouts at once, and the share of its life after that.
const BURST: Duration = Duration::from_millis(400);
const SHARE: f64 = 0.05;
/// What is allowed at least right after the user did something: loading may have used up
/// the rest, and this is when a wrong size stays on the screen.
const AFTER_INPUT: Duration = Duration::from_millis(250);
/// The same after the window's size changed, when pages lay everything out again.
const AFTER_RESIZE: Duration = Duration::from_millis(800);

/// Old answers a script gets once the time is spent, before a layout for it. Scripts that hide
/// one thing after the other until the rest fits would never end otherwise (CNN's menu).
/// It doubles each time until the browser's own layout comes.
const PATIENCE: u32 = 16;

/// Changed nodes remembered between layouts. Past that, any may have changed.
const MAX_GROWN: usize = 1000;

static UNLIMITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lets pages of this process force as many layouts as they like. For the web platform tests:
/// some ask for styles a thousand times, and what they get must not depend on how fast the
/// computer is. The browser never does this.
pub fn unlimited() {
    UNLIMITED.store(true, std::sync::atomic::Ordering::Relaxed);
}

struct Forced {
    revision: u64,
    laid: Laid,
}

pub(crate) struct Measuring {
    /// Elements restyled by a script, with the document revision that first has it, and
    /// whether that can only show in the boxes inside (custom properties).
    restyled: HashMap<NodeId, (u64, bool)>,
    /// Nodes whose children or text a script changed, with the revision that has it.
    grown: HashMap<NodeId, u64>,
    /// The revision that has the last change a script made to the stylesheets' rules.
    sheets: Option<u64>,
    /// How many nodes each published revision has that no layout came for yet.
    published: VecDeque<(u64, usize)>,
    /// The viewport changed.
    resized: bool,
    /// How often a script got an old answer since the last layout because the time was
    /// spent, and how often it may before it gets a new one all the same.
    denied: u32,
    patience: u32,
    /// The last forced layout, while the browser's is of an older document.
    /// Observers don't see it: they report finished layouts, and a script can measure
    /// halfway through its changes.
    forced: Option<Forced>,
    layouter: Layouter,
    /// The fonts the page has text in, as the browser's last layout said.
    fonts: Arc<Vec<FontWidths>>,
    spent: Duration,
    since: Instant,
}

impl Default for Measuring {
    fn default() -> Self {
        Self {
            restyled: HashMap::new(),
            grown: HashMap::new(),
            sheets: None,
            published: VecDeque::new(),
            resized: false,
            denied: 0,
            patience: PATIENCE,
            forced: None,
            layouter: Layouter::default(),
            fonts: Arc::default(),
            spent: Duration::ZERO,
            since: Instant::now(),
        }
    }
}

impl Measuring {
    /// The browser's layout measured with these.
    pub fn fonts_are(&mut self, fonts: &Arc<Vec<FontWidths>>) {
        if *fonts != self.fonts {
            self.fonts = fonts.clone();
            // What it remembers was measured without them.
            self.layouter = Layouter::default();
        }
    }

    fn allowed(&self) -> Duration {
        BURST + self.since.elapsed().mul_f64(SHARE)
    }

    /// Whether the page may still use up to `share` of its time.
    pub fn has_time(&self, share: f64) -> bool {
        self.spent < self.allowed().mul_f64(share) || UNLIMITED.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn spend(&mut self, time: Duration) {
        self.spent += time;
    }

    /// The layout a script forced, while it is the newest.
    pub fn forced(&self) -> Option<&Laid> {
        self.forced.as_ref().map(|f| &f.laid)
    }

    pub fn anything_restyled(&self) -> bool {
        !self.restyled.is_empty()
    }

    pub fn is_restyled(&self, id: NodeId) -> bool {
        self.restyled.contains_key(&id)
    }
}

impl State {
    /// An attribute of `id` is about to change to `value` (`None`: to go).
    pub fn mark_restyled(&mut self, id: NodeId, attr: &str, value: Option<&str>) {
        if !matches!(attr, "style" | "class" | "id" | "hidden" | "width" | "height") && !self.attribute_restyles(attr) {
            return;
        }
        let old = self.doc.element(id).and_then(|e| e.attr(attr));
        if old == value {
            return;
        }
        self.motion.note_attribute(attr, value);
        // Players set custom properties on themselves for what is inside and measure
        // themselves all the time, so those don't count for the element's own box.
        let plain = |s: &str| s.split(';').map(str::trim).filter(|d| !d.is_empty() && !d.starts_with("--")).collect::<Vec<_>>().join(";");
        let inside = attr == "style" && plain(old.unwrap_or("")) == plain(value.unwrap_or(""));
        // The change is published with the next revision.
        let at = self.doc.revision + 1;
        let e = self.measuring.restyled.entry(id).or_insert((at, inside));
        *e = (at, e.1 && inside);
    }

    /// A script changed the rules of a stylesheet, or which ones there are.
    pub fn script_changed_sheets(&mut self) {
        self.sheet_generation += 1;
        self.measuring.sheets = Some(self.doc.revision + 1);
    }

    /// The children or the text of `id` changed.
    pub fn mark_grown(&mut self, id: NodeId) {
        let at = self.doc.revision + 1;
        if self.measuring.grown.len() < MAX_GROWN {
            self.measuring.grown.insert(id, at);
        } else {
            self.measuring.grown.insert(Document::ROOT, at);
        }
    }

    /// The document as it is now goes to the browser.
    pub fn next_revision(&mut self) {
        self.doc.revision += 1;
        self.measuring.published.push_back((self.doc.revision, self.doc.len()));
    }

    /// How many nodes the document of `revision` had, forgetting older ones.
    pub fn nodes_in(&mut self, revision: u64) -> usize {
        let p = &mut self.measuring.published;
        while p.front().is_some_and(|&(r, _)| r < revision) {
            p.pop_front();
        }
        p.front().filter(|&&(r, _)| r == revision).map_or(self.doc.len(), |&(_, n)| n)
    }

    /// The user did something (or resized the window: `resized`).
    pub fn user_acted(&mut self, resized: bool) {
        if !resized {
            self.acted = crate::forms::now();
        }
        let m = &mut self.measuring;
        m.resized |= resized;
        m.spent = m.spent.min(m.allowed().saturating_sub(if resized { AFTER_RESIZE } else { AFTER_INPUT }));
    }

    /// The browser's layout of `revision` is in.
    pub fn layout_came(&mut self, revision: u64) {
        let width = self.laid.page.0;
        let m = &mut self.measuring;
        // One for the size before a resize may still have been on its way.
        let fits = (width - self.viewport.0).abs() <= 0.5;
        m.resized &= !fits;
        m.restyled.retain(|_, (r, _)| *r > revision);
        m.grown.retain(|_, r| *r > revision);
        m.sheets.take_if(|r| *r <= revision);
        m.forced.take_if(|f| f.revision <= revision && fits);
        (m.denied, m.patience) = (0, PATIENCE);
    }

    /// Lays the page out if `id`'s box is known to be out of date, or (`content`) what it
    /// scrolls to.
    pub fn bring_up_to_date(&mut self, id: NodeId, content: bool) {
        if self.viewport.0 < 1.0 {
            return;
        }
        if !self.measuring.restyled.is_empty() || !self.measuring.grown.is_empty() {
            // Transitions start from here (`el.offsetWidth` is how scripts ask for that).
            self.look();
        }
        let m = &self.measuring;
        let up = |n: NodeId| std::iter::successors(Some(n), |&n| self.doc.node(n).parent.or_else(|| self.doc.shadow_host(n)));
        let restyled = |n: NodeId| m.restyled.get(&n).is_some_and(|(_, inside)| !inside || n != id);
        let share = if m.resized || (!m.restyled.is_empty() && up(id).any(restyled)) {
            1.0
        } else if id != Document::ROOT && self.box_now(id).is_none() {
            // Hidden elements have none either, but they were there for the last layout.
            if m.sheets.is_none() && id.index() < self.laid_now().nodes || !self.doc.is_connected(id) {
                return;
            }
            0.5
        } else if m.sheets.is_some() {
            0.5
        } else {
            let within = |n: NodeId| id == Document::ROOT || n == Document::ROOT || up(n).any(|a| a == id);
            let changed = m.restyled.iter().filter(|(_, (_, inside))| !inside).map(|(&n, _)| n);
            if m.has_time(0.5) && (changed.clone().any(within) || content && m.restyled.keys().any(|&n| within(n))) {
                1.0
            } else if m.has_time(0.25) && m.grown.keys().any(|&n| within(n)) {
                0.5
            } else if changed.count() + m.grown.len() > 0 {
                0.25
            } else {
                return;
            }
        };
        self.force_layout(share);
    }

    /// Lays the page out if a script has changed anything about it.
    pub fn bring_all_up_to_date(&mut self) {
        if self.laid.page != (0.0, 0.0) {
            self.lay_out_for_styles();
        }
    }

    /// The same, also before the page's first layout.
    pub fn lay_out_for_styles(&mut self) {
        let m = &self.measuring;
        let changed = m.resized || m.sheets.is_some() || !m.restyled.is_empty() || !m.grown.is_empty();
        if self.viewport.0 >= 1.0 && (changed || (self.laid.page == (0.0, 0.0) && m.forced.is_none())) {
            self.force_layout(0.5);
        }
    }

    /// Lays the page out, unless more than `share` of the time for that is spent.
    fn force_layout(&mut self, share: f64) {
        if !self.measuring.has_time(share) {
            let m = &mut self.measuring;
            m.denied += 1;
            if m.denied < m.patience {
                return;
            }
            m.patience = m.patience.saturating_mul(2);
        }
        self.measuring.denied = 0;
        let styles = self.look();
        let t = Instant::now();
        let styles = styles.unwrap_or_else(|| self.all_styles());
        let mut layouter = std::mem::take(&mut self.measuring.layouter);
        let mut restyler = std::mem::take(self.restyler());
        let doc = self.styled_document().unwrap_or_else(|| Arc::new(self.doc.clone()));
        let (w, h) = self.viewport;
        let mut fonts = Fonts::new(self.measuring.fonts.clone());
        let (list, new) = oxide_layout::settled(&mut restyler, &doc, &styles, &mut |styles| {
            let styles = self.animated(styles);
            // Pictures keep the size they had: only the browser knows them.
            let sizes = |of: oxide_layout::boxes::Pictured<'_>| match of {
                oxide_layout::boxes::Pictured::Node(n) => self.box_now(n),
                oxide_layout::boxes::Pictured::Url(_) => None,
            };
            let sizes = |of: oxide_layout::boxes::Pictured<'_>| sizes(of).map(|b| (b.w, b.h)).filter(|s| s.0 > 0.0 && s.1 > 0.0);
            layouter.layout(&doc, &styles, &self.form, w, h, &mut fonts, &sizes).0
        });
        let laid = Laid::new(list.geometry, (list.width, list.height), self.doc.len());
        *self.restyler() = restyler;
        if let Some(styles) = new {
            self.styled(styles);
        }
        self.measuring.layouter = layouter;
        self.measuring.forced = Some(Forced { revision: self.revision_now(), laid });
        self.measuring.restyled.clear();
        self.measuring.grown.clear();
        self.measuring.sheets = None;
        self.measuring.resized = false;
        self.measuring.spend(t.elapsed());
        tracing::debug!(ms = t.elapsed().as_secs_f32() * 1000.0, "layout forced by a script");
    }
}

/// A font's families, and which of the known ones it is.
type Found = (Arc<Vec<String>>, Option<usize>);

/// Text widths from those of the page's fonts, or from the average proportions of a sans-serif
/// face where they aren't known (yet).
struct Fonts {
    known: Arc<Vec<FontWidths>>,
    /// Which of them a font is, by where its family is (held, so that nothing else gets there).
    found: HashMap<(usize, u16, bool), Found>,
}

impl Fonts {
    fn new(known: Arc<Vec<FontWidths>>) -> Self {
        Self { known, found: HashMap::new() }
    }

    /// The font itself, or else the one of its family that is most like it.
    fn find(&mut self, font: &FontSpec) -> Option<&FontWidths> {
        let key = (Arc::as_ptr(&font.family) as usize, font.weight, font.italic);
        let (_, i) = self.found.entry(key).or_insert_with(|| {
            let of = self.known.iter().enumerate().filter(|(_, k)| k.family == font.family);
            let best = of.min_by_key(|(_, k)| (k.weight.abs_diff(font.weight), k.italic != font.italic));
            (font.family.clone(), best.map(|b| b.0))
        });
        i.map(|i| &self.known[i])
    }
}

impl TextMeasurer for Fonts {
    fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
        let known = self.find(font);
        let mono = font.family.first().is_some_and(|f| f.to_ascii_lowercase().contains("mono"));
        let em = |c: char| match c {
            _ if mono => 0.6,
            'i' | 'j' | 'l' | '\'' | '|' => 0.22,
            ' ' | 't' | 'f' | 'I' | '.' | ',' | ':' | ';' | '!' | '/' | '[' | ']' => 0.28,
            'r' | '(' | ')' | '-' | '"' => 0.33,
            'm' | 'M' | 'W' | '@' | '%' => 0.86,
            'w' | 'C' | 'D' | 'G' | 'H' | 'N' | 'O' | 'Q' | 'R' | 'U' => 0.73,
            'A' | 'B' | 'E' | 'K' | 'P' | 'S' | 'V' | 'X' | 'Y' | '&' => 0.67,
            'c' | 'k' | 's' | 'v' | 'x' | 'y' | 'z' => 0.5,
            // CJK, kana, Hangul and emoji fill their square.
            '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}' => 1.0,
            '\u{1f300}'..='\u{1faff}' => 1.2,
            _ => 0.56,
        };
        let bold = if font.weight >= 600 && !mono { 1.06 } else { 1.0 };
        let em = |c| known.and_then(|k| k.width(c)).unwrap_or_else(|| em(c) * bold);
        text.chars().map(|c| em(c) * font.size + font.letter_spacing).sum()
    }

    fn baseline(&mut self, font: &FontSpec) -> f32 {
        let known = self.find(font);
        // (As the browser has it: on a whole pixel.)
        if let Some((above, below)) = known.and_then(|k| k.extent(font.size)) {
            return ((font.line_height - above - below) / 2.0).floor() + above;
        }
        match known {
            Some(known) => font.line_height / 2.0 + known.baseline * font.size,
            None => (font.line_height - font.size * 1.17) / 2.0 + font.size * 0.93,
        }
    }

    fn extent(&mut self, font: &FontSpec) -> (f32, f32) {
        self.find(font).and_then(|k| k.extent(font.size)).unwrap_or((font.size * 0.92, font.size * 0.26))
    }

    fn normal_line(&mut self, font: &FontSpec) -> f32 {
        self.find(font).and_then(|k| k.normal_line(font.size)).unwrap_or(font.size * 1.2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_as_wide_as_in_the_pages_fonts() {
        let family = Arc::new(vec!["Site Sans".to_string()]);
        let of = |weight, widths| FontWidths { family: family.clone(), weight, italic: false, baseline: 0.3, lines: None, widths };
        let mut m = Fonts::new(Arc::new(vec![of(400, vec![500; 191]), of(700, vec![600; 191])]));
        let mut font = FontSpec {
            family: family.clone(),
            size: 20.0,
            line_height: 30.0,
            weight: 400,
            italic: false,
            letter_spacing: 1.0,
            features: None,
        };
        assert_eq!((m.width("abÿ", &font), m.baseline(&font)), (33.0, 21.0));
        // One of the same name, elsewhere in memory, and a weight nothing is in yet.
        (font.family, font.weight) = (Arc::new(vec!["Site Sans".into()]), 600);
        assert_eq!(m.width("ab", &font), 26.0);
        // A letter that isn't in it, and a font nobody knows, are guessed.
        assert!((m.width("漢", &font) - 22.2).abs() < 0.01);
        font.family = Arc::new(vec!["Other".into()]);
        assert!((m.width("m", &font) - (0.86 * 1.06 * 20.0 + 1.0)).abs() < 0.01);
        // Broken tables are only ever wrong.
        let mut m = Fonts::new(Arc::new(vec![of(400, vec![])]));
        font.family = family;
        assert!(m.width("mm", &font) > 30.0);
    }
}
