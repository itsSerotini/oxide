//! User input: pointer, focus and keyboard. The runtime updates element state
//! (`:hover`, `:active`, `:focus`), dispatches DOM events through the prelude, and runs
//! default actions (text editing, focus traversal, activation) when nobody cancels them.

use oxide_html::{Document, FormState, NodeId, form};

use crate::Runtime;
use crate::engine::Value;
use crate::natives::{self, with};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// A key event as the UI saw it, in DOM terms.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyInput {
    /// `KeyboardEvent.key`: `"a"`, `"Enter"`, `"ArrowLeft"`…
    pub key: String,
    /// `KeyboardEvent.code`: `"KeyA"`, `"Enter"`…
    pub code: String,
    /// The text this key produces, if any (layout- and modifier-aware).
    pub text: Option<String>,
    pub mods: Modifiers,
    pub repeat: bool,
}

impl KeyInput {
    /// Text to insert into a field: printable, and not a shortcut (AltGr, reported as
    /// Ctrl+Alt on Windows, still types).
    fn insertable(&self) -> Option<&str> {
        let t = self.text.as_deref()?;
        let shortcut = (self.mods.ctrl && !self.mods.alt) || self.mods.meta;
        (!t.is_empty() && !shortcut && !t.chars().any(char::is_control)).then_some(t)
    }
}

fn id(n: Option<NodeId>) -> Value {
    n.map(|n| n.0).into()
}

fn tag_and_type(doc: &Document, n: NodeId) -> (String, String) {
    doc.element(n).map_or_else(Default::default, |e| {
        (e.name.to_string(), e.attr("type").unwrap_or(if &*e.name == "button" { "submit" } else { "text" }).to_ascii_lowercase())
    })
}

/// Start of the word before `i` (for Ctrl+Backspace / Ctrl+Left).
fn word_start(chars: &[char], mut i: usize) -> usize {
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// End of the word after `i` (for Ctrl+Delete / Ctrl+Right).
fn word_end(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    while i < chars.len() && !chars[i].is_whitespace() {
        i += 1;
    }
    i
}

/// Caret movement in a multi-line value: `Home`/`End` go to the ends of the caret's
/// line, `ArrowUp`/`ArrowDown` to the same column of the line above or below. These are the
/// text's own lines, for when the browser hasn't said where the field wraps them.
fn line_move(chars: &[char], c: usize, key: &str) -> usize {
    let line_start = |i: usize| chars[..i].iter().rposition(|&ch| ch == '\n').map_or(0, |p| p + 1);
    let line_end = |i: usize| chars[i..].iter().position(|&ch| ch == '\n').map_or(chars.len(), |p| i + p);
    let start = line_start(c);
    let col = c - start;
    match key {
        "Home" => start,
        "End" => line_end(c),
        "ArrowUp" if start == 0 => 0,
        "ArrowUp" => {
            let prev = line_start(start - 1);
            (prev + col).min(start - 1)
        }
        _ => {
            let end = line_end(c);
            if end == chars.len() {
                return chars.len();
            }
            let next_end = line_end(end + 1);
            (end + 1 + col).min(next_end)
        }
    }
}

/// A line of a text field as it is shown: the character it begins with, and where the
/// boundaries between its characters are (px).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldRow {
    pub start: usize,
    pub xs: Vec<f32>,
}

/// Caret movement among the lines a field is shown with. `goal`: where the caret was before
/// it came through shorter lines. Returns the character, and the goal for the next step;
/// nothing if the lines aren't those of the text.
fn row_move(rows: &[FieldRow], len: usize, c: usize, key: &str, goal: Option<f32>) -> Option<(usize, f32)> {
    // (They come from the browser, whose copy of the page may be older.)
    if rows.iter().any(|r| r.start + r.xs.len().saturating_sub(1) > len) {
        return None;
    }
    let i = rows.iter().rposition(|r| r.start <= c)?;
    let last = |i: usize| {
        let r: &FieldRow = &rows[i];
        let end = r.start + r.xs.len().saturating_sub(1);
        // The place after a line that goes on is the next one's first.
        rows.get(i + 1).map_or(end, |n| end.min(n.start.saturating_sub(1))).max(r.start)
    };
    let row = &rows[i];
    let x = goal.or_else(|| row.xs.get(c - row.start).copied())?;
    let to = match key {
        // From there on, up and down go straight.
        "Home" => return Some((row.start, *row.xs.first()?)),
        "End" => return Some((last(i), *row.xs.get(last(i) - row.start)?)),
        "ArrowUp" if i == 0 => return (row.start == 0).then_some((0, x)),
        "ArrowUp" => i - 1,
        _ if i + 1 == rows.len() => return (last(i) == len).then_some((len, x)),
        _ => i + 1,
    };
    let r = &rows[to];
    let near = r.xs.iter().enumerate().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(0, |(k, _)| k);
    Some(((r.start + near).min(last(to)).min(len), x))
}

