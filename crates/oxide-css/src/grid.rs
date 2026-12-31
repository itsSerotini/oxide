//! CSS Grid values: track lists, template areas and line placements.

use std::sync::Arc;

use crate::parser::ComponentValue as CV;
use crate::tokenizer::Token;
use crate::values::{self, LengthContext, LengthPercentage as LP, significant};

/// One end of a track size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Breadth {
    Fixed(LP),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    /// As large as the content, but no larger than this (only a maximum).
    FitContent(LP),
}

/// A track's sizing function: `minmax(min, max)` (a plain size is both ends; `1fr` is
/// `minmax(auto, 1fr)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Track {
    pub min: Breadth,
    pub max: Breadth,
}

impl Track {
    pub const AUTO: Track = Track { min: Breadth::Auto, max: Breadth::Auto };
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Repeat {
    Count(u32),
    AutoFill,
    AutoFit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackEntry {
    Track(Track),
    /// Its tracks, and the names of the lines before each of them and after the last.
    Repeat(Repeat, Vec<Track>, Vec<Vec<String>>),
    /// Names of the line that is here.
    Names(Vec<String>),
    /// First: the tracks are those of the grid around. The names of each line follow.
    Subgrid,
}

/// `grid-auto-flow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flow {
    pub column: bool,
    pub dense: bool,
}

impl Flow {
    pub fn parse(v: &[CV]) -> Option<Self> {
        let words: Vec<String> = significant(v).map(|c| c.ident().map(str::to_ascii_lowercase)).collect::<Option<_>>()?;
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (column, dense) = match words[..] {
            ["row"] => (false, false),
            ["column"] => (true, false),
            ["dense"] | ["row", "dense"] | ["dense", "row"] => (false, true),
            ["column", "dense"] | ["dense", "column"] => (true, true),
            _ => return None,
        };
        Some(Self { column, dense })
    }
}

/// `grid-template-areas`: each named area's rows and columns as half-open line ranges.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridAreas {
    pub rows: usize,
    pub cols: usize,
    pub areas: Vec<(String, std::ops::Range<usize>, std::ops::Range<usize>)>,
}

impl GridAreas {
    pub fn get(&self, name: &str) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
        self.areas.iter().find(|(n, _, _)| n == name).map(|(_, r, c)| (r.clone(), c.clone()))
    }
}

/// One side of a `grid-row` / `grid-column` placement.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum GridLine {
    #[default]
    Auto,
    /// A line number (1-based; negative counts from the end).
    Line(i32),
    Span(u32),
    /// A named area, or a line with that name (or `name-start` / `name-end`).
    Name(String),
    /// The how manieth line with a name (negative counts from the end).
    Nth(i32, String),
    /// `span 2 a`: until that many lines with the name have been passed.
    SpanTo(u32, String),
}

fn breadth(c: &CV, ctx: &LengthContext) -> Option<Breadth> {
    match c {
        CV::Token(Token::Dimension(n, u)) if u.eq_ignore_ascii_case("fr") => (*n >= 0.0).then_some(Breadth::Fr(*n)),
        _ => match c.ident().map(str::to_ascii_lowercase).as_deref() {
            Some("auto") => Some(Breadth::Auto),
            Some("min-content") => Some(Breadth::MinContent),
            Some("max-content") => Some(Breadth::MaxContent),
            Some(_) => None,
            None => values::lp_from(c, ctx).map(Breadth::Fixed),
        },
    }
}

fn args(a: &[CV]) -> Vec<Vec<&CV>> {
    let mut out = vec![Vec::new()];
    for c in significant(a) {
        if matches!(c, CV::Token(Token::Comma)) {
            out.push(Vec::new());
        } else if let Some(l) = out.last_mut() {
            l.push(c);
        }
    }
    out
}

