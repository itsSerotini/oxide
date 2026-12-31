//! CSS Syntax Level 3 tokenizer (§4). Comments are dropped; everything else is kept so
//! declarations can be re-serialised for `var()` substitution.

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    Function(String),
    AtKeyword(String),
    /// `#name`; `is_id` when it would be a valid identifier (an ID selector).
    Hash(String, bool),
    String(String),
    BadString,
    Url(String),
    BadUrl,
    Delim(char),
    Number(f32),
    Percentage(f32),
    Dimension(f32, String),
    /// The value of `unicode-range` as it was written (only in `@font-face`).
    Ranges(String),
    Whitespace,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    OpenSquare,
    CloseSquare,
    OpenParen,
    CloseParen,
    OpenCurly,
    CloseCurly,
}

/// Writes a name as CSS text (CSSOM "serialize an identifier"): `md:flex` is `md\:flex`.
/// `ident`: it must not start with a digit either.
fn escape(name: &str, ident: bool, out: &mut String) {
    use std::fmt::Write as _;
    for (i, c) in name.chars().enumerate() {
        let lead = i == 0 || (i == 1 && name.starts_with('-'));
        if (ident && lead && c.is_ascii_digit()) || c.is_ascii_control() {
            let _ = write!(out, "\\{:x} ", c as u32);
        } else {
            if !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii()) || name == "-" {
                out.push('\\');
            }
            out.push(c);
        }
    }
}

impl Token {
    /// Serialises back to CSS text (used after `var()` substitution).
    pub fn to_css(&self, out: &mut String) {
        use std::fmt::Write as _;
        match self {
            Token::Ident(s) => escape(s, true, out),
            Token::Function(s) => {
                escape(s, true, out);
                out.push('(');
            }
            Token::AtKeyword(s) => {
                out.push('@');
                escape(s, true, out);
            }
            Token::Hash(s, id) => {
                out.push('#');
                escape(s, *id, out);
            }
            Token::String(s) => {
                out.push('"');
                out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\a "));
                out.push('"');
            }
            Token::Url(s) => {
                let _ = write!(out, "url(\"{}\")", s.replace('\\', "\\\\").replace('"', "\\\""));
            }
            Token::BadString | Token::BadUrl => {}
            Token::Delim(c) => out.push(*c),
            Token::Number(n) => {
                let _ = write!(out, "{n}");
            }
            Token::Percentage(n) => {
                let _ = write!(out, "{n}%");
            }
            Token::Dimension(n, u) => {
                let _ = write!(out, "{n}{u}");
            }
            Token::Ranges(s) => out.push_str(s),
            Token::Whitespace => out.push(' '),
            Token::Cdo => out.push_str("<!--"),
            Token::Cdc => out.push_str("-->"),
            Token::Colon => out.push(':'),
            Token::Semicolon => out.push(';'),
            Token::Comma => out.push(','),
            Token::OpenSquare => out.push('['),
            Token::CloseSquare => out.push(']'),
            Token::OpenParen => out.push('('),
            Token::CloseParen => out.push(')'),
            Token::OpenCurly => out.push('{'),
            Token::CloseCurly => out.push('}'),
        }
    }
}

pub struct Tokenizer<'a> {
    s: &'a [u8],
    src: &'a str,
    pos: usize,
    /// Whether [`Self::skip_block`] has skipped a `{}` block inside another.
    pub nested: bool,
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}

