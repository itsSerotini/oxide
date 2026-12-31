//! Text controls: the value (or placeholder) of an `<input>` or `<textarea>`, laid out
//! inside the control's content box.
//!
//! - Single-line fields keep one line and scroll horizontally to keep the caret visible.
//! - Textareas break at their line breaks and wrap at the box width (at spaces, or
//!   anywhere in a word too long for a line), and scroll vertically to the caret.
//!
//! The focused field draws its caret. Every text field records its character geometry
//! ([`TextField`]), which the browser uses to put the caret where the user clicks.

use std::collections::HashMap;

use oxide_css::style::{ComputedStyle, TextAlign};

use super::Ctx;
use crate::boxes::{Editing, Field, LayoutBox};
use crate::display::{Deco, FieldLine, Fragment, Hit, Item, Join, TextField};
use crate::{FontSpec, Rect};

/// A line of a text control: its first char's index and its text.
type Line = (usize, String);

/// Breaks `text` into lines no wider than `width`: at line breaks, then greedily at
/// spaces (trailing spaces stay on their line), and inside words that don't fit alone.
pub(crate) fn wrap_lines(text: &str, width: f32, measure: &mut dyn FnMut(&str) -> f32) -> Vec<Line> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for para in text.split('\n') {
        let chars: Vec<char> = para.chars().collect();
        let mut line_start = 0usize;
        let mut i = 0usize;
        let mut last_break: Option<usize> = None;
        while i < chars.len() {
            let candidate: String = chars[line_start..=i].iter().collect();
            if chars[i] != ' ' && measure(&candidate) > width && i > line_start {
                let end = match last_break {
                    Some(b) if b > line_start => b,
                    _ => i, // a word longer than the line: break inside it
                };
                out.push((start + line_start, chars[line_start..end].iter().collect()));
                line_start = end;
                last_break = None;
                continue;
            }
            if chars[i] == ' ' {
                last_break = Some(i + 1);
            }
            i += 1;
        }
        out.push((start + line_start, chars[line_start..].iter().collect()));
        start += chars.len() + 1;
    }
    out
}

