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
//! Not covered: boxes that didn't exist in the last layout, those moved by a change
//! beside them, and those sized by a custom property set on themselves. They keep the
//! last layout's answer, as does everything once the page has spent its share of time.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use oxide_html::NodeId;
use oxide_layout::{FontSpec, TextMeasurer};

use crate::natives::State;

/// Time a page may spend on forced layouts at once, and the share of its life after that.
const BURST: Duration = Duration::from_millis(400);
const SHARE: f64 = 0.05;
/// What is allowed at least right after the user did something: loading may have used up
/// the rest, and this is when a wrong size stays on the screen.
const AFTER_INPUT: Duration = Duration::from_millis(250);
/// The same after the window's size changed, when pages lay everything out again.
const AFTER_RESIZE: Duration = Duration::from_millis(800);

struct Forced {
    revision: u64,
    boxes: HashMap<NodeId, [f32; 4]>,
    page_size: (f32, f32),
}

pub(crate) struct Measuring {
    /// Elements restyled by a script, with the document revision that first has it, and
    /// whether that can only show in the boxes inside (custom properties).
    restyled: HashMap<NodeId, (u64, bool)>,
    /// The viewport changed.
    resized: bool,
    /// The last forced layout, while the browser's is of an older document.
    /// Observers don't see it: they report finished layouts, and a script can measure
    /// halfway through its changes.
    forced: Option<Forced>,
    spent: Duration,
    since: Instant,
}

impl Default for Measuring {
    fn default() -> Self {
        Self { restyled: HashMap::new(), resized: false, forced: None, spent: Duration::ZERO, since: Instant::now() }
    }
}

impl Measuring {
    fn allowed(&self) -> Duration {
        BURST + self.since.elapsed().mul_f64(SHARE)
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
        // Players set custom properties on themselves for what is inside and measure
        // themselves all the time, so those don't count for the element's own box.
        let plain = |s: &str| s.split(';').map(str::trim).filter(|d| !d.is_empty() && !d.starts_with("--")).collect::<Vec<_>>().join(";");
        let inside = attr == "style" && plain(old.unwrap_or("")) == plain(value.unwrap_or(""));
        // The change is published with the next revision.
        let at = self.doc.revision + 1;
        let e = self.measuring.restyled.entry(id).or_insert((at, inside));
        *e = (at, e.1 && inside);
    }

    /// The document as it is now goes to the browser.
    pub fn next_revision(&mut self) {
        self.doc.revision += 1;
    }

    /// The user did something (or resized the window: `resized`).
    pub fn user_acted(&mut self, resized: bool) {
        let m = &mut self.measuring;
        m.resized |= resized;
        m.spent = m.spent.min(m.allowed().saturating_sub(if resized { AFTER_RESIZE } else { AFTER_INPUT }));
    }

    /// The browser's layout of `revision` is in.
    pub fn layout_came(&mut self, revision: u64) {
        let width = self.page_size.0;
        let m = &mut self.measuring;
        // One for the size before a resize may still have been on its way.
        let fits = (width - self.viewport.0).abs() <= 0.5;
        m.resized &= !fits;
        m.restyled.retain(|_, (r, _)| *r > revision);
        m.forced.take_if(|f| f.revision <= revision && fits);
    }

    /// `id`'s box in the newest layout of either side.
    pub fn box_now(&self, id: NodeId) -> Option<[f32; 4]> {
        self.measuring.forced.as_ref().map_or(&self.geometry, |f| &f.boxes).get(&id).copied()
    }

    pub fn page_size_now(&self) -> (f32, f32) {
        self.measuring.forced.as_ref().map_or(self.page_size, |f| f.page_size)
    }

    /// Lays the page out if `id`'s box is known to be out of date.
    pub fn bring_up_to_date(&mut self, id: NodeId) {
        let m = &self.measuring;
        if m.restyled.is_empty() && !m.resized || self.box_now(id).is_none() || self.viewport.0 < 1.0 {
            return;
        }
        let mut at = Some(id);
        while let Some(n) = at {
            if m.restyled.get(&n).is_some_and(|(_, inside)| !inside || n != id) {
                break;
            }
            at = self.doc.node(n).parent.or_else(|| self.doc.shadow_host(n));
        }
        if at.is_none() && !m.resized || m.spent >= m.allowed() {
            return;
        }
        let t = Instant::now();
        let styles = self.all_styles();
        // Pictures keep the size they had: only the browser knows them.
        let sizes = |n: NodeId| self.box_now(n).map(|b| (b[2], b[3])).filter(|s| s.0 > 0.0 && s.1 > 0.0);
        let (w, h) = self.viewport;
        let (list, _) = oxide_layout::layout_document_with(&self.doc, &styles, &self.form, w, h, &mut Approximate, &sizes);
        let boxes = list.element_boxes().into_iter().collect();
        let revision = self.doc.revision + u64::from(self.dirty);
        self.measuring.forced = Some(Forced { revision, boxes, page_size: (list.width, list.height) });
        self.measuring.restyled.clear();
        self.measuring.resized = false;
        self.measuring.spent += t.elapsed();
        tracing::debug!(ms = t.elapsed().as_secs_f32() * 1000.0, "layout forced by a script");
    }
}

/// Text widths from the average proportions of a sans-serif face.
struct Approximate;

impl TextMeasurer for Approximate {
    fn width(&mut self, text: &str, font: &FontSpec) -> f32 {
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
        text.chars().map(|c| em(c) * bold * font.size + font.letter_spacing).sum()
    }

    fn baseline(&mut self, font: &FontSpec) -> f32 {
        (font.line_height - font.size * 1.17) / 2.0 + font.size * 0.93
    }
}
