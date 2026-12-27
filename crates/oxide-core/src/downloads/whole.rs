//! A page saved with its pictures and styles: one HTML file, and beside it a folder
//! `<name>_files` with what the page shows.
//!
//! - **What is saved** is the page as it is now, not as its server sent it: what scripts
//!   added is in it. Its scripts aren't: they have done their work, and would do it again.
//!   A `Content-Security-Policy`, the first thing in the file, keeps what is left of them
//!   (`srcdoc`) from running wherever the file is opened. A picture that has scripts of its own
//!   stays on the web.
//! - **What it needs** is asked for as the page itself asked: with its cookies and its ad
//!   blocker, and from the cache where it is there. Fonts are only taken from the cache: a
//!   sheet often names hundreds, of which a page uses three.
//! - **Files get names of ours**, and a type that is told from their bytes: nothing a page
//!   names comes out as a program. What is of another type, or can't be had, keeps its address
//!   on the web. So do links, frames, sound and video.
//! - It is written twice over the same code ([`html`], [`css`]): first to learn what it
//!   names, then with the names of the files.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oxide_css::media::MediaContext;
use oxide_css::tokenizer::{Token, Tokenizer};
use oxide_html::dom::{ElementData, NodeData};
use oxide_html::{Document, NodeId};
use oxide_net::CacheUse;
use oxide_net::{Asker, Destination, NetClient, Request};
use url::Url;

/// The most files a page takes along, and how large they may be together.
const MOST_FILES: usize = 1000;
const MOST_BYTES: u64 = 512 << 20;
/// How many are asked for at a time.
const AT_A_TIME: usize = 6;

/// A page to save.
#[derive(Clone)]
pub struct Whole {
    pub document: Arc<Document>,
    pub url: Url,
    pub base: Url,
    pub asker: Asker,
    pub media: MediaContext,
}

impl Whole {
    pub fn of(page: &crate::page::Page) -> Self {
        Self {
            document: page.document.clone(),
            url: page.url.clone(),
            base: page.base.clone(),
            asker: page.asker.clone(),
            media: page.media,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Sheet,
    Picture,
    Font,
}

/// What an address becomes. (`None`: it stays as it is.)
type Names<'a> = dyn FnMut(Url, Kind) -> Option<String> + 'a;

/// The folder beside the page. It goes, with what was put in it, unless it is kept.
pub(super) struct Beside {
    path: PathBuf,
    files: parking_lot::Mutex<Vec<PathBuf>>,
    keep: AtomicBool,
    /// While someone has this there is still something to tidy up. It says whether the window
    /// is private.
    busy: Arc<bool>,
}

impl Beside {
    /// The next free one for a page named `name` in `dir`.
    fn create(dir: &Path, name: &str, busy: Arc<bool>) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("the downloads folder can't be used ({e})"))?;
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        for n in 0..10_000 {
            let path = dir.join(if n == 0 { format!("{stem}_files") } else { format!("{stem}_files ({n})") });
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path, files: Default::default(), keep: AtomicBool::new(false), busy }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("the page's folder can't be made ({e})")),
            }
        }
        Err("there are too many folders of that name".into())
    }

    fn put(&self, name: &str, data: &[u8], from: &Url) -> Result<(), String> {
        let path = self.path.join(name);
        let bad = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::StorageFull => "the disk is full".to_string(),
            _ => format!("a file of the page can't be written ({e})"),
        };
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(bad)?;
        self.files.lock().push(path.clone());
        super::system::mark(&path, (!*self.busy).then_some(from));
        std::io::Write::write_all(&mut f, data).map_err(bad)
    }

    pub(super) fn keep(&self) {
        self.keep.store(true, Ordering::SeqCst);
    }

    /// Its name, as an address in the page beside it.
    fn address(&self) -> String {
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        name.bytes().fold(String::new(), |mut s, b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                s.push(b as char);
            } else {
                let _ = write!(s, "%{b:02X}");
            }
            s
        })
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        if self.keep.load(Ordering::SeqCst) {
            return;
        }
        for f in self.files.lock().drain(..) {
            let _ = std::fs::remove_file(f);
        }
        // (Only if nobody else put something in it.)
        let _ = std::fs::remove_dir(&self.path);
    }
}