fn track(c: &CV, ctx: &LengthContext) -> Option<Track> {
    match c {
        CV::Function { name, args: a } if name.eq_ignore_ascii_case("minmax") => {
            let g = args(a);
            let (min, max) = (breadth(g.first()?.first()?, ctx)?, breadth(g.get(1)?.first()?, ctx)?);
            // A flexible minimum is invalid.
            (!matches!(min, Breadth::Fr(_))).then_some(Track { min, max })
        }
        CV::Function { name, args: a } if name.eq_ignore_ascii_case("fit-content") => {
            let lp = values::lp_from(args(a).first()?.first()?, ctx)?;
            Some(Track { min: Breadth::Auto, max: Breadth::FitContent(lp) })
        }
        _ => match breadth(c, ctx)? {
            Breadth::Fr(f) => Some(Track { min: Breadth::Auto, max: Breadth::Fr(f) }),
            b => Some(Track { min: b, max: b }),
        },
    }
}

/// The names in brackets, if this is that.
fn line_names(c: &CV) -> Option<Option<Vec<String>>> {
    let CV::Block { open: '[', contents } = c else { return None };
    let word = |c: &CV| c.ident().filter(|i| !i.eq_ignore_ascii_case("span") && !i.eq_ignore_ascii_case("auto")).map(str::to_string);
    Some(significant(contents).map(word).collect())
}

/// `grid-template-columns` / `-rows`: `none` (empty) or a track list.
pub fn track_list(v: &[CV], ctx: &LengthContext) -> Option<Arc<[TrackEntry]>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(Arc::from([]));
    }
    if significant(v).next().and_then(CV::ident).is_some_and(|w| w.eq_ignore_ascii_case("subgrid")) {
        return subgrid(v);
    }
    let mut out = Vec::new();
    for c in significant(v) {
        if let Some(names) = line_names(c) {
            out.push(TrackEntry::Names(names?));
            continue;
        }
        match c {
            CV::Function { name, args: a } if name.eq_ignore_ascii_case("repeat") => {
                let g = args(a);
                let count = g.first()?.first()?;
                let repeat = match count.ident().map(str::to_ascii_lowercase).as_deref() {
                    Some("auto-fill") => Repeat::AutoFill,
                    Some("auto-fit") => Repeat::AutoFit,
                    _ => match count {
                        CV::Token(Token::Number(n)) if *n >= 1.0 => Repeat::Count((*n as u32).min(1000)),
                        _ => return None,
                    },
                };
                let (mut tracks, mut names) = (Vec::new(), vec![Vec::new()]);
                for c in g.get(1)? {
                    if let (Some(of), Some(here)) = (line_names(c), names.last_mut()) {
                        here.extend(of?);
                    } else {
                        tracks.push(track(c, ctx)?);
                        names.push(Vec::new());
                    }
                }
                if tracks.is_empty() {
                    return None;
                }
                out.push(TrackEntry::Repeat(repeat, tracks, names));
            }
            _ => out.push(TrackEntry::Track(track(c, ctx)?)),
        }
    }
    out.iter().any(|e| !matches!(e, TrackEntry::Names(_))).then(|| Arc::from(out))
}

/// `subgrid [a] [b c] repeat(2, [d])`.
fn subgrid(v: &[CV]) -> Option<Arc<[TrackEntry]>> {
    let mut out = vec![TrackEntry::Subgrid];
    for c in significant(v).skip(1) {
        if let Some(names) = line_names(c) {
            out.push(TrackEntry::Names(names?));
            continue;
        }
        let CV::Function { name, args: a } = c else { return None };
        let g = args(a);
        let [count, names] = g.as_slice() else { return None };
        let [CV::Token(Token::Number(n))] = count.as_slice() else { return None };
        if !name.eq_ignore_ascii_case("repeat") || *n < 1.0 || names.is_empty() {
            return None;
        }
        let names: Vec<Vec<String>> = names.iter().map(|c| line_names(c)?).collect::<Option<_>>()?;
        for _ in 0..(*n as usize).min(1000 / names.len() + 1) {
            out.extend(names.iter().cloned().map(TrackEntry::Names));
        }
    }
    Some(Arc::from(out))
}

/// `grid-auto-columns` / `-rows`: one or more tracks, cycled for implicit tracks.
pub fn auto_tracks(v: &[CV], ctx: &LengthContext) -> Option<Arc<[Track]>> {
    let t: Vec<Track> = significant(v).map(|c| track(c, ctx)).collect::<Option<_>>()?;
    (!t.is_empty()).then(|| Arc::from(t))
}

