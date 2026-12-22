//! Tree construction with the error recovery that real-world markup relies on.

use smallvec::SmallVec;

use crate::dom::{Atom, Attr, Document, ElementData, NodeData, NodeId};
use crate::tokenizer::{Token, Tokenizer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    AfterBody,
}

fn is_void(n: &str) -> bool {
    matches!(
        n,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
            | "basefont"
            | "bgsound"
            | "frame"
            | "keygen"
    )
}

fn is_head_element(n: &str) -> bool {
    matches!(n, "base" | "basefont" | "bgsound" | "link" | "meta" | "title" | "style" | "script" | "noscript" | "template")
}

/// Start tags that close an open `<p>` in button scope.
fn closes_p(n: &str) -> bool {
    matches!(
        n,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "listing"
            | "section"
            | "summary"
            | "table"
            | "ul"
            | "li"
            | "dd"
            | "dt"
            | "plaintext"
            | "xmp"
            | "search"
    )
}

/// The spec's "special" category: generic end tags never pop past these.
fn is_special(n: &str) -> bool {
    closes_p(n)
        || matches!(
            n,
            "applet"
                | "area"
                | "base"
                | "basefont"
                | "bgsound"
                | "body"
                | "br"
                | "button"
                | "caption"
                | "col"
                | "colgroup"
                | "embed"
                | "frame"
                | "frameset"
                | "head"
                | "html"
                | "iframe"
                | "img"
                | "input"
                | "link"
                | "marquee"
                | "meta"
                | "noembed"
                | "noframes"
                | "noscript"
                | "object"
                | "param"
                | "script"
                | "select"
                | "source"
                | "style"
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
                | "wbr"
        )
}

/// Elements with optional end tags, closed by "generate implied end tags".
fn implied_end(n: &str) -> bool {
    matches!(n, "dd" | "dt" | "li" | "optgroup" | "option" | "p" | "rb" | "rp" | "rt" | "rtc")
}

