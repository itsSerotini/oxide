//! CSS Syntax Level 3 parsing (§5): component values, rules and declarations.

use std::sync::{Arc, OnceLock};

use url::Url;

use crate::container::ContainerQuery;
use crate::media::MediaList;
use crate::selector::{self, Selector};
use crate::tokenizer::{Token, Tokenizer};

#[derive(Debug, Clone, PartialEq)]
pub enum ComponentValue {
    Token(Token),
    Function {
        name: String,
        args: Vec<ComponentValue>,
    },
    /// A `[]`, `()` or `{}` block.
    Block {
        open: char,
        contents: Vec<ComponentValue>,
    },
}

impl ComponentValue {
    pub fn is_ws(&self) -> bool {
        matches!(self, ComponentValue::Token(Token::Whitespace))
    }

    pub fn ident(&self) -> Option<&str> {
        match self {
            ComponentValue::Token(Token::Ident(s)) => Some(s),
            _ => None,
        }
    }

    pub fn to_css(&self, out: &mut String) {
        match self {
            ComponentValue::Token(t) => t.to_css(out),
            ComponentValue::Function { name, args } => {
                out.push_str(name);
                out.push('(');
                args.iter().for_each(|a| a.to_css(out));
                out.push(')');
            }
            ComponentValue::Block { open, contents } => {
                out.push(*open);
                contents.iter().for_each(|a| a.to_css(out));
                out.push(match open {
                    '[' => ']',
                    '(' => ')',
                    _ => '}',
                });
            }
        }
    }
}

pub fn to_css(values: &[ComponentValue]) -> String {
    let mut s = String::new();
    values.iter().for_each(|v| v.to_css(&mut s));
    s
}

#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// Lower-cased, except custom properties (`--x`) which are case-sensitive.
    pub name: String,
    pub value: Vec<ComponentValue>,
    pub important: bool,
}

/// A sheet's text, with the URL its relative URLs resolve against.
#[derive(Debug)]
struct Source {
    text: Arc<str>,
    base: Option<Url>,
}

/// A style rule's declarations: a piece of the sheet's text until something needs them.
/// Pages bring tens of thousands of rules and use a few hundred; as parsed values, the
/// unused ones took over 20 times the memory of their text.
#[derive(Debug, Clone)]
pub struct Block {
    source: Arc<Source>,
    start: u32,
    end: u32,
    parsed: OnceLock<Box<[Declaration]>>,
}

impl Block {
    /// The text between the braces.
    pub fn text(&self) -> &str {
        self.source.text.get(self.start as usize..self.end as usize).unwrap_or("")
    }

    /// The declarations, parsed the first time they're asked for and then kept.
    pub fn declarations(&self) -> &[Declaration] {
        self.parsed.get_or_init(|| self.parse().into())
    }

    fn parse(&self) -> Vec<Declaration> {
        let mut out = parse_style_attribute(self.text());
        if let Some(base) = &self.source.base {
            out.iter_mut().for_each(|d| absolutize(&mut d.value, base));
        }
        out
    }

    /// Whether `test` holds for any declaration. Doesn't keep what it parses.
    pub fn any(&self, test: impl FnMut(&Declaration) -> bool) -> bool {
        match self.parsed.get() {
            Some(d) => d.iter().any(test),
            None => self.parse().iter().any(test),
        }
    }
}

