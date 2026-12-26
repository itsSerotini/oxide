//! Reads and writes the Netscape Bookmark File Format used by Chrome, Edge, Firefox, and Safari.

use std::fmt::Write as _;

use url::Url;

/// A bookmark or a folder from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A named group of bookmarks and nested folders.
    Folder { name: String, items: Vec<Item> },
    /// A single web bookmark.
    Link {
        url: String,
        title: String,
        /// Creation time in Unix seconds, when present and valid.
        added: Option<i64>,
    },
}

/// Maximum input size accepted by [`read`].
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Maximum total number of links and folders kept from one file.
pub const MAX_ITEMS: usize = 20_000;
/// Maximum folder nesting depth; deeper folders flatten into the deepest allowed one.
pub const MAX_DEPTH: usize = 16;
/// Maximum title or folder name length in Unicode scalar values.
pub const MAX_TITLE: usize = 1024;
/// Maximum normalized URL length in bytes.
pub const MAX_URL: usize = 8192;

/// Bookmarks read from a file, together with item counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub items: Vec<Item>,
    pub links: usize,
    /// Links left out because they were not web addresses, were too long, or exceeded the limit.
    pub skipped: usize,
}

/// Reads bookmarks from a Netscape HTML export.
/// Returns `None` if the input is too large or is not a bookmarks file at all.
pub fn read(bytes: &[u8]) -> Option<Read> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let raw = String::from_utf8_lossy(bytes);
    let text = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let head = &text.as_bytes()[..text.len().min(4096)];
    let has_doctype = contains_ascii_ci(head, b"<!doctype netscape-bookmark-file");

    let mut parser = Parser::new();
    scan(text, &mut parser);
    parser.finish(has_doctype)
}

/// Formats bookmarks in the Netscape HTML format for other browsers.
pub fn write(items: &[Item]) -> String {
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
         <!-- This is an automatically generated file.\n\
              It will be read and overwritten.\n\
              DO NOT EDIT! -->\n\
         <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
         <TITLE>Bookmarks</TITLE>\n\
         <H1>Bookmarks</H1>\n\
         <DL><p>\n",
    );

    let mut stack = vec![items.iter()];
    while let Some(next) = stack.last_mut().map(Iterator::next) {
        match next {
            Some(Item::Folder { name, items: children }) => {
                let depth = stack.len();
                push_indent(&mut out, depth);
                out.push_str("<DT><H3>");
                escape_html(&mut out, name);
                out.push_str("</H3>\n");
                push_indent(&mut out, depth);
                out.push_str("<DL><p>\n");
                stack.push(children.iter());
            }
            Some(Item::Link { url, title, added }) => {
                let depth = stack.len();
                push_indent(&mut out, depth);
                out.push_str("<DT><A HREF=\"");
                escape_html(&mut out, url);
                out.push('"');
                if let Some(ts) = added {
                    let _ = write!(out, " ADD_DATE=\"{ts}\"");
                }
                out.push('>');
                escape_html(&mut out, title);
                out.push_str("</A>\n");
            }
            None => {
                stack.pop();
                if !stack.is_empty() {
                    push_indent(&mut out, stack.len());
                    out.push_str("</DL><p>\n");
                }
            }
        }
    }

    out.push_str("</DL><p>\n");
    out
}

/// Reports whether an address may be a bookmark: `http` or `https` with a host, within `MAX_URL`.
pub fn allowed(url: &str) -> bool {
    parse_allowed(url).is_some()
}

fn parse_allowed(url: &str) -> Option<Url> {
    if url.len() > MAX_URL {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    if parsed.as_str().len() > MAX_URL {
        return None;
    }
    Some(parsed)
}

struct OpenFolder {
    name: String,
    items: Vec<Item>,
    /// `<DL>` levels opened inside this folder without creating a child folder.
    plain_dls: usize,
}

enum Capture<'a> {
    None,
    H3(TitleBuf),
    Link { href: Option<&'a str>, add_date: Option<&'a str>, title: TitleBuf },
}

struct Parser<'a> {
    root: Vec<Item>,
    root_plain_dls: usize,
    folders: Vec<OpenFolder>,
    pending_h3: Option<String>,
    capture: Capture<'a>,
    items_count: usize,
    links: usize,
    skipped: usize,
    has_dl: bool,
    has_a_href: bool,
}