fn heading(n: &str) -> bool {
    matches!(n, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

#[derive(Clone, Copy)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

fn scope_boundary(n: &str, scope: Scope) -> bool {
    let base = matches!(n, "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee" | "object" | "template" | "svg" | "math");
    match scope {
        Scope::Default => base,
        Scope::ListItem => base || matches!(n, "ol" | "ul"),
        Scope::Button => base || n == "button",
        Scope::Table => matches!(n, "html" | "table" | "template"),
    }
}

pub struct TreeBuilder {
    doc: Document,
    mode: Mode,
    stack: Vec<NodeId>,
    head: Option<NodeId>,
    body: Option<NodeId>,
    /// Depth inside `<svg>`/`<math>`, where `/>` self-closes any element.
    foreign: usize,
    /// A head element (e.g. a late `<title>`) reopened the head after `</head>`.
    reopened_head: bool,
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
            mode: Mode::BeforeHtml,
            stack: Vec::with_capacity(64),
            head: None,
            body: None,
            foreign: 0,
            reopened_head: false,
        }
    }

    /// Builds body content on its own (`innerHTML`); `foreign`: inside SVG or MathML.
    pub fn fragment(foreign: bool) -> Self {
        let mut b = Self::new();
        b.ensure_body();
        b.foreign = foreign as usize;
        b
    }

    pub fn run(mut self, tokens: Tokenizer<'_>) -> Document {
        for t in tokens {
            self.process(t);
        }
        self.ensure_body();
        self.doc
    }

    fn current(&self) -> NodeId {
        *self.stack.last().unwrap_or(&Document::ROOT)
    }

    fn name(&self, id: NodeId) -> &str {
        self.doc.element(id).map_or("", |e| &e.name)
    }

    fn current_name(&self) -> &str {
        self.name(self.current())
    }

    fn create_element(&mut self, name: Atom, attrs: SmallVec<[Attr; 4]>) -> NodeId {
        self.doc.create(NodeData::Element(ElementData::new(name, attrs)))
    }

    fn insert(&mut self, name: Atom, attrs: SmallVec<[Attr; 4]>, push: bool) -> NodeId {
        let parent = self.current();
        let id = self.create_element(name, attrs);
        self.doc.append(parent, id);
        if push {
            self.stack.push(id);
        }
        id
    }

    fn ensure_html(&mut self) {
        if self.mode == Mode::BeforeHtml {
            let html = self.create_element(Atom::from("html"), SmallVec::new());
            self.doc.append(Document::ROOT, html);
            self.stack.push(html);
            self.mode = Mode::BeforeHead;
        }
    }

    fn ensure_head(&mut self) {
        self.ensure_html();
        if self.mode == Mode::BeforeHead {
            let head = self.insert(Atom::from("head"), SmallVec::new(), true);
            self.head = Some(head);
            self.mode = Mode::InHead;
        }
    }

    fn ensure_body(&mut self) {
        self.ensure_head();
        if self.mode == Mode::InHead {
            self.pop_until_name("head");
            self.mode = Mode::AfterHead;
        }
        if self.mode == Mode::AfterHead {
            let body = self.insert(Atom::from("body"), SmallVec::new(), true);
            self.body = Some(body);
            self.mode = Mode::InBody;
        }
    }

    fn in_scope(&self, name: &str, scope: Scope) -> bool {
        for &n in self.stack.iter().rev() {
            let nn = self.name(n);
            if nn == name {
                return true;
            }
            if scope_boundary(nn, scope) {
                return false;
            }
        }
        false
    }

    fn pop_until_name(&mut self, name: &str) {
        while let Some(n) = self.stack.pop() {
            if self.name(n) == name {
                break;
            }
        }
    }

    fn pop_until(&mut self, pred: impl Fn(&str) -> bool) {
        while let Some(&n) = self.stack.last() {
            let done = pred(self.name(n));
            self.stack.pop();
            if done {
                break;
            }
        }
    }

    fn generate_implied_end_tags(&mut self, except: Option<&str>) {
        while self.stack.len() > 1 {
            let n = self.current_name();
            if implied_end(n) && Some(n) != except {
                self.stack.pop();
            } else {
                break;
            }
        }
    }

    fn close_p_if_open(&mut self) {
        if self.in_scope("p", Scope::Button) {
            self.generate_implied_end_tags(Some("p"));
            self.pop_until_name("p");
        }
    }

    fn insert_text(&mut self, text: &str) {
        let parent = self.current();
        self.doc.append_text(parent, text);
    }

    fn process(&mut self, token: Token) {
        match token {
            Token::Doctype { .. } => {
                if self.mode == Mode::BeforeHtml && !self.doc.has_doctype {
                    self.doc.has_doctype = true;
                    let name = match &token {
                        Token::Doctype { name } => name.clone(),
                        _ => unreachable!(),
                    };
                    let d = self.doc.create(NodeData::Doctype { name });
                    self.doc.append(Document::ROOT, d);
                }
            }
            Token::Comment(c) => {
                let parent = if self.mode == Mode::BeforeHtml { Document::ROOT } else { self.current() };
                let id = self.doc.create(NodeData::Comment(c));
                self.doc.append(parent, id);
            }
            Token::Text(t) => self.text(t),
            Token::StartTag { name, attrs, self_closing } => self.start_tag(name, attrs, self_closing),
            Token::EndTag { name } => self.end_tag(name),
        }
    }

    fn text(&mut self, t: String) {
        match self.mode {
            Mode::BeforeHtml | Mode::BeforeHead | Mode::InHead | Mode::AfterHead => {
                // Leading whitespace before content is dropped (or kept in head/raw text).
                let in_raw = matches!(self.current_name(), "title" | "style" | "script" | "noscript" | "template");
                if in_raw {
                    self.insert_text(&t);
                    return;
                }
                let trimmed = t.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
                if trimmed.is_empty() {
                    if self.mode != Mode::BeforeHtml && self.mode != Mode::BeforeHead {
                        self.insert_text(&t);
                    }
                    return;
                }
                self.ensure_body();
                self.insert_text(trimmed);
            }
            Mode::InBody => self.insert_text(&t),
            Mode::AfterBody => {
                if let Some(b) = self.body {
                    self.doc.append_text(b, &t);
                }
            }
        }
    }

    fn start_tag(&mut self, name: Atom, attrs: SmallVec<[Attr; 4]>, self_closing: bool) {
        let n: &str = &name;
        match n {
            "html" => {
                self.ensure_html();
                // Merge attributes onto the existing <html>.
                if let Some(&html) = self.stack.first()
                    && let NodeData::Element(e) = &mut self.doc.node_mut(html).data
                {
                    for a in attrs {
                        if e.attr(&a.name).is_none() {
                            e.attrs.push(a);
                        }
                    }
                }
                return;
            }
            "head" => {
                self.ensure_html();
                if self.mode == Mode::BeforeHead {
                    let head = self.insert(name, attrs, true);
                    self.head = Some(head);
                    self.mode = Mode::InHead;
                }
                return;
            }
            "body" => {
                if self.body.is_none() {
                    self.ensure_head();
                    if self.mode == Mode::InHead {
                        self.pop_until_name("head");
                    }
                    let body = self.insert(name, attrs, true);
                    self.body = Some(body);
                    self.mode = Mode::InBody;
                } else if let Some(b) = self.body
                    && let NodeData::Element(e) = &mut self.doc.node_mut(b).data
                {
                    for a in attrs {
                        if e.attr(&a.name).is_none() {
                            e.attrs.push(a);
                        }
                    }
                }
                return;
            }
            "frameset" => return,
            _ => {}
        }

        if is_head_element(n) && matches!(self.mode, Mode::BeforeHtml | Mode::BeforeHead | Mode::InHead | Mode::AfterHead) {
            self.ensure_head();
            // After </head>, head elements still go into the head element.
            let reopened = self.mode == Mode::AfterHead;
            if reopened && let Some(h) = self.head {
                self.stack.push(h);
            }
            let void = is_void(n);
            let raw = matches!(n, "title" | "style" | "script" | "noscript" | "template");
            self.insert(name, attrs, !void);
            if reopened && void {
                self.stack.pop();
            }
            if raw && reopened {
                // Its end tag pops the element, then the head again.
                self.mode = Mode::InHead;
                self.reopened_head = true;
            }
            return;
        }

        if self.mode != Mode::InBody {
            self.ensure_body();
        }
        if self.mode == Mode::AfterBody {
            self.mode = Mode::InBody;
            if let Some(b) = self.body
                && !self.stack.contains(&b)
            {
                self.stack.push(b);
            }
        }

        if self.foreign > 0 {
            let push = !self_closing;
            self.insert(name.clone(), attrs, push);
            if push && matches!(n, "svg" | "math") {
                self.foreign += 1;
            }
            return;
        }

        // Implicit closes.
        if closes_p(n) {
            self.close_p_if_open();
        }
        match n {
            _ if heading(n) => {
                if heading(self.current_name()) {
                    self.stack.pop();
                }
            }
            "li" => self.close_list_item(&["li"], Scope::ListItem),
            "dd" | "dt" => self.close_list_item(&["dd", "dt"], Scope::Default),
            "option" => {
                if self.current_name() == "option" {
                    self.stack.pop();
                }
            }
            "optgroup" => {
                if self.current_name() == "option" {
                    self.stack.pop();
                }
                if self.current_name() == "optgroup" {
                    self.stack.pop();
                }
            }
            "a" => {
                // Nested anchors are not allowed: close the open one.
                if self.in_scope("a", Scope::Default) {
                    self.pop_until_name("a");
                }
            }
            "button" => {
                if self.in_scope("button", Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_name("button");
                }
            }
            "tr" => {
                self.close_table_cell();
                if self.in_scope("tr", Scope::Table) {
                    self.pop_until_name("tr");
                }
                if self.current_name() == "table" {
                    self.insert(Atom::from("tbody"), SmallVec::new(), true);
                }
            }
            "td" | "th" => {
                self.close_table_cell();
                if matches!(self.current_name(), "table" | "tbody" | "thead" | "tfoot") {
                    if self.current_name() == "table" {
                        self.insert(Atom::from("tbody"), SmallVec::new(), true);
                    }
                    self.insert(Atom::from("tr"), SmallVec::new(), true);
                }
            }
            "tbody" | "thead" | "tfoot" | "caption" | "colgroup" => {
                if self.in_scope("table", Scope::Table) {
                    self.pop_until(|x| x == "table");
                    // Re-open the table we just popped to.
                    self.reopen_last_table();
                }
            }
            "table" => {}
            "select" => {}
            _ => {}
        }

        if matches!(n, "svg" | "math") && !self_closing {
            self.foreign += 1;
        }
        let void = is_void(n) || (self_closing && matches!(n, "svg" | "math"));
        self.insert(name, attrs, !void);
    }

    fn reopen_last_table(&mut self) {
        // pop_until removed the table; push it back as the current node.
        let current = self.current();
        let table = self.doc.children(current).filter(|&c| self.name(c) == "table").last();
        if let Some(t) = table {
            self.stack.push(t);
        }
    }

    fn close_table_cell(&mut self) {
        if self.in_scope("td", Scope::Table) || self.in_scope("th", Scope::Table) {
            self.generate_implied_end_tags(None);
            self.pop_until(|x| x == "td" || x == "th");
        }
    }

    fn close_list_item(&mut self, names: &[&str], scope: Scope) {
        for i in (0..self.stack.len()).rev() {
            let n = self.name(self.stack[i]).to_string();
            if names.contains(&n.as_str()) {
                if self.stack[i..].iter().all(|&s| {
                    let sn = self.name(s);
                    names.contains(&sn) || !is_special(sn) || matches!(sn, "address" | "div" | "p")
                }) {
                    self.generate_implied_end_tags(Some(&n));
                    self.stack.truncate(i);
                }
                return;
            }
            if is_special(&n) && !matches!(n.as_str(), "address" | "div" | "p") {
                return;
            }
            if scope_boundary(&n, scope) {
                return;
            }
        }
    }

    fn end_tag(&mut self, name: Atom) {
        let n: &str = &name;
        match n {
            "head" => {
                if self.mode == Mode::InHead {
                    self.pop_until_name("head");
                    self.mode = Mode::AfterHead;
                }
                return;
            }
            "body" | "html" => {
                if self.body.is_some() {
                    self.mode = Mode::AfterBody;
                }
                return;
            }
            "br" => {
                self.ensure_body();
                self.insert(Atom::from("br"), SmallVec::new(), false);
                return;
            }
            _ => {}
        }

        // Head-element end tags while in head (or reopened head after </head>).
        if self.mode == Mode::InHead {
            if self.current_name() == n {
                self.stack.pop();
                // A head element reopened after </head>: pop back out of head.
                if self.reopened_head && self.current_name() == "head" {
                    self.stack.pop();
                    self.mode = Mode::AfterHead;
                    self.reopened_head = false;
                }
            }
            return;
        }
        if matches!(self.mode, Mode::BeforeHtml | Mode::BeforeHead | Mode::AfterHead) {
            return;
        }

        if self.foreign > 0 && matches!(n, "svg" | "math") {
            self.foreign -= 1;
        }

        match n {
            "p" => {
                if !self.in_scope("p", Scope::Button) {
                    // "</p>" with no open p inserts an empty one.
                    self.insert(Atom::from("p"), SmallVec::new(), false);
                    return;
                }
                self.generate_implied_end_tags(Some("p"));
                self.pop_until_name("p");
            }
            "li" => {
                if self.in_scope("li", Scope::ListItem) {
                    self.generate_implied_end_tags(Some("li"));
                    self.pop_until_name("li");
                }
            }
            "dd" | "dt" => {
                if self.in_scope(n, Scope::Default) {
                    self.generate_implied_end_tags(Some(n));
                    self.pop_until_name(n);
                }
            }
            _ if heading(n) => {
                if ["h1", "h2", "h3", "h4", "h5", "h6"].iter().any(|h| self.in_scope(h, Scope::Default)) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(heading);
                }
            }
            "table" => {
                if self.in_scope("table", Scope::Table) {
                    self.pop_until_name("table");
                }
            }
            "tr" | "td" | "th" | "tbody" | "thead" | "tfoot" => {
                if self.in_scope(n, Scope::Table) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_name(n);
                }
            }
            _ if closes_p(n) || matches!(n, "button" | "applet" | "marquee" | "object" | "select") => {
                if self.in_scope(n, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until_name(n);
                }
            }
            _ => self.any_other_end_tag(n),
        }
    }

    /// The spec's "any other end tag" steps: pop to the matching element unless a special
    /// element is in the way, in which case the tag is ignored.
    fn any_other_end_tag(&mut self, n: &str) {
        for i in (0..self.stack.len()).rev() {
            let sn = self.name(self.stack[i]);
            if sn == n {
                let sn = sn.to_string();
                self.generate_implied_end_tags(Some(&sn));
                self.stack.truncate(i);
                return;
            }
            if is_special(sn) {
                return;
            }
        }
    }
}