/// Resolves every `url()` in a value against the sheet's own URL (CSS Values §4.5), so
/// later lookups don't need to know which sheet a value came from.
fn absolutize(v: &mut [ComponentValue], base: &Url) {
    for c in v {
        match c {
            ComponentValue::Token(Token::Url(u)) => {
                if let Ok(a) = base.join(u) {
                    *u = a.to_string();
                }
            }
            ComponentValue::Function { name, args } if name == "url" => {
                for a in args.iter_mut() {
                    if let ComponentValue::Token(Token::String(u)) = a
                        && let Ok(abs) = base.join(u)
                    {
                        *u = abs.to_string();
                    }
                }
            }
            ComponentValue::Function { args, .. } => absolutize(args, base),
            ComponentValue::Block { contents, .. } => absolutize(contents, base),
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub block: Block,
    /// The `@container` and `@scope` rules it is in.
    pub within: Option<Arc<Within>>,
}

/// What holds only for some elements, unlike `@media`: the innermost rule of that kind, and
/// those around it.
#[derive(Debug)]
pub struct Within {
    pub rule: Condition,
    pub outer: Option<Arc<Within>>,
}

#[derive(Debug)]
pub enum Condition {
    Container(ContainerQuery),
    Scope(Scope),
}

/// `@scope (start) to (end)`.
#[derive(Debug)]
pub struct Scope {
    /// `None`: what the sheet belongs to.
    pub start: Option<Vec<Selector>>,
    pub end: Option<Vec<Selector>>,
}

/// The name of a cascade layer: `a.b` is `b` in `a`. One without a name has a name that no
/// other has.
pub type LayerName = Vec<Arc<str>>;

#[derive(Debug, Clone)]
pub enum Rule {
    Style(StyleRule),
    Media {
        media: MediaList,
        rules: Vec<Rule>,
    },
    /// `@layer name { … }`.
    Layer {
        name: LayerName,
        rules: Vec<Rule>,
    },
    /// `@layer a, b;`: only their order.
    Layers(Vec<LayerName>),
    Import {
        url: String,
        media: MediaList,
        layer: Option<LayerName>,
        /// The layers that come before what is imported: a sheet of its own.
        before: Option<Arc<Vec<Rule>>>,
    },
    /// `@font-face`: its descriptors as declarations (`font-family`, `src`,
    /// `font-weight`, `font-style`).
    FontFace(Vec<Declaration>),
    /// `@keyframes <name>`.
    Keyframes(String, Arc<[Keyframe]>),
    /// `@counter-style <name>`.
    CounterStyle(String, Arc<crate::counters::CounterStyle>),
    /// `@property <name>`.
    Property(String, Arc<crate::style::Registration>),
}

/// One block of `@keyframes`.
#[derive(Debug, Clone)]
pub struct Keyframe {
    /// 0 to 1, for each of its selectors.
    pub offsets: Vec<f32>,
    pub block: Block,
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    /// Shared: a page keeps many copies of a sheet, one per snapshot that uses it.
    pub rules: Arc<Vec<Rule>>,
    /// Media conditions the whole sheet applies under (a `<link media>` or `<style media>`,
    /// and the `@import` lists that led to it). All must match.
    pub conditions: Vec<MediaList>,
    /// The layer it was imported into.
    pub layer: LayerName,
    /// The parent of the `<style>` or `<link>`, if a rule asks for it (`@scope` without a start).
    pub owner: Option<oxide_html::NodeId>,
    /// The browser's own, for this page: its important rules beat all of the page's.
    pub over_all: bool,
}

impl Stylesheet {
    /// All `@import` URLs (top level only, as the spec requires).
    pub fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        self.rules.iter().filter_map(|r| match r {
            Rule::Import { url, media, layer, before } => {
                Some(Import { url, media, layer: layer.as_deref().unwrap_or_default(), before: before.as_ref() })
            }
            _ => None,
        })
    }

    /// Whether the two are the same rules under the same conditions.
    pub fn is_same(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.rules, &o.rules)
            && self.conditions == o.conditions
            && self.layer == o.layer
            && self.owner == o.owner
            && self.over_all == o.over_all
    }

    /// Whether a layer in it, right at the top, has no name.
    pub(crate) fn has_unnamed_layers(&self) -> bool {
        self.rules.iter().any(|r| matches!(r, Rule::Layer { name, .. } if name.iter().any(|n| n.starts_with('\u{1}'))))
    }

    /// Whether a rule in it is about what the sheet belongs to.
    pub fn asks_for_owner(&self) -> bool {
        fn asks(within: &Option<Arc<Within>>) -> bool {
            std::iter::successors(within.as_ref(), |w| w.outer.as_ref())
                .any(|w| matches!(&w.rule, Condition::Scope(Scope { start: None, .. })))
        }
        fn any(rules: &[Rule]) -> bool {
            rules.iter().any(|r| if let Rule::Style(s) = r { asks(&s.within) } else { any(r.inside()) })
        }
        any(&self.rules)
    }

    /// Whether the sheet applies in `ctx` (its own conditions; `@media` rules inside it
    /// are evaluated per rule).
    pub fn applies(&self, ctx: &crate::media::MediaContext) -> bool {
        self.conditions.iter().all(|m| m.matches(ctx))
    }

    pub fn style_rule_count(&self) -> usize {
        fn count(rules: &[Rule]) -> usize {
            rules.iter().map(|r| if matches!(r, Rule::Style(_)) { 1 } else { count(r.inside()) }).sum()
        }
        count(&self.rules)
    }
}

/// One `@import`.
pub struct Import<'a> {
    pub url: &'a str,
    pub media: &'a MediaList,
    pub layer: &'a [Arc<str>],
    pub before: Option<&'a Arc<Vec<Rule>>>,
}

impl Rule {
    /// The rules in this one, if it holds rules.
    pub fn inside(&self) -> &[Rule] {
        match self {
            Rule::Media { rules, .. } | Rule::Layer { rules, .. } => rules,
            Rule::Style(_)
            | Rule::Layers(_)
            | Rule::Import { .. }
            | Rule::FontFace(_)
            | Rule::Keyframes(..)
            | Rule::CounterStyle(..)
            | Rule::Property(..) => &[],
        }
    }

    /// The same, unless it holds for another screen.
    pub fn inside_for(&self, ctx: &crate::media::MediaContext) -> &[Rule] {
        match self {
            Rule::Media { media, .. } if !media.matches(ctx) => &[],
            r => r.inside(),
        }
    }
}

/// How deep blocks and functions may be nested in a value or prelude. What is deeper is
/// left out, which makes the declaration or selector around it invalid: everything that
/// walks (or drops) these trees recurses, and pages choose how deep they are.
pub const MAX_NESTING: usize = 128;

/// How deep conditional rules (`@media`, `@supports`…) may be nested; deeper ones are skipped.
/// A web platform test (scope-deep.html) nests 90.
const MAX_RULE_NESTING: usize = 100;

/// Builds the component-value tree from the tokens, read as they're needed.
struct Parser<'a> {
    tokens: Tokenizer<'a>,
    /// The next token, if it has been looked at (`Some(None)`: the end).
    peeked: Option<Option<Token>>,
    /// Blocks and functions, and conditional rules, that are open.
    depth: usize,
    rule_depth: usize,
    /// The `@container` and `@scope` rules it is in.
    within: Option<Arc<Within>>,
    /// The selectors of the style rule it is in.
    parents: Option<Arc<[Selector]>>,
}