impl<'a> Parser<'a> {
    fn new() -> Self {
        Self {
            root: Vec::new(),
            root_plain_dls: 0,
            folders: Vec::new(),
            pending_h3: None,
            capture: Capture::None,
            items_count: 0,
            links: 0,
            skipped: 0,
            has_dl: false,
            has_a_href: false,
        }
    }

    fn push_item(&mut self, item: Item) {
        if let Some(folder) = self.folders.last_mut() {
            folder.items.push(item);
        } else {
            self.root.push(item);
        }
    }

    fn flush_pending_h3(&mut self) {
        let can_add = self.folders.len() < MAX_DEPTH && self.items_count < MAX_ITEMS;
        if let Some(name) = self.pending_h3.take().filter(|_| can_add) {
            self.items_count += 1;
            self.push_item(Item::Folder { name, items: Vec::new() });
        }
    }

    fn finish_capture(&mut self) {
        match std::mem::replace(&mut self.capture, Capture::None) {
            Capture::None => {}
            Capture::H3(buf) => {
                let name = buf.finish();
                self.pending_h3 = Some(if name.is_empty() { "Folder".into() } else { name });
            }
            Capture::Link { href, add_date, title } => {
                let Some(raw_href) = href else { return };
                if self.items_count >= MAX_ITEMS {
                    self.skipped += 1;
                    return;
                }
                let Some(decoded_url) = decode_url(raw_href) else {
                    self.skipped += 1;
                    return;
                };
                let Some(parsed) = parse_allowed(&decoded_url) else {
                    self.skipped += 1;
                    return;
                };
                let mut title = title.finish();
                if title.is_empty() {
                    title = parsed.host_str().unwrap_or("").chars().take(MAX_TITLE).collect();
                }
                let added = add_date.and_then(parse_add_date);
                let url: String = parsed.into();
                self.items_count += 1;
                self.links += 1;
                self.push_item(Item::Link { url, title, added });
            }
        }
    }

    fn open_dl(&mut self) {
        self.has_dl = true;
        let can_open = self.folders.len() < MAX_DEPTH && self.items_count < MAX_ITEMS;
        if let Some(name) = self.pending_h3.take().filter(|_| can_open) {
            self.items_count += 1;
            self.folders.push(OpenFolder { name, items: Vec::new(), plain_dls: 0 });
            return;
        }
        if let Some(top) = self.folders.last_mut() {
            top.plain_dls += 1;
        } else {
            self.root_plain_dls += 1;
        }
    }

    fn close_dl(&mut self) {
        if let Some(top) = self.folders.last_mut() {
            if top.plain_dls > 0 {
                top.plain_dls -= 1;
                return;
            }
            if let Some(folder) = self.folders.pop() {
                self.push_item(Item::Folder { name: folder.name, items: folder.items });
            }
        } else if self.root_plain_dls > 0 {
            self.root_plain_dls -= 1;
        }
    }

    fn on_text(&mut self, text: &str) {
        let buf = match &mut self.capture {
            Capture::None => return,
            Capture::H3(buf) | Capture::Link { title: buf, .. } => buf,
        };
        decode_entities_into(text, |c| buf.push_char(c));
    }

    fn on_tag(&mut self, is_end: bool, name: &str, href: Option<&'a str>, add_date: Option<&'a str>) {
        if is_end {
            if name.eq_ignore_ascii_case("dl") {
                self.finish_capture();
                self.flush_pending_h3();
                self.close_dl();
            } else if (name.eq_ignore_ascii_case("h3") && matches!(self.capture, Capture::H3(_)))
                || (name.eq_ignore_ascii_case("a") && matches!(self.capture, Capture::Link { .. }))
            {
                self.finish_capture();
            }
            return;
        }

        if name.eq_ignore_ascii_case("h3") {
            self.finish_capture();
            self.flush_pending_h3();
            self.capture = Capture::H3(TitleBuf::new());
        } else if name.eq_ignore_ascii_case("dl") {
            self.finish_capture();
            self.open_dl();
        } else if name.eq_ignore_ascii_case("a") {
            self.finish_capture();
            self.flush_pending_h3();
            if href.is_some() {
                self.has_a_href = true;
            }
            self.capture = Capture::Link { href, add_date, title: TitleBuf::new() };
        } else if name.eq_ignore_ascii_case("dt") || name.eq_ignore_ascii_case("dd") || name.eq_ignore_ascii_case("h1") {
            // Close any unclosed `<A>` or `<H3>`, but keep a pending H3 intact across `<DD>` descriptions.
            self.finish_capture();
        }
    }