impl Runtime {
    /// The lines around the caret of a text field as they are shown, for the key that comes
    /// next.
    pub fn set_rows(&mut self, node: NodeId, rows: Vec<FieldRow>) {
        with(|st| st.rows = Some((node, rows)));
    }

    /// Calls a prelude entry point and returns its result.
    pub(crate) fn call_value(&mut self, name: &str, args: &[Value]) -> Value {
        let out = self.engine.call(name, args).unwrap_or_else(|e| {
            natives::with(|st| st.console.push((crate::LogLevel::Error, format!("Uncaught {e}"))));
            Value::Undefined
        });
        self.run_jobs();
        out
    }

    /// The pointer moved onto `node` (`None`: off the page). Updates `:hover` and fires
    /// `mouseover`/`mouseout`/`mouseenter`/`mouseleave` when the element changes.
    pub fn pointer_move(&mut self, node: Option<NodeId>) {
        let old = with(|st| st.estate.hover);
        if old == node {
            return;
        }
        with(|st| {
            st.estate.hover = node;
            st.interaction_dirty = true;
        });
        self.call_value("__oxide_hover", &[id(old), id(node)]);
    }

    /// The pointer moved to `(x, y)` (viewport CSS px): `pointermove` and `mousemove` at the
    /// element under it, and the position mouse events report from now on.
    pub fn pointer_pos(&mut self, x: f32, y: f32) {
        let hover = with(|st| st.estate.hover);
        self.call_value("__oxide_mousemove", &[id(hover), Value::from(x), Value::from(y)]);
    }

    /// A button was pressed over `node`. The primary button sets `:active` and moves
    /// focus to the nearest focusable ancestor (or clears it) unless `mousedown` is
    /// cancelled.
    pub fn pointer_down(&mut self, node: Option<NodeId>, button: u16) {
        with(|st| st.user_acted(false));
        if button == 0 {
            with(|st| {
                st.estate.active = node;
                st.interaction_dirty = true;
            });
        }
        let proceed = self.call_value("__oxide_pointer", &[Value::from("down"), id(node), Value::from(button)]).truthy();
        if proceed && button == 0 {
            let target =
                with(|st| node.and_then(|n| std::iter::once(n).chain(st.doc.ancestors(n)).find(|&a| form::is_focusable(&st.doc, a))));
            // Clicking the focused field keeps its caret.
            if target.is_none() || target != with(|st| st.form.focus) {
                self.focus(target, false);
            }
        }
    }

    pub fn pointer_up(&mut self, node: Option<NodeId>, button: u16) {
        if button == 0 {
            with(|st| {
                st.estate.active = None;
                st.interaction_dirty = true;
            });
        }
        self.call_value("__oxide_pointer", &[Value::from("up"), id(node), Value::from(button)]);
    }

    /// The wheel turned over `node`: `wheel` events, which can only be cancelled if the
    /// browser waits for the answer (`cancelable`). Whether it may scroll.
    pub fn wheel(&mut self, node: Option<NodeId>, (dx, dy): (f32, f32), m: Modifiers, cancelable: bool) -> bool {
        let mods = [m.shift, m.ctrl, m.alt, m.meta].map(Value::from);
        let mut args = vec![id(node), Value::from(dx), Value::from(dy), Value::from(cancelable)];
        args.extend(mods);
        self.call_value("__oxide_wheel", &args).truthy()
    }

    /// A click (press and release on the same element): `click` plus its default action.
    pub fn click(&mut self, node: NodeId) {
        with(|st| st.user_acted(false));
        self.call_value("__oxide_click", &[id(Some(node))]);
    }

    /// Moves focus with `blur`/`focus` events. `visible` marks keyboard focus
    /// (`:focus-visible`).
    pub fn focus(&mut self, node: Option<NodeId>, visible: bool) {
        self.call_value("__oxide_focus", &[id(node), Value::from(visible)]);
    }