/// How a rule's prelude ended.
#[derive(PartialEq)]
enum PreludeEnd {
    /// At a `{`, which is consumed: the block follows.
    Block,
    /// At a `;`, or where the enclosing block or the sheet ends.
    NoBlock,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { tokens: Tokenizer::new(src), peeked: None, depth: 0, rule_depth: 0, within: None, parents: None }
    }

    fn peek(&mut self) -> Option<&Token> {
        self.peeked.get_or_insert_with(|| self.tokens.next()).as_ref()
    }

    fn next_tok(&mut self) -> Option<Token> {
        self.peeked.take().unwrap_or_else(|| self.tokens.next())
    }

    fn component(&mut self) -> Option<ComponentValue> {
        let t = self.next_tok()?;
        if self.depth >= MAX_NESTING
            && let Some(close) = closing(&t)
        {
            self.skip_nested(close);
            // Valid nowhere.
            return Some(ComponentValue::Token(Token::Delim('\0')));
        }
        Some(match t {
            Token::OpenCurly => ComponentValue::Block { open: '{', contents: self.block_contents(Token::CloseCurly) },
            Token::OpenSquare => ComponentValue::Block { open: '[', contents: self.block_contents(Token::CloseSquare) },
            Token::OpenParen => ComponentValue::Block { open: '(', contents: self.block_contents(Token::CloseParen) },
            Token::Function(name) => ComponentValue::Function { name, args: self.block_contents(Token::CloseParen) },
            t => ComponentValue::Token(t),
        })
    }

    fn block_contents(&mut self, close: Token) -> Vec<ComponentValue> {
        let mut out = Vec::new();
        self.depth += 1;
        while let Some(t) = self.peek() {
            if *t == close {
                self.next_tok();
                break;
            }
            out.extend(self.component());
        }
        self.depth -= 1;
        out
    }

    /// Reads up to `close`, and all blocks in between, without recursion.
    fn skip_nested(&mut self, close: Token) {
        let mut open = vec![close];
        while let Some(t) = self.next_tok() {
            if open.last() == Some(&t) {
                open.pop();
                if open.is_empty() {
                    return;
                }
            } else if let Some(close) = closing(&t) {
                open.push(close);
            }
        }
    }

    /// All rules up to the end of the sheet or, inside an at-rule (`!top_level`), up to
    /// its closing brace.
    fn rules(&mut self, top_level: bool, source: &Arc<Source>) -> Vec<Rule> {
        if let Some(parents) = self.parents.clone() {
            return self.nested_rules(&parents, source);
        }
        let mut rules = Vec::new();
        let scoped = self.scopes().next().is_some();
        while let Some(t) = self.peek() {
            match t {
                Token::Whitespace | Token::Semicolon => {
                    self.next_tok();
                }
                Token::Cdo | Token::Cdc if top_level => {
                    self.next_tok();
                }
                Token::CloseCurly if !top_level => {
                    self.next_tok();
                    break;
                }
                Token::AtKeyword(_) => {
                    if let Some(Token::AtKeyword(name)) = self.next_tok() {
                        self.at_rule(&name, top_level, source, &mut rules);
                    }
                }
                _ => {
                    let (prelude, end) = self.prelude(false, top_level);
                    if end == PreludeEnd::NoBlock {
                        continue;
                    }
                    let selectors = if scoped { selector::parse_scoped(&prelude) } else { selector::parse_list(&prelude) };
                    self.style_rule(selectors, source, &mut rules);
                }
            }
        }
        rules.shrink_to_fit();
        rules
    }

    /// The block of a style rule, whose `{` has been read, and the rules in it.
    fn style_rule(&mut self, selectors: Option<Vec<Selector>>, source: &Arc<Source>, out: &mut Vec<Rule>) {
        // Nothing has been looked at past the `{`.
        let start = self.tokens.position();
        self.tokens.nested = false;
        let end = self.tokens.skip_block();
        let Some(selectors) = selectors else { return };
        if !self.tokens.nested {
            let block = Block { source: source.clone(), start: start as u32, end: end as u32, parsed: OnceLock::new() };
            out.push(Rule::Style(StyleRule { selectors, block, within: self.within.clone() }));
        } else if self.rule_depth < MAX_RULE_NESTING {
            let parents: Arc<[Selector]> = selectors.into();
            let mut inner = Parser {
                tokens: Tokenizer::part(&source.text, start, end),
                peeked: None,
                depth: 0,
                rule_depth: self.rule_depth + 1,
                within: self.within.clone(),
                parents: Some(parents.clone()),
            };
            out.extend(inner.nested_rules(&parents, source));
        }
    }

    /// What is in a style rule, or in an `@media` and the like in one, up to its closing
    /// brace: declarations, which are for `parents`, and rules, in their order.
    fn nested_rules(&mut self, parents: &Arc<[Selector]>, source: &Arc<Source>) -> Vec<Rule> {
        let mut rules = Vec::new();
        // Where the declarations start that aren't in a rule yet.
        let mut run: Option<usize> = None;
        let within = self.within.clone();
        let flush = |run: &mut Option<usize>, to: usize, rules: &mut Vec<Rule>| {
            if let Some(from) = run.take() {
                let block = Block { source: source.clone(), start: from as u32, end: to as u32, parsed: OnceLock::new() };
                rules.push(Rule::Style(StyleRule { selectors: parents.to_vec(), block, within: within.clone() }));
            }
        };
        'items: loop {
            let at = self.tokens.position();
            match self.peek() {
                None | Some(Token::CloseCurly) => {
                    self.next_tok();
                    flush(&mut run, at, &mut rules);
                    break;
                }
                Some(Token::Whitespace | Token::Semicolon) => {
                    self.next_tok();
                    continue;
                }
                Some(Token::AtKeyword(_)) => {
                    flush(&mut run, at, &mut rules);
                    if let Some(Token::AtKeyword(name)) = self.next_tok() {
                        self.at_rule(&name, false, source, &mut rules);
                    }
                    continue;
                }
                Some(_) => {}
            }
            // A declaration up to its `;`, or a rule's selectors up to its `{`.
            let mut item: Vec<ComponentValue> = Vec::new();
            loop {
                let end = self.tokens.position();
                match self.peek() {
                    None | Some(Token::CloseCurly) => {
                        self.next_tok();
                        run.get_or_insert(at);
                        flush(&mut run, end, &mut rules);
                        break 'items;
                    }
                    Some(Token::Semicolon) => {
                        self.next_tok();
                        run.get_or_insert(at);
                        break;
                    }
                    Some(Token::OpenCurly) if !is_custom(&item) => {
                        self.next_tok();
                        flush(&mut run, at, &mut rules);
                        self.style_rule(selector::parse_nested(&item, parents), source, &mut rules);
                        break;
                    }
                    Some(_) => item.extend(self.component()),
                }
            }
        }
        rules
    }

    /// Consumes a prelude up to a `{` or, for at-rules, a `;`.
    fn prelude(&mut self, at_rule: bool, top_level: bool) -> (Vec<ComponentValue>, PreludeEnd) {
        let mut prelude = Vec::new();
        while let Some(t) = self.peek() {
            match t {
                Token::Semicolon if at_rule => {
                    self.next_tok();
                    break;
                }
                Token::OpenCurly => {
                    self.next_tok();
                    return (prelude, PreludeEnd::Block);
                }
                Token::CloseCurly if !top_level => break,
                _ => prelude.extend(self.component()),
            }
        }
        (prelude, PreludeEnd::NoBlock)
    }

    /// Parses the at-rule `name`, whose keyword has been consumed.
    fn at_rule(&mut self, name: &str, top_level: bool, source: &Arc<Source>, out: &mut Vec<Rule>) {
        let (prelude, end) = self.prelude(true, top_level);
        let block = end == PreludeEnd::Block;
        if block && self.rule_depth >= MAX_RULE_NESTING {
            self.tokens.skip_block();
            return;
        }
        // Few make sense in a style rule.
        if self.parents.is_some() && !matches!(name, "media" | "supports" | "container" | "layer" | "scope") {
            if block {
                self.tokens.skip_block();
            }
            return;
        }
        self.rule_depth += 1;
        if name == "import" && !block {
            // Only what comes first is one.
            if top_level && out.iter().all(|r| matches!(r, Rule::Import { .. } | Rule::Layers(_))) {
                let imported = import(&prelude, out);
                out.extend(imported);
            }
        } else {
            self.at_rule_block(name, prelude, block, source, out);
        }
        self.rule_depth -= 1;
    }

    /// The `@scope` rules it is in.
    fn scopes(&self) -> impl Iterator<Item = &Scope> {
        std::iter::successors(self.within.as_ref(), |w| w.outer.as_ref()).filter_map(|w| match &w.rule {
            Condition::Scope(s) => Some(s),
            _ => None,
        })
    }

    /// The rules of a block that holds only for some elements.
    fn rules_within(&mut self, rule: Option<Condition>, source: &Arc<Source>, out: &mut Vec<Rule>) {
        let Some(rule) = rule else {
            self.tokens.skip_block();
            return;
        };
        let outer = self.within.clone();
        self.within = Some(Arc::new(Within { rule, outer: outer.clone() }));
        out.extend(self.rules(false, source));
        self.within = outer;
    }

    fn at_rule_block(&mut self, name: &str, prelude: Vec<ComponentValue>, block: bool, source: &Arc<Source>, out: &mut Vec<Rule>) {
        match name {
            "media" if block => {
                let rules = self.rules(false, source);
                out.push(Rule::Media { media: MediaList::parse(&prelude), rules });
            }
            "supports" if block && crate::supports::matches(&prelude) => out.extend(self.rules(false, source)),
            "container" if block => self.rules_within(ContainerQuery::parse(&prelude).map(Condition::Container), source, out),
            "scope" if block => {
                let nested = self.scopes().next().is_some();
                // (In it, `&` is what it starts at.)
                let parents = self.parents.take();
                self.rules_within(scope(&prelude, nested).map(Condition::Scope), source, out);
                self.parents = parents;
            }
            "layer" => match (layer_names(&prelude), block) {
                (Some(names), false) if !names.is_empty() => out.push(Rule::Layers(names)),
                (Some(names), true) if names.len() < 2 => {
                    let name = names.into_iter().next().unwrap_or_else(unnamed_layer);
                    let rules = self.rules(false, source);
                    out.push(Rule::Layer { name, rules });
                }
                (_, true) => drop(self.tokens.skip_block()),
                (_, false) => {}
            },
            "font-face" if block => {
                let start = self.tokens.position();
                let end = self.tokens.skip_block();
                let text = source.text.get(start..end).unwrap_or("");
                let mut decls = parse_style_attribute(text);
                // (`U+26-2F` makes no sense as numbers and names.)
                if let Some(d) = decls.iter_mut().find(|d| d.name == "unicode-range")
                    && let Some(at) = text.to_ascii_lowercase().rfind("unicode-range")
                    && let Some((_, v)) = text.get(at..).and_then(|t| t.split_once(':'))
                {
                    let ranges = v.split([';', '}']).next().unwrap_or("").trim();
                    d.value = vec![ComponentValue::Token(Token::Ranges(ranges.to_string()))];
                }
                if let Some(base) = &source.base {
                    decls.iter_mut().for_each(|d| absolutize(&mut d.value, base));
                }
                out.push(Rule::FontFace(decls));
            }
            "counter-style" if block => {
                let style = crate::counters::CounterStyle::parse(&declarations(&self.block_contents(Token::CloseCurly)));
                if let (Some(name), Some(style)) = (crate::counters::rule_name(&prelude), style) {
                    out.push(Rule::CounterStyle(name, Arc::new(style)));
                }
            }
            "property" if block => {
                let property = crate::style::Registration::parse(&declarations(&self.block_contents(Token::CloseCurly)));
                let mut name = prelude.iter().filter(|c| !c.is_ws());
                if let (Some(name), None, Some(property)) = (name.next().and_then(ComponentValue::ident), name.next(), property)
                    && name.starts_with("--")
                {
                    out.push(Rule::Property(name.to_string(), Arc::new(property)));
                }
            }
            "keyframes" | "-webkit-keyframes" if block => {
                let frames = self.keyframes(source);
                let name = prelude.iter().find(|c| !c.is_ws()).and_then(|c| match c {
                    ComponentValue::Token(Token::String(s)) => Some(s.clone()),
                    c => c.ident().map(str::to_string),
                });
                out.extend(name.map(|n| Rule::Keyframes(n, frames)));
            }
            _ => {
                if block {
                    self.tokens.skip_block();
                }
                // (@page, @namespace, @starting-style… are not used yet.)
            }
        }
    }
}