    fn finish(mut self, has_doctype: bool) -> Option<Read> {
        self.finish_capture();
        self.flush_pending_h3();
        while let Some(folder) = self.folders.pop() {
            self.push_item(Item::Folder { name: folder.name, items: folder.items });
        }
        if !has_doctype && !(self.has_dl && self.has_a_href) {
            return None;
        }
        Some(Read { items: self.root, links: self.links, skipped: self.skipped })
    }
}

/// Linear-time tag scanner; every slice boundary is an ASCII byte or `text.len()`.
fn scan<'a>(text: &'a str, parser: &mut Parser<'a>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = 0;

    while pos < len {
        let text_start = pos;
        while pos < len && bytes[pos] != b'<' {
            pos += 1;
        }
        if pos > text_start {
            parser.on_text(&text[text_start..pos]);
        }
        if pos >= len {
            break;
        }

        let rest = &bytes[pos..];
        if rest.starts_with(b"<!--") {
            pos = match find_bytes(&bytes[pos + 4..], b"-->") {
                Some(rel) => pos + 4 + rel + 3,
                None => len,
            };
            continue;
        }
        if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
            pos += 2;
            while pos < len && bytes[pos] != b'>' {
                pos += 1;
            }
            if pos < len {
                pos += 1;
            }
            continue;
        }

        let is_end = bytes.get(pos + 1) == Some(&b'/');
        let name_start = if is_end { pos + 2 } else { pos + 1 };
        if !bytes.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            parser.on_text("<");
            pos += 1;
            continue;
        }

        let mut i = name_start;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let tag_name = &text[name_start..i];
        let want_attrs = !is_end && tag_name.eq_ignore_ascii_case("a");
        let mut href: Option<&'a str> = None;
        let mut add_date: Option<&'a str> = None;
        let mut closed = false;

        while i < len {
            while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
                i += 1;
            }
            if i >= len {
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                closed = true;
                break;
            }

            let attr_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' && bytes[i] != b'/' {
                i += 1;
            }
            let attr_name = &text[attr_start..i];

            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && bytes[i] == b'=' {
                i += 1;
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    i += 1;
                    let val_start = i;
                    while i < len && bytes[i] != quote {
                        i += 1;
                    }
                    let v = &text[val_start..i];
                    if i < len {
                        i += 1;
                    }
                    v
                } else if bytes[i] == b'>' {
                    ""
                } else {
                    let val_start = i;
                    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    &text[val_start..i]
                };
                if want_attrs {
                    if attr_name.eq_ignore_ascii_case("href") && href.is_none() {
                        href = Some(val);
                    } else if attr_name.eq_ignore_ascii_case("add_date") && add_date.is_none() {
                        add_date = Some(val);
                    }
                }
            }
        }

        pos = i;
        if closed {
            parser.on_tag(is_end, tag_name, href, add_date);
        }
    }
}

struct TitleBuf {
    out: String,
    chars: usize,
    pending_space: bool,
}

impl TitleBuf {
    fn new() -> Self {
        Self { out: String::new(), chars: 0, pending_space: false }
    }

    fn push_char(&mut self, c: char) {
        if self.chars >= MAX_TITLE {
            return;
        }
        // Check whitespace before control so \t, \n, and \r collapse to spaces instead of disappearing.
        if c.is_whitespace() {
            if self.chars > 0 {
                self.pending_space = true;
            }
        } else if !c.is_control() {
            if self.pending_space {
                if self.chars + 1 >= MAX_TITLE {
                    self.chars = MAX_TITLE;
                    return;
                }
                self.out.push(' ');
                self.chars += 1;
                self.pending_space = false;
            }
            self.out.push(c);
            self.chars += 1;
        }
    }

    fn finish(self) -> String {
        self.out
    }
}

