//! `document.open`, `write` and `close`.
//!
//! What a page writes arrives in pieces that needn't be whole elements
//! (`write('<ul>'); write('<li>one'); write('</ul>')`). Each write parses everything
//! written so far again and adds what is new to the document ([`grow`]): what is there
//! already stays, with whatever scripts did to it meanwhile.

use oxide_html::{Document, NodeData, NodeId};

use crate::engine::{Call, Native, Result, Value};
use crate::natives::{State, ids, valid, with};

/// Everything one stream may hold, so a page writing in a loop doesn't parse for ever.
const MAX_TEXT: usize = 32 << 20;

/// What has been written, and what became of it.
pub(crate) struct Stream {
    text: String,
    /// A whole document (after `open()`), or the content for a place in one: a parent, and
    /// the node after it.
    place: Option<(NodeId, Option<NodeId>)>,
    /// The script whose writing this is, if it's for a place.
    writer: Option<NodeId>,
    grown: Vec<Grown>,
    /// Scripts written so far that were complete.
    scripts: usize,
}

/// A parsed node, and the one it became in the document.
struct Grown {
    live: NodeId,
    /// A text or comment as it was written (scripts may have changed the live one).
    text: String,
    kids: Vec<Grown>,
}

fn same_kind(a: &NodeData, b: &NodeData) -> bool {
    match (a, b) {
        (NodeData::Element(a), NodeData::Element(b)) => a.name == b.name,
        (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// Makes what was written before (`known`, in `parent` before `before`) into what `from`
/// has under `at`. `added` gets the new subtrees. Mostly that's more at the end; but what
/// comes later can also move or replace things (`<table>` and then text).
fn grow(
    doc: &mut Document,
    from: &Document,
    at: NodeId,
    known: &mut Vec<Grown>,
    parent: NodeId,
    before: Option<NodeId>,
    added: &mut Vec<NodeId>,
) {
    let mut count = 0;
    for (i, n) in from.children(at).enumerate() {
        count = i + 1;
        let data = &from.node(n).data;
        if let Some(k) = known.get_mut(i)
            && same_kind(data, &doc.node(k.live).data)
        {
            match data {
                NodeData::Text(t) | NodeData::Comment(t) if *t != k.text => {
                    doc.set_data(k.live, t);
                    k.text.clone_from(t);
                }
                NodeData::Element(e) => {
                    // `<body>` may exist before its tag is written.
                    let missing: Vec<_> =
                        e.attrs.iter().filter(|a| doc.element(k.live).is_some_and(|l| l.attr(&a.name).is_none())).collect();
                    for a in missing {
                        doc.set_attr(k.live, &a.name, &a.value);
                    }
                }
                _ => {}
            }
            let live = k.live;
            grow(doc, from, n, &mut k.kids, live, None, added);
            continue;
        }
        let old = known.get(i).map(|k| k.live);
        let before = old.into_iter().chain(before).find(|b| doc.node(*b).parent == Some(parent));
        let live = doc.import(from, n);
        if doc.insert_before(parent, live, before) {
            added.push(live);
        }
        let new = copied(doc, live);
        // What was here may only have moved on: compare it with what comes next.
        if old.is_some() && from.node(n).next_sibling.is_some() {
            known.insert(i, new);
        } else if let Some(k) = known.get_mut(i) {
            let old = std::mem::replace(k, new);
            drop_written(doc, old.live, parent);
        } else {
            known.push(new);
        }
    }
    for k in known.drain(count.min(known.len())..) {
        drop_written(doc, k.live, parent);
    }
}

/// Removes something written, unless a script moved it.
fn drop_written(doc: &mut Document, live: NodeId, parent: NodeId) {
    if doc.node(live).parent == Some(parent) {
        doc.detach(live);
    }
}

fn copied(doc: &Document, live: NodeId) -> Grown {
    let text = match &doc.node(live).data {
        NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
        _ => String::new(),
    };
    Grown { live, text, kids: doc.children(live).map(|c| copied(doc, c)).collect() }
}

/// The scripts among `grown`, in the order they were written.
fn scripts(doc: &Document, grown: &[Grown], out: &mut Vec<NodeId>) {
    for g in grown {
        match doc.element(g.live).map(|e| &*e.name) {
            Some("script") => out.push(g.live),
            Some("template") => {}
            _ => scripts(doc, &g.kids, out),
        }
    }
}

impl State {
    fn write(&mut self, html: &str, writer: Option<NodeId>) -> Vec<NodeId> {
        // `<html>` and `<body>` can get attributes later than they're made.
        self.names_seen = Default::default();
        // Another script's writing starts somewhere else.
        if self.stream.as_ref().is_none_or(|s| s.place.is_some() && s.writer != writer) {
            let Some(w) = writer.filter(|&w| valid(&self.doc, w)) else { return Vec::new() };
            let Some(parent) = self.doc.node(w).parent else { return Vec::new() };
            let place = Some((parent, self.doc.node(w).next_sibling));
            self.stream = Some(Stream { text: String::new(), place, writer, grown: Vec::new(), scripts: 0 });
        }
        let Some(mut s) = self.stream.take() else { return Vec::new() };
        if s.text.len() + html.len() > MAX_TEXT {
            self.stream = Some(s);
            return Vec::new();
        }
        s.text.push_str(html);
        self.parse_written(s, false)
    }

    /// Brings the document up to date with what has been written. `whole`: no more comes.
    fn parse_written(&mut self, mut s: Stream, whole: bool) -> Vec<NodeId> {
        let mut added = Vec::new();
        // The start of a tag or a character reference is no text: it waits for the rest.
        let tail = s.text.len() - s.text.bytes().rev().take(40).take_while(|c| c.is_ascii_alphanumeric() || *c == b'#').count();
        let end = match s.text.rfind('<') {
            _ if whole => s.text.len(),
            Some(i) if !s.text[i..].contains('>') => i,
            _ if s.text[..tail].ends_with('&') => tail - 1,
            _ => s.text.len(),
        };
        match s.place {
            None => {
                let from = oxide_html::parse(&s.text[..end]);
                grow(&mut self.doc, &from, Document::ROOT, &mut s.grown, Document::ROOT, None, &mut added);
            }
            Some((parent, before)) => {
                let mut from = Document::new();
                let context = self.doc.element(parent).map_or_else(|| "body".to_string(), |e| e.name.to_string());
                let holder = from.create_element(&context);
                from.set_inner_html(holder, &s.text[..end]);
                grow(&mut self.doc, &from, holder, &mut s.grown, parent, before, &mut added);
            }
        }
        // The last script may still lack its end.
        let ended = s.text.to_ascii_lowercase().matches("</script").count();
        let mut all = Vec::new();
        scripts(&self.doc, &s.grown, &mut all);
        all.truncate(ended);
        let ready = all.split_off(s.scripts.min(all.len()));
        s.scripts += ready.len();
        self.stream = Some(s);
        self.sheet_generation += 1;
        self.touch();
        for n in added {
            self.added_by_parser(n);
        }
        ready
    }

    /// `document.open()`: an empty document, waiting for what is written.
    fn open_document(&mut self) {
        self.empty_document();
        self.stream = Some(Stream { text: String::new(), place: None, writer: None, grown: Vec::new(), scripts: 0 });
    }
}

fn open_document(_: &mut Call) -> Result<Value> {
    with(State::open_document);
    Ok(Value::Undefined)
}

/// `writeHtml(html, script | -1)`: adds to the open document, or after `script`, the one
/// that is running. Answers the scripts that are complete now, for [`run_written`].
fn write_html(c: &mut Call) -> Result<Value> {
    let html = c.str(0)?;
    let writer = crate::natives::id_arg(c, 1);
    Ok(ids(with(|st| st.write(&html, writer))))
}

/// `closeDocument()`: nothing more is written. Answers scripts like [`write_html`].
fn close_document(_: &mut Call) -> Result<Value> {
    Ok(ids(with(|st| {
        let s = st.stream.take();
        let scripts = s.map(|s| st.parse_written(s, true)).unwrap_or_default();
        st.stream = None;
        scripts
    })))
}

/// `runWritten(script)`: runs a written script now, as the parser does, fetching it first
/// if it has a `src`. False if that failed.
fn run_written(c: &mut Call) -> Result<Value> {
    let Some(n) = crate::natives::id_arg(c, 0) else { return Ok(Value::from(false)) };
    let Some((source, url)) = with(|st| st.start_written(n)) else { return Ok(Value::from(true)) };
    let (source, name) = match url {
        None => (source, "inline".to_string()),
        Some(url) => {
            let host = with(|st| st.script_host.clone());
            let loaded = c.blocking(|| host.map(|h| h.load_script(&url)));
            match loaded {
                Some(Ok(s)) => (s, url.to_string()),
                _ => return Ok(Value::from(false)),
            }
        }
    };
    c.run_script(&source, &name)?;
    Ok(Value::from(true))
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("openDocument", open_document, 0),
    ("writeHtml", write_html, 2),
    ("closeDocument", close_document, 0),
    ("runWritten", run_written, 1),
];