impl Parser<'_> {
    /// The blocks of an `@keyframes`, up to its closing brace.
    fn keyframes(&mut self, source: &Arc<Source>) -> Arc<[Keyframe]> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some(Token::CloseCurly) => {
                    self.next_tok();
                    break;
                }
                Some(_) => {}
            }
            let (prelude, end) = self.prelude(false, false);
            if end == PreludeEnd::NoBlock {
                continue;
            }
            let start = self.tokens.position() as u32;
            let end = self.tokens.skip_block() as u32;
            let offset = |s: &[ComponentValue]| match s.iter().filter(|c| !c.is_ws()).collect::<Vec<_>>()[..] {
                [ComponentValue::Token(Token::Percentage(p))] if (0.0..=100.0).contains(p) => Some(p / 100.0),
                [c] => c.ident().and_then(|i| match i.to_ascii_lowercase().as_str() {
                    "from" => Some(0.0),
                    "to" => Some(1.0),
                    _ => None,
                }),
                _ => None,
            };
            let offsets: Option<Vec<f32>> = prelude.split(|c| *c == ComponentValue::Token(Token::Comma)).map(offset).collect();
            if let Some(offsets) = offsets {
                out.push(Keyframe { offsets, block: Block { source: source.clone(), start, end, parsed: OnceLock::new() } });
            }
        }
        out.into()
    }
}