fn decode_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let cap = MAX_URL + 1;
    let mut out = String::new();
    let mut too_long = false;
    decode_entities_into(trimmed, |c| {
        if too_long {
            return;
        }
        if out.is_empty() && c.is_whitespace() {
            return;
        }
        if out.len() + c.len_utf8() > cap {
            too_long = true;
            return;
        }
        out.push(c);
    });
    if too_long {
        return None;
    }
    let end = out.trim_end().len();
    out.truncate(end);
    if out.len() > MAX_URL {
        return None;
    }
    Some(out)
}

fn parse_add_date(raw: &str) -> Option<i64> {
    let n: i64 = raw.trim().parse().ok()?;
    if n < 0 {
        return None;
    }
    if n > 100_000_000_000_000 {
        Some(n / 1_000_000)
    } else if n > 100_000_000_000 {
        Some(n / 1_000)
    } else {
        Some(n)
    }
}

fn decode_entities_into(s: &str, mut emit: impl FnMut(char)) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let start = i;
        while i < len && bytes[i] != b'&' {
            i += 1;
        }
        if i > start {
            for c in s[start..i].chars() {
                emit(c);
            }
        }
        if i >= len {
            break;
        }
        if let Some((ch, next)) = parse_entity(s, i) {
            emit(ch);
            i = next;
        } else {
            emit('&');
            i += 1;
        }
    }
}

fn parse_entity(s: &str, amp: usize) -> Option<(char, usize)> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut j = amp + 1;
    if j >= len {
        return None;
    }
    if bytes[j] == b'#' {
        j += 1;
        if j >= len {
            return None;
        }
        let hex = matches!(bytes[j], b'x' | b'X');
        if hex {
            j += 1;
        }
        let digit_start = j;
        let mut val: u32 = 0;
        while j < len {
            let d = match bytes[j] {
                b'0'..=b'9' => u32::from(bytes[j] - b'0'),
                b'a'..=b'f' if hex => u32::from(bytes[j] - b'a' + 10),
                b'A'..=b'F' if hex => u32::from(bytes[j] - b'A' + 10),
                _ => break,
            };
            val = val.saturating_mul(if hex { 16 } else { 10 }).saturating_add(d);
            j += 1;
        }
        if j > digit_start && j < len && bytes[j] == b';' {
            return Some((char::from_u32(val).unwrap_or('\u{FFFD}'), j + 1));
        }
        return None;
    }

    let name_start = j;
    let limit = (name_start + 4).min(len);
    while j < limit && bytes[j].is_ascii_alphabetic() {
        j += 1;
    }
    if j < len && bytes[j] == b';' {
        let name = &s[name_start..j];
        let ch = if name.eq_ignore_ascii_case("amp") {
            '&'
        } else if name.eq_ignore_ascii_case("lt") {
            '<'
        } else if name.eq_ignore_ascii_case("gt") {
            '>'
        } else if name.eq_ignore_ascii_case("quot") {
            '"'
        } else if name.eq_ignore_ascii_case("apos") {
            '\''
        } else if name.eq_ignore_ascii_case("nbsp") {
            '\u{00A0}'
        } else {
            return None;
        };
        return Some((ch, j + 1));
    }
    None
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn push_indent(out: &mut String, depth: usize) {
    for _ in 0..depth.min(MAX_DEPTH + 1) {
        out.push_str("    ");
    }
}

