//! CSS Syntax Level 3 parsing (§5): component values, rules and declarations.

use std::sync::{Arc, OnceLock};

use url::Url;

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
}

#[derive(Debug, Clone)]
pub enum Rule {
    Style(StyleRule),
    Media {
        media: MediaList,
        rules: Vec<Rule>,
    },
    Import {
        url: String,
        media: MediaList,
    },
    /// `@font-face`: its descriptors as declarations (`font-family`, `src`,
    /// `font-weight`, `font-style`).
    FontFace(Vec<Declaration>),
    /// `@keyframes <name>`.
    Keyframes(String, Arc<[Keyframe]>),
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
    /// The browser's own, for this page: its important rules beat all of the page's.
    pub over_all: bool,
}

impl Stylesheet {
    /// All `@import` URLs (top level only, as the spec requires).
    pub fn imports(&self) -> impl Iterator<Item = (&str, &MediaList)> {
        self.rules.iter().filter_map(|r| match r {
            Rule::Import { url, media } => Some((url.as_str(), media)),
            _ => None,
        })
    }

    /// Whether the sheet applies in `ctx` (its own conditions; `@media` rules inside it
    /// are evaluated per rule).
    pub fn applies(&self, ctx: &crate::media::MediaContext) -> bool {
        self.conditions.iter().all(|m| m.matches(ctx))
    }

    pub fn style_rule_count(&self) -> usize {
        fn count(rules: &[Rule]) -> usize {
            rules
                .iter()
                .map(|r| match r {
                    Rule::Style(_) => 1,
                    Rule::Media { rules, .. } => count(rules),
                    Rule::Import { .. } | Rule::FontFace(_) | Rule::Keyframes(..) => 0,
                })
                .sum()
        }
        count(&self.rules)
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
        Self { tokens: Tokenizer::new(src), peeked: None, depth: 0, rule_depth: 0 }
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
        let mut rules = Vec::new();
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
                    // Nothing has been looked at past the `{`.
                    let start = self.tokens.position() as u32;
                    let end = self.tokens.skip_block() as u32;
                    if let Some(selectors) = selector::parse_list(&prelude) {
                        let block = Block { source: source.clone(), start, end, parsed: OnceLock::new() };
                        rules.push(Rule::Style(StyleRule { selectors, block }));
                    }
                }
            }
        }
        rules.shrink_to_fit();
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
        self.rule_depth += 1;
        self.at_rule_block(name, prelude, block, source, out);
        self.rule_depth -= 1;
    }

    fn at_rule_block(&mut self, name: &str, prelude: Vec<ComponentValue>, block: bool, source: &Arc<Source>, out: &mut Vec<Rule>) {
        match name {
            "media" if block => {
                let rules = self.rules(false, source);
                out.push(Rule::Media { media: MediaList::parse(&prelude), rules });
            }
            // Treated as supported for now; feature queries arrive with the properties.
            "supports" | "layer" | "container" | "document" | "-moz-document" | "scope" | "starting-style" if block => {
                out.extend(self.rules(false, source));
            }
            "font-face" if block => {
                let mut decls = declarations(&self.block_contents(Token::CloseCurly));
                if let Some(base) = &source.base {
                    decls.iter_mut().for_each(|d| absolutize(&mut d.value, base));
                }
                out.push(Rule::FontFace(decls));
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
                // (@page, @namespace, @counter-style… are not used yet.)
                if name == "import" {
                    out.extend(import(&prelude));
                }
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

/// The token that ends the block or function `t` opens.
fn closing(t: &Token) -> Option<Token> {
    match t {
        Token::OpenCurly => Some(Token::CloseCurly),
        Token::OpenSquare => Some(Token::CloseSquare),
        Token::OpenParen | Token::Function(_) => Some(Token::CloseParen),
        _ => None,
    }
}

fn import(prelude: &[ComponentValue]) -> Option<Rule> {
    let mut it = prelude.iter().filter(|c| !c.is_ws());
    let url = match it.next()? {
        ComponentValue::Token(Token::Url(u) | Token::String(u)) => u.clone(),
        ComponentValue::Function { name, args } if name == "url" => match args.iter().find(|a| !a.is_ws())? {
            ComponentValue::Token(Token::String(u)) => u.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let rest: Vec<ComponentValue> = it.cloned().collect();
    Some(Rule::Import { url, media: MediaList::parse(&rest) })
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
                ComponentValue::Block { open: '{', .. } => {
                    // CSS nesting: a nested rule. Skipped until nesting is supported.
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

fn declaration(item: &[ComponentValue]) -> Option<Declaration> {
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
    Stylesheet { rules: Arc::new(rules), conditions: Vec::new(), over_all: false }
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
        assert!(s.imports().any(|(u, _)| u == "x.css"));
    }

    #[test]
    fn invalid_selectors_drop_the_rule_and_nesting_is_skipped() {
        let s = parse_stylesheet("a:unknown-pseudo { color: red } b { color: blue; &:hover { color: x } top: 0 }");
        assert_eq!(s.style_rule_count(), 1);
        let Rule::Style(r) = &s.rules[0] else { panic!() };
        let names: Vec<_> = r.block.declarations().iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["color", "top"]);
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
        let css = r##"a { content: "}"; b: '\'}'; /* } */ c: url(x}{/*y); d: URL( "}" ); e\}: 1; f: (}) [}] {}; g: h } b { i: #url(}) } c { x: 1e3url(}); y: z }"##;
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
            "@media print { a{b:c} @supports (d: e) { f{g:h} } @keyframes k { from { x: y } } junk } @layer z; i{j:k} @page { l: m } n{o:p}",
        );
        let Rule::Media { rules, .. } = &s.rules[0] else { panic!() };
        assert_eq!(rules.len(), 3, "{rules:?}");
        assert!(matches!(&rules[2], Rule::Keyframes(k, _) if k == "k"));
        assert_eq!(s.rules.len(), 3, "{:?}", s.rules);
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