/// The names in a row: dots are one of their own, with or without blanks around them.
fn cells(row: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in row.split_whitespace() {
        let mut dots = None;
        for ch in word.chars() {
            match (out.last_mut(), dots == Some(ch == '.')) {
                (Some(last), true) => last.push(ch),
                _ => out.push(ch.into()),
            }
            dots = Some(ch == '.');
        }
    }
    out
}

/// `grid-template-areas`: `none` or one string per row. Every named area must be a
/// rectangle; otherwise the value is invalid.
pub fn template_areas(v: &[CV]) -> Option<Option<Arc<GridAreas>>> {
    if values::keyword(v).as_deref() == Some("none") {
        return Some(None);
    }
    let rows: Vec<Vec<String>> = significant(v)
        .map(|c| match c {
            CV::Token(Token::String(s)) => Some(cells(s)),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let cols = rows.first()?.len();
    if cols == 0 || rows.iter().any(|r| r.len() != cols) {
        return None;
    }
    let mut areas: Vec<(String, std::ops::Range<usize>, std::ops::Range<usize>)> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, name) in row.iter().enumerate() {
            if name.chars().all(|ch| ch == '.') {
                continue;
            }
            match areas.iter_mut().find(|(n, _, _)| n == name) {
                Some((_, rr, cc)) => {
                    rr.start = rr.start.min(r);
                    rr.end = rr.end.max(r + 1);
                    cc.start = cc.start.min(c);
                    cc.end = cc.end.max(c + 1);
                }
                None => areas.push((name.clone(), r..r + 1, c..c + 1)),
            }
        }
    }
    // Each area must fill its bounding rectangle.
    for (name, rr, cc) in &areas {
        for r in rr.clone() {
            for c in cc.clone() {
                if rows[r][c] != *name {
                    return None;
                }
            }
        }
    }
    Some(Some(Arc::new(GridAreas { rows: rows.len(), cols, areas })))
}

/// `grid-template`, and with `all` `grid`: the values of `grid-template-rows`, `-columns`
/// and `-areas`, then `grid-auto-rows`, `-columns` and `-flow`.
pub fn shorthand(v: &[CV], all: bool) -> Option<[Vec<CV>; 6]> {
    let word = |s: &str| vec![CV::Token(Token::Ident(s.into()))];
    let is = |c: &CV, s: &str| c.ident().is_some_and(|k| k.eq_ignore_ascii_case(s));
    let is_string = |c: &CV| matches!(c, CV::Token(Token::String(_)));
    let mut out = [word("none"), word("none"), word("none"), word("auto"), word("auto"), word("row")];
    let parts: Vec<Vec<CV>> = slash_parts(v).into_iter().map(|p| p.into_iter().cloned().collect()).collect();
    if parts.iter().any(Vec::is_empty) {
        return None;
    }
    if all && let [rows, columns] = parts.as_slice() {
        // The side with `auto-flow` gives the automatic tracks, the other one the template.
        let flows = |side: &[CV]| side.iter().any(|c| is(c, "auto-flow"));
        let tracks = |side: &[CV]| -> Vec<CV> { side.iter().filter(|c| !is(c, "auto-flow") && !is(c, "dense")).cloned().collect() };
        let across = flows(columns);
        if across || flows(rows) {
            let (auto, template) = if across { (columns, rows) } else { (rows, columns) };
            if flows(template) {
                return None;
            }
            out[usize::from(!across)] = template.clone();
            let tracks = tracks(auto);
            if !tracks.is_empty() {
                out[if across { 4 } else { 3 }] = tracks;
            }
            out[5] = word(if across { "column" } else { "row" });
            if auto.iter().any(|c| is(c, "dense")) {
                out[5].extend(word("dense"));
            }
            return Some(out);
        }
    }
    match parts.as_slice() {
        [one] if one.len() == 1 && is(&one[0], "none") => {}
        [rows, rest @ ..] if rest.len() < 2 && rows.iter().any(is_string) => {
            // A string for each row, each with a size or none.
            let (mut areas, mut sizes, mut sized) = (Vec::new(), Vec::new(), true);
            for c in rows {
                if is_string(c) {
                    if !sized {
                        sizes.extend(word("auto"));
                    }
                    areas.push(c.clone());
                    sized = false;
                } else if matches!(c, CV::Block { open: '[', .. }) {
                    // Names of the line after that row.
                    if !sized {
                        sizes.extend(word("auto"));
                    }
                    sizes.push(c.clone());
                    sized = true;
                } else {
                    if sized {
                        return None;
                    }
                    sizes.push(c.clone());
                    sized = true;
                }
            }
            if !sized {
                sizes.extend(word("auto"));
            }
            (out[0], out[2]) = (sizes, areas);
            if let [columns] = rest {
                out[1] = columns.clone();
            }
        }
        [rows, columns] => (out[0], out[1]) = (rows.clone(), columns.clone()),
        _ => return None,
    }
    Some(out)
}