fn escape_html(out: &mut String, s: &str) {
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc = match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            _ => continue,
        };
        if i > start {
            out.push_str(&s[start..i]);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if start < s.len() {
        out.push_str(&s[start..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_like_sample() {
        let huge_icon = "A".repeat(4096);
        let html = format!(
            "\u{FEFF}<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
             <!-- This is an automatically generated file. -->\n\
             <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
             <TITLE>Bookmarks</TITLE>\n\
             <H1>Bookmarks</H1>\n\
             <DL><p>\n\
                 <DT><H3 ADD_DATE=\"1700000000\" PERSONAL_TOOLBAR_FOLDER=\"true\">Bookmarks bar</H3>\n\
                 <DL><p>\n\
                     <DT><A HREF=\"https://example.com/search?a=1&amp;b=2\" ADD_DATE=\"1700000001\" \
                         ICON=\"data:image/png;base64,{huge_icon}\">A &amp; B &lt;<b>C</b>&gt; &quot;D&quot; \
                         &#39;E&#39; &apos;F&apos; &nbsp; &#65; &#x1F980; &unknown; &#xD800;</A>\n\
                     <DT><H3>Nested</H3>\n\
                     <DL><p>\n\
                         <DT><A TITLE='x > y' HREF='http://rust-lang.org' ADD_DATE=1700000002>Rust</A>\n\
                     </DL><p>\n\
                 </DL><p>\n\
             </DL><p>\n"
        );

        let r = read(html.as_bytes()).unwrap();
        assert_eq!(r.links, 2);
        assert_eq!(r.skipped, 0);
        assert_eq!(
            r.items,
            vec![Item::Folder {
                name: "Bookmarks bar".into(),
                items: vec![
                    Item::Link {
                        url: "https://example.com/search?a=1&b=2".into(),
                        title: "A & B <C> \"D\" 'E' 'F' A 🦀 &unknown; \u{FFFD}".into(),
                        added: Some(1_700_000_001),
                    },
                    Item::Folder {
                        name: "Nested".into(),
                        items: vec![Item::Link { url: "http://rust-lang.org/".into(), title: "Rust".into(), added: Some(1_700_000_002) }],
                    },
                ],
            }]
        );
    }

    #[test]
    fn firefox_like_sample() {
        let html = "\
            <!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
            <META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n\
            <TITLE>Bookmarks</TITLE>\n\
            <H1>Bookmarks Menu</H1>\n\
            <DL><p>\n\
                <DT><H3 ADD_DATE=\"1600000000\">Reading</H3>\n\
                <DD>Folder description that must be ignored\n\
                <DL><p>\n\
                    <DT><A HREF=\"https://servo.org/blog\" ADD_DATE=\"1700000000000\" ICON=\"data:image/png;base64,AAAA\">Servo</A>\n\
                    <DD>Browser engine blog\n\
                    <HR>\n\
                    <DT><A HREF=\"https://wpt.fyi\" ADD_DATE=\"1700000005000000\">WPT</A>\n\
                    <DT><H3>Empty Inline</H3>\n\
                    <DT><A HREF=\"https://docs.rs\" ADD_DATE=\"-10\">Docs</A>\n\
                    <DT><A HREF=\"https://crates.io\" ADD_DATE=\"not-a-number\">Crates</A>\n\
                </DL><p>\n\
                <DT><H3>Empty Explicit</H3>\n\
                <DL><p></DL><p>\n\
            </DL><p>\n";

        let r = read(html.as_bytes()).unwrap();
        assert_eq!(r.links, 4);
        assert_eq!(r.skipped, 0);
        assert_eq!(
            r.items,
            vec![
                Item::Folder {
                    name: "Reading".into(),
                    items: vec![
                        Item::Link { url: "https://servo.org/blog".into(), title: "Servo".into(), added: Some(1_700_000_000) },
                        Item::Link { url: "https://wpt.fyi/".into(), title: "WPT".into(), added: Some(1_700_000_005) },
                        Item::Folder { name: "Empty Inline".into(), items: vec![] },
                        Item::Link { url: "https://docs.rs/".into(), title: "Docs".into(), added: None },
                        Item::Link { url: "https://crates.io/".into(), title: "Crates".into(), added: None },
                    ],
                },
                Item::Folder { name: "Empty Explicit".into(), items: vec![] },
            ]
        );
    }

    #[test]
    fn skips_disallowed_schemes_and_long_urls() {
        assert!(allowed("https://example.com"));
        assert!(allowed("http://example.com/a?b=c"));
        assert!(!allowed("javascript:alert(1)"));
        assert!(!allowed("data:text/html,<script>alert(1)</script>"));
        assert!(!allowed("file:///etc/passwd"));
        assert!(!allowed("about:blank"));
        assert!(!allowed("chrome://settings"));
        assert!(!allowed("oxide://tokens"));
        assert!(!allowed("place:sort=8&maxResults=10"));
        assert!(!allowed("http://"));
        assert!(!allowed(&format!("https://example.com/{}", "a".repeat(MAX_URL))));

        let long_url = format!("https://example.com/{}", "a".repeat(MAX_URL));
        let html = format!(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1><DL>\n\
             <DT><A HREF=\"javascript:alert(1)\">JS</A>\n\
             <DT><A HREF=\"data:text/html,hi\">Data</A>\n\
             <DT><A HREF=\"place:type=6&sort=14\">Most Visited</A>\n\
             <DT><A HREF=\"file:///C:/secret\">File</A>\n\
             <DT><A HREF=\"about:blank\">About</A>\n\
             <DT><A HREF=\"chrome://flags\">Chrome</A>\n\
             <DT><A HREF=\"oxide://newtab\">Oxide</A>\n\
             <DT><A HREF=\"{long_url}\">Too Long</A>\n\
             <DT><A HREF=\"https://valid.example/\">Good</A>\n\
             </DL>"
        );
        let r = read(html.as_bytes()).unwrap();
        assert_eq!(r.links, 1);
        assert_eq!(r.skipped, 8);
        assert_eq!(r.items, vec![Item::Link { url: "https://valid.example/".into(), title: "Good".into(), added: None }]);
    }

    #[test]
    fn depth_ten_thousand_does_not_overflow_and_flattens() {
        let depth = 10_000;

        // 10,000 nested folders flatten at MAX_DEPTH.
        let mut nested = String::from("<!DOCTYPE NETSCAPE-Bookmark-file-1>");
        for i in 0..depth {
            let _ = write!(nested, "<H3>F{i}</H3><DL>");
        }
        nested.push_str("<A HREF=\"https://deep.example/\">Deep</A>");
        for _ in 0..depth {
            nested.push_str("</DL>");
        }

        let r = read(nested.as_bytes()).unwrap();
        assert_eq!(r.links, 1);
        assert_eq!(r.skipped, 0);

        let mut cur = r.items.as_slice();
        let mut folders = 0;
        while let [Item::Folder { items, .. }] = cur {
            folders += 1;
            cur = items.as_slice();
        }
        assert_eq!(folders, MAX_DEPTH);
        assert_eq!(cur, [Item::Link { url: "https://deep.example/".into(), title: "Deep".into(), added: None }].as_slice());

        // 10,000 bare <DL> nesting levels.
        let mut bare = String::from("<!DOCTYPE NETSCAPE-Bookmark-file-1>");
        for _ in 0..depth {
            bare.push_str("<DL>");
        }
        bare.push_str("<A HREF=\"https://bare.example/\">Bare</A>");
        for _ in 0..depth {
            bare.push_str("</DL>");
        }
        let r = read(bare.as_bytes()).unwrap();
        assert_eq!(r.links, 1);
        assert_eq!(r.items.len(), 1);
    }

    #[test]
    fn truncates_hundred_thousand_links_to_max_items() {
        let total = 100_000;
        let mut html = String::with_capacity(total * 44);
        html.push_str("<!DOCTYPE NETSCAPE-Bookmark-file-1><DL>");
        for i in 0..total {
            let _ = write!(html, "<DT><A HREF=\"https://example.com/{i}\">{i}</A>");
        }
        html.push_str("</DL>");

        let r = read(html.as_bytes()).unwrap();
        assert_eq!(r.links, MAX_ITEMS);
        assert_eq!(r.items.len(), MAX_ITEMS);
        assert_eq!(r.skipped, total - MAX_ITEMS);
    }

    #[test]
    fn unclosed_file_and_extra_closing_dl() {
        let html = "<!DOCTYPE NETSCAPE-Bookmark-file-1></DL></DL><DL>\
                    <DT><H3>Open Folder</H3><DL>\
                    <DT><A HREF=\"https://first.example\">First</A>\
                    <DT><A HREF=\"https://second.example\">Second";
        let r = read(html.as_bytes()).unwrap();
        assert_eq!(r.links, 2);
        assert_eq!(r.skipped, 0);
        assert_eq!(
            r.items,
            vec![Item::Folder {
                name: "Open Folder".into(),
                items: vec![
                    Item::Link { url: "https://first.example/".into(), title: "First".into(), added: None },
                    Item::Link { url: "https://second.example/".into(), title: "Second".into(), added: None },
                ],
            }]
        );
    }

    #[test]
    fn truncations_and_garbage_bytes_never_panic() {
        let sample = "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n\
                      <!-- 日本語コメント -->\n\
                      <DL><DT><H3>フォルダ 🦀</H3><DL>\
                      <DT><A HREF=\"https://example.com/café?a=1&amp;b=2\" ADD_DATE=\"1700000000\">Café &amp; 🦀</A>\
                      </DL></DL>"
            .as_bytes();
        for n in 0..=sample.len() {
            let _ = read(&sample[..n]);
        }

        let mut garbage: Vec<u8> = b"<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><A HREF=\"".to_vec();
        garbage.extend_from_slice(&[0xFF, 0xFE, 0x80, 0xC3, 0xE2, 0x82, 0xF0, 0x9F, 0x00, 0x07]);
        garbage.extend_from_slice(b"\">1 < 2 &amp;&#x;&#999999999999999999999;<!--");
        garbage.extend_from_slice(&[0xED, 0xA0, 0x80, 0xC0, 0xAF]);
        for n in 0..=garbage.len() {
            let _ = read(&garbage[..n]);
        }
    }

    #[test]
    fn round_trip_write_read() {
        let items = vec![
            Item::Folder {
                name: "Dev & <Docs> \"Quotes\" 'Single'".into(),
                items: vec![
                    Item::Link {
                        url: "https://example.com/search?a=1&b=2".into(),
                        title: "Search <A & B> \"now\" 'here'".into(),
                        added: Some(1_700_000_000),
                    },
                    Item::Folder { name: "Empty".into(), items: vec![] },
                ],
            },
            Item::Link { url: "http://rust-lang.org/".into(), title: "Rust 🦀".into(), added: None },
        ];

        let written = write(&items);
        assert!(written.contains("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
        assert!(written.contains("&amp;"));
        assert!(written.contains("&lt;"));
        assert!(written.contains("&gt;"));
        assert!(written.contains("&quot;"));
        assert!(written.contains("&#39;"));

        let parsed = read(written.as_bytes()).unwrap();
        assert_eq!(parsed.items, items);
        assert_eq!(parsed.links, 2);
        assert_eq!(parsed.skipped, 0);

        // Deeply nested write does not recurse or overflow the stack.
        let mut deep = vec![Item::Link { url: "https://a.example/".into(), title: "A".into(), added: None }];
        for _ in 0..500 {
            deep = vec![Item::Folder { name: "F".into(), items: deep }];
        }
        assert!(write(&deep).contains("https://a.example/"));
    }

    #[test]
    fn rejects_non_bookmarks_and_oversize() {
        assert_eq!(read(b""), None);
        assert_eq!(read(b"just some plain text"), None);
        assert_eq!(read(b"<html><body><a href=\"https://example.com\">link</a></body></html>"), None);
        assert_eq!(read(b"<dl><dt>term</dt><dd>definition</dd></dl>"), None);
        assert_eq!(read(&vec![b' '; MAX_BYTES + 1]), None);

        // Without DOCTYPE, having both <DL> and <A HREF=...> counts as a bookmarks file.
        let minimal = read(b"<dl><a href=https://example.com>Ex</a></dl>").unwrap();
        assert_eq!(minimal.links, 1);
    }

    #[test]
    fn title_fallbacks_and_cleaning() {
        let long_title = "🦀".repeat(MAX_TITLE + 50);
        let html = format!(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1><DL>\n\
             <DT><H3>  \t\n\x07 </H3><DL>\n\
             <DT><A HREF=\"https://sub.example.com/page\">  \x00\x1B </A>\n\
             <DT><A HREF=\"https://a.example/\">  hello\t\n\x07world  </A>\n\
             <DT><A HREF=\"https://b.example/\">{long_title}</A>\n\
             </DL></DL>"
        );
        let r = read(html.as_bytes()).unwrap();
        assert_eq!(
            r.items,
            vec![Item::Folder {
                name: "Folder".into(),
                items: vec![
                    Item::Link { url: "https://sub.example.com/page".into(), title: "sub.example.com".into(), added: None },
                    Item::Link { url: "https://a.example/".into(), title: "hello world".into(), added: None },
                    Item::Link { url: "https://b.example/".into(), title: "🦀".repeat(MAX_TITLE), added: None },
                ],
            }]
        );
    }
}