/// Gets what `page` needs into a folder in `dir`, and gives the text of the page. `came` hears
/// of the bytes that came.
pub(super) async fn save(
    page: Whole,
    net: NetClient,
    dir: PathBuf,
    name: String,
    busy: Arc<bool>,
    came: impl Fn(u64),
) -> Result<(String, Option<Arc<Beside>>), String> {
    let page = Arc::new(page);
    let mut wanted = super::blocking({
        let page = page.clone();
        move || {
            let mut all = Wanted::default();
            html(&page, &mut |u, k| all.name(u, k));
            Ok(all)
        }
    })
    .await?;
    let beside = match wanted.next.is_empty() {
        true => None,
        false => Some(Arc::new(super::blocking(move || Beside::create(&dir, &name, busy)).await?)),
    };
    let (mut files, mut sheets) = (HashMap::new(), Vec::new());
    let (mut running, mut bytes, mut made) = (tokio::task::JoinSet::new(), 0u64, 0usize);
    loop {
        while running.len() < AT_A_TIME && bytes < MOST_BYTES {
            let Some((url, kind)) = wanted.next.pop() else { break };
            let (net, asker, of) = (net.clone(), page.asker.clone(), page.url.clone());
            running.spawn(async move { (get(&net, &url, kind, &asker, &of).await, url, kind) });
        }
        let Some(done) = running.join_next().await else { break };
        let (got, url, kind) = done.map_err(|_| "a file of the page couldn't be had")?;
        let Some((data, ext, from)) = got else { continue };
        bytes += data.len() as u64;
        came(bytes);
        made += 1;
        let file = file_name(made, &url, ext);
        files.insert((url, kind), file.clone());
        if kind == Kind::Sheet {
            // Written once the names of what it needs are known.
            let text = String::from_utf8(data).unwrap_or_default();
            css(&text, &from, &mut |u, k| wanted.name(u, k));
            sheets.push((file, text, from));
        } else if let Some(b) = beside.clone() {
            super::blocking(move || b.put(&file, &data, &from)).await?;
        }
    }
    // (Nothing could be had: no folder.)
    let beside = beside.filter(|_| !files.is_empty());
    super::blocking(move || {
        let named = |url: &Url, kind: Kind, folder: &str| {
            let mut plain = url.clone();
            plain.set_fragment(None);
            let to = files.get(&(plain, kind)).map(|f| format!("{folder}{f}"));
            Some(match (to, url.fragment()) {
                (Some(f), Some(part)) => format!("{f}#{part}"),
                (Some(f), None) => f,
                (None, _) => url.to_string(),
            })
        };
        if let Some(b) = &beside {
            for (file, text, from) in &sheets {
                let mut text = css(text, from, &mut |u, k| named(&u, k, ""));
                if !text.is_ascii() {
                    text.insert_str(0, "@charset \"utf-8\";\n");
                }
                b.put(file, text.as_bytes(), from)?;
            }
        }
        let folder = beside.as_ref().map(|b| format!("{}/", b.address())).unwrap_or_default();
        Ok((html(&page, &mut |u, k| named(&u, k, &folder)), beside))
    })
    .await
}

/// The files a page names, each once.
#[derive(Default)]
struct Wanted {
    seen: std::collections::HashSet<(Url, Kind)>,
    next: Vec<(Url, Kind)>,
}

impl Wanted {
    fn name(&mut self, mut url: Url, kind: Kind) -> Option<String> {
        url.set_fragment(None);
        if matches!(url.scheme(), "http" | "https") && self.seen.len() < MOST_FILES && self.seen.insert((url.clone(), kind)) {
            self.next.push((url, kind));
        }
        None
    }
}