/// One `grid-row-start` (etc.) value.
pub fn grid_line(parts: &[&CV]) -> Option<GridLine> {
    let int = |c: &CV| match c {
        CV::Token(Token::Number(n)) if n.fract() == 0.0 && *n != 0.0 => Some(*n as i32),
        _ => None,
    };
    let is_span = |c: &&CV| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("span"));
    if parts.len() > 1 && (is_span(&parts[0]) || is_span(&parts[parts.len() - 1])) {
        // `span`, then a number, a name or both in any order.
        let rest = if is_span(&parts[0]) { &parts[1..] } else { &parts[..parts.len() - 1] };
        let (mut n, mut name) = (None, None);
        for c in rest {
            match (int(c), c.ident()) {
                (Some(i), _) if i > 0 && n.is_none() => n = Some(i as u32),
                (None, Some(w)) if name.is_none() && !is_span(c) && !w.eq_ignore_ascii_case("auto") => name = Some(w.to_string()),
                _ => return None,
            }
        }
        return Some(match name {
            Some(name) => GridLine::SpanTo(n.unwrap_or(1), name),
            None => GridLine::Span(n?),
        });
    }
    match parts {
        [c] if c.ident().is_some_and(|i| i.eq_ignore_ascii_case("auto")) => Some(GridLine::Auto),
        [c] => int(c)
            .map(GridLine::Line)
            .or_else(|| c.ident().filter(|i| !i.eq_ignore_ascii_case("span")).map(|i| GridLine::Name(i.to_string()))),

        [a, b] => {
            let (n, name) = int(a).zip(b.ident()).or_else(|| int(b).zip(a.ident()))?;
            (!name.eq_ignore_ascii_case("auto")).then(|| GridLine::Nth(n, name.to_string()))
        }
        _ => None,
    }
}

/// Splits a `grid-row` / `grid-column` / `grid-area` value at its slashes.
pub fn slash_parts(v: &[CV]) -> Vec<Vec<&CV>> {
    let mut out = vec![Vec::new()];
    for c in significant(v) {
        if matches!(c, CV::Token(Token::Delim('/'))) {
            out.push(Vec::new());
        } else if let Some(l) = out.last_mut() {
            l.push(c);
        }
    }
    out
}

/// The tracks of a grid as they were laid out.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Tracks {
    /// Those of the lists come first.
    pub columns: Vec<f32>,
    pub rows: Vec<f32>,
    /// How many `grid-template-columns` and `-rows` make.
    pub listed: [usize; 2],
    /// How many there are before the first of the lists.
    pub before: [usize; 2],
}

fn breadth_text(b: Breadth) -> String {
    match b {
        Breadth::Fixed(l) => crate::serialize::lp(l),
        Breadth::Fr(f) => format!("{}fr", crate::serialize::num(f)),
        Breadth::Auto => "auto".into(),
        Breadth::MinContent => "min-content".into(),
        Breadth::MaxContent => "max-content".into(),
        Breadth::FitContent(l) => format!("fit-content({})", crate::serialize::lp(l)),
    }
}

pub fn track_text(t: &Track) -> String {
    match (t.min, t.max) {
        (Breadth::Auto, Breadth::Fr(_) | Breadth::FitContent(_)) => breadth_text(t.max),
        (a, b) if a == b => breadth_text(a),
        (a, b) => format!("minmax({}, {})", breadth_text(a), breadth_text(b)),
    }
}