    /// Tab / Shift+Tab: the next focusable element in tree order, wrapping around.
    pub fn focus_next(&mut self, reverse: bool) {
        let next = with(|st| {
            let doc = &st.doc;
            // Tab stays in the modal dialog in front.
            let shown = |&d: &NodeId| doc.is_connected(d) && doc.element(d).is_some_and(|e| e.attr("open").is_some());
            let top = st.estate.modals.iter().rev().flatten().copied().find(shown).unwrap_or(Document::ROOT);
            let all: Vec<NodeId> = doc
                .descendants(top)
                .filter(|&n| {
                    form::is_focusable(doc, n)
                        && !doc
                            .element(n)
                            .and_then(|e| e.attr("tabindex"))
                            .and_then(|t| t.trim().parse::<i32>().ok())
                            .is_some_and(|t| t < 0)
                })
                .collect();
            if all.is_empty() {
                return None;
            }
            let pos = st.form.focus.and_then(|f| all.iter().position(|&n| n == f));
            Some(match (pos, reverse) {
                (None, false) => all[0],
                (None, true) => all[all.len() - 1],
                (Some(i), false) => all[(i + 1) % all.len()],
                (Some(i), true) => all[(i + all.len() - 1) % all.len()],
            })
        });
        if next.is_some() {
            self.focus(next, true);
        }
    }

    fn dispatch_key(&mut self, kind: &str, k: &KeyInput) -> bool {
        let target = with(|st| st.form.focus.filter(|&f| st.doc.is_connected(f)).or_else(|| st.doc.find_element("body")));
        let m = k.mods;
        self.call_value(
            "__oxide_key",
            &[
                Value::from(kind),
                id(target),
                Value::from(&k.key),
                Value::from(&k.code),
                Value::from(m.shift),
                Value::from(m.ctrl),
                Value::from(m.alt),
                Value::from(m.meta),
                Value::from(k.repeat),
            ],
        )
        .truthy()
    }