/// A file, the ending it gets, and where it came from.
async fn get(net: &NetClient, url: &Url, kind: Kind, asker: &Asker, page: &Url) -> Option<(Vec<u8>, &'static str, Url)> {
    let to = match kind {
        Kind::Sheet => Destination::Style,
        Kind::Picture => Destination::Image,
        Kind::Font => Destination::Font,
    };
    let mut req = Request::subresource(url.clone(), to, asker);
    req.cache = if kind == Kind::Font { CacheUse::Only } else { CacheUse::Force };
    let r = net.fetch(req, &|_, _| {}).await.inspect_err(|e| tracing::debug!(%url, error = %e, "not saved")).ok()?;
    if !r.status.is_success() {
        return None;
    }
    if kind == Kind::Sheet {
        let may = crate::guard::may_style(&r, page);
        return may.then(|| (oxide_net::charset::decode(&r.body, r.content_type(), false).0.into_bytes(), "css", r.url));
    }
    let ext = ending(&r.body, kind)?;
    Some((r.body.to_vec(), ext, r.url))
}

/// What the bytes are.
fn ending(b: &[u8], kind: Kind) -> Option<&'static str> {
    if kind == Kind::Font {
        return match b.get(..4)? {
            b"wOF2" => Some("woff2"),
            b"wOFF" => Some("woff"),
            b"OTTO" => Some("otf"),
            [0, 1, 0, 0] | b"true" | b"ttcf" => Some("ttf"),
            _ => None,
        };
    }
    let starts = |s: &[u8]| b.starts_with(s);
    Some(match () {
        () if starts(b"\x89PNG") => "png",
        () if starts(b"\xff\xd8\xff") => "jpg",
        () if starts(b"GIF8") => "gif",
        () if starts(b"RIFF") && b.get(8..12) == Some(b"WEBP") => "webp",
        () if b.get(4..8) == Some(b"ftyp") && b.get(8..12).is_some_and(|t| t.starts_with(b"avi")) => "avif",
        () if starts(b"BM") => "bmp",
        () if starts(b"\0\0\x01\0") => "ico",
        () => {
            let text = String::from_utf8_lossy(&b[..b.len().min(4096)]);
            let text = text.trim_start_matches('\u{feff}').trim_start();
            let page = text.get(..14).is_some_and(|t| t.eq_ignore_ascii_case("<!doctype html"));
            return (text.starts_with('<') && !page && text.contains("<svg") && !acts(b)).then_some("svg");
        }
    })
}

#[cfg(test)]
pub(super) fn is_saved_picture(b: &[u8]) -> bool {
    ending(b, Kind::Picture).is_some()
}

/// Whether an SVG file does more than show a picture. (Opened by itself, it is a page.)
fn acts(b: &[u8]) -> bool {
    let text = String::from_utf8_lossy(b).to_ascii_lowercase();
    let handler = |rest: &str| {
        let name = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric());
        name.len() < rest.len() && name.trim_start().starts_with('=')
    };
    ["<script", ":script", "javascript:", "<!entity", "foreignobject"].iter().any(|s| text.contains(s))
        || text
            .match_indices("on")
            .any(|(at, _)| text[..at].ends_with(|c: char| c.is_whitespace() || "\"'/".contains(c)) && handler(&text[at + 2..]))
}

/// A name that says a little of what it is. (It starts with a number: no device is called so.)
fn file_name(n: usize, url: &Url, ext: &str) -> String {
    let last = url.path_segments().and_then(|mut s| s.next_back()).unwrap_or_default();
    let stem = last.split('.').next().unwrap_or_default();
    let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(40).collect();
    if stem.is_empty() { format!("{n}.{ext}") } else { format!("{n}-{stem}.{ext}") }
}

