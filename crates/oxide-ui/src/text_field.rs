//! Text fields of the browser's own pages and panels, of one line or several. What the user
//! types stays in the field ([`Field`]) until whoever draws it takes it over.

use std::time::Instant;

use oxide_gfx::{FontRole, Rect, TextStyle};

use crate::ui::{Align, CursorKind, EditKey, Id, Ui};

/// The most a field takes, in bytes.
const MAX_TEXT: usize = 256 << 10;
const MAX_UNDO: usize = 100;

/// A text being edited. Places in it are in bytes.
#[derive(Clone, Default)]
pub struct Field {
    pub text: String,
    caret: usize,
    /// The other end of what is selected.
    anchor: usize,
    /// How far it is scrolled, and whether the caret is to be brought into view.
    scroll: (f32, f32),
    follow: bool,
    /// A double click chose a word: the pointer that is still down doesn't change that.
    word: bool,
    /// What it was, with the caret: before each run of typing.
    undo: Vec<(String, usize)>,
    /// What kind of keys came last: those of a kind are undone together (0: each alone).
    run: u8,
    /// The caret is solid from here on, then it blinks.
    since: Option<Instant>,
    /// A password: it doesn't stay in memory.
    secret: bool,
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Field").field("secret", &self.secret).finish_non_exhaustive()
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        if self.secret {
            use zeroize::Zeroize;
            self.text.zeroize();
            self.undo.iter_mut().for_each(|u| u.0.zeroize());
        }
    }
}

/// The field with the keyboard, for the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Editing {
    pub id: Id,
    /// Where the caret is.
    pub caret: Rect,
    pub since: Instant,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    /// Shown while it is empty.
    pub hint: &'a str,
    pub mono: bool,
    /// More than one line: Enter starts another one.
    pub lines: bool,
    /// A password: nobody reads it over the user's shoulder, and it isn't copied.
    pub secret: bool,
    /// It is as secret, but the user wants to see it: what they copy leaves the clipboard again.
    pub seen: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// The text, if it has just changed.
    pub changed: Option<String>,
    /// The text, as the user leaves the field.
    pub left: Option<String>,
    /// Enter.
    pub entered: bool,
    /// Escape: it has its old text again.
    pub cancelled: bool,
    pub focused: bool,
}