    /// A key was pressed: `keydown`, then (unless cancelled) the default action —
    /// editing the focused field, Tab navigation, or activating a focused control.
    pub fn key_down(&mut self, k: &KeyInput) {
        with(|st| st.user_acted(false));
        if !self.dispatch_key("keydown", k) {
            return;
        }
        if k.key == "Tab" && !k.mods.ctrl && !k.mods.alt && !k.mods.meta {
            self.focus_next(k.mods.shift);
            return;
        }
        let focus = with(|st| st.form.focus.filter(|&f| st.doc.is_connected(f)));
        if let Some(f) = focus.filter(|&f| with(|st| form::has_own_keys(&st.doc, f))) {
            let m = k.mods;
            let args =
                [id(Some(f)), Value::from(&k.key), Value::from(m.shift), Value::from(m.ctrl), Value::from(m.alt), Value::from(m.meta)];
            if self.call_value("__oxide_controlKey", &args).truthy() {
                return;
            }
        }
        if let Some(f) = focus.filter(|&f| with(|st| form::is_text_field(&st.doc, f))) {
            self.edit(f, k);
            return;
        }
        if k.insertable().is_some() && !self.dispatch_key("keypress", k) {
            return;
        }
        let Some(f) = focus else {
            self.scroll_key(k);
            return;
        };
        let (tag, ty) = with(|st| tag_and_type(&st.doc, f));
        if tag == "select" && with(|st| form::list_rows(&st.doc, f)).is_none() {
            match k.key.as_str() {
                "ArrowDown" | "ArrowUp" if k.mods.alt => with(|st| st.requests.push(crate::HostRequest::OpenPicker(f))),
                "ArrowDown" => self.call_global("__oxide_selectStep", &[id(Some(f)), Value::from(1)]),
                "ArrowUp" => self.call_global("__oxide_selectStep", &[id(Some(f)), Value::from(-1)]),
                " " | "Enter" | "F4" => with(|st| st.requests.push(crate::HostRequest::OpenPicker(f))),
                _ => {}
            }
            return;
        }
        let activates = match k.key.as_str() {
            "Enter" => {
                tag == "a"
                    || tag == "area"
                    || tag == "summary"
                    || (tag == "button")
                    || (tag == "input" && matches!(ty.as_str(), "submit" | "button" | "reset" | "image"))
            }
            " " => {
                tag == "button"
                    || tag == "summary"
                    || (tag == "input" && matches!(ty.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset"))
            }
            _ => false,
        };
        if activates {
            self.click(f);
        } else {
            self.scroll_key(k);
        }
    }

    /// Keyboard scrolling (the default action of an uncancelled key outside text fields):
    /// arrows by a line, Page Up/Down and Space by most of a screen, Home/End to the ends.
    /// The browser does the scrolling; the page learns the position as usual.
    fn scroll_key(&mut self, k: &KeyInput) {
        if k.mods.ctrl || k.mods.alt || k.mods.meta {
            return;
        }
        with(|st| {
            let page = st.viewport.1 * 0.875;
            let dy = match k.key.as_str() {
                "ArrowDown" => 40.0,
                "ArrowUp" => -40.0,
                "PageDown" => page,
                "PageUp" => -page,
                " " if k.mods.shift => -page,
                " " => page,
                "Home" => f32::NEG_INFINITY,
                "End" => f32::INFINITY,
                _ => return,
            };
            let max = (st.laid.page.1 - st.viewport.1).max(0.0);
            let (x, y) = st.scroll;
            let to = (y + dy).clamp(0.0, max);
            if (to - y).abs() < 0.5 {
                return;
            }
            st.scroll = (x, to);
            st.moved();
            st.requests.retain(|r| !matches!(r, crate::HostRequest::Scroll { .. }));
            st.requests.push(crate::HostRequest::Scroll { x, y: to, smooth: false });
        });
    }

    pub fn key_up(&mut self, k: &KeyInput) {
        self.dispatch_key("keyup", k);
    }

    /// Inserts text at the caret of the focused field (typing, IME), replacing the
    /// selection.
    pub fn insert_text(&mut self, text: &str) {
        self.insert_as(text, "insertText");
    }

    /// Clipboard text pasted into the page: a cancelable `paste` event at the focused
    /// element, then (unless cancelled) the text goes into the focused field. Single-line
    /// fields drop line breaks.
    pub fn paste(&mut self, text: &str) {
        let focus = with(|st| st.form.focus.filter(|&f| st.doc.is_connected(f)));
        let out = self.call_value("__oxide_clipboard", &[Value::from("paste"), id(focus), Value::from(text)]);
        if matches!(out, Value::Null | Value::Undefined) {
            return;
        }
        let Some(f) = focus.filter(|&f| with(|st| form::is_text_field(&st.doc, f))) else { return };
        let textarea = with(|st| st.doc.element(f).is_some_and(|e| &*e.name == "textarea"));
        let text = if textarea { text.replace("\r\n", "\n").replace('\r', "\n") } else { text.replace(['\r', '\n'], "") };
        self.insert_as(&text, "insertFromPaste");
    }

    fn insert_as(&mut self, text: &str, kind: &'static str) {
        let Some(f) = with(|st| st.form.focus.filter(|&f| form::is_text_field(&st.doc, f))) else { return };
        let sel = with(|st| st.form.selection_in(f));
        self.apply_edit(f, |chars, caret| {
            let ins: Vec<char> = text.chars().collect();
            let (a, b) = sel.map_or((caret, caret), |(a, b)| (a.min(chars.len()), b.min(chars.len())));
            chars.splice(a..b, ins.iter().copied());
            Some((kind, Some(text.to_string()), a + ins.len()))
        });
    }

    /// The input method's composition changed (`None`: it ended without committing).
    /// The text shows at the caret of the focused field; `compositionstart` /
    /// `compositionupdate` fire on the way.
    pub fn set_composition(&mut self, text: Option<String>) {
        let Some(f) = with(|st| st.form.focus.filter(|&f| form::is_text_field(&st.doc, f))) else { return };
        let text = text.filter(|t| !t.is_empty());
        let old = with(|st| std::mem::replace(&mut st.form.preedit, text.clone()));
        with(|st| st.interaction_dirty = true);
        match (old.is_some(), &text) {
            (false, Some(t)) => {
                self.call_global("__oxide_composition", &[Value::from("compositionstart"), id(Some(f)), Value::from("")]);
                self.call_global("__oxide_composition", &[Value::from("compositionupdate"), id(Some(f)), Value::from(t)]);
            }
            (true, Some(t)) => self.call_global("__oxide_composition", &[Value::from("compositionupdate"), id(Some(f)), Value::from(t)]),
            (true, None) => self.call_global("__oxide_composition", &[Value::from("compositionend"), id(Some(f)), Value::from("")]),
            (false, None) => {}
        }
    }

    /// Text committed by an input method (or another text source): ends a composition
    /// in progress (`compositionend`), then inserts the text.
    pub fn commit_text(&mut self, text: &str) {
        let composing = with(|st| st.form.preedit.take().is_some());
        if composing {
            with(|st| st.interaction_dirty = true);
            let f = with(|st| st.form.focus);
            self.call_global("__oxide_composition", &[Value::from("compositionend"), id(f), Value::from(text)]);
        }
        self.insert_text(text);
    }

    /// The user picked option `index` (among all its `<option>`s) of a `<select>`.
    pub fn select_option(&mut self, node: NodeId, index: usize) {
        self.call_global("__oxide_selectOption", &[id(Some(node)), Value::from(index)]);
    }

    /// Puts the caret in the focused text field `node` (a click there). With `extend`
    /// (Shift+click, dragging), the selection runs from where it started to `caret`.
    pub fn set_caret(&mut self, node: NodeId, caret: usize, extend: bool) {
        with(|st| {
            if st.form.focus != Some(node) || !form::is_text_field(&st.doc, node) {
                return;
            }
            let len = st.value(node).chars().count();
            let caret = caret.min(len);
            let old = st.form.caret.min(len);
            st.form.anchor = if extend { Some(st.form.anchor.unwrap_or(old)) } else { None };
            st.form.caret = caret;
            if st.form.anchor == Some(caret) {
                st.form.anchor = None;
            }
            st.interaction_dirty = true;
        });
    }

    /// The user has selected this much of the page's text (`None`: nothing is any more).
    pub fn text_selected(&mut self, ends: Option<crate::Ends>) {
        let ends = with(|st| ends.and_then(|(a, b)| Some((st.units_at(a)?, st.units_at(b)?))));
        let args: Vec<Value> = match ends {
            Some((a, b)) => [a.0.0, a.1, b.0.0, b.1].map(Value::from).into(),
            None => vec![Value::Null],
        };
        // (`false`: the page wouldn't have it.)
        if self.call_value("__oxide_select", &args).truthy() {
            with(|st| st.selection_is_known());
        }
    }

    /// The selected text of the focused field (never a password's).
    fn selected_text(&self, f: NodeId) -> Option<String> {
        with(|st| {
            let (a, b) = st.form.selection_in(f)?;
            if form::is_password(&st.doc, f) {
                return None;
            }
            Some(st.value(f).chars().skip(a).take(b - a).collect())
        })
    }

    /// Ctrl+C / Ctrl+X in a field: `copy`/`cut` events, then the clipboard request (and
    /// for cut, deleting the selection).
    fn copy_selection(&mut self, f: NodeId, cut: bool) {
        let Some(text) = self.selected_text(f) else { return };
        let out = self.call_value("__oxide_clipboard", &[Value::from(if cut { "cut" } else { "copy" }), id(Some(f)), Value::from(&text)]);
        let Value::Str(data) = out else { return };
        with(|st| st.requests.push(crate::HostRequest::Copy(data)));
        if cut {
            self.delete_selection(f, "deleteByCut");
        }
    }

    /// Deletes the focused field's selection. Returns whether there was one.
    fn delete_selection(&mut self, f: NodeId, kind: &'static str) -> bool {
        let Some((a, b)) = with(|st| st.form.selection_in(f)) else { return false };
        self.apply_edit(f, |chars, _| {
            chars.drain(a.min(chars.len())..b.min(chars.len()));
            Some((kind, None, a))
        });
        true
    }

    fn edit(&mut self, f: NodeId, k: &KeyInput) {
        let word = k.mods.ctrl || k.mods.alt;
        let shortcut = (k.mods.ctrl && !k.mods.alt) || k.mods.meta;
        let textarea = with(|st| st.doc.element(f).is_some_and(|e| &*e.name == "textarea"));
        match k.key.to_ascii_lowercase().as_str() {
            "a" if shortcut => with(|st| {
                let len = st.value(f).chars().count();
                st.form.anchor = (len > 0).then_some(0);
                st.form.caret = len;
                st.interaction_dirty = true;
            }),
            "c" if shortcut => self.copy_selection(f, false),
            "x" if shortcut => self.copy_selection(f, true),
            "backspace" if self.delete_selection(f, "deleteContentBackward") => {}
            "delete" if self.delete_selection(f, "deleteContentForward") => {}
            "backspace" => self.apply_edit(f, |chars, c| {
                (c > 0).then(|| {
                    let start = if word { word_start(chars, c) } else { c - 1 };
                    chars.drain(start..c);
                    ("deleteContentBackward", None, start)
                })
            }),
            "delete" => self.apply_edit(f, |chars, c| {
                (c < chars.len()).then(|| {
                    let end = if word { word_end(chars, c) } else { c + 1 };
                    chars.drain(c..end);
                    ("deleteContentForward", None, c)
                })
            }),
            "arrowleft" | "arrowright" | "home" | "end" | "arrowup" | "arrowdown" => {
                with(|st| {
                    let chars: Vec<char> = st.value(f).chars().collect();
                    let c = st.form.caret.min(chars.len());
                    let sel = st.form.selection_in(f);
                    let next = match k.key.as_str() {
                        // Without Shift, Left/Right first collapse a selection to its end.
                        "ArrowLeft" if !k.mods.shift && sel.is_some() => sel.map_or(c, |s| s.0),
                        "ArrowRight" if !k.mods.shift && sel.is_some() => sel.map_or(c, |s| s.1),
                        "ArrowLeft" if word => word_start(&chars, c),
                        "ArrowLeft" => c.saturating_sub(1),
                        "ArrowRight" if word => word_end(&chars, c),
                        "ArrowRight" => (c + 1).min(chars.len()),
                        // Textareas move within and between lines.
                        key if textarea && !k.mods.ctrl => {
                            let goal = st.goal.filter(|g| (g.0, g.1) == (f, c) && key.starts_with("Arrow")).map(|g| g.2);
                            let rows = st.rows.take().filter(|r| r.0 == f);
                            match rows.and_then(|(_, rows)| row_move(&rows, chars.len(), c, key, goal)) {
                                Some((to, x)) => {
                                    st.goal = Some((f, to, x));
                                    to
                                }
                                None => line_move(&chars, c, key),
                            }
                        }
                        "Home" | "ArrowUp" => 0,
                        _ => chars.len(),
                    };
                    // Shift extends the selection from where it started.
                    st.form.anchor = if k.mods.shift { Some(st.form.anchor.unwrap_or(c)).filter(|&a| a != next) } else { None };
                    st.form.caret = next;
                    st.interaction_dirty = true;
                });
            }
            "enter" if textarea => self.insert_text("\n"),
            "enter" => {
                self.call_value("__oxide_implicitSubmit", &[id(Some(f))]);
            }
            _ => {
                if let Some(t) = k.insertable().map(str::to_string)
                    && self.dispatch_key("keypress", k)
                {
                    self.insert_text(&t);
                }
            }
        }
    }

    /// Applies an edit to the focused field's chars and caret; on change, stores the new
    /// value and fires `input`. `maxlength` caps insertions.
    fn apply_edit(&mut self, f: NodeId, op: impl FnOnce(&mut Vec<char>, usize) -> Option<(&'static str, Option<String>, usize)>) {
        let changed = with(|st| {
            let old = st.value(f);
            let mut chars: Vec<char> = old.chars().collect();
            let caret = st.form.caret.min(chars.len());
            let (kind, data, mut new_caret) = op(&mut chars, caret)?;
            if kind.starts_with("insert")
                && let Some(max) = st.doc.element(f).and_then(|e| e.attr("maxlength")).and_then(|m| m.trim().parse::<usize>().ok())
                && chars.len() > max
                && chars.len() > old.chars().count()
            {
                // Keep what fits.
                let over = chars.len() - max.max(old.chars().count());
                let start = new_caret - over;
                chars.drain(start..new_caret);
                new_caret = start;
            }
            let value: String = chars.into_iter().collect();
            if value == old {
                return None;
            }
            st.typed.insert(f);
            st.store_value(f, value);
            st.mark_grown(f);
            st.form.caret = new_caret;
            st.form.anchor = None;
            st.interaction_dirty = true;
            Some((kind, data))
        });
        if let Some((kind, data)) = changed {
            let data = Value::from(data);
            self.call_value("__oxide_input", &[id(Some(f)), Value::from(kind), data]);
        }
    }

    /// Element state for styling (`:hover`, `:active`, `:focus`…).
    pub fn element_state(&self) -> oxide_css::ElementState {
        with(|st| st.estate)
    }

    pub fn form_state(&self) -> FormState {
        with(|st| st.form.clone())
    }

    /// Whether element state or form values changed since the last call.
    pub fn take_interaction_dirty(&mut self) -> bool {
        with(|st| std::mem::take(&mut st.interaction_dirty))
    }
}
