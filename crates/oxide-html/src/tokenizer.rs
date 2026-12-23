//! Byte-oriented HTML tokenizer.
//!
//! Every byte that is syntax in HTML is ASCII, so the tokenizer scans bytes and slices
//! text runs straight out of the UTF-8 input without decoding them char by char.

use smallvec::SmallVec;

use crate::dom::{Atom, Attr};
use crate::entities::{self, Replacement};

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Doctype { name: String, public_id: Option<String>, system_id: Option<String>, force_quirks: bool },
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
    /// The tree builder is in SVG or MathML: `<title>` or `<style>` hold no raw text there,
    /// and there is CDATA.
    pub(crate) foreign: bool,
    /// `<noscript>` holds raw text.
    pub(crate) scripting: bool,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

/// Appends `s` to `out`, decoding character references.
pub(crate) fn push_decoded(out: &mut String, s: &str, in_attribute: bool) {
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

/// U+0000 is never part of names, values or raw text.
fn no_nulls(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\0') { std::borrow::Cow::Owned(s.replace('\0', "\u{FFFD}")) } else { std::borrow::Cow::Borrowed(s) }
}

fn normalize_newlines(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') { std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n")) } else { std::borrow::Cow::Borrowed(s) }
}

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        Self { src, pos: 0, mode: Mode::Data, raw_end: None, foreign: false, scripting: false }
    }

    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.bytes().get(self.pos + off).copied()
    }

    fn starts_with_ci(&self, at: usize, pat: &str) -> bool {
        self.bytes().get(at..at + pat.len()).is_some_and(|s| s.eq_ignore_ascii_case(pat.as_bytes()))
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

    /// Finds the end tag `</name` at or after `from`.
    fn find_end_tag(&self, from: usize, name: &str) -> Option<usize> {
        if name == "script" {
            return self.find_script_end(from);
        }
        let b = self.bytes();
        let mut i = from;
        while let Some(off) = memchr(b'<', &b[i..]) {
            let at = i + off;
            if self.tag_at(at, "/", name) {
                return Some(at);
            }
            i = at + 1;
        }
        None
    }

    /// Whether `<` + `slash` + `name` and the end of a tag name are at `at`.
    fn tag_at(&self, at: usize, slash: &str, name: &str) -> bool {
        let name_at = at + 1 + slash.len();
        self.src[at + 1..].starts_with(slash)
            && self.starts_with_ci(name_at, name)
            && self.bytes().get(name_at + name.len()).is_some_and(|&c| is_ws(c) || c == b'/' || c == b'>')
    }

    /// The end of a script. In `<!-- … <script> … </script> … -->`, an old way to hide
    /// code, the inner end tag isn't it.
    fn find_script_end(&self, from: usize) -> Option<usize> {
        let b = self.bytes();
        let (mut i, mut comment, mut inner) = (from, false, false);
        while i < b.len() {
            match b[i] {
                b'<' if !comment && self.src[i..].starts_with("<!--") => {
                    comment = true;
                    // `<!-->` is over at once.
                    i += 2;
                    continue;
                }
                b'<' if self.tag_at(i, "/", "script") => {
                    if !inner {
                        return Some(i);
                    }
                    inner = false;
                }
                b'<' if comment && !inner && self.tag_at(i, "", "script") => inner = true,
                b'-' if comment && self.src[i..].starts_with("-->") => (comment, inner) = (false, false),
                _ => {}
            }
            i += 1;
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
        if raw.bytes().any(|c| c.is_ascii_uppercase() || c == 0) {
            Atom::from(no_nulls(&raw.to_ascii_lowercase()).as_ref())
        } else {
            Atom::from(raw)
        }
    }

    fn skip_ws(&mut self) {
        while self.peek(0).is_some_and(is_ws) {
            self.pos += 1;
        }
    }

    /// Reads attributes up to and including `>`. Returns (attrs, self_closing), or `None`
    /// if the input ends in the tag, which is no tag then.
    fn read_attrs(&mut self) -> Option<(SmallVec<[Attr; 4]>, bool)> {
        let mut attrs: SmallVec<[Attr; 4]> = SmallVec::new();
        let b = self.bytes();
        loop {
            self.skip_ws();
            match self.peek(0) {
                None => return None,
                Some(b'>') => {
                    self.pos += 1;
                    return Some((attrs, false));
                }
                Some(b'/') => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'>') {
                        self.pos += 1;
                        return Some((attrs, true));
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
            let name = Atom::from(no_nulls(&self.src[start..self.pos].to_ascii_lowercase()).as_ref());
            self.skip_ws();
            let mut value = String::new();
            if self.peek(0) == Some(b'=') {
                self.pos += 1;
                self.skip_ws();
                match self.peek(0) {
                    Some(q @ (b'"' | b'\'')) => {
                        self.pos += 1;
                        let vstart = self.pos;
                        let Some(end) = memchr(q, &b[vstart..]).map(|e| vstart + e) else {
                            self.pos = b.len();
                            return None;
                        };
                        push_decoded(&mut value, &no_nulls(&normalize_newlines(&self.src[vstart..end])), true);
                        self.pos = end + 1;
                    }
                    _ => {
                        let vstart = self.pos;
                        while self.pos < b.len() && !is_ws(b[self.pos]) && b[self.pos] != b'>' {
                            self.pos += 1;
                        }
                        push_decoded(&mut value, &no_nulls(&self.src[vstart..self.pos]), true);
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
            let ends = [("-->", 3), ("--!>", 4)].map(|(s, n)| find(&b[start..], s.as_bytes()).map(|e| (start + e, n)));
            let (end, len) = ends.into_iter().flatten().min().unwrap_or_else(|| {
                // The input ends in it: dashes at the end were to be its end.
                let rest = &self.src[start..];
                let text = ["--!", "--", "-"].iter().find_map(|s| rest.strip_suffix(s)).unwrap_or(rest);
                (start + text.len(), b.len())
            });
            let text = no_nulls(&normalize_newlines(&self.src[start..end])).into_owned();
            self.pos = (end + len).min(b.len());
            return Token::Comment(text);
        }
        if self.starts_with_ci(self.pos + 2, "doctype") {
            return self.doctype();
        }
        if self.foreign && self.src[self.pos + 2..].starts_with("[CDATA[") {
            let start = self.pos + 9;
            let end = find(&b[start..], b"]]>").map_or(b.len(), |e| start + e);
            let text = self.src[start..end].to_string();
            self.pos = (end + 3).min(b.len());
            return Token::Text(text);
        }
        self.bogus_comment(self.pos + 2)
    }

    /// `<!DOCTYPE name PUBLIC "…" "…">`.
    fn doctype(&mut self) -> Token {
        let b = self.bytes();
        self.pos += 9;
        self.skip_ws();
        let start = self.pos;
        while self.peek(0).is_some_and(|c| !is_ws(c) && c != b'>') {
            self.pos += 1;
        }
        let name = no_nulls(&self.src[start..self.pos].to_ascii_lowercase()).into_owned();
        self.skip_ws();
        let public = self.starts_with_ci(self.pos, "public");
        let system = self.starts_with_ci(self.pos, "system");
        let (mut public_id, mut system_id) = (None, None);
        // Anything but `>` that isn't one of these is an error, as is an ID without quotes.
        let mut force_quirks = name.is_empty() || !public && !system && self.peek(0) != Some(b'>');
        if public || system {
            self.pos += 6;
            if public {
                (public_id, force_quirks) = self.quoted();
            }
            if !force_quirks && (system || !matches!(self.peek_word(), Some(b'>'))) {
                (system_id, force_quirks) = self.quoted();
            }
        }
        // (Junk after a system ID is no reason for quirks.)
        let end = memchr(b'>', &b[self.pos..]);
        force_quirks |= end.is_none();
        self.pos = end.map_or(b.len(), |e| self.pos + e + 1);
        Token::Doctype { name, public_id, system_id, force_quirks }
    }

    fn peek_word(&mut self) -> Option<u8> {
        self.skip_ws();
        self.peek(0)
    }

    /// A quoted string, which `>` ends too. True if it wasn't a whole one.
    fn quoted(&mut self) -> (Option<String>, bool) {
        let Some(q @ (b'"' | b'\'')) = self.peek_word() else { return (None, true) };
        self.pos += 1;
        let rest = &self.src[self.pos..];
        let end = rest.find([q as char, '>']).unwrap_or(rest.len());
        self.pos += end;
        let whole = self.peek(0) == Some(q);
        self.pos += whole as usize;
        (Some(no_nulls(&normalize_newlines(&rest[..end])).into_owned()), !whole)
    }

    fn bogus_comment(&mut self, start: usize) -> Token {
        let b = self.bytes();
        let end = memchr(b'>', &b[start..]).map_or(b.len(), |e| start + e);
        let text = no_nulls(&normalize_newlines(&self.src[start..end])).into_owned();
        self.pos = (end + 1).min(b.len());
        Token::Comment(text)
    }

    fn enter_mode_for(&mut self, name: &Atom) {
        if self.foreign {
            return;
        }
        let mode = match &**name {
            "title" | "textarea" => Mode::RcData,
            "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" => Mode::RawText,
            "noscript" if self.scripting => Mode::RawText,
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
        // `</>` is nothing.
        while self.mode == Mode::Data && self.src[self.pos..].starts_with("</>") {
            self.pos += 3;
        }
        let b = self.bytes();
        if self.pos >= b.len() {
            return None;
        }
        match self.mode {
            Mode::PlainText => {
                let t = self.text(&no_nulls(&self.src[self.pos..]), false);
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
                    let t = self.text(&no_nulls(&self.src[self.pos..end]), decode);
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
                let (attrs, self_closing) = self.read_attrs()?;
                self.enter_mode_for(&name);
                Some(Token::StartTag { name, attrs, self_closing })
            }
            Some(b'/') => match self.peek(2) {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.pos += 2;
                    let name = self.read_tag_name();
                    self.read_attrs()?;
                    Some(Token::EndTag { name })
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
        assert_eq!(t[0], Token::Doctype { name: "html".into(), public_id: None, system_id: None, force_quirks: false });
        assert_eq!(t[1], Token::Comment(" c ".into()));
        assert!(matches!(&t[2], Token::StartTag { self_closing: true, .. }));
        assert_eq!(t[3], Token::Comment(String::new()));
    }

    #[test]
    fn doctypes_with_ids() {
        let t = toks("<!DOCTYPE HTML PUBLIC '-//X//' \"y.dtd\" ><!doctype html system 'a><p>");
        let doctype = |p: Option<&str>, s: Option<&str>, q| Token::Doctype {
            name: "html".into(),
            public_id: p.map(String::from),
            system_id: s.map(String::from),
            force_quirks: q,
        };
        assert_eq!(t[..2], [doctype(Some("-//X//"), Some("y.dtd"), false), doctype(None, Some("a"), true)]);
    }

    #[test]
    fn scripts_hidden_in_comments() {
        let script = |s: &str| match toks(&format!("<script>{s}</script>x")).get(1) {
            Some(Token::Text(t)) => t.clone(),
            t => panic!("{t:?}"),
        };
        assert_eq!(script("<!-- <script>a</script> -->b"), "<!-- <script>a</script> -->b");
        assert_eq!(script("<!-- a"), "<!-- a");
        assert_eq!(script("<!--><script>"), "<!--><script>");
        assert_eq!(toks("<a b='"), [], "a tag that doesn't end is none");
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