/// Whether it is the start of `--name: …`, which may have blocks in it.
fn is_custom(item: &[ComponentValue]) -> bool {
    let mut it = item.iter().filter(|c| !c.is_ws());
    it.next().and_then(ComponentValue::ident).is_some_and(|n| n.starts_with("--"))
        && matches!(it.next(), Some(ComponentValue::Token(Token::Colon)))
}

/// The token that ends the block or function `t` opens.
fn closing(t: &Token) -> Option<Token> {
    match t {
        Token::OpenCurly => Some(Token::CloseCurly),
        Token::OpenSquare => Some(Token::CloseSquare),
        Token::OpenParen | Token::Function(_) => Some(Token::CloseParen),
        _ => None,
    }
}

/// `name` as it can be written in a sheet.
fn escaped(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.char_indices() {
        if c.is_ascii_alphabetic() || c == '_' || !c.is_ascii() || (i > 0 && (c.is_ascii_digit() || c == '-')) {
            out.push(c);
        } else {
            out += &format!("\\{:x} ", c as u32);
        }
    }
    out
}

/// The `@layer` statements among `rules`, as a sheet's text. (A layer without a name can't be
/// written: the name it was given isn't one that anything else could have.)
pub fn layers_text(rules: &[Rule]) -> String {
    let mut out = String::new();
    for r in rules {
        if let Rule::Layers(names) = r {
            let name = |n: &LayerName| n.iter().map(|w| escaped(w)).collect::<Vec<_>>().join(".");
            out += &format!("@layer {};", names.iter().map(name).collect::<Vec<_>>().join(", "));
        }
    }
    out
}

/// `a.b, c`: none if there is nothing.
fn layer_names(prelude: &[ComponentValue]) -> Option<Vec<LayerName>> {
    if prelude.iter().all(ComponentValue::is_ws) {
        return Some(Vec::new());
    }
    prelude.split(|c| matches!(c, ComponentValue::Token(Token::Comma))).map(layer_name).collect()
}

fn layer_name(v: &[ComponentValue]) -> Option<LayerName> {
    let from = v.iter().position(|c| !c.is_ws())?;
    let to = v.iter().rposition(|c| !c.is_ws())?;
    let mut name = Vec::new();
    // (No spaces around the dots.)
    for (i, c) in v[from..=to].iter().enumerate() {
        match c {
            ComponentValue::Token(Token::Delim('.')) if i % 2 == 1 => {}
            c if i % 2 == 0 => {
                let word = c.ident()?;
                if ["initial", "inherit", "unset", "revert", "revert-layer"].iter().any(|w| word.eq_ignore_ascii_case(w)) {
                    return None;
                }
                name.push(Arc::from(word));
            }
            _ => return None,
        }
    }
    ((to - from) % 2 == 0).then_some(name)
}

