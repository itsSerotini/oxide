//! `border-collapse: collapse`: cells, rows, row groups and the table share the lines between
//! them (CSS 2.2 §17.6.2). Which border wins each line is found out before layout, and one
//! cell beside it gets it, so that layout and painting know only of cells with borders.

use std::sync::Arc;

use oxide_css::ComputedStyle;
use oxide_css::style::{BorderStyle, Display};
use oxide_css::values::ColorValue;

use crate::boxes::{BoxKind, LayoutBox};

/// Tables with more places than this keep every cell's own borders.
const MAX_PLACES: usize = 1 << 20;

/// The border of one side: its width, style and colour.
#[derive(Clone, Copy, PartialEq)]
struct Line(f32, BorderStyle, ColorValue);

impl Line {
    const NONE: Self = Self(0.0, BorderStyle::None, ColorValue::CurrentColor);

    /// `side`: from the top clockwise.
    fn of(s: &ComputedStyle, side: usize) -> Self {
        let (w, st, c) = (&s.border_width, &s.border_style, &s.border_color);
        let (w, st, c) = match side {
            0 => (w.top, st.top, c.top),
            1 => (w.right, st.right, c.right),
            2 => (w.bottom, st.bottom, c.bottom),
            _ => (w.left, st.left, c.left),
        };
        Self(if st == BorderStyle::None { 0.0 } else { w }, st, ColorValue::Rgba(s.resolve_color(c)))
    }

    fn put(self, s: &mut ComputedStyle, side: usize) {
        let (w, st, c) = (&mut s.border_width, &mut s.border_style, &mut s.border_color);
        let (w, st, c) = match side {
            0 => (&mut w.top, &mut st.top, &mut c.top),
            1 => (&mut w.right, &mut st.right, &mut c.right),
            2 => (&mut w.bottom, &mut st.bottom, &mut c.bottom),
            _ => (&mut w.left, &mut st.left, &mut c.left),
        };
        (*w, *st, *c) = (self.0, self.1, self.2);
    }

    /// Whether it is drawn instead of `other`, which counts more if they are the same.
    fn beats(&self, other: &Self) -> bool {
        let rank = |l: &Self| match l.1 {
            BorderStyle::Hidden => (f32::INFINITY, 9),
            BorderStyle::None => (0.0, 0),
            BorderStyle::Double => (l.0, 8),
            BorderStyle::Solid => (l.0, 7),
            BorderStyle::Dashed => (l.0, 6),
            BorderStyle::Dotted => (l.0, 5),
            _ => (l.0, 4),
        };
        rank(self) > rank(other)
    }
}

/// Where a cell is: the first row and column it takes, and the first after it.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub row: usize,
    pub col: usize,
    pub rows: usize,
    pub cols: usize,
}

/// Columns a table can have; cells past them share the last one.
const MAX_COLUMNS: usize = 10_000;

/// Places cells on the grid of a table: each takes the first column not covered by a
/// `rowspan` from a row above. `rows`: the `colspan` and `rowspan` of each cell. Also how
/// many columns there are.
pub(crate) fn places(rows: &[Vec<(usize, usize)>]) -> (Vec<Place>, usize) {
    // The first row below the cells above, for each column.
    let mut free_from: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    let mut ncols = 0;
    for (r, cells) in rows.iter().enumerate() {
        let mut col = 0;
        for &(cols, down) in cells {
            while free_from.get(col).is_some_and(|&row| row > r) {
                col += 1;
            }
            col = col.min(MAX_COLUMNS - 1);
            let cols = cols.min(MAX_COLUMNS - col);
            let down = match down {
                0 => rows.len() - r,
                n => n.min(rows.len() - r),
            }
            .max(1);
            free_from.resize(free_from.len().max(col + cols), 0);
            free_from[col..col + cols].iter_mut().for_each(|row| *row = (*row).max(r + down));
            out.push(Place { row: r, col, rows: down, cols });
            col += cols;
            ncols = ncols.max(col);
        }
    }
    (out, ncols)
}

/// A row: where its cells are in the tree, and what else has a border there.
#[derive(Default)]
struct Row {
    cells: Vec<Vec<usize>>,
    style: Option<Arc<ComputedStyle>>,
    /// The group it is in, and its number.
    group: Option<(usize, Arc<ComputedStyle>)>,
}

fn rows(b: &LayoutBox, path: &mut Vec<usize>, group: Option<(usize, Arc<ComputedStyle>)>, out: &mut Vec<Row>, groups: &mut usize) {
    // Cells without a row share one with their neighbours.
    let mut open = false;
    for (i, c) in b.children.iter().enumerate() {
        path.push(i);
        match (&c.kind, c.style.display) {
            (BoxKind::TableRow, _) => {
                let is_cell = |x: &&(usize, &LayoutBox)| matches!(x.1.kind, BoxKind::TableCell);
                let cells = c.children.iter().enumerate().collect::<Vec<_>>();
                let cells = cells.iter().filter(is_cell).map(|(k, _)| [&path[..], &[*k]].concat()).collect();
                out.push(Row { cells, style: Some(c.style.clone()), group: group.clone() });
                open = false;
            }
            (BoxKind::TableCell, _) => {
                if !open {
                    out.push(Row { group: group.clone(), ..Default::default() });
                    open = true;
                }
                out.last_mut().expect("just added").cells.push(path.clone());
            }
            (_, Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup) => {
                *groups += 1;
                rows(c, path, Some((*groups, c.style.clone())), out, groups);
                open = false;
            }
            _ => {}
        }
        path.pop();
    }
}

