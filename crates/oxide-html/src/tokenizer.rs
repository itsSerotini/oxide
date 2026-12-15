//! Byte-oriented HTML tokenizer.
//!
//! Every byte that is syntax in HTML is ASCII, so the tokenizer scans bytes and slices
//! text runs straight out of the UTF-8 input without decoding them char by char.

use smallvec::SmallVec;

use crate::dom::{Atom, Attr};
use crate::entities::{self, Replacement};

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Doctype { name: String },
    StartTag { name: Atom, attrs: SmallVec<[Attr; 4]>, self_closing: bool },
    EndTag { name: Atom },
    Text(String),
    Comment(String),
}

/// Content model the tokenizer is in after a start tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Data,
    /// `<title>`, `<textarea>`: text with character references, ends at `</name`.
    RcData,
    /// `<style>`, `<script>`, `<xmp>`, `<iframe>`, `<noembed>`, `<noframes>`: raw text.
    RawText,
    /// `<plaintext>`: everything until EOF.
    PlainText,
}

pub struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    mode: Mode,
    /// The element whose end tag ends RCDATA/RAWTEXT.
    raw_end: Option<Atom>,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

/// Appends `s` to `out`, decoding character references.
fn push_decoded(out: &mut String, s: &str, in_attribute: bool) {
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match entities::decode(after, in_attribute) {
            Some((r, used)) => {
                match r {
                    Replacement::Char(c) => out.push(c),
                    Replacement::Str(s) => out.push_str(s),
                }
                rest = &after[used..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
}

fn normalize_newlines(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        Self { src, pos: 0, mode: Mode::Data, raw_end: None }
    }

    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.bytes().get(self.pos + off).copied()
    }

    fn starts_with_ci(&self, at: usize, pat: &str) -> bool {
        self.bytes()
            .get(at..at + pat.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(pat.as_bytes()))
    }

    fn text(&self, raw: &str, decode: bool) -> Token {
        let raw = normalize_newlines(raw);
        if decode && raw.contains('&') {
            let mut s = String::with_capacity(raw.len());
            push_decoded(&mut s, &raw, false);
            Token::Text(s)
        } else {
            Token::Text(raw.into_owned())
        }
    }

    /// Finds `</name` (followed by whitespace, `/` or `>`) at or after `from`.
    fn find_end_tag(&self, from: usize, name: &str) -> Option<usize> {
        let b = self.bytes();
        let mut i = from;
        while let Some(off) = memchr(b'<', &b[i..]) {
            let at = i + off;
            if b.get(at + 1) == Some(&b'/') && self.starts_with_ci(at + 2, name) {
                let after = b.get(at + 2 + name.len()).copied();
                if after.is_none_or(|c| is_ws(c) || c == b'/' || c == b'>') {
                    return Some(at);
                }
            }
            i = at + 1;
        }
        None
    }

    fn read_tag_name(&mut self) -> Atom {
        let b = self.bytes();
        let start = self.pos;
        while self.pos < b.len() && !is_ws(b[self.pos]) && b[self.pos] != b'/' && b[self.pos] != b'>' {
            self.pos += 1;
        }
        let raw = &self.src[start..self.pos];
        if raw.bytes().any(|c| c.is_ascii_uppercase()) {
            Atom::from(raw.to_ascii_lowercase())
        } else {
            Atom::from(raw)
        }
    }

    fn skip_ws(&mut self) {
        while self.peek(0).is_some_and(is_ws) {
            self.pos += 1;
        }
    }

    /// Reads attributes up to and including `>`. Returns (attrs, self_closing).
    fn read_attrs(&mut self) -> (SmallVec<[Attr; 4]>, bool) {
        let mut attrs: SmallVec<[Attr; 4]> = SmallVec::new();
        let b = self.bytes();
        loop {
            self.skip_ws();
            match self.peek(0) {
                None => return (attrs, false),
                Some(b'>') => {
                    self.pos += 1;
                    return (attrs, false);
                }
                Some(b'/') => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'>') {
                        self.pos += 1;
                        return (attrs, true);
                    }
                    continue;
                }
                _ => {}
            }
            // Attribute name (a leading '=' is part of the name, per spec).
            let start = self.pos;
            self.pos += 1;
            while self.pos < b.len() && !is_ws(b[self.pos]) && !matches!(b[self.pos], b'/' | b'>' | b'=') {
                self.pos += 1;
            }
            let name = Atom::from(self.src[start..self.pos].to_ascii_lowercase());
            self.skip_ws();
            let mut value = String::new();
            if self.peek(0) == Some(b'=') {
                self.pos += 1;
                self.skip_ws();
                match self.peek(0) {
                    Some(q @ (b'"' | b'\'')) => {
                        self.pos += 1;
                        let vstart = self.pos;
                        let end = memchr(q, &b[vstart..]).map_or(b.len(), |e| vstart + e);
                        push_decoded(&mut value, &normalize_newlines(&self.src[vstart..end]), true);
                        self.pos = (end + 1).min(b.len());
                    }
                    _ => {
                        let vstart = self.pos;
                        while self.pos < b.len() && !is_ws(b[self.pos]) && b[self.pos] != b'>' {
                            self.pos += 1;
                        }
                        push_decoded(&mut value, &self.src[vstart..self.pos], true);
                    }
                }
            }
            // Duplicate attributes: the first one wins.
            if !attrs.iter().any(|a| a.name == name) {
                attrs.push(Attr { name, value });
            }
        }
    }

    fn comment_or_doctype(&mut self) -> Token {
        // At "<!".
        let b = self.bytes();
        if self.starts_with_ci(self.pos + 2, "--") {
            let start = self.pos + 4;
            // "<!-->" and "<!--->" are empty comments.
            for short in [">", "->"] {
                if self.src[start..].starts_with(short) {
                    self.pos = start + short.len();
                    return Token::Comment(String::new());
                }
            }
            let end = find(&b[start..], b"-->").map_or(b.len(), |e| start + e);
            let text = self.src[start..end].to_string();
            self.pos = (end + 3).min(b.len());
            return Token::Comment(text);
        }
        if self.starts_with_ci(self.pos + 2, "doctype") {
            let start = self.pos + 9;
            let end = memchr(b'>', &b[start..]).map_or(b.len(), |e| start + e);
            let name = self.src[start..end].split_whitespace().next().unwrap_or("").to_ascii_lowercase();
            self.pos = (end + 1).min(b.len());
            return Token::Doctype { name };
        }
        if self.starts_with_ci(self.pos + 2, "[CDATA[") {
            let start = self.pos + 9;
            let end = find(&b[start..], b"]]>").map_or(b.len(), |e| start + e);
            let text = self.src[start..end].to_string();
            self.pos = (end + 3).min(b.len());
            return Token::Text(text);
        }
        self.bogus_comment(self.pos + 2)
    }

    fn bogus_comment(&mut self, start: usize) -> Token {
        let b = self.bytes();
        let end = memchr(b'>', &b[start..]).map_or(b.len(), |e| start + e);
        let text = self.src[start..end].to_string();
        self.pos = (end + 1).min(b.len());
        Token::Comment(text)
    }

    fn enter_mode_for(&mut self, name: &Atom) {
        let mode = match &**name {
            "title" | "textarea" => Mode::RcData,
            "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" => Mode::RawText,
            "plaintext" => Mode::PlainText,
            _ => return,
        };
        self.mode = mode;
        self.raw_end = Some(name.clone());
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        let b = self.bytes();
        if self.pos >= b.len() {
            return None;
        }
        match self.mode {
            Mode::PlainText => {
                let t = self.text(&self.src[self.pos..], false);
                self.pos = b.len();
                return Some(t);
            }
            Mode::RcData | Mode::RawText => {
                let name = self.raw_end.clone().unwrap_or_else(|| Atom::from(""));
                let end = self.find_end_tag(self.pos, &name).unwrap_or(b.len());
                let decode = self.mode == Mode::RcData;
                self.mode = Mode::Data;
                self.raw_end = None;
                if end > self.pos {
                    let t = self.text(&self.src[self.pos..end], decode);
                    self.pos = end;
                    return Some(t);
                }
                // Empty raw text: fall through to the end tag.
            }
            Mode::Data => {}
        }

        if b[self.pos] != b'<' {
            let start = self.pos;
            let end = memchr(b'<', &b[start..]).map_or(b.len(), |e| start + e);
            self.pos = end;
            return Some(self.text(&self.src[start..end], true));
        }

        // At '<'.
        match self.peek(1) {
            Some(c) if c.is_ascii_alphabetic() => {
                self.pos += 1;
                let name = self.read_tag_name();
                let (attrs, self_closing) = self.read_attrs();
                self.enter_mode_for(&name);
                Some(Token::StartTag { name, attrs, self_closing })
            }
            Some(b'/') => match self.peek(2) {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.pos += 2;
                    let name = self.read_tag_name();
                    let _ = self.read_attrs();
                    Some(Token::EndTag { name })
                }
                Some(b'>') => {
                    self.pos += 3;
                    self.next()
                }
                None => {
                    self.pos = b.len();
                    Some(Token::Text("</".into()))
                }
                _ => Some(self.bogus_comment(self.pos + 2)),
            },
            Some(b'!') => Some(self.comment_or_doctype()),
            Some(b'?') => Some(self.bogus_comment(self.pos + 1)),
            _ => {
                // A lone '<' is text.
                let start = self.pos;
                let end = memchr(b'<', &b[start + 1..]).map_or(b.len(), |e| start + 1 + e);
                self.pos = end;
                Some(self.text(&self.src[start..end], true))
            }
        }
    }
}

fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&b| b == needle)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Token> {
        Tokenizer::new(s).collect()
    }

    #[test]
    fn tags_attributes_and_text() {
        let t = toks(r#"<A HREF="/x?a=1&amp;b=2" class=big data-x='y' checked>Hi &lt;3</a>"#);
        let Token::StartTag { name, attrs, .. } = &t[0] else { panic!() };
        assert_eq!(&**name, "a");
        assert_eq!(attrs[0].value, "/x?a=1&b=2");
        assert_eq!(attrs[1].value, "big");
        assert_eq!(attrs[2].value, "y");
        assert_eq!(&*attrs[3].name, "checked");
        assert_eq!(t[1], Token::Text("Hi <3".into()));
        assert_eq!(t[2], Token::EndTag { name: Atom::from("a") });
    }

    #[test]
    fn raw_text_ignores_markup() {
        let t = toks("<script>if (a < b) { x = '</div>' }</script><p>");
        assert_eq!(t[1], Token::Text("if (a < b) { x = '</div>' }".into()));
        assert_eq!(t[2], Token::EndTag { name: Atom::from("script") });
    }

    #[test]
    fn rcdata_decodes_entities() {
        let t = toks("<title>A &amp; B <b></title>");
        assert_eq!(t[1], Token::Text("A & B <b>".into()));
    }

    #[test]
    fn comments_doctype_and_self_closing() {
        let t = toks("<!DOCTYPE html><!-- c --><br/><!---->");
        assert_eq!(t[0], Token::Doctype { name: "html".into() });
        assert_eq!(t[1], Token::Comment(" c ".into()));
        assert!(matches!(&t[2], Token::StartTag { self_closing: true, .. }));
        assert_eq!(t[3], Token::Comment(String::new()));
    }

    #[test]
    fn stray_lt_and_legacy_entities() {
        let t = toks("a < b &copy 2024 &#x41;&#65;&bogus;");
        let text: String = t
            .into_iter()
            .map(|t| match t {
                Token::Text(s) => s,
                _ => String::new(),
            })
            .collect();
        assert_eq!(text, "a < b © 2024 AA&bogus;");
    }
}