/// `grid-template-columns` / `-rows` as text; for a grid that was laid out (`used`: its
/// tracks, how many of them are the list's, and how many are before those) with the sizes they have.
pub fn track_list_text(list: &[TrackEntry], used: Option<(&[f32], usize, usize)>) -> String {
    let bracket = |names: &[String]| format!("[{}]", names.join(" "));
    if let Some(TrackEntry::Subgrid) = list.first() {
        let names = list.iter().filter_map(|e| if let TrackEntry::Names(n) = e { Some(format!(" {}", bracket(n))) } else { None });
        return format!("subgrid{}", names.collect::<String>());
    }
    let mut out: Vec<String> = Vec::new();
    let Some((sizes, listed, before)) = used else {
        for e in list {
            out.push(match e {
                TrackEntry::Track(t) => track_text(t),
                TrackEntry::Names(n) => bracket(n),
                TrackEntry::Subgrid => continue,
                TrackEntry::Repeat(count, tracks, names) => {
                    let mut inner = Vec::new();
                    for (i, n) in names.iter().enumerate() {
                        inner.extend((!n.is_empty()).then(|| bracket(n)));
                        inner.extend(tracks.get(i).map(track_text));
                    }
                    let count = match count {
                        Repeat::Count(n) => n.to_string(),
                        Repeat::AutoFill => "auto-fill".into(),
                        Repeat::AutoFit => "auto-fit".into(),
                    };
                    format!("repeat({count}, {})", inner.join(" "))
                }
            });
        }
        return if out.is_empty() { "none".into() } else { out.join(" ") };
    };
    if sizes.is_empty() {
        return "none".into();
    }
    // The names of each line.
    let mut lines: Vec<Vec<&str>> = vec![Vec::new(); listed + 1];
    let fixed: usize = list
        .iter()
        .map(|e| match e {
            TrackEntry::Track(_) => 1,
            TrackEntry::Repeat(Repeat::Count(n), t, _) => *n as usize * t.len(),
            _ => 0,
        })
        .sum();
    let mut at = 0;
    fn name<'a>(lines: &mut [Vec<&'a str>], at: usize, names: &'a [String]) {
        if let Some(l) = lines.get_mut(at) {
            l.extend(names.iter().map(String::as_str));
        }
    }
    for e in list {
        match e {
            TrackEntry::Names(n) => name(&mut lines, at, n),
            TrackEntry::Track(_) => at += 1,
            TrackEntry::Subgrid => {}
            TrackEntry::Repeat(count, tracks, names) => {
                let times = match count {
                    Repeat::Count(n) => *n as usize,
                    _ => listed.saturating_sub(fixed) / tracks.len().max(1),
                };
                for _ in 0..times {
                    if at > listed {
                        break;
                    }
                    names.iter().enumerate().for_each(|(i, n)| name(&mut lines, at + i, n));
                    at += tracks.len();
                }
            }
        }
    }
    for i in 0..=sizes.len() {
        out.extend(i.checked_sub(before).and_then(|i| lines.get(i)).filter(|n| !n.is_empty()).map(|n| format!("[{}]", n.join(" "))));
        out.extend(sizes.get(i).map(|s| format!("{}px", crate::serialize::num(*s))));
    }
    out.join(" ")
}