fn unnamed_layer() -> LayerName {
    use std::hash::{BuildHasher, RandomState};
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static HERE: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| RandomState::new().hash_one(0));
    // (Nobody writes this character in a name. The number of this process is in it because an
    // imported sheet's layer is named in the browser's and read in the page's.)
    vec![format!("\u{1}{:x}-{}", *HERE, NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).into()]
}

/// `(start) to (end)`, both optional.
fn scope(prelude: &[ComponentValue], nested: bool) -> Option<Scope> {
    let words: Vec<&ComponentValue> = prelude.iter().filter(|c| !c.is_ws()).collect();
    let list = |c: &ComponentValue, scoped: bool| match c {
        ComponentValue::Block { open: '(', contents } => {
            let list = if scoped { selector::parse_scoped(contents)? } else { selector::parse_list(contents)? };
            list.iter().all(|s| s.pseudo_element.is_none()).then_some(list)
        }
        _ => None,
    };
    let is_to = |c: &ComponentValue| c.ident().is_some_and(|i| i.eq_ignore_ascii_case("to"));
    Some(match words[..] {
        [] => Scope { start: None, end: None },
        [start] => Scope { start: Some(list(start, nested)?), end: None },
        [to, end] if is_to(to) => Scope { start: None, end: Some(list(end, true)?) },
        [start, to, end] if is_to(to) => Scope { start: Some(list(start, nested)?), end: Some(list(end, true)?) },
        _ => return None,
    })
}