fn before(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn after(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_before(s: &str, i: usize) -> usize {
    let t = s[..i].trim_end_matches(|c: char| !is_word(c));
    t.trim_end_matches(is_word).len()
}

fn word_after(s: &str, i: usize) -> usize {
    let t = s[i..].trim_start_matches(is_word);
    s.len() - t.trim_start_matches(|c: char| !is_word(c)).len()
}

fn line_start(s: &str, i: usize) -> usize {
    s[..i].rfind('\n').map_or(0, |j| j + 1)
}

fn line_end(s: &str, i: usize) -> usize {
    s[i..].find('\n').map_or(s.len(), |j| i + j)
}

const DOT: &str = "•";

fn dots(s: &str) -> String {
    DOT.repeat(s.chars().count())
}

impl Field {
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// Puts dots in place of the text, which it returns.
    fn cover(&mut self) -> String {
        let at = |i: usize| self.text[..i].chars().count() * DOT.len();
        (self.caret, self.anchor) = (at(self.caret), at(self.anchor));
        let covered = dots(&self.text);
        std::mem::replace(&mut self.text, covered)
    }

    fn uncover(&mut self, real: String) {
        let at = |i: usize| real.char_indices().nth(i / DOT.len()).map_or(real.len(), |(j, _)| j);
        (self.caret, self.anchor) = (at(self.caret), at(self.anchor));
        self.text = real;
    }

    fn new(text: &str, now: Instant) -> Self {
        let mut f = Self::default();
        (f.text, f.caret, f.anchor, f.follow, f.since) = (text.into(), text.len(), text.len(), true, Some(now));
        f
    }

    fn selected(&self) -> std::ops::Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn remember(&mut self, run: u8) {
        // (A secret isn't kept in all its versions.)
        if !self.secret && (run == 0 || run != self.run) {
            self.undo.push((self.text.clone(), self.caret));
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
        self.run = run;
    }

    fn replace(&mut self, range: std::ops::Range<usize>, with: &str) -> bool {
        if range.is_empty() && with.is_empty() || self.text.len() - range.len() + with.len() > MAX_TEXT {
            return false;
        }
        self.caret = range.start + with.len();
        self.anchor = self.caret;
        self.text.replace_range(range, with);
        true
    }

    /// Where the word at `i` starts and ends, without the space after it.
    fn word_at(&self, i: usize) -> (usize, usize) {
        let s = &self.text;
        let start = word_before(s, after(s, i));
        (start, s[start..].find(|c| !is_word(c)).map_or(s.len(), |n| (start + n).max(i)))
    }

    fn go(&mut self, to: usize, select: bool) {
        self.caret = to;
        if !select {
            self.anchor = to;
        }
        self.run = 0;
    }

    /// Does what a key says. Returns whether the text changed; text to copy goes to `copied`.
    pub fn key(&mut self, k: &EditKey, lines: bool, copied: &mut Option<String>) -> bool {
        use EditKey as K;
        let sel = self.selected();
        let s = &self.text;
        self.follow = true;
        match k {
            K::Insert(t) => {
                let t: String = if lines {
                    t.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || !c.is_control()).collect()
                } else {
                    t.trim_matches(['\r', '\n']).chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
                };
                self.remember(u8::from(t.chars().count() == 1 && t != " "));
                return self.replace(sel, &t);
            }
            K::Backspace { .. } | K::Delete { .. } if !sel.is_empty() => {
                self.remember(0);
                return self.replace(sel, "");
            }
            K::Backspace { word } => {
                let from = if *word { word_before(s, self.caret) } else { before(s, self.caret) };
                self.remember(if *word { 0 } else { 2 });
                return self.replace(from..self.caret, "");
            }
            K::Delete { word } => {
                let to = if *word { word_after(s, self.caret) } else { after(s, self.caret) };
                self.remember(if *word { 0 } else { 2 });
                return self.replace(self.caret..to, "");
            }
            K::Left { word, select } => {
                let to = match (sel.is_empty() || *select, word) {
                    (false, _) => sel.start,
                    (_, true) => word_before(s, self.caret),
                    (_, false) => before(s, self.caret),
                };
                self.go(to, *select);
            }
            K::Right { word, select } => {
                let to = match (sel.is_empty() || *select, word) {
                    (false, _) => sel.end,
                    (_, true) => word_after(s, self.caret),
                    (_, false) => after(s, self.caret),
                };
                self.go(to, *select);
            }
            K::Up { select } | K::Down { select } => {
                let start = line_start(s, self.caret);
                let column = s[start..self.caret].chars().count();
                let line = match k {
                    K::Up { .. } if start == 0 => return self.key(&K::Home { all: true, select: *select }, lines, copied),
                    K::Up { .. } => line_start(s, start - 1),
                    _ => match line_end(s, self.caret) {
                        end if end == s.len() => return self.key(&K::End { all: true, select: *select }, lines, copied),
                        end => end + 1,
                    },
                };
                let to = s[line..line_end(s, line)].char_indices().nth(column).map_or(line_end(s, line), |(i, _)| line + i);
                self.go(to, *select);
            }
            K::Home { all, select } => self.go(if *all { 0 } else { line_start(s, self.caret) }, *select),
            K::End { all, select } => self.go(if *all { s.len() } else { line_end(s, self.caret) }, *select),
            K::PageUp | K::PageDown => {
                let step = if *k == K::PageUp { K::Up { select: false } } else { K::Down { select: false } };
                for _ in 0..8 {
                    self.key(&step, lines, copied);
                }
            }
            K::SelectAll => (self.anchor, self.caret) = (0, self.text.len()),
            K::Copy | K::Cut => {
                if !sel.is_empty() {
                    *copied = Some(s[sel.clone()].to_string());
                    if *k == K::Cut {
                        self.remember(0);
                        return self.replace(sel, "");
                    }
                }
            }
            K::Undo => {
                if let Some((text, caret)) = self.undo.pop() {
                    (self.text, self.caret, self.anchor, self.run) = (text, caret, caret, 0);
                    return true;
                }
            }
            K::Enter { ctrl } if lines && !ctrl => {
                self.remember(0);
                return self.replace(sel, "\n");
            }
            K::Enter { .. } | K::Escape => {}
        }
        false
    }

    /// The place in the text at (`x`, `y`) from its corner.
    fn place(&self, ui: &mut Ui, style: &TextStyle, x: f32, y: f32) -> usize {
        let n = (y / style.line_height).max(0.0) as usize;
        let mut start = 0;
        for _ in 0..n {
            match self.text[start..].find('\n') {
                Some(j) => start += j + 1,
                None => break,
            }
        }
        let line = &self.text[start..line_end(&self.text, start)];
        let mut best = (0, x.abs());
        for (i, c) in line.char_indices() {
            let end = i + c.len_utf8();
            let d = (ui.text.measure_width(style, &line[..end]).width - x).abs();
            if d > best.1 {
                break;
            }
            best = (end, d);
        }
        start + best.0
    }
}

/// A text field that shows `value` until the user edits it.
pub fn text_field(ui: &mut Ui, key: Id, r: Rect, value: &str, o: Options<'_>) -> Outcome {
    let tk = ui.theme.tokens;
    let p = *ui.theme.p();
    let mut out = Outcome::default();
    let resp = ui.interact(key, r, true);
    if resp.hovered {
        ui.cursor = CursorKind::Text;
    }
    let mut style = tk.type_.body;
    if o.mono {
        style = TextStyle { role: FontRole::Mono, size: tk.type_.url.size, ..style };
    }
    if resp.press_started && ui.state.focus != Some(key) {
        (ui.state.focus, ui.state.focus_visible) = (Some(key), false);
    }
    // (A click elsewhere takes the focus at the end of this frame.)
    let focused = ui.state.focus == Some(key);
    let mut field = ui.state.fields.remove(&key);
    if !focused && let Some(mut f) = field.take() {
        // (A secret stays only with whoever has taken it over.)
        out.left = (!f.secret).then(|| std::mem::take(&mut f.text));
        ui.wants_redraw = true;
    }
    if focused {
        ui.state.focus_rect = Some(r);
        let f = field.get_or_insert_with(|| {
            let mut f = Field::new(value, ui.now);
            f.secret = o.secret || o.seen;
            // The keyboard's way to it: what is typed takes the old text's place.
            if ui.state.focus_visible && !o.lines {
                f.anchor = 0;
            }
            f
        });
        let mut changed = false;
        for k in std::mem::take(&mut ui.input.keys) {
            f.since = Some(ui.now);
            match &k {
                EditKey::Escape => {
                    out.cancelled = true;
                    break;
                }
                EditKey::Enter { ctrl } if !o.lines || *ctrl => out.entered = true,
                EditKey::Copy | EditKey::Cut if o.secret => {}
                k if o.seen => changed |= f.key(k, o.lines, &mut ui.state.copied_secret),
                k => changed |= f.key(k, o.lines, &mut ui.state.copied),
            }
        }
        if out.cancelled {
            ui.state.focus = None;
            ui.wants_redraw = true;
            field = None;
        } else if changed {
            out.changed = Some(f.text.clone());
        }
    }
    out.focused = focused && !out.cancelled;

    let fill = ui.theme.interactive_fill(p.bg_surface, resp.hover_t * 0.5, 0.0);
    ui.panel(r, fill, tk.radius.md, if out.focused { p.accent } else { p.border_strong });
    if out.focused && ui.state.focus_visible {
        ui.focus_ring(r, tk.radius.md);
    }
    let pad = tk.space.s3;
    let inner = if o.lines { r.inset_xy(pad, tk.space.s2) } else { r.inset_xy(pad, ((r.h - style.line_height) * 0.5).floor()) };
    // (From here on it is dots, and changes no more. The places in it move with them.)
    let real = field.as_mut().filter(|_| o.secret).map(Field::cover);
    let shown = match &field {
        Some(f) => f.text.clone(),
        None if o.secret => dots(value),
        None => value.to_string(),
    };
    if shown.is_empty() && ui.state.preedit.is_empty() || shown.is_empty() && !out.focused {
        ui.label(&style, o.hint, Rect::new(inner.x, inner.y, inner.w, style.line_height), p.text_tertiary, Align::Start, Some(fill));
    }
    let preedit = if out.focused { ui.state.preedit.clone() } else { String::new() };
    let preedit = if o.secret { dots(&preedit) } else { preedit };
    let prev = ui.push_clip(Rect::new(inner.x - 2.0, inner.y, inner.w + 4.0, inner.h));
    let mut scroll = (0.0, 0.0);
    if let Some(f) = &mut field {
        let line = line_start(&f.text, f.caret);
        let caret_x = ui.text.measure_width(&style, &f.text[line..f.caret]).width + ui.text.measure_width(&style, &preedit).width;
        let caret_y = f.text[..line].matches('\n').count() as f32 * style.line_height;
        let total = (f.text.matches('\n').count() + 1) as f32 * style.line_height;
        if resp.hovered && o.lines && ui.input.scroll != 0.0 {
            f.scroll.1 += std::mem::take(&mut ui.input.scroll);
        }
        if std::mem::take(&mut f.follow) || !preedit.is_empty() {
            // (A field can be smaller than its caret.)
            f.scroll.0 = f.scroll.0.max(caret_x - inner.w + 2.0).min(caret_x).max(0.0);
            f.scroll.1 = f.scroll.1.max(caret_y + style.line_height - inner.h).min(caret_y).max(0.0);
        }
        f.scroll.1 = f.scroll.1.clamp(0.0, (total - inner.h).max(0.0));
        scroll = f.scroll;
        // The pointer puts the caret, and selects.
        let held = ui.state.active == Some(key) && ui.input.down;
        if (resp.press_started || held && ui.input.mouse_moved && !f.word)
            && let Some(m) = ui.input.mouse
        {
            let at = f.place(ui, &style, m.x - inner.x + scroll.0, m.y - inner.y + scroll.1);
            f.go(at, !resp.press_started || ui.input.shift);
            f.word = resp.press_started && ui.input.double_click;
            if f.word {
                (f.anchor, f.caret) = if o.secret { (0, f.text.len()) } else { f.word_at(at) };
            }
            f.since = Some(ui.now);
            // (A drag past the edge scrolls.)
            f.follow = held;
        }
        let sel = f.selected();
        if !sel.is_empty() {
            let mut at = 0;
            for (n, l) in f.text.split('\n').enumerate() {
                let (a, b) = (sel.start.max(at), sel.end.min(at + l.len()));
                let y = inner.y - scroll.1 + n as f32 * style.line_height;
                let seen = y + style.line_height >= inner.y && y <= inner.bottom();
                if seen && a <= b && sel.start <= at + l.len() && sel.end >= at {
                    let x0 = ui.text.measure_width(&style, &l[..a - at]).width;
                    let x1 = ui.text.measure_width(&style, &l[..b - at]).width + if sel.end > at + l.len() { 4.0 } else { 0.0 };
                    ui.fill(Rect::new(inner.x - scroll.0 + x0, y, x1 - x0, style.line_height), p.accent.fade(0.3), 0.0);
                }
                at += l.len() + 1;
            }
        }
    }
    let caret_line = field.as_ref().map(|f| f.text[..f.caret].matches('\n').count());
    for (n, l) in shown.split('\n').enumerate() {
        let y = inner.y - scroll.1 + n as f32 * style.line_height;
        if y + style.line_height < inner.y || y > inner.bottom() {
            continue;
        }
        let x = inner.x - scroll.0;
        match &field {
            Some(f) if caret_line == Some(n) && !preedit.is_empty() => {
                let at = f.caret - line_start(&f.text, f.caret);
                let w = ui.measure(&style, &l[..at]).width;
                ui.text_at(&style, &format!("{}{preedit}{}", &l[..at], &l[at..]), x, y, p.text_primary);
                let pw = ui.measure(&style, &preedit).width;
                ui.fill(Rect::new(x + w, y + style.line_height - 2.0, pw, 1.0), p.text_primary, 0.0);
            }
            _ => drop(ui.text_at(&style, l, x, y, p.text_primary)),
        }
    }
    if let (Some(f), true) = (&field, out.focused) {
        let line = line_start(&f.text, f.caret);
        let x = ui.measure(&style, &f.text[line..f.caret]).width + ui.measure(&style, &preedit).width;
        let y = inner.y - scroll.1 + caret_line.unwrap_or(0) as f32 * style.line_height;
        let caret = Rect::new((inner.x - scroll.0 + x).round(), y + 1.0, 1.5, style.line_height - 2.0);
        let since = f.since.unwrap_or(ui.now);
        let half = tk.motion.caret_blink;
        let elapsed = ui.now.saturating_duration_since(since).as_secs_f32();
        if !half.is_finite() || ((elapsed / half) as u32).is_multiple_of(2) {
            ui.fill(caret, p.text_primary, 0.0);
        }
        ui.state.editing = Some(Editing { id: key, caret, since });
    }
    ui.restore_clip(prev);
    if let Some(mut f) = field {
        if let Some(real) = real {
            f.uncover(real);
        }
        ui.state.fields.insert(key, f);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ui::Input;

    fn press(f: &mut Field, keys: &[EditKey]) -> Option<String> {
        let mut copied = None;
        for k in keys {
            f.key(k, true, &mut copied);
        }
        copied
    }

    #[test]
    fn dots_have_the_same_places() {
        let mut f = Field::new("pässwörd", Instant::now());
        (f.caret, f.anchor) = (3, 1);
        let real = f.cover();
        assert_eq!((f.text.as_str(), f.caret, f.anchor), ("••••••••", 6, 3));
        f.caret = f.text.len();
        f.uncover(real);
        assert_eq!((f.text.as_str(), f.caret, f.anchor), ("pässwörd", f.text.len(), 1));
    }

    #[test]
    fn a_double_click_selects_the_word() {
        let (key, r) = (crate::ui::id("field"), Rect::new(0.0, 0.0, 300.0, 32.0));
        let mut state = crate::ui::UiState::default();
        let (mut text, mut clicks) = (oxide_gfx::TextSystem::new(), crate::ui::DoubleClick::default());
        let start = Instant::now();
        let mut frame = |x: f32, input: Input| {
            let input = Input { mouse: Some(oxide_gfx::Point { x, y: 16.0 }), mouse_moved: true, ..input };
            let mut scene = oxide_gfx::Scene::default();
            let theme = crate::tokens::Theme::new(crate::tokens::ThemeMode::Dark);
            let mut ui = Ui::new(&mut scene, &mut text, theme, &input, &mut state, start);
            text_field(&mut ui, key, r, "one two three", Options::default());
            ui.finish();
            state.editing.is_some().then(|| state.fields.get(&key).map(|f| f.text[f.selected()].to_string())).flatten()
        };
        frame(50.0, Input::default());
        let mut press = |ms: u64, x: f32| {
            let double = clicks.press(start + Duration::from_millis(ms), Some(oxide_gfx::Point { x, y: 16.0 })) == 2;
            frame(x, Input { down: true, pressed: true, double_click: double, ..Input::default() });
            // The hand trembles.
            let is = frame(x + 1.0, Input { down: true, ..Input::default() });
            frame(x + 1.0, Input { released: true, ..Input::default() });
            is.unwrap_or_default()
        };
        assert_ne!(press(0, 50.0), "two");
        assert_eq!(press(200, 51.0), "two");
        assert_ne!(press(300, 51.0), "two", "a third press begins anew");
        assert_ne!(press(900, 51.0), "two", "too late");
        assert_ne!(press(1000, 60.0), "two", "too far");
    }

    #[test]
    fn a_secret_goes_with_its_field() {
        let (key, r) = (crate::ui::id("field"), Rect::new(0.0, 0.0, 300.0, 32.0));
        let mut state = crate::ui::UiState { focus: Some(key), ..Default::default() };
        let mut text = oxide_gfx::TextSystem::new();
        let mut frame = |drawn: bool, keys: Vec<EditKey>, state: &mut crate::ui::UiState| {
            let input = Input { keys, ..Input::default() };
            let mut scene = oxide_gfx::Scene::default();
            let theme = crate::tokens::Theme::new(crate::tokens::ThemeMode::Dark);
            let mut ui = Ui::new(&mut scene, &mut text, theme, &input, state, Instant::now());
            let o = Options { seen: true, ..Options::default() };
            let changed = drawn.then(|| text_field(&mut ui, key, r, "", o).changed).flatten();
            ui.finish();
            changed
        };
        let keys = vec![EditKey::Insert("sesame".into()), EditKey::SelectAll, EditKey::Copy];
        assert_eq!(frame(true, keys, &mut state).as_deref(), Some("sesame"));
        assert_eq!((state.copied.take(), state.copied_secret.take().as_deref()), (None, Some("sesame")));
        assert!(!format!("{state:?}").contains("sesame") && state.fields[&key].undo.is_empty());
        frame(false, Vec::new(), &mut state);
        assert!(state.fields.is_empty());
    }

    #[test]
    fn a_text_is_edited() {
        use EditKey::*;
        let mut f = Field::new("naïve über-test", Instant::now());
        press(&mut f, &[Left { word: true, select: false }, Backspace { word: false }, Backspace { word: false }]);
        assert_eq!(f.text, "naïve übetest");
        press(&mut f, &[Home { all: false, select: false }, Right { word: false, select: false }, Delete { word: true }]);
        assert_eq!(f.text, "nübetest");
        press(&mut f, &[Insert("x".into()), Insert("y".into()), Undo]);
        assert_eq!(f.text, "nübetest", "a run of typing is undone at once");
        press(&mut f, &[SelectAll, Insert("a\r\nbcd\u{7}\ne".into())]);
        assert_eq!(f.text, "a\nbcd\ne");
        press(&mut f, &[Up { select: false }, End { all: false, select: false }, Up { select: false }]);
        assert_eq!(f.caret, 1, "a shorter line ends sooner");
        let cut = press(&mut f, &[Home { all: true, select: false }, Down { select: true }, Cut]);
        assert_eq!((cut.as_deref(), f.text.as_str()), (Some("a\n"), "bcd\ne"));
        press(&mut f, &[End { all: true, select: false }, Enter { ctrl: false }]);
        assert_eq!(f.text, "bcd\ne\n");
        let mut one = Field::new("", Instant::now());
        one.key(&Insert("a\nb\n".into()), false, &mut None);
        assert_eq!(one.text, "a b", "one line stays one");
        assert!(!one.key(&Insert("x".repeat(MAX_TEXT)), false, &mut None));
    }
}
