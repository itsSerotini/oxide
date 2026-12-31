//! Which font shows which character: CSS font matching (CSS Fonts §5) for the fonts that are
//! installed and those that pages bring.
//!
//! A `font-family` list becomes a list of [`Pick`]s, one font file each. Every character goes
//! to the first of them that has it, and only what none has is left to the fallback of the
//! shaping library.

use std::ops::Range;
use std::sync::Arc;

use glyphon::fontdb::{Database, FaceInfo, ID};
use glyphon::{Style, Weight};
use ttf_parser::Tag;

/// A font a page brings, as its `@font-face` describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct WebFace {
    /// What pages call it.
    pub family: String,
    /// TrueType or OpenType data.
    pub data: Arc<Vec<u8>>,
    /// The weights it is for: twice the same unless the font has several. `None`: all that
    /// are in the file.
    pub weight: Option<(u16, u16)>,
    pub italic: bool,
    /// The characters it is for (`unicode-range`); none: all it has.
    pub ranges: Arc<[(u32, u32)]>,
}

impl WebFace {
    /// A font for all characters, of the usual weight.
    pub fn plain(family: &str, data: Arc<Vec<u8>>) -> Self {
        Self { family: family.into(), data, weight: Some((400, 400)), italic: false, ranges: [].into() }
    }

    /// Whether it says that it is for `c`.
    pub fn is_for(&self, c: u32) -> bool {
        self.ranges.is_empty() || self.ranges.iter().any(|r| (r.0..=r.1).contains(&c))
    }
}

/// A web font that was added.
#[derive(Debug)]
pub(crate) struct Loaded {
    /// Keeps the data alive: faces are known by its address.
    pub face: Arc<WebFace>,
    /// Lower-cased.
    pub css: String,
    /// What it is called here, and nothing else is: whatever the file says, neither the window
    /// nor other pages get it in place of an installed font.
    pub name: String,
    id: ID,
    /// The weights the font itself can take on.
    axis: Option<(u16, u16)>,
    /// Those it is used for.
    weight: (u16, u16),
    cover: Arc<Coverage>,
}

/// One family of a `font-family` list that exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Member {
    Installed(String),
    /// The faces of one name, by their index.
    Web(Vec<u32>),
}

/// The characters a font has.
#[derive(Debug, Default)]
pub(crate) struct Coverage {
    ranges: Vec<(u32, u32)>,
    ascii: u128,
}

impl Coverage {
    fn of(face: &ttf_parser::Face<'_>) -> Self {
        let mut all: Vec<u32> = Vec::new();
        for t in face.tables().cmap.iter().flat_map(|c| c.subtables) {
            if t.is_unicode() || matches!(t.platform_id, ttf_parser::PlatformId::Windows) {
                t.codepoints(|c| all.push(c));
            }
        }
        all.sort_unstable();
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for c in all {
            match ranges.last_mut() {
                Some(r) if c <= r.1 + 1 => r.1 = r.1.max(c),
                _ => ranges.push((c, c)),
            }
        }
        let mut out = Self { ranges, ascii: 0 };
        out.ascii = (0..128).filter(|c| out.search(*c)).fold(0, |m, c| m | 1 << c);
        out
    }

    fn search(&self, c: u32) -> bool {
        // (A font that doesn't say is taken to have everything.)
        self.ranges.is_empty()
            || self
                .ranges
                .binary_search_by(|r| {
                    if r.1 < c {
                        std::cmp::Ordering::Less
                    } else if r.0 > c {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .is_ok()
    }

    pub fn has(&self, c: char) -> bool {
        match c as u32 {
            c if c < 128 => self.ascii >> c & 1 == 1,
            c => self.search(c),
        }
    }
}

/// How high the lines of a font are, in em.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Lines {
    pub ascent: f32,
    pub descent: f32,
    pub gap: f32,
}

impl Lines {
    /// Above and below the baseline, in whole pixels.
    pub fn extent(&self, size: f32) -> (f32, f32) {
        ((self.ascent * size).round(), (self.descent * size).round())
    }

    /// `line-height: normal`, rounded as other browsers do.
    pub fn height(&self, size: f32) -> f32 {
        (self.ascent * size).round() + (self.descent * size).round() + (self.gap * size).round()
    }
}

/// One font file for some text, and how it is asked for.
#[derive(Debug, Clone)]
pub(crate) struct Pick {
    pub name: String,
    pub weight: Weight,
    pub style: Style,
    /// It has no bold of its own: its letters are drawn twice.
    pub fake_bold: bool,
    pub lines: Option<Lines>,
    ranges: Arc<[(u32, u32)]>,
    cover: Arc<Coverage>,
}

impl Pick {
    /// Whether the lines are as high as it says: the first font that is for blanks, going by
    /// what the page says of it (fonts of signs have none, and count).
    pub fn is_for_text(&self) -> bool {
        self.ranges.is_empty() || self.ranges.iter().any(|r| (r.0..=r.1).contains(&32))
    }

    fn covers(&self, c: char) -> bool {
        self.cover.has(c) && (self.ranges.is_empty() || self.ranges.iter().any(|r| (r.0..=r.1).contains(&(c as u32))))
    }
}

/// Characters that go with what is around them.
fn clings(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c as u32, 0x300..=0x36f | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfeff | 0x1f3fb..=0x1f3ff | 0xe0100..=0xe01ef)
}

/// Divides a text among the picks: parts of it, and which pick each goes to.
pub(crate) fn divide(text: &str, picks: &[Pick]) -> Vec<(Range<usize>, usize)> {
    // Nearly all text is of one font.
    if picks.len() < 2 || text.chars().all(|c| picks[0].covers(c) || clings(c)) {
        return vec![(0..text.len(), 0)];
    }
    let mut out: Vec<(Range<usize>, usize)> = Vec::new();
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        let own = if clings(c) { None } else { Some(picks.iter().position(|p| p.covers(c)).unwrap_or(0)) };
        match (out.last_mut(), own) {
            (Some(last), own) if own.is_none_or(|o| o == last.1) => last.0.end = end,
            (_, own) => out.push((at..end, own.unwrap_or(0))),
        }
    }
    out
}