impl GridAreas {
    pub fn to_css(&self) -> String {
        let mut cells = vec![vec!["."; self.cols]; self.rows];
        for (name, rows, cols) in &self.areas {
            for r in rows.clone() {
                cells[r][cols.clone()].fill(name);
            }
        }
        cells.iter().map(|r| format!("\"{}\"", r.join(" "))).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_values;

    fn ctx() -> LengthContext {
        LengthContext::new(16.0, 16.0, (1000.0, 800.0))
    }

    #[test]
    fn track_lists_parse() {
        let t = track_list(&parse_values("[a] 100px 1fr [b] minmax(50px, 2fr) repeat(2, auto 10%)"), &ctx()).unwrap();
        let names = |n: &[&str]| TrackEntry::Names(n.iter().map(|n| n.to_string()).collect());
        assert_eq!((t.len(), &t[0], &t[3]), (6, &names(&["a"]), &names(&["b"])));
        let t: Vec<TrackEntry> = t.iter().filter(|e| !matches!(e, TrackEntry::Names(_))).cloned().collect();
        assert_eq!(t[0], TrackEntry::Track(Track { min: Breadth::Fixed(LP::px(100.0)), max: Breadth::Fixed(LP::px(100.0)) }));
        assert_eq!(t[1], TrackEntry::Track(Track { min: Breadth::Auto, max: Breadth::Fr(1.0) }));
        assert_eq!(t[2], TrackEntry::Track(Track { min: Breadth::Fixed(LP::px(50.0)), max: Breadth::Fr(2.0) }));
        let TrackEntry::Repeat(Repeat::Count(2), r, _) = &t[3] else { panic!() };
        assert_eq!(r.len(), 2);
        let t = track_list(&parse_values("repeat(3, [x y] 1px 2px [z])"), &ctx()).unwrap();
        let TrackEntry::Repeat(_, _, n) = &t[0] else { panic!() };
        assert_eq!(*n, [vec!["x".to_string(), "y".into()], vec![], vec!["z".into()]]);
        for bad in ["[a]", "[a 1] 1px", "[span] 1px", "repeat(2, [a])"] {
            assert!(track_list(&parse_values(bad), &ctx()).is_none(), "{bad}");
        }
        let fill = track_list(&parse_values("repeat(auto-fill, minmax(200px, 1fr))"), &ctx()).unwrap();
        assert!(matches!(&fill[0], TrackEntry::Repeat(Repeat::AutoFill, ..)));
        assert!(track_list(&parse_values("minmax(1fr, 10px)"), &ctx()).is_none(), "flexible minimum");
        assert!(track_list(&parse_values("none"), &ctx()).unwrap().is_empty());
    }

    #[test]
    fn subgrids_name_their_lines() {
        let t = track_list(&parse_values("subgrid [a] [] repeat(2, [b c])"), &ctx()).unwrap();
        let names = |n: &[&str]| TrackEntry::Names(n.iter().map(|n| n.to_string()).collect());
        assert_eq!(*t, [TrackEntry::Subgrid, names(&["a"]), names(&[]), names(&["b", "c"]), names(&["b", "c"])]);
        for bad in ["subgrid 1px", "[a] subgrid", "subgrid repeat(2, 1px)"] {
            assert!(track_list(&parse_values(bad), &ctx()).is_none(), "{bad}");
        }
    }

    #[test]
    fn areas_must_be_rectangles() {
        let a = template_areas(&parse_values("'head head' 'nav main' '. foot'")).unwrap().unwrap();
        assert_eq!((a.rows, a.cols), (3, 2));
        assert_eq!(a.get("head"), Some((0..1, 0..2)));
        assert_eq!(a.get("main"), Some((1..2, 1..2)));
        assert_eq!(a.get("foot"), Some((2..3, 1..2)));
        // Spotify's footer.
        let a = template_areas(&parse_values("'.country' 'links copyright' 'lang..'")).unwrap().unwrap();
        assert_eq!((a.cols, a.get("country"), a.get("lang")), (2, Some((0..1, 1..2)), Some((2..3, 0..1))));
        assert!(template_areas(&parse_values("'a b' 'b a'")).is_none(), "not rectangles");
        assert!(template_areas(&parse_values("'a b' 'c'")).is_none(), "ragged rows");
    }

    #[test]
    fn grid_lines_parse() {
        let parts = |s: &str| {
            let v = parse_values(s);
            slash_parts(&v).into_iter().map(|p| grid_line(&p)).collect::<Vec<_>>()
        };
        assert_eq!(parts("1 / -1"), vec![Some(GridLine::Line(1)), Some(GridLine::Line(-1))]);
        assert_eq!(parts("span 2 / auto"), vec![Some(GridLine::Span(2)), Some(GridLine::Auto)]);
        assert_eq!(parts("main"), vec![Some(GridLine::Name("main".into()))]);
        assert_eq!(parts("0"), vec![None], "line 0 is invalid");
        let to = |n, s: &str| Some(GridLine::SpanTo(n, s.into()));
        assert_eq!(parts("span a / 2 b span"), vec![to(1, "a"), to(2, "b")]);
        assert_eq!(parts("span / span 0 / a span b / span auto"), vec![None; 4]);
        assert_eq!(parts("2 a / b -1"), vec![Some(GridLine::Nth(2, "a".into())), Some(GridLine::Nth(-1, "b".into()))]);
    }
}
