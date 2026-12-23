//! Tree construction, as the HTML standard has it (§13.2.6): insertion modes, the stack of
//! open elements, the list of active formatting elements with the adoption agency, foster
//! parenting around tables, templates, framesets, foreign content and fragments.
//!
//! Where this differs: names of SVG elements and attributes stay lower-case, template
//! contents are the template's children, `<?…>` makes a comment, and `form` owners aren't
//! recorded.

use smallvec::SmallVec;

use crate::dom::{Atom, Attr, Document, ElementData, NodeData, NodeId};
use crate::shadow::{DECLARED_SHADOW, can_host_shadow};
use crate::tokenizer::{Token, Tokenizer};

type Attrs = SmallVec<[Attr; 4]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    /// In raw text (`<script>`, `<title>`, …), until its end tag.
    Text,
    InTable,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

/// An element's namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ns {
    Html,
    Svg,
    MathMl,
}

/// An entry of the stack of open elements.
#[derive(Clone)]
struct Open {
    id: NodeId,
    name: Atom,
    ns: Ns,
}

impl Open {
    fn is(&self, name: &str) -> bool {
        self.ns == Ns::Html && &*self.name == name
    }

    fn any(&self, names: &[&str]) -> bool {
        self.ns == Ns::Html && names.contains(&&*self.name)
    }

    fn special(&self) -> bool {
        match self.ns {
            Ns::Html => is_special(&self.name),
            Ns::MathMl => is_mathml_text(&self.name) || &*self.name == "annotation-xml",
            Ns::Svg => matches!(&*self.name, "foreignobject" | "desc" | "title"),
        }
    }
}

/// An entry of the list of active formatting elements.
#[derive(Clone)]
enum Formatting {
    /// The start of a cell, caption, template or object: nothing before it is reopened.
    Marker,
    Element {
        id: NodeId,
        name: Atom,
        attrs: Attrs,
    },
}

/// Where a node goes: a parent, and the child after it.
type Place = (NodeId, Option<NodeId>);

fn is_mathml_text(n: &str) -> bool {
    matches!(n, "mi" | "mo" | "mn" | "ms" | "mtext")
}