/// CSS with other addresses.
pub(super) fn css(text: &str, base: &Url, names: &mut Names) -> String {
    let mut out = String::with_capacity(text.len());
    let mut tokens = Tokenizer::new(text);
    // The at-rule whose head this is; the brackets that are open, each with whether a string
    // in it is an address; and at which depth an `@font-face` began.
    let (mut head, mut open, mut font) = (String::new(), Vec::<bool>::new(), None);
    loop {
        let from = tokens.position();
        let Some(t) = tokens.next() else { break };
        let was = &text[from..tokens.position()];
        let sheet = head == "import" && open.iter().all(|f| *f);
        let address = match &t {
            Token::Url(u) if head != "namespace" => Some(u),
            Token::String(u) if sheet || open.last() == Some(&true) => Some(u),
            _ => None,
        };
        let to = address.filter(|u| !u.is_empty() && !u.starts_with('#')).and_then(|u| base.join(u).ok()).and_then(|u| {
            let kind = match () {
                () if sheet => Kind::Sheet,
                () if font.is_some() => Kind::Font,
                () => Kind::Picture,
            };
            if matches!(u.scheme(), "http" | "https") { names(u, kind) } else { None }
        });
        match t {
            Token::AtKeyword(ref k) => {
                head = k.to_ascii_lowercase();
                if head == "font-face" {
                    font = Some(open.len());
                }
            }
            Token::Function(ref f) => {
                let f = f.to_ascii_lowercase();
                open.push(matches!(&*f, "url" | "src" | "image-set" | "-webkit-image-set") && head != "namespace");
            }
            Token::OpenParen | Token::OpenSquare => open.push(false),
            Token::OpenCurly => {
                open.push(false);
                head.clear();
            }
            Token::CloseParen | Token::CloseSquare | Token::CloseCurly => {
                open.pop();
                if t == Token::CloseCurly && font.is_some_and(|d| open.len() <= d) {
                    font = None;
                }
            }
            Token::Semicolon => head.clear(),
            _ => {}
        }
        match to {
            None => out.push_str(was),
            Some(to) => {
                // (The comments before it kept it apart from what came before.)
                if was.starts_with("/*") {
                    out.push_str("/**/");
                }
                let new = if matches!(t, Token::Url(_)) { Token::Url(to) } else { Token::String(to) };
                new.to_css(&mut out);
            }
        }
    }
    out
}

