//! Native primitives for form controls (`forms.js`): files the user chose, sliders,
//! pickers, and what the style system must know of controls.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, Instant};

use oxide_html::checked::flag;
use oxide_html::{Document, NodeId, form};

use crate::Runtime;
use crate::engine::{Call, Native, Result, Value};
use crate::natives::{HostRequest, State, id_arg, ids, on_node, with};

pub(crate) const FORMS: &str = include_str!("forms.js");

/// How long after the user did something a page may open a picker.
const RECENT: Duration = Duration::from_secs(5);

/// The most controls that are looked at for `:valid` and the like.
const MAX_JUDGED: usize = 5000;

/// The longest piece of a file that is read at once.
pub const MAX_READ: u64 = 16 << 20;

/// A file the user gave to a page. Pages know files only by such a number, which nobody
/// can guess: the browser keeps where they are to itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FileId(pub u128);

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl FromStr for FileId {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, ()> {
        if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(());
        }
        u128::from_str_radix(s, 16).map(Self).map_err(|_| ())
    }
}

/// What a page is told of a file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChosenFile {
    pub id: FileId,
    /// The name alone, without where it is.
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: i64,
}

/// A piece of a request's body.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BodyPart {
    Bytes(Vec<u8>),
    File { id: FileId, start: u64, len: u64 },
}

/// A request body from JS: `text` at `i` (a "byte string", one char per byte, if `binary`
/// at `i + 1`), and at `i + 2` how it is made up, if there are files in it: the lengths of
/// the text's pieces, and `<file>:<start>:<length>`.
pub(crate) fn body(c: &mut Call, i: usize) -> Result<Option<Vec<BodyPart>>> {
    let Some(text) = c.opt_str(i)? else { return Ok(None) };
    let bytes: Vec<u8> = if c.truthy(i + 1) { text.chars().map(|c| c as u32 as u8).collect() } else { text.into_bytes() };
    if c.opt_str(i + 2)?.is_none() {
        return Ok(Some(vec![BodyPart::Bytes(bytes)]));
    }
    let mut rest = &bytes[..];
    let mut out = Vec::new();
    for entry in c.strs(i + 2)? {
        let mut parts = entry.split(':');
        let (first, start, len) = (parts.next().unwrap_or_default(), parts.next(), parts.next());
        if let (Ok(id), Some(Ok(start)), Some(Ok(len))) = (first.parse(), start.map(str::parse), len.map(str::parse)) {
            out.push(BodyPart::File { id, start, len });
        } else if let Ok(n) = first.parse::<usize>() {
            let (piece, after) = rest.split_at(n.min(rest.len()));
            out.push(BodyPart::Bytes(piece.to_vec()));
            rest = after;
        }
    }
    Ok(Some(out))
}

/// The arguments of `readFile(id, start, length)`.
pub(crate) fn wanted(c: &mut Call) -> Result<Option<(FileId, u64, u64)>> {
    let id = c.str(0)?.parse::<FileId>().ok();
    let mut number = |i| c.number(i).map(|n| n.unwrap_or(0.0).max(0.0) as u64);
    let (start, len) = (number(1)?, number(2)?);
    Ok(id.filter(|_| len <= MAX_READ).map(|id| (id, start, len)))
}

/// `readFile(id, start, length)` → bytes, or `null` if it can't be read (any more).
fn read_file(c: &mut Call) -> Result<Value> {
    let Some((id, start, len)) = wanted(c)? else { return Ok(Value::Null) };
    let host = with(|st| st.script_host.clone());
    let bytes = c.blocking(|| host.and_then(|h| h.read_file(id, start, len)));
    Ok(bytes.map_or(Value::Null, Value::Bytes))
}

/// `flag(id, flags)`, `setFlag(id, flags, on)`: see [`oxide_html::checked::flag`].
fn get_flag(c: &mut Call) -> Result<Value> {
    let f = c.number(1)?.unwrap_or(0.0) as u16;
    Ok(on_node(c, false, |st, id| st.doc.has_flag(id, f)).into())
}