/// How well a font whose weights are `have` does for `want` (CSS Fonts §5.2): less is better.
fn weight_distance(have: (u16, u16), want: u16) -> u32 {
    let nearest = want.clamp(have.0.min(have.1), have.1.max(have.0));
    let off = u32::from(nearest.abs_diff(want));
    let (lighter, heavier) = (nearest < want, nearest > want);
    match want {
        _ if off == 0 => 0,
        // Up to 500 first, then lighter ones, then heavier ones.
        400..=500 if heavier && nearest <= 500 => off,
        400..=500 if lighter => 1000 + off,
        400..=500 => 2000 + off,
        ..400 if lighter => off,
        501.. if heavier => off,
        _ => 1000 + off,
    }
}

fn axis(face: &ttf_parser::Face<'_>) -> Option<(u16, u16)> {
    let a = face.variation_axes().into_iter().find(|a| a.tag == Tag::from_bytes(b"wght"))?;
    Some((a.min_value as u16, a.max_value as u16))
}

fn lines(face: &ttf_parser::Face<'_>) -> Option<Lines> {
    let em = f32::from(face.units_per_em());
    let l = Lines {
        ascent: f32::from(face.ascender()) / em,
        descent: -f32::from(face.descender()) / em,
        gap: f32::from(face.line_gap()).max(0.0) / em,
    };
    (0.2..5.0).contains(&(l.ascent + l.descent)).then_some(l)
}