impl Ctx<'_, '_> {
    /// Lays out a text control's text into `frag` at `origin` (the content box, `w`×`h`).
    /// Returns whether the content overflows (and needs clipping).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn text_control(
        &mut self,
        b: &LayoutBox,
        s: &ComputedStyle,
        (text, placeholder): (&str, bool),
        field: Option<&Field>,
        multiline: bool,
        origin: (f32, f32),
        w: f32,
        h: f32,
        frag: &mut Fragment,
    ) -> bool {
        let font = FontSpec::of(s, self.m);
        let lh = font.line_height;
        let base = self.m.baseline(&font);
        let editing = field.and_then(|f| f.editing.as_ref());
        // An IME composition shows at the caret (underlined), and the caret after it.
        let preedit = editing.filter(|e| !e.preedit.is_empty());
        let mut composed = None;
        let owned;
        let (text, placeholder) = match preedit {
            Some(Editing { preedit: p, caret, .. }) => {
                let mut chars: Vec<char> = if placeholder { Vec::new() } else { text.chars().collect() };
                let c = (*caret).min(chars.len());
                let n = p.chars().count();
                chars.splice(c..c, p.chars());
                composed = Some((c, c + n));
                owned = chars.into_iter().collect::<String>();
                (owned.as_str(), false)
            }
            None => (text, placeholder),
        };
        let mut color = s.text_color();
        // (The hint may have letters of its own; the caret is that of the field.)
        let (mut shown, mut shown_base) = (font.clone(), base);
        if placeholder {
            let hint = s.look.placeholder.clone();
            let (its, style) = hint.unwrap_or((oxide_css::values::Rgba { a: s.color.a / 2, ..s.color }, None));
            color = its;
            if let Some(style) = style {
                shown = FontSpec::of(&style, self.m);
                shown_base = self.m.baseline(&shown);
            }
        }
        let mut widths: HashMap<char, f32> = HashMap::new();
        let m = &mut *self.m;
        let mut char_w = |c: char| *widths.entry(c).or_insert_with(|| m.width(c.encode_utf8(&mut [0; 4]), &shown));
        let lines: Vec<Line> =
            if multiline { wrap_lines(text, w, &mut |t: &str| t.chars().map(&mut char_w).sum()) } else { vec![(0, text.to_string())] };
        // Character boundaries of each line (a sum of character widths: close to the
        // shaped run, and the same numbers the caret and clicks use).
        let xs: Vec<Vec<f32>> = lines
            .iter()
            .map(|(_, t)| {
                let mut acc = 0.0;
                std::iter::once(0.0)
                    .chain(t.chars().map(|c| {
                        acc += char_w(c);
                        acc
                    }))
                    .collect()
            })
            .collect();

        // The caret (focused field only) and the scroll that keeps it in view.
        let caret = editing.map(|e| e.caret).map(|c| match composed {
            Some((_, end)) => end,
            None if placeholder => 0,
            None => c,
        });
        let caret_pos = caret.map(|c| {
            let li = lines.iter().rposition(|(start, _)| *start <= c).unwrap_or(0);
            let col = (c - lines[li].0).min(xs[li].len() - 1);
            (li, xs[li][col])
        });
        let (mut shift_x, mut shift_y) = (0.0f32, 0.0f32);
        if let Some((li, cx)) = caret_pos {
            if multiline {
                shift_y = ((li + 1) as f32 * lh - h).max(0.0);
            } else {
                shift_x = (cx - w + 1.0).max(0.0);
            }
        }
        let lines_n = lines.len();
        // Single-line text is centred vertically; textareas start at the top.
        let top = if multiline { origin.1 - shift_y } else { origin.1 + (h - lh) / 2.0 };
        // (A line that is too long begins at its start.)
        let room = if multiline { 0.0 } else { (w - xs[0].last().unwrap_or(&0.0)).max(0.0) };
        let aligned = match s.text_align {
            TextAlign::Center | TextAlign::WebkitCenter => room / 2.0,
            TextAlign::Right | TextAlign::End => room,
            _ => 0.0,
        };
        let left = origin.0 - shift_x + aligned;
        let mut overflow = shift_x > 0.0 || shift_y > 0.0;

        // The selection, under the text: Oxide's accent, translucent.
        if let Some((a, z)) = editing.and_then(|e| e.selection).filter(|_| !placeholder) {
            for (i, (start, t)) in lines.iter().enumerate() {
                let end = start + t.chars().count();
                let (from, to) = (a.max(*start), z.min(end));
                // A selected line break shows as a sliver after the line's text.
                let newline = z > end && a <= end && i + 1 < lines.len() && lines[i + 1].0 > end;
                if from > to || (from == to && !newline) {
                    continue;
                }
                let x0 = xs[i][from - start];
                let x1 = xs[i][to - start] + if newline { font.size * 0.3 } else { 0.0 };
                frag.inside().items.push(Item::Rect {
                    rect: Rect::new(left + x0, top + i as f32 * lh, x1 - x0, lh),
                    color: oxide_css::values::Rgba { r: 0xD9, g: 0x6B, b: 0x43, a: 0x55 },
                    radius: [0.0; 4],
                });
            }
        }

        for (i, (_, t)) in lines.iter().enumerate() {
            let own = shown.line_height;
            let y = top + if multiline { i as f32 * own } else { (lh - own) / 2.0 };
            let tw = *xs[i].last().unwrap_or(&0.0);
            overflow |= tw > w || y + own > origin.1 + h + 0.5;
            if t.is_empty() || y + own <= origin.1 || y >= origin.1 + h {
                continue;
            }
            frag.inside().items.push(Item::Text {
                x: left,
                y,
                width: tw.min(w),
                text: t.clone(),
                font: shown.clone(),
                color,
                baseline: shown_base,
                deco: Deco::NONE,
                look: None,
                link: Hit { link: b.link, node: b.node },
                source: None,
                before: Join::Break,
            });
        }
        // The composition's underline.
        if let Some((a, z)) = composed {
            for (i, (start, t)) in lines.iter().enumerate() {
                let end = start + t.chars().count();
                let (from, to) = (a.max(*start), z.min(end));
                if from < to {
                    let (x0, x1) = (xs[i][from - start], xs[i][to - start]);
                    let y = top + i as f32 * lh + base + (font.size * 0.12).max(1.0);
                    frag.inside().items.push(Item::Rect {
                        rect: Rect::new(left + x0, y.round(), x1 - x0, 1.0),
                        color: s.color,
                        radius: [0.0; 4],
                    });
                }
            }
        }
        if let Some((li, cx)) = caret_pos {
            let mut caret_color = s.text_look.caret.map_or(s.color, |c| s.resolve_color(c));
            if s.text_look.caret.is_none() {
                caret_color.a = caret_color.a.max(200);
            }
            frag.inside().items.push(Item::Rect {
                rect: Rect::new((left + cx).round(), top + li as f32 * lh, 1.0, lh),
                color: caret_color,
                radius: [0.0; 4],
            });
        }
        if field.is_some()
            && let Some(node) = b.node
        {
            let lines = if placeholder { vec![(0, String::new())] } else { lines };
            let field_lines = lines
                .iter()
                .enumerate()
                .map(|(i, (start, _))| FieldLine {
                    x: left,
                    y: top + i as f32 * lh,
                    height: lh,
                    start: *start,
                    xs: if placeholder { vec![0.0] } else { xs[i].clone() },
                })
                .collect();
            frag.inside().items.push(Item::Field(Box::new(TextField {
                node,
                rect: Rect::new(origin.0, origin.1, w, h),
                lines: field_lines,
                space: None,
            })));
        }
        // What the text would take without scrolling (a textarea's `scrollHeight`).
        let widest = xs.iter().filter_map(|x| x.last()).fold(0.0f32, |a, b| a.max(*b));
        frag.content = (origin.0 + widest, origin.1 + if multiline { lines_n as f32 * lh } else { h });
        frag.baseline = Some(if multiline { origin.1 + base } else { origin.1 + (h - lh) / 2.0 + base });
        overflow
    }
}

#[cfg(test)]
mod tests {
    use super::wrap_lines;

    #[test]
    fn lines_break_at_newlines_spaces_and_inside_long_words() {
        // Every character is 1 unit wide.
        let mut m = |t: &str| t.chars().count() as f32;
        let lines = wrap_lines("one two three\n\nabcdefghij", 8.0, &mut m);
        assert_eq!(
            lines,
            vec![(0, "one two ".to_string()), (8, "three".into()), (14, "".into()), (15, "abcdefgh".into()), (23, "ij".into())]
        );
    }
}