fn set_flag(c: &mut Call) -> Result<Value> {
    let f = c.number(1)?.unwrap_or(0.0) as u16;
    let on = c.truthy(2);
    on_node(c, (), |st, id| {
        if st.doc.set_flag(id, f, on) {
            st.touch();
        }
    });
    Ok(Value::Undefined)
}

/// `sliderAt(id, place)` → the value that far (0 to 1) along a slider.
fn slider_at(c: &mut Call) -> Result<Value> {
    let place = c.number(1)?.unwrap_or(0.0).clamp(0.0, 1.0);
    Ok(on_node(c, None, |st, id| {
        let s = form::slider(&st.doc, id)?;
        Some(s.write(s.fit(s.min * (1.0 - place) + s.max * place)))
    })
    .into())
}

/// `sliderBy(id, steps)` → the value that many steps on (10: a tenth of the way).
fn slider_by(c: &mut Call) -> Result<Value> {
    let by = c.number(1)?.unwrap_or(0.0);
    Ok(on_node(c, None, |st, id| {
        let s = form::slider(&st.doc, id)?;
        let now = form::number(&st.value(id)).unwrap_or(s.min);
        let tenth = s.max / 10.0 - s.min / 10.0;
        let step = s.step.unwrap_or(tenth / 10.0);
        let to = if by.is_infinite() {
            if by > 0.0 { s.max } else { s.min }
        } else {
            now + by.signum() * if by.abs() >= 10.0 { tenth.max(step) } else { step }
        };
        Some(s.write(s.fit(to.clamp(s.min, s.max))))
    })
    .into())
}

/// `openPicker(id)`: the browser is asked for the picker of this control.
fn open_picker(c: &mut Call) -> Result<Value> {
    if let Some(id) = id_arg(c, 0) {
        with(|st| {
            // One is enough.
            st.requests.retain(|r| !matches!(r, HostRequest::OpenPicker(_)));
            st.requests.push(HostRequest::OpenPicker(id));
        });
    }
    Ok(Value::Undefined)
}

/// `complain(id, text)`: the browser says at this field what is wrong with it.
fn complain(c: &mut Call) -> Result<Value> {
    if let Some(node) = id_arg(c, 0) {
        let text = c.str(1)?.chars().take(300).collect();
        with(|st| {
            st.requests.retain(|r| !matches!(r, HostRequest::Complain { .. }));
            st.requests.push(HostRequest::Complain { node, text });
        });
    }
    Ok(Value::Undefined)
}

/// `recentlyUsed()`: whether the user did something in the page just now.
fn recently_used(_: &mut Call) -> Result<Value> {
    Ok(with(|st| st.acted.is_some_and(|t| t.elapsed() < RECENT)).into())
}

/// `isInert(id)`.
fn is_inert(c: &mut Call) -> Result<Value> {
    Ok(on_node(c, false, |st, id| form::is_inert(&st.doc, id)).into())
}

/// `valueKept(id)`: a `change` event has told of the field's value.
fn value_kept(c: &mut Call) -> Result<Value> {
    on_node(c, (), |st, id| {
        if st.form.focus == Some(id) && st.focus_value.is_some() {
            st.focus_value = Some(st.value(id));
        }
    });
    Ok(Value::Undefined)
}

/// `staleForms()` → the controls to judge again (see `forms.js`), or `null` if nothing
/// changed since the last time.
fn stale_forms(_: &mut Call) -> Result<Value> {
    Ok(with(|st| if st.forms_stale() { ids(st.to_judge()) } else { Value::Null }))
}

/// `formsJudged()`: they were.
fn forms_judged(_: &mut Call) -> Result<Value> {
    with(|st| st.judged = Some((st.generation, st.values_changed)));
    Ok(Value::Undefined)
}

impl State {
    fn forms_stale(&self) -> bool {
        self.judged != Some((self.generation, self.values_changed))
    }