fn read<T>(db: &Database, id: ID, f: impl FnOnce(&ttf_parser::Face<'_>) -> T) -> Option<T> {
    db.with_face_data(id, |data, index| ttf_parser::Face::parse(data, index).ok().map(|face| f(&face)))?
}

/// Puts a web font into the database. `None`: it isn't a font.
pub(crate) fn load(db: &mut Database, face: WebFace, number: usize) -> Option<Loaded> {
    let css = face.family.trim().to_lowercase();
    let mut loaded = None;
    for id in db.load_font_source(glyphon::fontdb::Source::Binary(face.data.clone())) {
        let Some(info) = db.face(id).cloned() else { continue };
        db.remove_face(id);
        if loaded.is_some() {
            continue;
        }
        let Some(lang) = info.families.first().map(|f| f.1) else { continue };
        let name = format!("web font {number} {css}");
        let style = if face.italic { Style::Italic } else { Style::Normal };
        // (Its weight is what the page says, not what the file does.)
        let info = FaceInfo { families: vec![(name.clone(), lang)], weight: Weight::NORMAL, style, stretch: Default::default(), ..info };
        let id = db.push_face_info(info);
        let (axis, cover) = read(db, id, |f| (axis(f), Coverage::of(f))).unwrap_or_default();
        let weight = face.weight.or(axis).unwrap_or((400, 400));
        loaded = Some(Loaded { face: Arc::new(face.clone()), css: css.clone(), name, id, axis, weight, cover: Arc::new(cover) });
    }
    loaded
}

/// The faces for a text of this weight and slant, in the order of `members`.
pub(crate) fn picks(db: &Database, loaded: &[Loaded], members: &[Member], weight: u16, italic: bool) -> Vec<Pick> {
    let mut out = Vec::new();
    for m in members {
        match m {
            Member::Installed(name) => out.extend(installed(db, name, weight, italic)),
            Member::Web(faces) => {
                let faces = || faces.iter().filter_map(|i| loaded.get(*i as usize));
                let rank = |l: &Loaded| (l.face.italic != italic, weight_distance(l.weight, weight));
                let Some(best) = faces().map(rank).min() else { continue };
                // (Those that are declared later count more.)
                for l in faces().filter(|l| rank(l) == best).collect::<Vec<_>>().into_iter().rev() {
                    let (low, high) = l.weight;
                    let own = weight.clamp(low.min(high), high.max(low));
                    let has = l.axis.map_or(own, |a| own.clamp(a.0, a.1.max(a.0)));
                    out.push(Pick {
                        name: l.name.clone(),
                        weight: l.axis.map_or(Weight::NORMAL, |_| Weight(has)),
                        style: if italic || l.face.italic { Style::Italic } else { Style::Normal },
                        fake_bold: weight >= 600 && has < 600,
                        lines: read(db, l.id, lines).flatten(),
                        ranges: l.face.ranges.clone(),
                        cover: l.cover.clone(),
                    });
                }
            }
        }
    }
    out
}

fn installed(db: &Database, name: &str, weight: u16, italic: bool) -> Option<Pick> {
    let slanted = |f: &FaceInfo| f.style != Style::Normal;
    let faces = db.faces().filter(|f| f.families.iter().any(|(n, _)| n == name));
    let mut best: Option<(_, &FaceInfo, _)> = None;
    for f in faces {
        let axis = read(db, f.id, axis).flatten();
        let has = axis.unwrap_or((f.weight.0, f.weight.0));
        let off = f.stretch.to_number().abs_diff(5);
        // (Not as with page fonts: Windows takes the nearest one, of two the heavier.)
        let apart = weight.abs_diff(weight.clamp(has.0, has.1.max(has.0)));
        let rank = (off, slanted(f) != italic, (apart, has.1 < weight));
        if best.as_ref().is_none_or(|(b, ..)| rank < *b) {
            best = Some((rank, f, axis));
        }
    }
    let (_, f, axis) = best?;
    let has = axis.map_or(f.weight.0, |a| weight.clamp(a.0, a.1.max(a.0)));
    let (cover, lines) = read(db, f.id, |f| (Coverage::of(f), lines(f))).unwrap_or_default();
    Some(Pick {
        name: name.into(),
        weight: Weight(has),
        style: if italic && !slanted(f) { Style::Italic } else { f.style },
        fake_bold: weight >= 600 && has < 600,
        lines,
        ranges: [].into(),
        cover: Arc::new(cover),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_weight_is_taken_as_css_says() {
        let nearest = |have: &[u16], want| *have.iter().min_by_key(|h| weight_distance((**h, **h), want)).unwrap();
        assert_eq!(nearest(&[400, 700], 600), 700);
        assert_eq!(nearest(&[400, 700], 500), 400);
        assert_eq!(nearest(&[300, 500, 700], 400), 500);
        assert_eq!(nearest(&[300, 700], 400), 300);
        assert_eq!(nearest(&[100, 400, 900], 300), 100);
        assert_eq!(nearest(&[400, 500], 900), 500);
        assert_eq!(weight_distance((100, 900), 650), 0);
    }

    fn pick(from: char, to: char) -> Pick {
        let mut cover = Coverage { ranges: vec![(from as u32, to as u32)], ascii: 0 };
        cover.ascii = (0..128).filter(|c| cover.search(*c)).fold(0, |m, c| m | 1 << c);
        let (weight, style) = (Weight::NORMAL, Style::Normal);
        Pick { name: String::new(), weight, style, fake_bold: false, lines: None, ranges: [].into(), cover: Arc::new(cover) }
    }

    #[test]
    fn fonts_of_signs_say_how_high_their_lines_are() {
        let signs = pick('a', 'z');
        assert!(signs.is_for_text() && !signs.covers(' '));
        assert!(!Pick { ranges: [(0x400, 0x4ff)].into(), ..signs }.is_for_text());
    }

    #[test]
    fn each_character_goes_to_the_first_font_that_has_it() {
        let picks = [pick('a', 'z'), pick('A', 'я')];
        assert_eq!(divide("abc def", &picks), [(0..7, 0)]);
        assert_eq!(divide("abC d", &picks), [(0..2, 0), (2..4, 1), (4..5, 0)]);
        // An accent stays with its letter, and what nobody has goes to the first.
        assert_eq!(divide("жa\u{301} 9", &picks), [(0..2, 1), (2..7, 0)]);
        assert_eq!(divide("", &picks), [(0..0, 0)]);
    }
}