/// The text of a page with other addresses.
pub(super) fn html(page: &Whole, names: &mut Names) -> String {
    enum Step {
        Open(NodeId),
        Shadow(NodeId),
        Close(String),
    }
    let doc = &*page.document;
    let mut out = String::new();
    let children = |n: NodeId, todo: &mut Vec<Step>| {
        let at = todo.len();
        todo.extend(doc.children(n).map(Step::Open));
        todo[at..].reverse();
    };
    let mut todo = Vec::new();
    children(Document::ROOT, &mut todo);
    // Before all that a page wrote, so that it counts whatever that is.
    let mut policy = Some("<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\">");
    while let Some(step) = todo.pop() {
        if !matches!(step, Step::Open(n) if matches!(doc.node(n).data, NodeData::Doctype { .. } | NodeData::Comment(_))) {
            out.push_str(policy.take().unwrap_or_default());
        }
        let n = match step {
            Step::Close(name) => {
                let _ = write!(out, "</{name}>");
                continue;
            }
            Step::Shadow(root) => {
                out.push_str("<template shadowrootmode=\"open\">");
                sheets_of(page, root, &mut out, names);
                todo.push(Step::Close("template".into()));
                children(root, &mut todo);
                continue;
            }
            Step::Open(n) => n,
        };
        let e = match &doc.node(n).data {
            NodeData::Element(e) => e,
            NodeData::Text(t) => {
                out.push_str(&t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\u{a0}', "&nbsp;"));
                continue;
            }
            NodeData::Doctype { name, public_id, system_id } => {
                // (They decide how the page is laid out.)
                let name = if is_name(name) { name } else { "html" };
                let clean = |s: &str| s.replace(['"', '>'], "");
                let _ = match (public_id.is_empty(), system_id.is_empty()) {
                    (true, true) => writeln!(out, "<!DOCTYPE {name}>"),
                    (true, false) => writeln!(out, "<!DOCTYPE {name} SYSTEM \"{}\">", clean(system_id)),
                    (false, true) => writeln!(out, "<!DOCTYPE {name} PUBLIC \"{}\">", clean(public_id)),
                    (false, false) => writeln!(out, "<!DOCTYPE {name} PUBLIC \"{}\" \"{}\">", clean(public_id), clean(system_id)),
                };
                continue;
            }
            NodeData::Comment(_) | NodeData::Document => continue,
        };
        // (A renderer may say anything.)
        if !e.name.starts_with(|c: char| c.is_ascii_alphabetic()) || !is_name(&e.name) || is_left_out(page, n, e) {
            continue;
        }
        // A parser takes all that is in these for text, whatever it says: no `&lt;` there.
        let name = if matches!(&*e.name, "xmp" | "plaintext") { "pre" } else { &*e.name };
        // A sheet that scripts changed is what they made of it.
        if let Some(text) = doc.changed_sheet(n).filter(|_| &*e.name == "link" && !in_svg(doc, n)) {
            let from = e.attr("href").and_then(|h| page.base.join(h.trim()).ok()).unwrap_or_else(|| page.base.clone());
            style(text, e.attr("media"), &from, &mut out, names);
            continue;
        }
        let _ = write!(out, "<{name}");
        attributes(page, n, e, &mut out, names);
        out.push('>');
        if oxide_html::is_void(&e.name) {
            continue;
        }
        match name {
            "style" => {
                let css = inside(&css(&doc.style_text(n), &page.base, names));
                out.push_str(&if in_svg(doc, n) { css.replace('&', "&amp;").replace('<', "&lt;") } else { css });
                let _ = write!(out, "</{}>", e.name);
                continue;
            }
            // (Nobody sees it.)
            "iframe" | "noembed" | "noframes" => {
                let _ = write!(out, "</{}>", e.name);
                continue;
            }
            "head" => sheets_of(page, Document::ROOT, &mut out, names),
            // (A parser drops the first line break.)
            "pre" | "textarea" | "listing" => out.push('\n'),
            _ => {}
        }
        todo.push(Step::Close(name.to_string()));
        children(n, &mut todo);
        if let Some(root) = doc.shadow_root(n) {
            todo.push(Step::Shadow(root));
        }
    }
    out
}

/// Whether a parser reads what is in it as it reads SVG.
fn in_svg(doc: &Document, n: NodeId) -> bool {
    let mut up = std::iter::successors(doc.node(n).parent, |p| doc.node(*p).parent).filter_map(|p| doc.element(p));
    up.find_map(|e| match &*e.name {
        "svg" | "math" => Some(true),
        "foreignobject" => Some(false),
        _ => None,
    })
    .unwrap_or(false)
}

/// Whether a parser would read it as one name, and not write it otherwise.
fn is_name(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(|c: char| c.is_ascii_uppercase() || c.is_ascii_whitespace() || c.is_ascii_control() || "<>/=\"'`".contains(c))
}

/// The sheets that scripts gave a tree.
fn sheets_of(page: &Whole, root: NodeId, out: &mut String, names: &mut Names) {
    for text in page.document.adopted_sheets(root) {
        style(text, None, &page.base, out, names);
    }
}

fn style(text: &str, media: Option<&str>, base: &Url, out: &mut String, names: &mut Names) {
    out.push_str("<style");
    if let Some(m) = media {
        attribute("media", m, out);
    }
    let _ = write!(out, ">{}</style>", inside(&css(text, base, names)));
}

/// CSS that doesn't end the `<style>` it is in.
fn inside(css: &str) -> String {
    css.replace("</", "<\\/")
}

/// Scripts, and what only hurries or steers the page on the web.
fn is_left_out(page: &Whole, n: NodeId, e: &ElementData) -> bool {
    let in_picture = || {
        let picture = page.document.node(n).parent.and_then(|p| page.document.element(p));
        picture.is_some_and(|p| &*p.name == "picture")
    };
    match &*e.name {
        "script" | "noscript" | "base" => true,
        // The `<img>` has the one that is shown.
        "source" => in_picture(),
        "meta" => {
            let says = e.attr("http-equiv").map(|v| v.trim().to_ascii_lowercase());
            let steers = matches!(says.as_deref(), Some("content-security-policy" | "refresh" | "content-type" | "x-ua-compatible"));
            e.attr("charset").is_some() || steers
        }
        "link" => {
            let rel = e.attr("rel").unwrap_or_default().to_ascii_lowercase();
            let hurry = ["preload", "modulepreload", "prefetch", "preconnect", "dns-prefetch", "prerender", "manifest"];
            rel.split_ascii_whitespace().any(|r| hurry.contains(&r))
        }
        _ => false,
    }
}

fn attribute(name: &str, value: &str, out: &mut String) {
    let v = value.replace('&', "&amp;").replace('"', "&quot;").replace('\u{a0}', "&nbsp;");
    let v = v.replace('<', "&lt;").replace('>', "&gt;");
    let _ = write!(out, " {name}=\"{v}\"");
}

fn attributes(page: &Whole, n: NodeId, e: &ElementData, out: &mut String, names: &mut Names) {
    let doc = &*page.document;
    let rel = e.attr("rel").unwrap_or_default().to_ascii_lowercase();
    let name = &*e.name;
    let file = |a: &str| match (name, a) {
        ("link", "href") if oxide_css::sheets::link_sheet_url(doc, n, &page.base).is_some() => Some(Kind::Sheet),
        ("link", "href") if rel.contains("icon") => Some(Kind::Picture),
        ("input", "src") | ("video", "poster") | (_, "background") => Some(Kind::Picture),
        ("image", "href" | "xlink:href") => Some(Kind::Picture),
        _ => None,
    };
    if name == "img" {
        let chosen = oxide_css::srcset::choose(doc, n, &page.base, &page.media);
        if let Some(c) = chosen {
            let to = match c.url.scheme() {
                "http" | "https" => names(c.url.clone(), Kind::Picture),
                _ => None,
            };
            let to = to.unwrap_or_else(|| c.url.to_string());
            attribute("src", &to, out);
            if c.density != 1.0 && !to.contains([' ', ',']) {
                attribute("srcset", &format!("{to} {}x", c.density), out);
            }
        }
    }
    for a in &e.attrs {
        // (Those of SVG have capitals, and a renderer may give any. A parser sees none.)
        let (low, value) = (a.name.to_ascii_lowercase(), &*a.value);
        let key = if in_svg(doc, n) || name == "svg" { &*a.name } else { &*low };
        match &*low {
            _ if !is_name(&low) || low.starts_with("on") => continue,
            "nonce" | "integrity" | "ping" => continue,
            // (A file may ask no server for it.)
            "crossorigin" if matches!(name, "img" | "link") => continue,
            "src" | "srcset" | "sizes" | "loading" if name == "img" => continue,
            "style" if value.contains('(') => {
                attribute(key, &css(value, &page.base, names), out);
                continue;
            }
            _ => {}
        }
        let link = matches!(&*low, "href" | "src" | "action" | "formaction" | "data" | "poster" | "background" | "xlink:href");
        let trimmed = value.trim();
        if !link || trimmed.is_empty() || trimmed.starts_with('#') || (key == "data" && name != "object") {
            attribute(key, value, out);
            continue;
        }
        match page.base.join(trimmed) {
            Ok(u) if u.scheme() == "javascript" => {}
            Ok(u) => {
                let to = file(key).filter(|_| matches!(u.scheme(), "http" | "https")).and_then(|k| names(u.clone(), k));
                attribute(key, &to.unwrap_or_else(|| u.to_string()), out);
            }
            Err(_) => attribute(key, value, out),
        }
    }
}