    /// Controls whose value may not do, radio buttons, and what is flagged now.
    fn to_judge(&self) -> Vec<NodeId> {
        const JUDGED: u16 = flag::INVALID | flag::OUT_OF_RANGE | flag::CUSTOM;
        let doc: &Document = &self.doc;
        let limits = ["required", "pattern", "min", "max", "step", "minlength", "maxlength"];
        let judged = |n: &NodeId| {
            let Some(e) = doc.element(*n) else { return false };
            if !matches!(&*e.name, "input" | "select" | "textarea" | "button" | "form" | "fieldset" | "output") {
                return false;
            }
            let ty = e.attr("type").unwrap_or_default();
            doc.has_flag(*n, JUDGED)
                || matches!(&*e.name, "input" | "select" | "textarea") && limits.iter().any(|a| e.attr(a).is_some())
                || &*e.name == "input"
                    && ["radio", "email", "url", "number", "range", "date", "month", "week", "time", "datetime-local"]
                        .iter()
                        .any(|t| ty.eq_ignore_ascii_case(t))
        };
        (0..doc.len()).map(|i| NodeId(i as u32)).filter(judged).take(MAX_JUDGED).collect()
    }
}

impl Runtime {
    /// Brings `:invalid` and the like up to date.
    pub(crate) fn judge_forms(&mut self) {
        let any = with(|st| {
            let popovers = st.doc.flagged(flag::POPOVER).next().is_some();
            let any = st.forms_stale() && (popovers || !st.to_judge().is_empty());
            if !any {
                st.judged = Some((st.generation, st.values_changed));
            }
            any
        });
        if any {
            self.call_value("__oxide_refreshForms", &[]);
        }
        // What became inert can not keep the focus.
        if with(|st| st.form.focus.is_some_and(|f| form::is_inert(&st.doc, f))) {
            self.focus(None, false);
        }
    }

    /// The user chose these files for an `<input type=file>` (`None`: chose none).
    pub fn files_chosen(&mut self, node: NodeId, files: Option<Vec<ChosenFile>>) {
        let files = files.map_or(Value::Null, |f| Value::list(flat(f)));
        self.call_value("__oxide_files", &[Value::from(node.0), files]);
    }

    /// Files were dropped at `(x, y)` (viewport CSS px), over `node`.
    pub fn files_dropped(&mut self, node: Option<NodeId>, (x, y): (f32, f32), files: Vec<ChosenFile>) {
        with(|st| st.user_acted(false));
        self.call_value("__oxide_drop", &[node.map(|n| n.0).into(), Value::from(x), Value::from(y), Value::list(flat(files))]);
    }

    /// A picker has this value now (`None`: still the old one). `done`: it is closed.
    pub fn value_picked(&mut self, node: NodeId, value: Option<String>, done: bool) {
        with(|st| st.user_acted(false));
        self.call_value("__oxide_picked", &[Value::from(node.0), value.into(), Value::from(done)]);
    }

    /// The browser fills a text field with what the user chose there.
    pub fn fill(&mut self, node: NodeId, value: &str) {
        self.call_value("__oxide_fill", &[Value::from(node.0), Value::from(value)]);
    }
}

fn flat(files: Vec<ChosenFile>) -> Vec<Value> {
    files
        .into_iter()
        .flat_map(|f| [f.id.to_string(), f.name, f.mime, f.size.to_string(), f.modified.to_string()].map(Value::from))
        .collect()
}

pub(crate) fn now() -> Option<Instant> {
    Some(Instant::now())
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("readFile", read_file, 3),
    ("flag", get_flag, 2),
    ("setFlag", set_flag, 3),
    ("sliderAt", slider_at, 2),
    ("sliderBy", slider_by, 2),
    ("openPicker", open_picker, 1),
    ("complain", complain, 2),
    ("recentlyUsed", recently_used, 0),
    ("valueKept", value_kept, 1),
    ("isInert", is_inert, 1),
    ("staleForms", stale_forms, 0),
    ("formsJudged", forms_judged, 0),
];