fn at<'a>(table: &'a mut LayoutBox, path: &[usize]) -> &'a mut LayoutBox {
    path.iter().fold(table, |b, i| &mut b.children[*i])
}

/// Gives each line of the table to one cell beside it.
pub(crate) fn collapse(table: &mut LayoutBox) {
    let mut all = Vec::new();
    rows(table, &mut Vec::new(), None, &mut all, &mut 0);
    let paths: Vec<Vec<usize>> = all.iter().flat_map(|r| r.cells.iter().cloned()).collect();
    let spans: Vec<Vec<(usize, usize)>> = {
        let mut of = |p: &Vec<usize>| {
            let a = &at(table, p).attrs;
            (a.colspan, a.rowspan)
        };
        all.iter().map(|r| r.cells.iter().map(&mut of).collect()).collect()
    };
    let (places, ncols) = places(&spans);
    let nrows = all.len();
    if places.is_empty() || nrows.saturating_mul(ncols) > MAX_PLACES {
        return;
    }
    // Which cell is where.
    let mut grid: Vec<Option<usize>> = vec![None; nrows * ncols];
    for (i, p) in places.iter().enumerate() {
        for r in p.row..p.row + p.rows {
            grid[r * ncols + p.col..r * ncols + p.col + p.cols].fill(Some(i));
        }
    }
    // Sides of the table that cells are missing at keep its own border.
    let full = [
        (0..ncols).all(|c| grid[c].is_some()),
        (0..nrows).all(|r| grid[r * ncols + ncols - 1].is_some()),
        (0..ncols).all(|c| grid[(nrows - 1) * ncols + c].is_some()),
        (0..nrows).all(|r| grid[r * ncols].is_some()),
    ];
    let around = table.style.clone();
    let mut lines: Vec<[Line; 4]> = Vec::with_capacity(places.len());
    for (p, path) in places.iter().zip(&paths) {
        let own = at(table, path).style.clone();
        let (first, last) = (&all[p.row], &all[p.row + p.rows - 1]);
        let group = |r: usize| all.get(r).and_then(|r| r.group.as_ref()).map(|g| g.0);
        let new_group = |r: usize, s: &Row| s.group.is_some() && group(r) != s.group.as_ref().map(|g| g.0);
        let edge = [p.row == 0, p.col + p.cols == ncols, p.row + p.rows == nrows, p.col == 0];
        lines.push(std::array::from_fn(|side| {
            let mut line = Line::of(&own, side);
            let mut meets = |s: &ComputedStyle| {
                let other = Line::of(s, side);
                if other.beats(&line) {
                    line = other;
                }
            };
            let row = if side == 2 { last } else { first };
            let sideways = side % 2 == 1;
            if !sideways || edge[side] {
                row.style.iter().for_each(|s| meets(s));
            }
            let at_group = match side {
                0 => p.row == 0 || new_group(p.row - 1, first),
                2 => new_group(p.row + p.rows, last),
                _ => edge[side],
            };
            if at_group {
                row.group.iter().for_each(|(_, s)| meets(s));
            }
            if edge[side] && full[side] {
                meets(&around);
            }
            line
        }));
    }
    // Between two cells the one on the left or above keeps the line if both have the same.
    let given: Vec<[Line; 4]> = lines.clone();
    for (i, p) in places.iter().enumerate() {
        let right = (p.row..p.row + p.rows).filter(|_| p.col + p.cols < ncols).map(|r| r * ncols + p.col + p.cols);
        let below = (p.col..p.col + p.cols).filter(|_| p.row + p.rows < nrows).map(|c| (p.row + p.rows) * ncols + c);
        for (side, other, next) in [(1, 3, right.collect::<Vec<_>>()), (2, 0, below.collect())] {
            let mut beside: Vec<usize> = next.iter().filter_map(|g| grid[*g]).collect();
            beside.dedup();
            let mine = given[i][side];
            // It gives way only if all beside it have more.
            let all_more = !beside.is_empty() && beside.iter().all(|n| given[*n][other].beats(&mine));
            if all_more {
                lines[i][side] = Line::NONE;
            } else {
                beside.iter().for_each(|n| lines[*n][other] = Line::NONE);
            }
        }
    }
    for (path, lines) in paths.iter().zip(lines) {
        let cell = at(table, path);
        // (Nearly all have none at all.)
        let same = |a: Line, b: Line| a == b || a.0 == 0.0 && b.0 == 0.0;
        if (0..4).any(|side| !same(Line::of(&cell.style, side), lines[side])) {
            let style = Arc::make_mut(&mut cell.style);
            lines.into_iter().enumerate().for_each(|(side, l)| l.put(style, side));
        }
    }
    if (0..4).any(|side| full[side] && Line::of(&around, side).0 > 0.0) {
        let style = Arc::make_mut(&mut table.style);
        (0..4).filter(|side| full[*side]).for_each(|side| Line::NONE.put(style, side));
    }
}