/// An `@import`; `before`: the rules before it.
fn import(prelude: &[ComponentValue], before: &[Rule]) -> Option<Rule> {
    let mut it = prelude.iter().filter(|c| !c.is_ws()).peekable();
    let url = match it.next()? {
        ComponentValue::Token(Token::Url(u) | Token::String(u)) => u.clone(),
        ComponentValue::Function { name, args } if name == "url" => match args.iter().find(|a| !a.is_ws())? {
            ComponentValue::Token(Token::String(u)) => u.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let mut layer = None;
    if let Some(ComponentValue::Function { name, args }) = it.peek()
        && name.eq_ignore_ascii_case("layer")
        && let Some(n) = layer_name(args)
    {
        layer = Some(n);
        it.next();
    } else if it.peek().and_then(|c| c.ident()).is_some_and(|i| i.eq_ignore_ascii_case("layer")) {
        layer = Some(unnamed_layer());
        it.next();
    }
    if let Some(ComponentValue::Function { name, args }) = it.peek()
        && name.eq_ignore_ascii_case("supports")
    {
        // (A declaration needs no more parentheses.)
        let inner = [ComponentValue::Block { open: '(', contents: args.clone() }];
        if !crate::supports::matches(args) && !crate::supports::matches(&inner) {
            return None;
        }
        it.next();
    }
    let rest: Vec<ComponentValue> = it.cloned().collect();
    // What is imported comes before this sheet, and its layers after those named so far.
    let since = before.iter().rposition(|r| matches!(r, Rule::Import { .. })).map_or(0, |i| i + 1);
    let mut named: Vec<Rule> = before[since..].iter().filter(|r| matches!(r, Rule::Layers(_))).cloned().collect();
    // (It has its place even if the sheet can't be loaded.)
    named.extend(layer.iter().map(|l| Rule::Layers(vec![l.clone()])));
    let before = (!named.is_empty()).then(|| Arc::new(named));
    Some(Rule::Import { url, media: MediaList::parse(&rest), layer, before })
}

/// Parses a declaration list (a style rule's block or a `style` attribute).
pub fn declarations(block: &[ComponentValue]) -> Vec<Declaration> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < block.len() {
        // Gather one item up to a top-level ';'.
        let start = i;
        let mut nested_rule = false;
        while i < block.len() {
            match &block[i] {
                ComponentValue::Token(Token::Semicolon) => break,
                ComponentValue::Block { open: '{', .. } if !is_custom(&block[start..i]) => {
                    // A rule. (Those in a sheet have been taken out: see `nested_rules`.)
                    nested_rule = true;
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        let item = &block[start..i.min(block.len())];
        if i < block.len() && matches!(block[i], ComponentValue::Token(Token::Semicolon)) {
            i += 1;
        }
        if nested_rule {
            continue;
        }
        if let Some(d) = declaration(item) {
            out.push(d);
        }
    }
    out
}

pub(crate) fn declaration(item: &[ComponentValue]) -> Option<Declaration> {
    let mut it = item.iter().skip_while(|c| c.is_ws());
    let name = it.next()?.ident()?.to_string();
    let mut it = it.skip_while(|c| c.is_ws());
    if !matches!(it.next()?, ComponentValue::Token(Token::Colon)) {
        return None;
    }
    let mut value: Vec<ComponentValue> = it.cloned().collect();
    // Trim whitespace and detect `!important`.
    while value.last().is_some_and(ComponentValue::is_ws) {
        value.pop();
    }
    let mut important = false;
    if value.last().and_then(ComponentValue::ident).is_some_and(|s| s.eq_ignore_ascii_case("important")) {
        let mut j = value.len() - 1;
        while j > 0 && value[j - 1].is_ws() {
            j -= 1;
        }
        if j > 0 && value[j - 1] == ComponentValue::Token(Token::Delim('!')) {
            important = true;
            value.truncate(j - 1);
            while value.last().is_some_and(ComponentValue::is_ws) {
                value.pop();
            }
        }
    }
    while value.first().is_some_and(ComponentValue::is_ws) {
        value.remove(0);
    }
    let name = if name.starts_with("--") { name } else { name.to_ascii_lowercase() };
    Some(Declaration { name, value, important })
}

pub fn parse_stylesheet(src: &str) -> Stylesheet {
    parse_stylesheet_at(src.into(), None)
}

/// Parses a sheet whose relative URLs resolve against `base`. Its rules share `text`.
pub fn parse_stylesheet_at(text: Arc<str>, base: Option<Url>) -> Stylesheet {
    // Offsets into the text are 32-bit; the network layer's size limit is far below this.
    if u32::try_from(text.len()).is_err() {
        return Stylesheet::default();
    }
    let source = Arc::new(Source { text, base });
    let mut rules = Parser::new(&source.text).rules(true, &source);
    rules.shrink_to_fit();
    Stylesheet { rules: Arc::new(rules), ..Default::default() }
}

/// Parses the contents of a `style="…"` attribute.
pub fn parse_style_attribute(src: &str) -> Vec<Declaration> {
    let mut p = Parser::new(src);
    let mut values = Vec::new();
    while p.peek().is_some() {
        if let Some(c) = p.component() {
            values.push(c);
        }
    }
    declarations(&values)
}

/// Parses a standalone value (used after `var()` substitution).
pub fn parse_values(src: &str) -> Vec<ComponentValue> {
    let mut p = Parser::new(src);
    let mut values = Vec::new();
    while p.peek().is_some() {
        if let Some(c) = p.component() {
            values.push(c);
        }
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_declarations() {
        let s = parse_stylesheet(
            "/* c */ a, .b > p { color: red; margin: 0 auto !important; --Brand: #f00 }\n\
             @media (max-width: 600px) { p { display: none } }\n\
             @import url(x.css) print; @font-face { font-family: X } bogus{",
        );
        // `bogus{` is cut off at EOF but still a (valid, empty) rule per CSS Syntax §5.
        assert_eq!(s.style_rule_count(), 3);
        let Rule::Style(r) = &s.rules[0] else { panic!() };
        assert_eq!(r.selectors.len(), 2);
        assert_eq!(r.block.declarations().len(), 3);
        assert!(r.block.declarations()[1].important);
        assert_eq!(to_css(&r.block.declarations()[1].value), "0 auto");
        assert_eq!(r.block.declarations()[2].name, "--Brand");
        assert_eq!(s.imports().count(), 0, "it comes too late");
        assert!(parse_stylesheet("@layer a; @import url(x.css) print; b{}").imports().any(|i| i.url == "x.css"));
    }

    #[test]
    fn rules_are_kept_where_their_conditions_can_hold() {
        let s = parse_stylesheet(
            "@supports (display: grid) { a{b:c} } @supports (display: nope) { d{e:f} } @supports not (display: nope) { g{h:i} }
             @starting-style { j{k:l} } @-moz-document url-prefix() { m{n:o} } @container (width > 1px) { p{q:r} } @container nonsense! { s{t:u} }
             @layer v.w { x{y:z} } @layer { a{b:c} } @layer d . e { f{g:h} } @layer inherit { i{j:k} } @scope (l) to (> m) { > n{o:p} q{} }",
        );
        assert_eq!(s.style_rule_count(), 7, "{:#?}", s.rules);
        let named = |r: &Rule| matches!(r, Rule::Layer { name, .. } if name.iter().map(|n| &**n).eq(["v", "w"]));
        assert!(s.rules.iter().any(named));
        let within = |r: &&Rule| matches!(r, Rule::Style(s) if s.within.is_some());
        assert_eq!(s.rules.iter().filter(within).count(), 3);
    }

    #[test]
    fn imports_can_have_layers_and_conditions() {
        let s = parse_stylesheet(
            "@layer a, b; @import 'one.css' layer(c.d) supports(display: grid) print; @import 'two.css' supports(not (display: grid));
             @import 'three.css' layer screen; @import 'four.css' layer(1);",
        );
        let all: Vec<_> = s.imports().map(|i| (i.url, i.layer.len(), i.media.to_css(), i.before.map_or(0, |b| b.len()))).collect();
        assert_eq!(all[..2], [("one.css", 2, "print".into(), 2), ("three.css", 1, "screen".into(), 1)]);
        assert_eq!((all[2].0, all[2].1, all.len()), ("four.css", 0, 3));
    }

    #[test]
    fn invalid_selectors_drop_the_rule() {
        let s = parse_stylesheet("a:unknown-pseudo { color: red; b { top: 0 } } b { color: blue }");
        assert_eq!(s.style_rule_count(), 1);
    }

    /// The rules of a sheet: what they are for, and their declarations.
    fn flat(css: &str) -> Vec<(Vec<Selector>, String)> {
        fn walk(rules: &[Rule], out: &mut Vec<(Vec<Selector>, String)>) {
            for r in rules {
                if let Rule::Style(s) = r {
                    let names: Vec<_> = s.block.declarations().iter().map(|d| d.name.as_str()).collect();
                    out.push((s.selectors.clone(), names.join(" ")));
                }
                walk(r.inside(), out);
            }
        }
        let mut out = Vec::new();
        walk(&parse_stylesheet(css).rules, &mut out);
        out
    }

    #[test]
    fn rules_in_rules() {
        // Each is the same as rules that aren't in others.
        for (nested, plain) in [
            (".a { color: red; &:hover { top: 0 } left: 0 }", ".a { color: x } .a:hover { top: 0 } .a { left: 0 }"),
            (".a { .b { top: 0 } > c { left: 0 } + .d & {right: 0} }", ".a .b { top: 0 } .a > c { left: 0 }"),
            (".a { .c & { top: 0 } &.d &.e {} }", ".c :is(.a) { top: 0 } :is(.a).d :is(.a).e {}"),
            (".a { &div { top: 0 } .c:is(&) {} }", "div.a { top: 0 } .c:is(:is(.a)) {}"),
            ("a.x { div& { top: 0 } }", "div:is(a.x) { top: 0 }"),
            (
                ".a { @media print { color: red; .b { top: 0 } } @page { x: y } bottom: 0 }",
                "@media print { .a { color: x } .a .b { top: 0 } } .a { bottom: 0 }",
            ),
            (".a { .b { .c { top: 0 } &::before { left: 0 } } }", ".a .b .c { top: 0 } .a .b::before { left: 0 }"),
            (".a { --x: { y: z }; top: 0; b { left: 0 } }", ".a { --x: { y: z }; top: 0 } .a b { left: 0 }"),
            (
                ".a { color: red; b:who { top: 0 } ::nobody { left: 0 } right: 0; } .z { top: 0 }",
                ".a { color: x } .a { right: 0 } .z { top: 0 }",
            ),
            (".a::before { & b { top: 0 } @media all { left: 0 } }", "@media all { .a::before { left: 0 } }"),
            (".a { b { top: 0", ".a b { top: 0 }"),
        ] {
            let (mut got, want) = (flat(nested), flat(plain));
            if nested.contains("+ .d") {
                assert_eq!(got.pop().unwrap().0.len(), 1);
            }
            assert_eq!(got, want, "{nested}");
        }
        // Of several, the one that counts most counts for all.
        let several = flat("#a, .b { .c { top: 0 } }").remove(0).0;
        assert_eq!(several.iter().map(|s| selector::specificity_parts(s.specificity)).collect::<Vec<_>>(), [(1, 1, 0); 2]);
        // Pages choose how deep they are.
        flat(&"& & { top: 0; ".repeat(5000));
        flat(&"a, b, c { top: 0; ".repeat(5000));
        flat(&":has(&) { ".repeat(200));
    }

    #[test]
    fn escaped_names_survive_nesting() {
        // At-rule contents are parsed again from their text.
        let s = parse_stylesheet(r#"@media screen { .md\:w-1\/2, #\31 0 { content: "a\\b\"" } }"#);
        let Rule::Media { rules, .. } = &s.rules[0] else { panic!() };
        let Rule::Style(r) = &rules[0] else { panic!("the rule was dropped") };
        assert_eq!(&**r.selectors[0].subject().classes.first().unwrap(), "md:w-1/2");
        assert_eq!(r.selectors[1].subject().id.as_deref(), Some("10"));
        assert_eq!(r.block.declarations()[0].value, [ComponentValue::Token(Token::String("a\\b\"".into()))]);
    }

    #[test]
    fn blocks_end_where_their_tokens_say() {
        // Braces in strings, comments, escapes and unquoted URLs don't close a rule, and
        // declarations parsed late are the ones parsed at once would have been.
        let css = r##"a { content: "}"; b: '\'}'; /* } */ c: url(x}{/*y); d: URL( "}" ); e\}: 1; --f: (}) [}] {}; g: h } b { i: #url(}) } c { x: 1e3url(}); y: z }"##;
        let s = parse_stylesheet(css);
        assert_eq!(s.style_rule_count(), 3);
        let block = |i: usize| match &s.rules[i] {
            Rule::Style(r) => r.block.text().trim(),
            _ => panic!(),
        };
        assert!(block(0).ends_with("g: h"), "{}", block(0));
        assert_eq!(block(1), "i: #url(})");
        assert_eq!(block(2), "x: 1e3url(}); y: z");
        // Skipping a block ends where building its values would.
        for r in s.rules.iter() {
            let Rule::Style(r) = r else { panic!() };
            let whole = format!("{}}}", r.block.text());
            let mut p = Parser::new(&whole);
            p.block_contents(Token::CloseCurly);
            assert_eq!(p.tokens.position(), whole.len(), "{whole}");
        }
        // Cut off anywhere, it still parses, and the blocks stay inside the text.
        for end in (0..css.len()).filter(|&e| css.is_char_boundary(e)) {
            for r in parse_stylesheet(&css[..end]).rules.iter() {
                if let Rule::Style(r) = r {
                    r.block.declarations();
                }
            }
        }
    }

    #[test]
    fn at_rules_end_with_their_own_brace() {
        let s = parse_stylesheet(
            "@media print { a{b:c} @supports (color: red) { f{g:h} } @keyframes k { from { x: y } } junk } @layer z; i{j:k} @page { l: m } n{o:p}",
        );
        let Rule::Media { rules, .. } = &s.rules[0] else { panic!() };
        assert_eq!(rules.len(), 3, "{rules:?}");
        assert!(matches!(&rules[2], Rule::Keyframes(k, _) if k == "k"));
        assert_eq!(s.rules.len(), 4, "{:?}", s.rules);
    }

    #[test]
    fn urls_resolve_against_the_sheet() {
        let s = parse_stylesheet_at(
            "a { background: url(i.png), image-set(url('j.png') 1x) } @font-face { src: url(f.woff) }".into(),
            Url::parse("https://a.test/css/s.css").ok(),
        );
        let Rule::Style(r) = &s.rules[0] else { panic!() };
        let css = to_css(&r.block.declarations()[0].value);
        assert!(css.contains("https://a.test/css/i.png") && css.contains("https://a.test/css/j.png"), "{css}");
        let Rule::FontFace(d) = &s.rules[1] else { panic!() };
        assert!(to_css(&d[0].value).contains("https://a.test/css/f.woff"));
    }

    #[test]
    fn style_attribute() {
        let d = parse_style_attribute("color:red;;  BACKGROUND : blue ; junk");
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].name, "background");
    }
}