/// The standard's "special" category: generic end tags never close past these.
fn is_special(n: &str) -> bool {
    matches!(
        n,
        "address"
            | "applet"
            | "area"
            | "article"
            | "aside"
            | "base"
            | "basefont"
            | "bgsound"
            | "blockquote"
            | "body"
            | "br"
            | "button"
            | "caption"
            | "center"
            | "col"
            | "colgroup"
            | "dd"
            | "details"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "embed"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "frame"
            | "frameset"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "head"
            | "header"
            | "hgroup"
            | "hr"
            | "html"
            | "iframe"
            | "img"
            | "input"
            | "keygen"
            | "li"
            | "link"
            | "listing"
            | "main"
            | "marquee"
            | "menu"
            | "meta"
            | "nav"
            | "noembed"
            | "noframes"
            | "noscript"
            | "object"
            | "ol"
            | "p"
            | "param"
            | "plaintext"
            | "pre"
            | "script"
            | "search"
            | "section"
            | "select"
            | "source"
            | "style"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "template"
            | "textarea"
            | "tfoot"
            | "th"
            | "thead"
            | "title"
            | "tr"
            | "track"
            | "ul"
            | "wbr"
            | "xmp"
    )
}

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
/// Elements whose end tags are optional everywhere ("generate implied end tags").
const IMPLIED: &[&str] = &["dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc"];
/// What more is closed at the end of a template.
const IMPLIED_THOROUGHLY: &[&str] = &["caption", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"];

#[derive(Clone, Copy)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

impl Scope {
    fn ends_at(self, e: &Open) -> bool {
        if let Scope::Table = self {
            return e.any(&["html", "table", "template"]);
        }
        let base = match e.ns {
            Ns::Html => {
                matches!(&*e.name, "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee" | "object" | "select" | "template")
            }
            _ => e.special(),
        };
        base || match self {
            Scope::ListItem => e.any(&["ol", "ul"]),
            Scope::Button => e.is("button"),
            _ => false,
        }
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

/// Splits off leading white space.
fn split_space(t: &str) -> (&str, &str) {
    t.split_at(t.len() - t.trim_start_matches(is_space).len())
}

/// Whether a doctype asks for quirks mode.
fn quirky(name: &str, public: Option<&str>, system: Option<&str>) -> bool {
    const PREFIXES: &[&str] = &[
        "+//silmaril//dtd html pro v0r11 19970101//",
        "-//as//dtd html 3.0 aswedit + extensions//",
        "-//advasoft ltd//dtd html 3.0 aswedit + extensions//",
        "-//ietf//dtd html ",
        "-//ietf//dtd html//",
        "-//metrius//dtd metrius presentational//",
        "-//microsoft//dtd internet explorer ",
        "-//netscape comm. corp.//dtd ",
        "-//o'reilly and associates//dtd html ",
        "-//sq//dtd html 2.0 hotmetal + extensions//",
        "-//softquad",
        "-//spyglass//dtd html 2.0 extended//",
        "-//sun microsystems corp.//dtd hotjava ",
        "-//w3c//dtd html 3",
        "-//w3c//dtd html 4.0 frameset//",
        "-//w3c//dtd html 4.0 transitional//",
        "-//w3c//dtd html experimental ",
        "-//w3c//dtd w3 html",
        "-//w3o//dtd w3 html 3.0//",
        "-//webtechs//dtd mozilla html ",
    ];
    let public = public.map(str::to_ascii_lowercase);
    name != "html"
        || system.is_some_and(|s| s.eq_ignore_ascii_case("http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd"))
        || public.is_some_and(|p| {
            matches!(&*p, "-//w3o//dtd w3 html strict 3.0//en//" | "-/w3c/dtd html 4.0 transitional/en" | "html")
                || PREFIXES.iter().any(|x| p.starts_with(x))
                || system.is_none()
                    && (p.starts_with("-//w3c//dtd html 4.01 frameset//") || p.starts_with("-//w3c//dtd html 4.01 transitional//"))
        })
}

/// How deep elements are nested; what a page nests deeper becomes siblings, as in other
/// browsers (they have the same number). Most of what walks a document recurses.
pub const MAX_TREE_DEPTH: usize = 512;

/// Open elements past [`MAX_TREE_DEPTH`] still count for matching end tags, but not without
/// end: every start tag looks through them.
const MAX_OPEN: usize = 2048;

/// Formatting elements (`<b>`, `<a>`…) that are opened again in every new block.
const MAX_FORMATTING: usize = 256;

/// Where parsing stops: the memory is the browser's.
const MAX_NODES: usize = 3_000_000;

/// Elements the insertion mode depends on.
const TABLE_PARTS: &[&str] =
    &["html", "body", "table", "tbody", "thead", "tfoot", "tr", "td", "th", "caption", "colgroup", "select", "template"];

pub struct TreeBuilder {
    doc: Document,
    mode: Mode,
    /// Where [`Mode::Text`] goes back to.
    original: Mode,
    stack: Vec<Open>,
    formatting: Vec<Formatting>,
    templates: Vec<Mode>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    /// Nothing in the body so far rules out a `<frameset>` instead.
    frameset_ok: bool,
    foster: bool,
    /// Text inside a table, until what follows it: it goes in front unless it's all space.
    table_text: Option<String>,
    /// The line break after `<pre>`, `<listing>` and `<textarea>` isn't content.
    skip_newline: bool,
    quirks: bool,
    /// `noscript` holds text, as scripts run.
    scripting: bool,
    /// The element this is the content of (`innerHTML`).
    context: Option<Open>,
}

impl Default for TreeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeBuilder {
    pub fn new() -> Self {
        Self {
            doc: Document::new(),
            mode: Mode::Initial,
            original: Mode::InBody,
            stack: Vec::with_capacity(64),
            formatting: Vec::new(),
            templates: Vec::new(),
            head: None,
            form: None,
            frameset_ok: true,
            foster: false,
            table_text: None,
            skip_newline: false,
            quirks: true,
            scripting: true,
            context: None,
        }
    }

    /// Builds the content of an element (`innerHTML`): the children of the result's
    /// `<html>`. The content of an `html` element is a document's, without scripts.
    pub fn fragment(context: &str, ns: Ns) -> Self {
        let mut b = Self::new();
        b.quirks = false;
        let html = b.doc.create(NodeData::Element(ElementData::new(Atom::from("html"), Attrs::new())));
        b.doc.append(Document::ROOT, html);
        b.stack.push(Open { id: html, name: Atom::from("html"), ns: Ns::Html });
        let context = Open { id: html, name: Atom::from(context), ns };
        b.scripting = !context.is("html");
        if context.is("template") {
            b.templates.push(Mode::InTemplate);
        }
        b.context = Some(context);
        b.reset_mode();
        b
    }

    pub fn run(mut self, mut tokens: Tokenizer<'_>) -> Document {
        tokens.scripting = self.scripting;
        loop {
            tokens.foreign = self.adjusted_current().is_some_and(|e| e.ns != Ns::Html);
            let Some(t) = tokens.next().filter(|_| self.doc.len() < MAX_NODES) else { break };
            self.process(t);
        }
        self.finish();
        self.doc.has_doctype = !self.quirks;
        self.doc
    }

    fn process(&mut self, token: Token) {
        if self.table_text.is_some() && !matches!(token, Token::Text(_)) {
            self.flush_table_text();
        }
        let skip = std::mem::take(&mut self.skip_newline);
        let mut next = match token {
            Token::Text(t) if skip && t.starts_with('\n') => Some(Token::Text(t[1..].to_string())),
            t => Some(t),
        };
        while let Some(t) = next {
            if matches!(&t, Token::Text(t) if t.is_empty()) {
                return;
            }
            next = if self.is_foreign(&t) { self.foreign(t) } else { self.html(t) };
        }
    }

    /// The end of the input.
    fn finish(&mut self) {
        self.flush_table_text();
        if self.mode == Mode::Text {
            self.stack.pop();
            self.mode = self.original;
        }
        loop {
            match self.mode {
                Mode::Initial => self.mode = Mode::BeforeHtml,
                Mode::BeforeHtml => self.open_html(Attrs::new()),
                Mode::BeforeHead => self.open_head(Attrs::new()),
                Mode::InHead => self.close_head(),
                Mode::AfterHead => self.open_body(Attrs::new()),
                _ if self.has_template() => self.close_template(),
                _ => return,
            }
        }
    }

    // -----------------------------------------------------------------------------------
    // Nodes and the stack

    fn current_is(&self, names: &[&str]) -> bool {
        self.stack.last().is_some_and(|e| e.any(names))
    }

    fn adjusted_current(&self) -> Option<&Open> {
        match &self.context {
            Some(c) if self.stack.len() == 1 => Some(c),
            _ => self.stack.last(),
        }
    }

    /// Where a new child of `target` goes: with foster parenting, what can't be in a table
    /// goes in front of it.
    fn place(&self, target: Option<usize>) -> Place {
        let i = target.unwrap_or(self.stack.len().wrapping_sub(1));
        let Some(t) = self.stack.get(i) else { return (Document::ROOT, None) };
        if !self.foster || !t.any(&["table", "tbody", "tfoot", "thead", "tr"]) {
            return (t.id, None);
        }
        let last = |n: &str| self.stack.iter().rposition(|e| e.is(n));
        let (template, table) = (last("template"), last("table"));
        match (template, table) {
            (Some(t), table) if table.is_none_or(|b| t > b) => (self.stack[t].id, None),
            (_, Some(b)) => match self.doc.node(self.stack[b].id).parent {
                Some(p) => (p, Some(self.stack[b].id)),
                None => (self.stack[b.saturating_sub(1)].id, None),
            },
            _ => (self.stack[0].id, None),
        }
    }

    fn put(&mut self, node: NodeId, at: Place) {
        self.doc.insert_before(at.0, node, at.1);
    }

    fn insert_text(&mut self, text: &str) {
        let (parent, before) = self.place(None);
        // Text isn't a document's child.
        if text.is_empty() || parent == Document::ROOT {
            return;
        }
        let Some(before) = before else { return self.doc.append_text(parent, text) };
        if let Some(prev) = self.doc.node(before).prev_sibling
            && let NodeData::Text(t) = &mut self.doc.node_mut(prev).data
        {
            t.push_str(text);
            return;
        }
        let id = self.doc.create_text(text);
        self.put(id, (parent, Some(before)));
    }

    fn insert_comment(&mut self, text: String, at: Option<NodeId>) {
        let place = at.map_or_else(|| self.place(None), |p| (p, None));
        let id = self.doc.create(NodeData::Comment(text));
        self.put(id, place);
    }

    fn insert_ns(&mut self, name: Atom, attrs: Attrs, ns: Ns) -> NodeId {
        if self.stack.len() >= MAX_OPEN && !self.current_is(TABLE_PARTS) {
            self.stack.pop();
        }
        let mut at = self.place(None);
        // Too deep: next to its parent, not in it.
        if self.stack.len() > MAX_TREE_DEPTH
            && at.1.is_none()
            && let Some(p) = self.doc.node(at.0).parent
        {
            at.0 = p;
        }
        let id = self.doc.create(NodeData::Element(ElementData::new(name.clone(), attrs)));
        self.put(id, at);
        self.stack.push(Open { id, name, ns });
        id
    }

    fn insert(&mut self, name: Atom, attrs: Attrs) -> NodeId {
        self.insert_ns(name, attrs, Ns::Html)
    }

    fn insert_new(&mut self, name: &str) -> NodeId {
        self.insert(Atom::from(name), Attrs::new())
    }

    fn insert_void(&mut self, name: Atom, attrs: Attrs) {
        self.insert(name, attrs);
        self.stack.pop();
    }

    /// Raw text: what follows up to the end tag is one text token.
    fn insert_raw(&mut self, name: Atom, attrs: Attrs) {
        self.insert(name, attrs);
        self.original = self.mode;
        self.mode = Mode::Text;
    }

    fn add_missing_attrs(&mut self, id: NodeId, attrs: Attrs) {
        for a in attrs {
            if self.doc.element(id).is_some_and(|e| e.attr(&a.name).is_none()) {
                self.doc.set_attr(id, &a.name, &a.value);
            }
        }
    }

    fn in_scope(&self, names: &[&str], scope: Scope) -> bool {
        for e in self.stack.iter().rev() {
            if e.any(names) {
                return true;
            }
            if scope.ends_at(e) {
                return false;
            }
        }
        false
    }

    fn has_template(&self) -> bool {
        self.stack.iter().any(|e| e.is("template"))
    }

    /// Pops up to and including the first of `names`.
    fn pop_through(&mut self, names: &[&str]) {
        while let Some(e) = self.stack.pop() {
            if e.any(names) {
                break;
            }
        }
    }

    /// Pops until the current element is one of `names`.
    fn pop_to(&mut self, names: &[&str]) {
        while self.stack.len() > 1 && !self.current_is(names) {
            self.stack.pop();
        }
    }

    fn implied_end_tags(&mut self, except: &str) {
        while self.stack.last().is_some_and(|e| e.any(IMPLIED) && &*e.name != except) {
            self.stack.pop();
        }
    }

    fn close_p(&mut self) {
        if self.in_scope(&["p"], Scope::Button) {
            self.implied_end_tags("p");
            self.pop_through(&["p"]);
        }
    }

    // -----------------------------------------------------------------------------------
    // Active formatting elements

    fn clear_formatting_to_marker(&mut self) {
        while let Some(f) = self.formatting.pop() {
            if matches!(f, Formatting::Marker) {
                break;
            }
        }
    }

    fn push_formatting(&mut self, id: NodeId, name: Atom, attrs: Attrs) {
        // At most three alike ("Noah's Ark").
        let same = |f: &Formatting| match f {
            Formatting::Element { name: n, attrs: a, .. } => *n == name && a.len() == attrs.len() && a.iter().all(|x| attrs.contains(x)),
            Formatting::Marker => false,
        };
        let start = self.formatting.iter().rposition(|f| matches!(f, Formatting::Marker)).map_or(0, |i| i + 1);
        let alike: Vec<usize> = (start..self.formatting.len()).filter(|&i| same(&self.formatting[i])).collect();
        if alike.len() >= 3 {
            self.formatting.remove(alike[0]);
        } else if self.formatting.len() - start >= MAX_FORMATTING {
            self.formatting.remove(start);
        }
        self.formatting.push(Formatting::Element { id, name, attrs });
    }

    fn formatting_position(&self, node: NodeId) -> Option<usize> {
        self.formatting.iter().position(|f| matches!(f, Formatting::Element { id, .. } if *id == node))
    }

    fn stack_position(&self, node: NodeId) -> Option<usize> {
        self.stack.iter().rposition(|e| e.id == node)
    }

    /// The last formatting element of this name after the last marker.
    fn active(&self, name: &str) -> Option<(usize, NodeId)> {
        for (i, f) in self.formatting.iter().enumerate().rev() {
            match f {
                Formatting::Marker => return None,
                Formatting::Element { id, name: n, .. } if &**n == name => return Some((i, *id)),
                _ => {}
            }
        }
        None
    }

    /// Opens the formatting elements again that a block's end closed too early
    /// (`<p><b>x<p>y`).
    fn reconstruct_formatting(&mut self) {
        let closed = |b: &Self, f: &Formatting| match f {
            Formatting::Marker => false,
            Formatting::Element { id, .. } => b.stack_position(*id).is_none(),
        };
        let mut i = self.formatting.len();
        while i > 0 && closed(self, &self.formatting[i - 1]) {
            i -= 1;
        }
        for i in i..self.formatting.len() {
            let Formatting::Element { name, attrs, .. } = self.formatting[i].clone() else { continue };
            let new = self.insert(name.clone(), attrs.clone());
            self.formatting[i] = Formatting::Element { id: new, name, attrs };
        }
    }

    /// The end tag of a formatting element (`<b><p>x</b>y</p>`): the adoption agency.
    fn adoption_agency(&mut self, subject: &str) {
        if let Some(e) = self.stack.last()
            && e.is(subject)
            && self.formatting_position(e.id).is_none()
        {
            self.stack.pop();
            return;
        }
        for _ in 0..8 {
            let Some((active, fmt)) = self.active(subject) else { return self.other_end_tag(subject) };
            let Some(open) = self.stack_position(fmt) else {
                self.formatting.remove(active);
                return;
            };
            if !self.in_scope_id(fmt) {
                return;
            }
            // The furthest block: the topmost special element in it.
            let Some(block) = (open + 1..self.stack.len()).find(|&i| self.stack[i].special()) else {
                self.stack.truncate(open);
                self.formatting.remove(active);
                return;
            };
            let block_id = self.stack[block].id;
            let mut bookmark = active;
            let (mut last, mut node) = (block_id, block);
            let mut inner = 0;
            loop {
                inner += 1;
                node -= 1;
                let entry = self.stack[node].clone();
                if entry.id == fmt {
                    break;
                }
                let mut listed = self.formatting_position(entry.id);
                if inner > 3
                    && let Some(i) = listed.take()
                {
                    self.formatting.remove(i);
                    if i < bookmark {
                        bookmark -= 1;
                    }
                }
                let Some(i) = listed else {
                    self.stack.remove(node);
                    continue;
                };
                let Formatting::Element { name, attrs, .. } = self.formatting[i].clone() else { return };
                let copy = self.doc.create(NodeData::Element(ElementData::new(name.clone(), attrs.clone())));
                self.formatting[i] = Formatting::Element { id: copy, name: name.clone(), attrs };
                self.stack[node] = Open { id: copy, name, ns: Ns::Html };
                if last == block_id {
                    bookmark = i + 1;
                }
                self.put(last, (copy, None));
                last = copy;
            }
            let Some(open) = self.stack_position(fmt) else { return };
            // As if the common ancestor were the current element.
            let foster = std::mem::replace(&mut self.foster, true);
            let at = self.place(Some(open - 1));
            self.foster = foster;
            self.put(last, at);
            let Some(active) = self.formatting_position(fmt) else { return };
            let Formatting::Element { name, attrs, .. } = self.formatting[active].clone() else { return };
            let copy = self.doc.create(NodeData::Element(ElementData::new(name.clone(), attrs.clone())));
            while let Some(c) = self.doc.node(block_id).first_child {
                self.put(c, (copy, None));
            }
            self.put(copy, (block_id, None));
            self.formatting.remove(active);
            if active < bookmark {
                bookmark -= 1;
            }
            self.formatting.insert(bookmark.min(self.formatting.len()), Formatting::Element { id: copy, name: name.clone(), attrs });
            self.stack.remove(open);
            let block = self.stack_position(block_id).unwrap_or(self.stack.len() - 1);
            self.stack.insert(block + 1, Open { id: copy, name, ns: Ns::Html });
        }
    }

    fn in_scope_id(&self, node: NodeId) -> bool {
        for e in self.stack.iter().rev() {
            if e.id == node {
                return true;
            }
            if Scope::Default.ends_at(e) {
                return false;
            }
        }
        false
    }

    // -----------------------------------------------------------------------------------
    // Modes

    fn reset_mode(&mut self) {
        for i in (0..self.stack.len()).rev() {
            let last = i == 0;
            let e = match &self.context {
                Some(c) if last => c,
                _ => &self.stack[i],
            };
            if e.ns == Ns::Html {
                self.mode = match &*e.name {
                    "td" | "th" if !last => Mode::InCell,
                    "tr" => Mode::InRow,
                    "tbody" | "thead" | "tfoot" => Mode::InTableBody,
                    "caption" => Mode::InCaption,
                    "colgroup" => Mode::InColumnGroup,
                    "table" => Mode::InTable,
                    "template" => self.templates.last().copied().unwrap_or(Mode::InTemplate),
                    "head" if !last => Mode::InHead,
                    "body" => Mode::InBody,
                    "frameset" => Mode::InFrameset,
                    "html" => {
                        if self.head.is_none() {
                            Mode::BeforeHead
                        } else {
                            Mode::AfterHead
                        }
                    }
                    _ if last => Mode::InBody,
                    _ => continue,
                };
                return;
            }
            if last {
                self.mode = Mode::InBody;
            }
        }
    }

    fn open_html(&mut self, attrs: Attrs) {
        self.insert(Atom::from("html"), attrs);
        self.mode = Mode::BeforeHead;
    }

    fn open_head(&mut self, attrs: Attrs) {
        self.head = Some(self.insert(Atom::from("head"), attrs));
        self.mode = Mode::InHead;
    }

    fn close_head(&mut self) {
        self.stack.pop();
        self.mode = Mode::AfterHead;
    }

    fn open_body(&mut self, attrs: Attrs) {
        self.insert(Atom::from("body"), attrs);
        self.mode = Mode::InBody;
    }

    /// The rules of the current mode. Returns the token if it's to be processed again,
    /// in the mode this changed to.
    fn html(&mut self, t: Token) -> Option<Token> {
        self.in_mode(self.mode, t)
    }

    fn in_mode(&mut self, mode: Mode, t: Token) -> Option<Token> {
        match mode {
            Mode::Initial => self.initial(t),
            Mode::BeforeHtml => self.before_html(t),
            Mode::BeforeHead => self.before_head(t),
            Mode::InHead => self.in_head(t),
            Mode::AfterHead => self.after_head(t),
            Mode::InBody => self.in_body(t),
            Mode::Text => self.raw_text(t),
            Mode::InTable => self.in_table(t),
            Mode::InCaption => self.in_caption(t),
            Mode::InColumnGroup => self.in_column_group(t),
            Mode::InTableBody => self.in_table_body(t),
            Mode::InRow => self.in_row(t),
            Mode::InCell => self.in_cell(t),
            Mode::InTemplate => self.in_template(t),
            Mode::AfterBody => self.after_body(t),
            Mode::InFrameset => self.in_frameset(t),
            Mode::AfterFrameset => self.after_frameset(t),
            Mode::AfterAfterBody => self.after_after_body(t),
            Mode::AfterAfterFrameset => self.after_after_frameset(t),
        }
    }

    fn initial(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => {
                let rest = split_space(&t).1;
                if rest.is_empty() {
                    return None;
                }
                self.mode = Mode::BeforeHtml;
                Some(Token::Text(rest.to_string()))
            }
            Token::Comment(c) => {
                self.insert_comment(c, Some(Document::ROOT));
                None
            }
            Token::Doctype { name, public_id, system_id, force_quirks } => {
                self.quirks = force_quirks || quirky(&name, public_id.as_deref(), system_id.as_deref());
                let d = self.doc.create(NodeData::Doctype {
                    name,
                    public_id: public_id.unwrap_or_default(),
                    system_id: system_id.unwrap_or_default(),
                });
                self.doc.append(Document::ROOT, d);
                self.mode = Mode::BeforeHtml;
                None
            }
            t => {
                self.mode = Mode::BeforeHtml;
                Some(t)
            }
        }
    }

    fn before_html(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Doctype { .. } => return None,
            Token::Comment(c) => {
                self.insert_comment(c, Some(Document::ROOT));
                return None;
            }
            Token::Text(t) => {
                let rest = split_space(&t).1;
                if rest.is_empty() {
                    return None;
                }
                self.open_html(Attrs::new());
                return Some(Token::Text(rest.to_string()));
            }
            Token::StartTag { name, attrs, .. } if &*name == "html" => {
                self.open_html(attrs);
                return None;
            }
            Token::EndTag { ref name } if !matches!(&**name, "head" | "body" | "html" | "br") => return None,
            _ => {}
        }
        self.open_html(Attrs::new());
        Some(t)
    }

    fn before_head(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Doctype { .. } => return None,
            Token::Comment(c) => {
                self.insert_comment(c, None);
                return None;
            }
            Token::Text(t) => {
                let rest = split_space(&t).1;
                if rest.is_empty() {
                    return None;
                }
                self.open_head(Attrs::new());
                return Some(Token::Text(rest.to_string()));
            }
            Token::StartTag { ref name, .. } if &**name == "html" => return self.in_body(t),
            Token::StartTag { name, attrs, .. } if &*name == "head" => {
                self.open_head(attrs);
                return None;
            }
            Token::EndTag { ref name } if !matches!(&**name, "head" | "body" | "html" | "br") => return None,
            _ => {}
        }
        self.open_head(Attrs::new());
        Some(t)
    }

    fn in_head(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Doctype { .. } => return None,
            Token::Comment(c) => {
                self.insert_comment(c, None);
                return None;
            }
            Token::Text(t) => {
                let (space, rest) = split_space(&t);
                self.insert_text(space);
                if rest.is_empty() {
                    return None;
                }
                self.close_head();
                return Some(Token::Text(rest.to_string()));
            }
            Token::StartTag { ref name, .. } if &**name == "html" => return self.in_body(t),
            Token::StartTag { name, attrs, self_closing } => match &*name {
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.insert_void(name, attrs);
                    return None;
                }
                "title" | "noframes" | "style" | "script" => {
                    self.insert_raw(name, attrs);
                    return None;
                }
                "noscript" => {
                    if self.scripting {
                        self.insert_raw(name, attrs);
                    } else {
                        // Its content is head content; anything else ends the head.
                        self.insert(name, attrs);
                    }
                    return None;
                }
                "template" => {
                    self.insert_template(name, attrs);
                    self.formatting.push(Formatting::Marker);
                    self.frameset_ok = false;
                    self.mode = Mode::InTemplate;
                    self.templates.push(Mode::InTemplate);
                    return None;
                }
                "head" => return None,
                _ => {
                    self.leave_head_noscript();
                    self.close_head();
                    return Some(Token::StartTag { name, attrs, self_closing });
                }
            },
            Token::EndTag { ref name } => match &**name {
                "head" => {
                    self.leave_head_noscript();
                    self.close_head();
                    return None;
                }
                "noscript" => {
                    self.leave_head_noscript();
                    return None;
                }
                "template" => {
                    self.close_template();
                    return None;
                }
                "body" | "html" | "br" => {}
                _ => return None,
            },
        }
        self.leave_head_noscript();
        self.close_head();
        Some(t)
    }

    fn leave_head_noscript(&mut self) {
        if self.current_is(&["noscript"]) {
            self.stack.pop();
        }
    }

    /// Inserts a `<template>`, or with `shadowrootmode` the shadow root it stands for.
    fn insert_template(&mut self, name: Atom, attrs: Attrs) {
        let mode = attrs.iter().find(|a| &*a.name == DECLARED_SHADOW).map(|a| a.value.to_ascii_lowercase());
        let mode = mode.filter(|m| self.context.is_none() && matches!(m.as_str(), "open" | "closed"));
        let host = self.stack.last().filter(|e| e.ns == Ns::Html && can_host_shadow(&e.name)).map(|e| e.id);
        match (mode, host.filter(|&h| self.doc.shadow_root(h).is_none())) {
            (Some(mode), Some(host)) => {
                let id = self.doc.attach_shadow(host);
                self.doc.set_attr(id, DECLARED_SHADOW, &mode);
                self.stack.push(Open { id, name, ns: Ns::Html });
            }
            _ => {
                self.insert(name, attrs);
            }
        }
    }

    fn close_template(&mut self) {
        if !self.has_template() {
            return;
        }
        while self.stack.last().is_some_and(|e| e.any(IMPLIED) || e.any(IMPLIED_THOROUGHLY)) {
            self.stack.pop();
        }
        self.pop_through(&["template"]);
        self.clear_formatting_to_marker();
        self.templates.pop();
        self.reset_mode();
    }

    fn after_head(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Doctype { .. } => return None,
            Token::Comment(c) => {
                self.insert_comment(c, None);
                return None;
            }
            Token::Text(t) => {
                let (space, rest) = split_space(&t);
                self.insert_text(space);
                if rest.is_empty() {
                    return None;
                }
                self.open_body(Attrs::new());
                return Some(Token::Text(rest.to_string()));
            }
            Token::StartTag { ref name, .. } if &**name == "html" => return self.in_body(t),
            Token::StartTag { name, attrs, self_closing } => match &*name {
                "body" => {
                    self.open_body(attrs);
                    self.frameset_ok = false;
                    return None;
                }
                "frameset" => {
                    self.insert(name, attrs);
                    self.mode = Mode::InFrameset;
                    return None;
                }
                "head" => return None,
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style" | "template" | "title" => {
                    // Late head content still goes into the head.
                    if let Some(id) = self.head {
                        self.stack.push(Open { id, name: Atom::from("head"), ns: Ns::Html });
                    }
                    let again = self.in_head(Token::StartTag { name, attrs, self_closing });
                    if let Some(i) = self.head.and_then(|h| self.stack_position(h)) {
                        self.stack.remove(i);
                    }
                    return again;
                }
                _ => {
                    self.open_body(Attrs::new());
                    return Some(Token::StartTag { name, attrs, self_closing });
                }
            },
            Token::EndTag { ref name } => match &**name {
                "template" => {
                    self.close_template();
                    return None;
                }
                "body" | "html" | "br" => {}
                _ => return None,
            },
        }
        self.open_body(Attrs::new());
        Some(t)
    }

    fn raw_text(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => self.insert_text(&t),
            _ => {
                self.stack.pop();
                self.mode = self.original;
            }
        }
        None
    }

    fn body_text(&mut self, t: &str) {
        let clean;
        let t = if t.contains('\0') {
            clean = t.replace('\0', "");
            &clean
        } else {
            t
        };
        if t.is_empty() {
            return;
        }
        self.reconstruct_formatting();
        self.insert_text(t);
        if !split_space(t).1.is_empty() {
            self.frameset_ok = false;
        }
    }

    fn in_body(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => self.body_text(&t),
            Token::Comment(c) => self.insert_comment(c, None),
            Token::Doctype { .. } => {}
            Token::StartTag { name, attrs, self_closing } => return self.body_start(name, attrs, self_closing),
            Token::EndTag { name } => return self.body_end(name),
        }
        None
    }

    fn body_start(&mut self, name: Atom, attrs: Attrs, self_closing: bool) -> Option<Token> {
        match &*name {
            "html" => {
                if !self.has_template()
                    && let Some(id) = self.stack.first().map(|e| e.id)
                {
                    self.add_missing_attrs(id, attrs);
                }
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style" | "template" | "title" => {
                return self.in_head(Token::StartTag { name, attrs, self_closing });
            }
            "body" => {
                let body = self.stack.get(1).filter(|e| e.is("body")).map(|e| e.id);
                if let Some(b) = body.filter(|_| !self.has_template()) {
                    self.frameset_ok = false;
                    self.add_missing_attrs(b, attrs);
                }
            }
            "frameset" => {
                let b = self.stack.get(1).filter(|e| e.is("body")).map(|e| e.id)?;
                if self.frameset_ok {
                    self.doc.detach(b);
                    self.stack.truncate(1);
                    self.insert(name, attrs);
                    self.mode = Mode::InFrameset;
                }
            }
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog" | "dir" | "div" | "dl" | "fieldset"
            | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "main" | "menu" | "nav" | "ol" | "p" | "search" | "section"
            | "summary" | "ul" => {
                self.close_p();
                self.insert(name, attrs);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p();
                if self.current_is(HEADINGS) {
                    self.stack.pop();
                }
                self.insert(name, attrs);
            }
            "pre" | "listing" => {
                self.close_p();
                self.insert(name, attrs);
                self.skip_newline = true;
                self.frameset_ok = false;
            }
            "form" => {
                if self.form.is_some() && !self.has_template() {
                    return None;
                }
                self.close_p();
                let id = self.insert(name, attrs);
                if !self.has_template() {
                    self.form = Some(id);
                }
            }
            "li" => {
                self.close_list_item(&["li"]);
                self.insert(name, attrs);
            }
            "dd" | "dt" => {
                self.close_list_item(&["dd", "dt"]);
                self.insert(name, attrs);
            }
            "plaintext" => {
                self.close_p();
                self.insert(name, attrs);
            }
            "button" => {
                if self.in_scope(&["button"], Scope::Default) {
                    self.implied_end_tags("");
                    self.pop_through(&["button"]);
                }
                self.reconstruct_formatting();
                self.insert(name, attrs);
                self.frameset_ok = false;
            }
            "a" => {
                if let Some((_, id)) = self.active("a") {
                    self.adoption_agency("a");
                    if let Some(i) = self.formatting_position(id) {
                        self.formatting.remove(i);
                    }
                    if let Some(i) = self.stack_position(id) {
                        self.stack.remove(i);
                    }
                }
                self.open_formatting(name, attrs);
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong" | "tt" | "u" => {
                self.open_formatting(name, attrs)
            }
            "nobr" => {
                self.reconstruct_formatting();
                if self.in_scope(&["nobr"], Scope::Default) {
                    self.adoption_agency("nobr");
                }
                self.open_formatting(name, attrs);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_formatting();
                self.insert(name, attrs);
                self.formatting.push(Formatting::Marker);
                self.frameset_ok = false;
            }
            "table" => {
                if !self.quirks {
                    self.close_p();
                }
                self.insert(name, attrs);
                self.frameset_ok = false;
                self.mode = Mode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" => {
                self.reconstruct_formatting();
                self.insert_void(name, attrs);
                self.frameset_ok = false;
            }
            "input" => {
                if self.context.as_ref().is_some_and(|c| c.is("select")) {
                    return None;
                }
                if self.in_scope(&["select"], Scope::Default) {
                    self.pop_through(&["select"]);
                }
                let hidden = attrs.iter().any(|a| &*a.name == "type" && a.value.eq_ignore_ascii_case("hidden"));
                self.reconstruct_formatting();
                self.insert_void(name, attrs);
                self.frameset_ok &= hidden;
            }
            "param" | "source" | "track" => self.insert_void(name, attrs),
            "hr" => {
                self.close_p();
                if self.in_scope(&["select"], Scope::Default) {
                    self.implied_end_tags("");
                }
                self.insert_void(name, attrs);
                self.frameset_ok = false;
            }
            "image" => return Some(Token::StartTag { name: Atom::from("img"), attrs, self_closing }),
            "textarea" => {
                self.insert_raw(name, attrs);
                self.skip_newline = true;
                self.frameset_ok = false;
            }
            "xmp" => {
                self.close_p();
                self.reconstruct_formatting();
                self.frameset_ok = false;
                self.insert_raw(name, attrs);
            }
            "iframe" => {
                self.frameset_ok = false;
                self.insert_raw(name, attrs);
            }
            "noembed" => self.insert_raw(name, attrs),
            "noscript" if self.scripting => self.insert_raw(name, attrs),
            "select" => {
                if self.context.as_ref().is_some_and(|c| c.is("select")) {
                    return None;
                }
                if self.in_scope(&["select"], Scope::Default) {
                    self.pop_through(&["select"]);
                    return None;
                }
                self.reconstruct_formatting();
                self.insert(name, attrs);
                self.frameset_ok = false;
            }
            "option" => {
                if self.in_scope(&["select"], Scope::Default) {
                    self.implied_end_tags("optgroup");
                } else if self.current_is(&["option"]) {
                    self.stack.pop();
                }
                self.reconstruct_formatting();
                self.insert(name, attrs);
            }
            "optgroup" => {
                if self.in_scope(&["select"], Scope::Default) {
                    self.implied_end_tags("");
                } else if self.current_is(&["option"]) {
                    self.stack.pop();
                }
                self.reconstruct_formatting();
                self.insert(name, attrs);
            }
            "rb" | "rtc" => {
                if self.in_scope(&["ruby"], Scope::Default) {
                    self.implied_end_tags("");
                }
                self.insert(name, attrs);
            }
            "rp" | "rt" => {
                if self.in_scope(&["ruby"], Scope::Default) {
                    self.implied_end_tags("rtc");
                }
                self.insert(name, attrs);
            }
            "math" | "svg" => {
                self.reconstruct_formatting();
                let ns = if &*name == "svg" { Ns::Svg } else { Ns::MathMl };
                self.insert_ns(name, attrs, ns);
                if self_closing {
                    self.stack.pop();
                }
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" => {}
            _ => {
                self.reconstruct_formatting();
                self.insert(name, attrs);
            }
        }
        None
    }

    fn open_formatting(&mut self, name: Atom, attrs: Attrs) {
        self.reconstruct_formatting();
        let id = self.insert(name.clone(), attrs.clone());
        self.push_formatting(id, name, attrs);
    }

    fn close_list_item(&mut self, names: &[&str]) {
        self.frameset_ok = false;
        for i in (0..self.stack.len()).rev() {
            let e = &self.stack[i];
            if e.any(names) {
                let name = e.name.clone();
                self.implied_end_tags(&name);
                self.pop_through(&[&name]);
                break;
            }
            if e.special() && !e.any(&["address", "div", "p"]) {
                break;
            }
        }
        self.close_p();
    }

    fn body_end(&mut self, name: Atom) -> Option<Token> {
        match &*name {
            "template" => self.close_template(),
            "body" => {
                if self.in_scope(&["body"], Scope::Default) {
                    self.mode = Mode::AfterBody;
                }
            }
            "html" => {
                if self.in_scope(&["body"], Scope::Default) {
                    self.mode = Mode::AfterBody;
                    return Some(Token::EndTag { name });
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details" | "dialog" | "dir" | "div" | "dl"
            | "fieldset" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol"
            | "pre" | "search" | "section" | "select" | "summary" | "ul" => {
                if self.in_scope(&[&name], Scope::Default) {
                    self.implied_end_tags("");
                    self.pop_through(&[&name]);
                }
            }
            "form" => {
                if self.has_template() {
                    if self.in_scope(&["form"], Scope::Default) {
                        self.implied_end_tags("");
                        self.pop_through(&["form"]);
                    }
                } else if let Some(f) = self.form.take()
                    && self.in_scope_id(f)
                {
                    self.implied_end_tags("");
                    if let Some(i) = self.stack_position(f) {
                        self.stack.remove(i);
                    }
                }
            }
            "p" => {
                if !self.in_scope(&["p"], Scope::Button) {
                    self.insert_new("p");
                }
                self.close_p();
            }
            "li" => {
                if self.in_scope(&["li"], Scope::ListItem) {
                    self.implied_end_tags("li");
                    self.pop_through(&["li"]);
                }
            }
            "dd" | "dt" => {
                if self.in_scope(&[&name], Scope::Default) {
                    self.implied_end_tags(&name);
                    self.pop_through(&[&name]);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.in_scope(HEADINGS, Scope::Default) {
                    self.implied_end_tags("");
                    self.pop_through(HEADINGS);
                }
            }
            "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small" | "strike" | "strong" | "tt" | "u" => {
                self.adoption_agency(&name)
            }
            "applet" | "marquee" | "object" => {
                if self.in_scope(&[&name], Scope::Default) {
                    self.implied_end_tags("");
                    self.pop_through(&[&name]);
                    self.clear_formatting_to_marker();
                }
            }
            "br" => {
                self.reconstruct_formatting();
                self.insert_void(name, Attrs::new());
                self.frameset_ok = false;
            }
            _ => self.other_end_tag(&name),
        }
        None
    }

    /// Any other end tag: closes the element it matches, unless a special one is in the way.
    fn other_end_tag(&mut self, name: &str) {
        for i in (0..self.stack.len()).rev() {
            if self.stack[i].is(name) {
                self.implied_end_tags(name);
                self.stack.truncate(i.max(1));
                return;
            }
            if self.stack[i].special() {
                return;
            }
        }
    }

    // -----------------------------------------------------------------------------------
    // Tables

    /// By the body's rules, but in front of the table.
    fn foster_parented(&mut self, t: Token) -> Option<Token> {
        self.foster = true;
        let again = self.in_body(t);
        self.foster = false;
        // `image`, `</html>`: once more by the same rules.
        again.and_then(|t| if self.mode == Mode::AfterBody { Some(t) } else { self.foster_parented(t) })
    }

    fn flush_table_text(&mut self) {
        let Some(t) = self.table_text.take().filter(|t| !t.is_empty()) else { return };
        if split_space(&t).1.is_empty() {
            self.insert_text(&t);
        } else {
            self.foster_parented(Token::Text(t));
        }
    }

    fn in_table(&mut self, t: Token) -> Option<Token> {
        const CONTEXT: &[&str] = &["table", "template", "html"];
        match t {
            Token::Text(ref s) if self.current_is(&["table", "tbody", "template", "tfoot", "thead", "tr"]) => {
                self.table_text.get_or_insert_default().push_str(&s.replace('\0', ""));
                None
            }
            Token::Comment(c) => {
                self.insert_comment(c, None);
                None
            }
            Token::Doctype { .. } => None,
            Token::StartTag { ref name, ref attrs, .. } => {
                match &**name {
                    "caption" => {
                        self.pop_to(CONTEXT);
                        self.formatting.push(Formatting::Marker);
                        self.insert(name.clone(), attrs.clone());
                        self.mode = Mode::InCaption;
                    }
                    "colgroup" => {
                        self.pop_to(CONTEXT);
                        self.insert(name.clone(), attrs.clone());
                        self.mode = Mode::InColumnGroup;
                    }
                    "col" => {
                        self.pop_to(CONTEXT);
                        self.insert_new("colgroup");
                        self.mode = Mode::InColumnGroup;
                        return Some(t);
                    }
                    "tbody" | "tfoot" | "thead" => {
                        self.pop_to(CONTEXT);
                        self.insert(name.clone(), attrs.clone());
                        self.mode = Mode::InTableBody;
                    }
                    "td" | "th" | "tr" => {
                        self.pop_to(CONTEXT);
                        self.insert_new("tbody");
                        self.mode = Mode::InTableBody;
                        return Some(t);
                    }
                    "table" => {
                        if !self.in_scope(&["table"], Scope::Table) {
                            return None;
                        }
                        self.pop_through(&["table"]);
                        self.reset_mode();
                        return Some(t);
                    }
                    "style" | "script" | "template" => return self.in_head(t),
                    "input" if attrs.iter().any(|a| &*a.name == "type" && a.value.eq_ignore_ascii_case("hidden")) => {
                        self.insert_void(name.clone(), attrs.clone());
                    }
                    "form" => {
                        if self.form.is_none() && !self.has_template() {
                            self.form = Some(self.insert(name.clone(), attrs.clone()));
                            self.stack.pop();
                        }
                    }
                    _ => return self.foster_parented(t),
                }
                None
            }
            Token::EndTag { ref name } => match &**name {
                "table" => {
                    if self.in_scope(&["table"], Scope::Table) {
                        self.pop_through(&["table"]);
                        self.reset_mode();
                    }
                    None
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" => None,
                "template" => {
                    self.close_template();
                    None
                }
                _ => self.foster_parented(t),
            },
            t => self.foster_parented(t),
        }
    }

    fn in_caption(&mut self, t: Token) -> Option<Token> {
        let again = match &t {
            Token::StartTag { name, .. } => {
                matches!(&**name, "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr")
            }
            Token::EndTag { name } => match &**name {
                "caption" => false,
                "table" => true,
                "body" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" => return None,
                _ => return self.in_body(t),
            },
            _ => return self.in_body(t),
        };
        if matches!(t, Token::StartTag { .. }) && !again {
            return self.in_body(t);
        }
        if !self.in_scope(&["caption"], Scope::Table) {
            return None;
        }
        self.implied_end_tags("");
        self.pop_through(&["caption"]);
        self.clear_formatting_to_marker();
        self.mode = Mode::InTable;
        again.then_some(t)
    }

    fn in_column_group(&mut self, t: Token) -> Option<Token> {
        let t = match t {
            Token::Text(t) => {
                let (space, rest) = split_space(&t);
                self.insert_text(space);
                if rest.is_empty() {
                    return None;
                }
                Token::Text(rest.to_string())
            }
            Token::Comment(c) => {
                self.insert_comment(c, None);
                return None;
            }
            Token::Doctype { .. } => return None,
            Token::StartTag { ref name, ref attrs, .. } => match &**name {
                "html" => return self.in_body(t),
                "col" => {
                    self.insert_void(name.clone(), attrs.clone());
                    return None;
                }
                "template" => return self.in_head(t),
                _ => t,
            },
            Token::EndTag { ref name } => match &**name {
                "colgroup" => {
                    if self.current_is(&["colgroup"]) {
                        self.stack.pop();
                        self.mode = Mode::InTable;
                    }
                    return None;
                }
                "col" => return None,
                "template" => return self.in_head(t),
                _ => t,
            },
        };
        if !self.current_is(&["colgroup"]) {
            return None;
        }
        self.stack.pop();
        self.mode = Mode::InTable;
        Some(t)
    }

    fn in_table_body(&mut self, t: Token) -> Option<Token> {
        const CONTEXT: &[&str] = &["tbody", "tfoot", "thead", "template", "html"];
        let again = match &t {
            Token::StartTag { name, attrs, .. } => match &**name {
                "tr" => {
                    self.pop_to(CONTEXT);
                    self.insert(name.clone(), attrs.clone());
                    self.mode = Mode::InRow;
                    return None;
                }
                "th" | "td" => {
                    self.pop_to(CONTEXT);
                    self.insert_new("tr");
                    self.mode = Mode::InRow;
                    return Some(t);
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => true,
                _ => return self.in_table(t),
            },
            Token::EndTag { name } => match &**name {
                "tbody" | "tfoot" | "thead" => {
                    if !self.in_scope(&[name], Scope::Table) {
                        return None;
                    }
                    false
                }
                "table" => true,
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => return None,
                _ => return self.in_table(t),
            },
            _ => return self.in_table(t),
        };
        if !self.in_scope(&["tbody", "tfoot", "thead"], Scope::Table) {
            return None;
        }
        self.pop_to(CONTEXT);
        self.stack.pop();
        self.mode = Mode::InTable;
        again.then_some(t)
    }

    fn in_row(&mut self, t: Token) -> Option<Token> {
        const CONTEXT: &[&str] = &["tr", "template", "html"];
        let again = match &t {
            Token::StartTag { name, attrs, .. } => match &**name {
                "th" | "td" => {
                    self.pop_to(CONTEXT);
                    self.insert(name.clone(), attrs.clone());
                    self.mode = Mode::InCell;
                    self.formatting.push(Formatting::Marker);
                    return None;
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => true,
                _ => return self.in_table(t),
            },
            Token::EndTag { name } => match &**name {
                "tr" => false,
                "table" => true,
                "tbody" | "tfoot" | "thead" => {
                    if !self.in_scope(&[name], Scope::Table) {
                        return None;
                    }
                    true
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => return None,
                _ => return self.in_table(t),
            },
            _ => return self.in_table(t),
        };
        if !self.in_scope(&["tr"], Scope::Table) {
            return None;
        }
        self.pop_to(CONTEXT);
        self.stack.pop();
        self.mode = Mode::InTableBody;
        again.then_some(t)
    }

    fn close_cell(&mut self) {
        self.implied_end_tags("");
        self.pop_through(&["td", "th"]);
        self.clear_formatting_to_marker();
        self.mode = Mode::InRow;
    }

    fn in_cell(&mut self, t: Token) -> Option<Token> {
        match &t {
            Token::StartTag { name, .. }
                if matches!(&**name, "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr") =>
            {
                if !self.in_scope(&["td", "th"], Scope::Table) {
                    return None;
                }
                self.close_cell();
                Some(t)
            }
            Token::EndTag { name } => match &**name {
                "td" | "th" => {
                    if self.in_scope(&[name], Scope::Table) {
                        self.implied_end_tags("");
                        self.pop_through(&[name]);
                        self.clear_formatting_to_marker();
                        self.mode = Mode::InRow;
                    }
                    None
                }
                "body" | "caption" | "col" | "colgroup" | "html" => None,
                "table" | "tbody" | "tfoot" | "thead" | "tr" => {
                    if !self.in_scope(&[name], Scope::Table) {
                        return None;
                    }
                    self.close_cell();
                    Some(t)
                }
                _ => self.in_body(t),
            },
            _ => self.in_body(t),
        }
    }

    // -----------------------------------------------------------------------------------
    // Templates, framesets and the end

    fn in_template(&mut self, t: Token) -> Option<Token> {
        let mode = match &t {
            Token::StartTag { name, .. } => match &**name {
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style" | "template" | "title" => {
                    return self.in_head(t);
                }
                "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                "col" => Mode::InColumnGroup,
                "tr" => Mode::InTableBody,
                "td" | "th" => Mode::InRow,
                _ => Mode::InBody,
            },
            Token::EndTag { name } => {
                if &**name == "template" {
                    self.close_template();
                }
                return None;
            }
            _ => return self.in_body(t),
        };
        self.templates.pop();
        self.templates.push(mode);
        self.mode = mode;
        Some(t)
    }

    fn after_body(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(ref s) if split_space(s).1.is_empty() => return self.in_body(t),
            Token::Comment(c) => {
                let html = self.stack.first().map(|e| e.id);
                self.insert_comment(c, html);
                return None;
            }
            Token::Doctype { .. } => return None,
            Token::StartTag { ref name, .. } if &**name == "html" => return self.in_body(t),
            Token::EndTag { ref name } if &**name == "html" => {
                if self.context.is_none() {
                    self.mode = Mode::AfterAfterBody;
                }
                return None;
            }
            _ => {}
        }
        self.mode = Mode::InBody;
        Some(t)
    }

    /// Only white space counts between and after frames.
    fn frameset_text(&mut self, t: &str) {
        let space: String = t.chars().filter(|c| is_space(*c)).collect();
        self.insert_text(&space);
    }

    fn in_frameset(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => self.frameset_text(&t),
            Token::Comment(c) => self.insert_comment(c, None),
            Token::Doctype { .. } => {}
            Token::StartTag { ref name, ref attrs, .. } => match &**name {
                "html" => return self.in_body(t),
                "frameset" => {
                    self.insert(name.clone(), attrs.clone());
                }
                "frame" => self.insert_void(name.clone(), attrs.clone()),
                "noframes" => return self.in_head(t),
                _ => {}
            },
            Token::EndTag { name } => {
                if &*name == "frameset" && self.stack.len() > 1 {
                    self.stack.pop();
                    if self.context.is_none() && !self.current_is(&["frameset"]) {
                        self.mode = Mode::AfterFrameset;
                    }
                }
            }
        }
        None
    }

    fn after_frameset(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => self.frameset_text(&t),
            Token::Comment(c) => self.insert_comment(c, None),
            Token::StartTag { ref name, .. } => match &**name {
                "html" => return self.in_body(t),
                "noframes" => return self.in_head(t),
                _ => {}
            },
            Token::EndTag { name } if &*name == "html" => self.mode = Mode::AfterAfterFrameset,
            _ => {}
        }
        None
    }

    fn after_after_body(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Comment(c) => {
                self.insert_comment(c, Some(Document::ROOT));
                None
            }
            Token::Doctype { .. } => None,
            Token::Text(ref s) if split_space(s).1.is_empty() => self.in_body(t),
            Token::StartTag { ref name, .. } if &**name == "html" => self.in_body(t),
            t => {
                self.mode = Mode::InBody;
                Some(t)
            }
        }
    }

    fn after_after_frameset(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Comment(c) => self.insert_comment(c, Some(Document::ROOT)),
            Token::Text(t) => self.frameset_text(&t),
            Token::StartTag { ref name, .. } => match &**name {
                "html" => return self.in_body(t),
                "noframes" => return self.in_head(t),
                _ => {}
            },
            _ => {}
        }
        None
    }

    // -----------------------------------------------------------------------------------
    // SVG and MathML

    fn is_foreign(&self, t: &Token) -> bool {
        let Some(e) = self.adjusted_current() else { return false };
        if e.ns == Ns::Html {
            return false;
        }
        let start = match t {
            Token::StartTag { name, .. } => Some(&**name),
            _ => None,
        };
        let text = matches!(t, Token::Text(_));
        if e.ns == Ns::MathMl && is_mathml_text(&e.name) && (text || start.is_some_and(|n| !matches!(n, "mglyph" | "malignmark"))) {
            return false;
        }
        if e.ns == Ns::MathMl && &*e.name == "annotation-xml" && start == Some("svg") {
            return false;
        }
        !(self.holds_html(e) && (text || start.is_some()))
    }

    /// An "HTML integration point".
    fn holds_html(&self, e: &Open) -> bool {
        match e.ns {
            Ns::Html => false,
            Ns::Svg => matches!(&*e.name, "foreignobject" | "desc" | "title"),
            Ns::MathMl => {
                &*e.name == "annotation-xml"
                    && self
                        .doc
                        .element(e.id)
                        .and_then(|d| d.attr("encoding"))
                        .is_some_and(|v| v.eq_ignore_ascii_case("text/html") || v.eq_ignore_ascii_case("application/xhtml+xml"))
            }
        }
    }

    fn foreign(&mut self, t: Token) -> Option<Token> {
        match t {
            Token::Text(t) => {
                self.insert_text(&t.replace('\0', "\u{FFFD}"));
                if t.chars().any(|c| !is_space(c) && c != '\0') {
                    self.frameset_ok = false;
                }
            }
            Token::Comment(c) => self.insert_comment(c, None),
            Token::Doctype { .. } => {}
            Token::StartTag { ref name, ref attrs, self_closing } => {
                let html = match &**name {
                    "b" | "big" | "blockquote" | "body" | "br" | "center" | "code" | "dd" | "div" | "dl" | "dt" | "em" | "embed" | "h1"
                    | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "hr" | "i" | "img" | "li" | "listing" | "menu" | "meta" | "nobr"
                    | "ol" | "p" | "pre" | "ruby" | "s" | "small" | "span" | "strong" | "strike" | "sub" | "sup" | "table" | "tt" | "u"
                    | "ul" | "var" => true,
                    "font" => attrs.iter().any(|a| matches!(&*a.name, "color" | "face" | "size")),
                    _ => false,
                };
                if html {
                    self.leave_foreign();
                    return self.html(t);
                }
                let ns = self.adjusted_current().map_or(Ns::Html, |e| e.ns);
                self.insert_ns(name.clone(), attrs.clone(), ns);
                if self_closing {
                    self.stack.pop();
                }
            }
            Token::EndTag { ref name } => {
                if matches!(&**name, "br" | "p") {
                    self.leave_foreign();
                    return self.html(t);
                }
                for i in (1..self.stack.len()).rev() {
                    if self.stack[i].ns == Ns::Html {
                        return self.html(t);
                    }
                    if self.stack[i].name == *name {
                        self.stack.truncate(i);
                        break;
                    }
                }
            }
        }
        None
    }

    fn leave_foreign(&mut self) {
        while self.stack.len() > 1 {
            let Some(e) = self.stack.last() else { return };
            if e.ns == Ns::Html || self.holds_html(e) || e.ns == Ns::MathMl && is_mathml_text(&e.name) {
                return;
            }
            self.stack.pop();
        }
    }
}
