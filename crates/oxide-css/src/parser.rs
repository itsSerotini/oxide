//! CSS Syntax Level 3 parsing (§5): component values, rules and declarations.

use std::sync::Arc;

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

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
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
    /// `@keyframes <name>`: only the name is kept (the browser fires animation events
    /// for animations whose keyframes exist; values don't animate yet).
    Keyframes(String),
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    /// Shared: a page keeps many copies of a sheet, one per snapshot that uses it.
    pub rules: Arc<Vec<Rule>>,
    /// Media conditions the whole sheet applies under (a `<link media>` or `<style media>`,
    /// and the `@import` lists that led to it). All must match.
    pub conditions: Vec<MediaList>,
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
                    Rule::Import { .. } | Rule::FontFace(_) | Rule::Keyframes(_) => 0,
                })
                .sum()
        }
        count(&self.rules)
    }
}

/// Builds the component-value tree from a token stream.
struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn new(src: &str) -> Self {
        Self { toks: Tokenizer::new(src).collect(), pos: 0 }
    }

    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn next_tok(&mut self) -> Option<Token> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn component(&mut self) -> Option<ComponentValue> {
        let t = self.next_tok()?;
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
        while let Some(t) = self.peek() {
            if *t == close {
                self.pos += 1;
                break;
            }
            if let Some(c) = self.component() {
                out.push(c);
            }
        }
        out
    }

    fn rules(&mut self, top_level: bool) -> Vec<Rule> {
        let mut rules = Vec::new();
        while let Some(t) = self.peek().cloned() {
            match t {
                Token::Whitespace | Token::Semicolon => self.pos += 1,
                Token::Cdo | Token::Cdc if top_level => self.pos += 1,
                Token::AtKeyword(name) => {
                    self.pos += 1;
                    let (prelude, block) = self.prelude_and_block(true);
                    if let Some(r) = at_rule(&name, &prelude, block) {
                        rules.extend(r);
                    }
                }
                _ => {
                    let (prelude, block) = self.prelude_and_block(false);
                    let Some(block) = block else { continue };
                    if let Some(selectors) = selector::parse_list(&prelude) {
                        rules.push(Rule::Style(StyleRule { selectors, declarations: declarations(&block) }));
                    }
                }
            }
        }
        rules
    }

    /// Consumes a prelude up to a `{}` block (returned) or, for at-rules, a `;`.
    fn prelude_and_block(&mut self, at_rule: bool) -> (Vec<ComponentValue>, Option<Vec<ComponentValue>>) {
        let mut prelude = Vec::new();
        while let Some(t) = self.peek() {
            match t {
                Token::Semicolon if at_rule => {
                    self.pos += 1;
                    return (prelude, None);
                }
                Token::OpenCurly => {
                    self.pos += 1;
                    let block = self.block_contents(Token::CloseCurly);
                    return (prelude, Some(block));
                }
                _ => {
                    if let Some(c) = self.component() {
                        prelude.push(c);
                    }
                }
            }
        }
        (prelude, None)
    }
}

fn at_rule(name: &str, prelude: &[ComponentValue], block: Option<Vec<ComponentValue>>) -> Option<Vec<Rule>> {
    let nested = |block: Vec<ComponentValue>| -> Vec<Rule> {
        // Re-parse the block's contents as a rule list.
        let mut css = String::new();
        block.iter().for_each(|c| c.to_css(&mut css));
        Parser::new(&css).rules(false)
    };
    match name {
        "media" => {
            let media = MediaList::parse(prelude);
            Some(vec![Rule::Media { media, rules: nested(block?) }])
        }
        // Treated as supported for now; feature queries arrive with the properties.
        "supports" | "layer" | "container" | "document" | "-moz-document" | "scope" | "starting-style" => {
            Some(nested(block?).into_iter().collect())
        }
        "import" => {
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
            Some(vec![Rule::Import { url, media: MediaList::parse(&rest) }])
        }
        "font-face" => Some(vec![Rule::FontFace(declarations(&block?))]),
        "keyframes" | "-webkit-keyframes" => {
            block?;
            let name = prelude.iter().find(|c| !c.is_ws()).and_then(|c| match c {
                ComponentValue::Token(Token::String(s)) => Some(s.clone()),
                c => c.ident().map(str::to_string),
            })?;
            Some(vec![Rule::Keyframes(name)])
        }
        // @keyframes, @page, @namespace, @counter-style… are not used yet.
        _ => None,
    }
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
    Stylesheet { rules: Arc::new(Parser::new(src).rules(true)), conditions: Vec::new() }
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
        assert_eq!(r.declarations.len(), 3);
        assert!(r.declarations[1].important);
        assert_eq!(to_css(&r.declarations[1].value), "0 auto");
        assert_eq!(r.declarations[2].name, "--Brand");
        assert!(s.imports().any(|(u, _)| u == "x.css"));
    }

    #[test]
    fn invalid_selectors_drop_the_rule_and_nesting_is_skipped() {
        let s = parse_stylesheet("a:unknown-pseudo { color: red } b { color: blue; &:hover { color: x } top: 0 }");
        assert_eq!(s.style_rule_count(), 1);
        let Rule::Style(r) = &s.rules[0] else { panic!() };
        let names: Vec<_> = r.declarations.iter().map(|d| d.name.as_str()).collect();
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
        assert_eq!(r.declarations[0].value, [ComponentValue::Token(Token::String("a\\b\"".into()))]);
    }

    #[test]
    fn style_attribute() {
        let d = parse_style_attribute("color:red;;  BACKGROUND : blue ; junk");
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].name, "background");
    }
}