fn is_name(c: u8) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == b'-'
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self::part(src, 0, src.len())
    }

    /// For the text from `start` to `end`, with places in the whole.
    pub fn part(src: &'a str, start: usize, end: usize) -> Self {
        let src = src.get(..end).unwrap_or(src);
        Self { s: src.as_bytes(), src, pos: start, nested: false }
    }

    /// Where the next token starts, in bytes.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Skips the contents of a `{}` block (after its `{`) and its closing brace, without
    /// building tokens. Returns where the contents end.
    ///
    /// Braces only count where the tokenizer would see them as tokens: not in strings,
    /// comments, escapes or unquoted URLs. A closing bracket only closes its own kind.
    pub fn skip_block(&mut self) -> usize {
        let mut open = vec![b'}'];
        while let Some(c) = self.at(0) {
            match c {
                b'/' if self.at(1) == Some(b'*') => self.skip_comment(),
                b'"' | b'\'' => self.skip_string(c),
                b'#' | b'@' => {
                    // A name that no `(` can turn into a function.
                    self.pos += 1;
                    if self.at(0).is_some_and(is_name) || self.valid_escape(0) {
                        self.skip_name();
                    }
                }
                c if is_name(c) || self.valid_escape(0) => {
                    let name = self.skip_name();
                    if name && self.at(0) == Some(b'(') {
                        self.pos += 1;
                        while self.at(0).is_some_and(is_ws) {
                            self.pos += 1;
                        }
                        if matches!(self.at(0), Some(b'"' | b'\'')) {
                            open.push(b')');
                        } else {
                            self.url();
                        }
                    }
                }
                b'(' | b'[' | b'{' => {
                    self.nested |= c == b'{';
                    open.push(match c {
                        b'(' => b')',
                        b'[' => b']',
                        _ => b'}',
                    });
                    self.pos += 1;
                }
                c => {
                    let at = self.pos;
                    self.pos += 1;
                    if open.last() == Some(&c) {
                        open.pop();
                        if open.is_empty() {
                            return at;
                        }
                    }
                }
            }
        }
        self.pos
    }

    fn skip_comment(&mut self) {
        let rest = &self.src[self.pos + 2..];
        self.pos = rest.find("*/").map_or(self.s.len(), |e| self.pos + 2 + e + 2);
    }

    fn skip_string(&mut self, quote: u8) {
        self.pos += 1;
        while let Some(c) = self.at(0) {
            match c {
                b'\n' => return,
                b'\\' if self.at(1) == Some(b'\n') => self.pos += 2,
                b'\\' if self.at(1).is_some() => {
                    self.pos += 1;
                    self.escape();
                }
                _ => {
                    self.pos += 1;
                    if c == quote {
                        return;
                    }
                }
            }
        }
    }

    /// Skips a name; whether it is `url`.
    fn skip_name(&mut self) -> bool {
        let start = self.pos;
        while self.at(0).is_some_and(is_name) {
            self.pos += 1;
        }
        if self.valid_escape(0) {
            self.pos = start;
            return self.name().eq_ignore_ascii_case("url");
        }
        self.s[start..self.pos].eq_ignore_ascii_case(b"url")
    }

    fn at(&self, off: usize) -> Option<u8> {
        self.s.get(self.pos + off).copied()
    }

    fn valid_escape(&self, off: usize) -> bool {
        self.at(off) == Some(b'\\') && self.at(off + 1).is_some_and(|c| c != b'\n')
    }

    fn starts_ident(&self, off: usize) -> bool {
        match self.at(off) {
            Some(b'-') => self.at(off + 1).is_some_and(|c| is_name_start(c) || c == b'-') || self.valid_escape(off + 1),
            Some(c) if is_name_start(c) => true,
            Some(b'\\') => self.valid_escape(off),
            _ => false,
        }
    }

    fn starts_number(&self, off: usize) -> bool {
        match self.at(off) {
            Some(b'+' | b'-') => {
                self.at(off + 1).is_some_and(|c| c.is_ascii_digit())
                    || (self.at(off + 1) == Some(b'.') && self.at(off + 2).is_some_and(|c| c.is_ascii_digit()))
            }
            Some(b'.') => self.at(off + 1).is_some_and(|c| c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        }
    }

    /// Consumes an escape (after the backslash).
    fn escape(&mut self) -> char {
        let start = self.pos;
        let mut n = 0;
        while n < 6 && self.at(0).is_some_and(|c| c.is_ascii_hexdigit()) {
            self.pos += 1;
            n += 1;
        }
        if n > 0 {
            let v = u32::from_str_radix(&self.src[start..self.pos], 16).unwrap_or(0xFFFD);
            if self.at(0).is_some_and(is_ws) {
                self.pos += 1;
            }
            return match v {
                0 | 0xD800..=0xDFFF => '\u{FFFD}',
                v => char::from_u32(v).unwrap_or('\u{FFFD}'),
            };
        }
        match self.src[self.pos..].chars().next() {
            Some(c) => {
                self.pos += c.len_utf8();
                c
            }
            None => '\u{FFFD}',
        }
    }

    fn name(&mut self) -> String {
        let mut out = String::new();
        loop {
            let start = self.pos;
            while self.at(0).is_some_and(is_name) {
                self.pos += 1;
            }
            out.push_str(&self.src[start..self.pos]);
            if self.valid_escape(0) {
                self.pos += 1;
                out.push(self.escape());
            } else {
                return out;
            }
        }
    }

    fn number(&mut self) -> f32 {
        let start = self.pos;
        if matches!(self.at(0), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.at(0) == Some(b'.') && self.at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
            while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.at(0), Some(b'e' | b'E'))
            && (self.at(1).is_some_and(|c| c.is_ascii_digit())
                || (matches!(self.at(1), Some(b'+' | b'-')) && self.at(2).is_some_and(|c| c.is_ascii_digit())))
        {
            self.pos += 2;
            while self.at(0).is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        crate::values::clamp_number(self.src[start..self.pos].parse().unwrap_or(0.0))
    }

    fn numeric(&mut self) -> Token {
        let n = self.number();
        if self.starts_ident(0) {
            Token::Dimension(n, self.name().to_ascii_lowercase())
        } else if self.at(0) == Some(b'%') {
            self.pos += 1;
            Token::Percentage(n)
        } else {
            Token::Number(n)
        }
    }

    fn string(&mut self, quote: u8) -> Token {
        self.pos += 1;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while self.at(0).is_some_and(|c| c != quote && c != b'\\' && c != b'\n') {
                self.pos += 1;
            }
            out.push_str(&self.src[start..self.pos]);
            match self.at(0) {
                None => return Token::String(out),
                Some(c) if c == quote => {
                    self.pos += 1;
                    return Token::String(out);
                }
                Some(b'\n') => return Token::BadString,
                Some(_) => {
                    // Backslash.
                    match self.at(1) {
                        None => self.pos += 1,
                        Some(b'\n') => self.pos += 2,
                        Some(_) => {
                            self.pos += 1;
                            out.push(self.escape());
                        }
                    }
                }
            }
        }
    }

    fn ident_like(&mut self) -> Token {
        let name = self.name();
        if self.at(0) == Some(b'(') {
            self.pos += 1;
            if name.eq_ignore_ascii_case("url") {
                while self.at(0).is_some_and(is_ws) {
                    self.pos += 1;
                }
                if !matches!(self.at(0), Some(b'"' | b'\'')) {
                    return self.url();
                }
            }
            return Token::Function(name.to_ascii_lowercase());
        }
        Token::Ident(name)
    }

    fn url(&mut self) -> Token {
        let mut out = String::new();
        loop {
            match self.at(0) {
                None => return Token::Url(out),
                Some(b')') => {
                    self.pos += 1;
                    return Token::Url(out);
                }
                Some(c) if is_ws(c) => {
                    while self.at(0).is_some_and(is_ws) {
                        self.pos += 1;
                    }
                    if matches!(self.at(0), Some(b')') | None) {
                        continue;
                    }
                    return self.bad_url();
                }
                Some(b'"' | b'\'' | b'(') => return self.bad_url(),
                Some(b'\\') if self.valid_escape(0) => {
                    self.pos += 1;
                    out.push(self.escape());
                }
                Some(_) => {
                    let c = self.src[self.pos..].chars().next().unwrap_or('\u{FFFD}');
                    self.pos += c.len_utf8();
                    out.push(c);
                }
            }
        }
    }

    fn bad_url(&mut self) -> Token {
        while let Some(c) = self.at(0) {
            self.pos += 1;
            if c == b')' {
                break;
            }
        }
        Token::BadUrl
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        // Comments.
        while self.at(0) == Some(b'/') && self.at(1) == Some(b'*') {
            self.skip_comment();
        }
        let c = self.at(0)?;
        let tok = match c {
            c if is_ws(c) => {
                while self.at(0).is_some_and(is_ws) {
                    self.pos += 1;
                }
                return Some(Token::Whitespace);
            }
            b'"' | b'\'' => return Some(self.string(c)),
            b'#' => {
                if self.at(1).is_some_and(is_name) || self.valid_escape(1) {
                    self.pos += 1;
                    let is_id = self.starts_ident(0);
                    return Some(Token::Hash(self.name(), is_id));
                }
                Token::Delim('#')
            }
            b'(' => Token::OpenParen,
            b')' => Token::CloseParen,
            b'[' => Token::OpenSquare,
            b']' => Token::CloseSquare,
            b'{' => Token::OpenCurly,
            b'}' => Token::CloseCurly,
            b',' => Token::Comma,
            b':' => Token::Colon,
            b';' => Token::Semicolon,
            b'+' | b'.' if self.starts_number(0) => return Some(self.numeric()),
            b'-' => {
                if self.starts_number(0) {
                    return Some(self.numeric());
                }
                if self.at(1) == Some(b'-') && self.at(2) == Some(b'>') {
                    self.pos += 3;
                    return Some(Token::Cdc);
                }
                if self.starts_ident(0) {
                    return Some(self.ident_like());
                }
                Token::Delim('-')
            }
            b'<' if self.src[self.pos..].starts_with("<!--") => {
                self.pos += 4;
                return Some(Token::Cdo);
            }
            b'@' => {
                if self.starts_ident(1) {
                    self.pos += 1;
                    return Some(Token::AtKeyword(self.name().to_ascii_lowercase()));
                }
                Token::Delim('@')
            }
            b'\\' => {
                if self.valid_escape(0) {
                    return Some(self.ident_like());
                }
                Token::Delim('\\')
            }
            c if c.is_ascii_digit() => return Some(self.numeric()),
            c if is_name_start(c) => return Some(self.ident_like()),
            _ => {
                let ch = self.src[self.pos..].chars().next().unwrap_or('\u{FFFD}');
                self.pos += ch.len_utf8();
                return Some(Token::Delim(ch));
            }
        };
        self.pos += 1;
        Some(tok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Token> {
        Tokenizer::new(s).filter(|t| *t != Token::Whitespace).collect()
    }

    #[test]
    fn basics() {
        assert_eq!(
            toks("a.b#c{margin:-1.5em 10%;color:#fff}"),
            vec![
                Token::Ident("a".into()),
                Token::Delim('.'),
                Token::Ident("b".into()),
                Token::Hash("c".into(), true),
                Token::OpenCurly,
                Token::Ident("margin".into()),
                Token::Colon,
                Token::Dimension(-1.5, "em".into()),
                Token::Percentage(10.0),
                Token::Semicolon,
                Token::Ident("color".into()),
                Token::Colon,
                Token::Hash("fff".into(), true),
                Token::CloseCurly,
            ]
        );
    }

    #[test]
    fn urls_strings_comments_functions() {
        assert_eq!(
            toks("/* x */ url( a.png ) url('b.png') \"q\\\"\" var(--x) @media"),
            vec![
                Token::Url("a.png".into()),
                Token::Function("url".into()),
                Token::String("b.png".into()),
                Token::CloseParen,
                Token::String("q\"".into()),
                Token::Function("var".into()),
                Token::Ident("--x".into()),
                Token::CloseParen,
                Token::AtKeyword("media".into()),
            ]
        );
    }

    #[test]
    fn hash_digits_is_not_id_and_escapes() {
        assert_eq!(toks("#123"), vec![Token::Hash("123".into(), false)]);
        assert_eq!(toks(".a\\:b"), vec![Token::Delim('.'), Token::Ident("a:b".into())]);
        assert_eq!(toks("1e3px"), vec![Token::Dimension(1000.0, "px".into())]);
    }
}
