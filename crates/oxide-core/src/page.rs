//! The page-loading pipeline: fetch → decode → parse HTML → fetch stylesheets (and
//! their `@import`s) concurrently → cascade. Runs on a Tokio runtime; parsing and style
//! run on blocking threads so the network reactor never stalls.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_css::media::MediaContext;
use oxide_css::parser::layers_text;
use oxide_css::sheets::{self, SheetPart, SheetStore};
use oxide_css::{StyleContext, Styles, Stylesheet, compute_styles, parse_stylesheet};

use crate::image::ImageStore;
use crate::origin::{Principal, Sandbox};
use oxide_html::{Document, NodeId};
use oxide_js::Source;
use oxide_net::{Asker, Destination, NetClient, NetError, Referrer, Request};
use url::Url;

/// Linked stylesheets fetched for a page as it loads.
const MAX_STYLESHEETS: usize = 256;
/// How many of them, and of their imports, arrive at a time.
const SHEETS_AT_A_TIME: usize = 32;
const MAX_IMPORT_DEPTH: usize = 4;
/// Sheets one stylesheet may import, directly or not: each can import the same many again.
const MAX_IMPORTS: usize = 256;

#[derive(Debug, Clone, Default)]
pub struct PageStats {
    pub bytes: usize,
    pub subresource_bytes: usize,
    pub fetch: Duration,
    pub parse: Duration,
    pub subresources: Duration,
    pub style: Duration,
    pub total: Duration,
    pub from_cache: bool,
    pub redirects: usize,
    pub stylesheets: usize,
    pub stylesheet_failures: usize,
    pub style_rules: usize,
    pub nodes: usize,
    pub elements: usize,
    pub selectors_matched: usize,
}

/// A loaded document with computed styles. Layout and paint consume this in Phase 3.
#[derive(Clone)]
pub struct Page {
    pub url: Url,
    /// The document's origin, which its URL needn't tell (see [`crate::origin`]).
    pub principal: Principal,
    /// How many `<iframe>`s deep it is (0: it is a tab's own).
    pub depth: u8,
    /// Its sandbox keeps its scripts from running.
    pub no_scripts: bool,
    /// Its sandbox keeps it from saving files.
    pub no_downloads: bool,
    /// Who its requests are from. `top` is the top-level page, whose site partitions
    /// cookies: the page itself, except in frames.
    pub asker: Asker,
    /// Base URL for relative references (`<base href>` or the document URL).
    pub base: Url,
    pub status: u16,
    pub http_version: &'static str,
    pub content_type: String,
    pub title: Option<String>,
    pub document: Arc<Document>,
    /// (As the sheets have them: what animates is in `animations`.)
    pub styles: Arc<Styles>,
    pub animations: Arc<oxide_css::animate::Animations>,
    /// Typed values, focus and caret (owned by the page thread; empty at load).
    pub form: Arc<oxide_html::FormState>,
    pub stats: PageStats,
    /// What its `<img>`s show at this size.
    pub sources: Arc<crate::image::Sources>,
    /// Decoded images, filled in after the page is shown. Shared by script snapshots.
    pub images: Arc<ImageStore>,
    /// Web fonts (`@font-face`), loaded after the page is shown like images.
    pub fonts: Arc<crate::fonts::FontStore>,
    /// Media elements' decoded pictures and clocks, shared by script snapshots.
    pub players: Arc<crate::media::MediaHub>,
    /// What the ad blocker hides in it.
    pub hiding: Option<Arc<crate::hiding::Hiding>>,
    /// Author stylesheets in cascade order, kept so script changes can be restyled.
    pub sheets: Arc<Vec<Stylesheet>>,
    /// Every stylesheet loaded for the page so far; `sheets` is assembled from it.
    pub sheet_store: Arc<SheetStore>,
    /// The URL the document was loaded from: its links resolve against this even after
    /// `history.pushState` changed `url`.
    pub loaded_from: Url,
    pub media: MediaContext,
    /// Parser-inserted classic scripts in document order, already fetched.
    pub scripts: Arc<Vec<PageScript>>,
}

/// What a document in an `<iframe>` gets from around it.
#[derive(Debug, Clone)]
pub struct FrameLoad {
    /// The document that shows it, as its own requests are.
    pub around: Asker,
    /// See [`Page::depth`].
    pub depth: u8,
    /// The site that asks for it (see [`Asker::site`]).
    pub asked_by: String,
    /// Whose `about:` documents are: the origin and base URL of the page that asked.
    pub creator: (Principal, Url),
    pub sandbox: Sandbox,
    /// The HTML of an `about:srcdoc` document.
    pub html: Option<String>,
}

/// A `<script>` element ready to run.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PageScript {
    pub node: NodeId,
    /// URL for external scripts, `inline` otherwise (for error messages).
    pub name: String,
    pub source: Result<Source, String>,
    /// `<script type=module>`: runs as a module, after the classic scripts.
    pub module: bool,
    /// An external script (`name` is its URL).
    pub external: bool,
}

/// What `<meta name=referrer>` asks for.
fn referrer_meta(doc: &Document) -> Option<Referrer> {
    let metas = doc.descendants(Document::ROOT).filter_map(|n| doc.element(n)).filter(|e| &*e.name == "meta");
    metas
        .filter(|e| e.attr("name").is_some_and(|n| n.eq_ignore_ascii_case("referrer")))
        .filter_map(|e| Referrer::parse(e.attr("content")?))
        .last()
}

/// Parser-inserted scripts, in the order they run: those the parser would stop at, then the
/// ones for when it is done (`defer`, and modules), each in document order. `nomodule`
/// fallbacks are skipped, since modules are supported. So are `async` ones, which hold nothing
/// up: the page asks for them itself (`Runtime::start_async_scripts`).
fn collect_scripts(doc: &Document, base: &Url) -> Vec<(NodeId, Option<Url>, String, bool)> {
    let mut out = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        if &*e.name != "script" {
            continue;
        }
        let ty = e.attr("type").map(|t| t.trim().to_ascii_lowercase());
        let module = ty.as_deref() == Some("module");
        if !module && (!oxide_js::is_classic_script(ty.as_deref()) || e.attr("nomodule").is_some()) || oxide_js::is_async_script(e) {
            continue;
        }
        match e.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
            Some(src) => {
                if let Ok(u) = base.join(src) {
                    out.push((n, Some(u), String::new(), module));
                }
            }
            None => out.push((n, None, doc.text_content(n), module)),
        }
    }
    let waits = |n: NodeId| doc.element(n).is_some_and(|e| e.attr("defer").is_some() && e.attr("src").is_some());
    out.sort_by_key(|(n, _, _, module)| *module || waits(*n));
    out
}

/// Fetches external scripts concurrently; results stay in document order.
async fn fetch_scripts(net: NetClient, found: Vec<(NodeId, Option<Url>, String, bool)>, page: Url, asker: Asker) -> Vec<PageScript> {
    let mut set = tokio::task::JoinSet::new();
    let mut out: Vec<Option<PageScript>> = vec![None; found.len()];
    for (i, (node, url, inline, module)) in found.into_iter().enumerate() {
        match url {
            None => out[i] = Some(PageScript { node, name: "inline".into(), source: Ok(inline.into()), module, external: false }),
            Some(u) => {
                let net = net.clone();
                let asker = asker.clone();
                let page = page.clone();
                set.spawn(async move {
                    let name = u.to_string();
                    let source = if module {
                        crate::script::fetch_module(&net, &u, &page, &asker).await
                    } else {
                        fetch_script(&net, u, &page, &asker).await
                    };
                    (i, PageScript { node, name, source, module, external: true })
                });
            }
        }
    }
    while let Some(r) = set.join_next().await {
        if let Ok((i, s)) = r {
            out[i] = Some(s);
        }
    }
    out.into_iter().flatten().collect()
}

/// Fetches one script (parser and dynamically inserted ones) for a document whose origin
/// `page` names, with what was kept of it.
pub async fn fetch_script(net: &NetClient, url: Url, page: &Url, asker: &Asker) -> Result<Source, String> {
    let (text, cached) = fetch_script_text(net, url, page, asker).await?;
    Ok(crate::code::with_code(net, &asker.top, text, false, cached).await)
}

/// [`fetch_script`] as text only, and whether the cache has it.
pub async fn fetch_script_text(net: &NetClient, url: Url, page: &Url, asker: &Asker) -> Result<(String, bool), String> {
    if url.scheme() == "data" {
        return crate::image::data_url(url.as_str())
            .map(|(b, _)| (String::from_utf8_lossy(&b).into_owned(), false))
            .ok_or_else(|| "invalid data: URL".to_string());
    }
    let req = Request::subresource(url, Destination::Script, asker);
    match net.fetch(req, &|_, _| {}).await {
        Ok(r) if r.status.is_success() => match crate::guard::may_run(&r, page)? {
            true => Ok((oxide_net::charset::decode(&r.body, r.content_type(), false).0, r.kept)),
            false => {
                tracing::debug!(url = %r.url, "not a script");
                Ok((String::new(), false))
            }
        },
        Ok(r) => Err(format!("HTTP {}", r.status)),
        Err(e) => Err(e.to_string()),
    }
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page").field("url", &self.url.as_str()).field("status", &self.status).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum PageError {
    #[error(transparent)]
    Net(#[from] NetError),
    /// The page's renderer process died (a crash, or killed for using too much memory).
    #[error("{0}")]
    Crashed(String),
    /// The renderer was stopped because a script kept it busy (by the watchdog or the user).
    #[error("{0}")]
    Stopped(String),
    #[error("Oxide can't display `{0}` content yet")]
    UnsupportedContent(String),
    /// It is a file to save, not a page: nothing changes in the tab that asked for it.
    #[error("This address is a file. It is in the downloads list")]
    File(crate::downloads::Handoff),
}

impl PageError {
    pub fn title(&self) -> &'static str {
        match self {
            PageError::Net(e) => e.title(),
            PageError::UnsupportedContent(_) => "Can't display this file",
            PageError::File(_) => "This is a file",
            PageError::Crashed(_) => "This page crashed",
            PageError::Stopped(_) => "This page stopped responding",
        }
    }
}

fn http_version_of(r: &oxide_net::Response) -> &'static str {
    match format!("{:?}", r.version).as_str() {
        "HTTP/2.0" => "HTTP/2",
        "HTTP/3.0" => "HTTP/3",
        "HTTP/1.0" => "HTTP/1.0",
        _ => "HTTP/1.1",
    }
}

/// Fetches a stylesheet or a font, as `what` says (`data:` URLs too).
pub(crate) async fn fetch_style_resource(
    net: &NetClient,
    url: &Url,
    what: Destination,
    asker: &Asker,
) -> Result<oxide_net::Response, NetError> {
    if url.scheme() == "data" {
        let (bytes, mime) = crate::image::data_url(url.as_str()).ok_or_else(|| NetError::InvalidUrl(url.to_string()))?;
        return Ok(oxide_net::Response::synthetic(url.clone(), &mime, bytes));
    }
    net.fetch(Request::subresource(url.clone(), what, asker), &|_, _| {}).await
}

/// Types shown as the text they are.
fn is_text(content_type: &str) -> bool {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    matches!(ct, "text/plain" | "text/css" | "application/json" | "text/xml" | "application/xml")
        || ct.contains("javascript")
        || ct.ends_with("+json")
        || ct.ends_with("+xml")
}

/// Whether a response to a document request can be shown.
pub(crate) fn can_show(r: &oxide_net::Response) -> bool {
    let ct = r.content_type().unwrap_or("text/html").to_ascii_lowercase();
    r.is_html() || is_text(&ct) || file_document(&ct, &r.url).is_some()
}

/// The page that shows a picture, video or sound opened by itself, as browsers make one.
fn file_document(content_type: &str, url: &Url) -> Option<String> {
    let escape = |s: &str| s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    let (kind, _) = content_type.trim().split_once('/')?;
    let src = escape(url.as_str());
    let shown = match kind {
        "image" => format!("<img src=\"{src}\">"),
        "video" => format!("<video src=\"{src}\" controls autoplay></video>"),
        "audio" => format!("<audio src=\"{src}\" controls autoplay></audio>"),
        _ => return None,
    };
    let name = url.path_segments().and_then(|mut s| s.next_back()).filter(|n| url.scheme() != "data" && !n.is_empty()).unwrap_or("");
    let title = escape(&percent_encoding::percent_decode_str(name).decode_utf8_lossy());
    Some(format!(
        "<!doctype html><title>{title}</title><style>
           body {{ margin: 0; height: 100vh; background: #0e0e0e; display: flex; align-items: center; justify-content: center }}
           img, video {{ max-width: 100%; max-height: 100vh }}
         </style>{shown}"
    ))
}

/// What the fetches of a page's stylesheets share.
#[derive(Clone)]
pub(crate) struct SheetLoad {
    /// Whose room for text they take.
    store: Arc<SheetStore>,
    /// So many files arrive at a time.
    turns: Arc<tokio::sync::Semaphore>,
    /// How many files the sheet imported so far.
    imported: Arc<std::sync::atomic::AtomicUsize>,
}

impl SheetLoad {
    /// For one stylesheet and what it imports.
    pub fn new(store: Arc<SheetStore>, turns: Arc<tokio::sync::Semaphore>) -> Self {
        Self { store, turns, imported: Arc::default() }
    }
}

/// Fetches a stylesheet and, recursively, its `@import`s, in cascade order (`None`: the
/// sheet itself failed).
pub(crate) async fn fetch_sheet(
    net: NetClient,
    url: Url,
    page: Url,
    asker: Asker,
    ctx: MediaContext,
    load: SheetLoad,
) -> Option<Vec<SheetPart>> {
    fetch_sheet_in(net, url, page, asker, ctx, Default::default(), 0, load).await
}

/// `media` and `layer`: the import conditions that led here.
#[allow(clippy::too_many_arguments)]
fn fetch_sheet_in(
    net: NetClient,
    url: Url,
    page: Url,
    asker: Asker,
    ctx: MediaContext,
    (media, layer): (Vec<String>, Vec<String>),
    depth: usize,
    load: SheetLoad,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Vec<SheetPart>>> + Send>> {
    Box::pin(async move {
        let turn = load.turns.acquire().await.ok()?;
        let resp = match fetch_style_resource(&net, &url, Destination::Style, &asker).await {
            Ok(r) if r.status.is_success() => r,
            Ok(r) => {
                tracing::debug!(url = %url, status = %r.status, "stylesheet HTTP error");
                return None;
            }
            Err(e) => {
                tracing::debug!(url = %url, error = %e, "stylesheet failed");
                return None;
            }
        };
        if !crate::guard::may_style(&resp, &page) {
            tracing::debug!(url = %url, content_type = ?resp.content_type(), "not a stylesheet");
            return None;
        }
        let text = oxide_net::charset::decode(&resp.body, resp.content_type(), false).0;
        if !load.store.take(text.len()) {
            tracing::debug!(url = %url, "too much CSS for one page");
            return None;
        }
        drop(turn);
        let mut out = Vec::new();
        // Only sheets that mention `@import` are parsed for them here.
        if depth < MAX_IMPORT_DEPTH && text.contains("@import") {
            let sheet = parse_stylesheet(&text);
            let mut set = tokio::task::JoinSet::new();
            let mut before = Vec::new();
            for (i, import) in sheet.imports().enumerate() {
                if let Some(named) = import.before {
                    let part = SheetPart {
                        base: resp.url.to_string(),
                        text: layers_text(named).into(),
                        media: media.clone(),
                        layer: layer.clone(),
                    };
                    before.push((i, Some(vec![part])));
                }
                let Some(u) = Some(import.media).filter(|m| sheets::could_match(m, &ctx)).and_then(|_| resp.url.join(import.url).ok())
                else {
                    continue;
                };
                if load.imported.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_IMPORTS {
                    break;
                }
                let (mut media, mut layer) = (media.clone(), layer.clone());
                if !import.media.is_empty() {
                    media.push(import.media.to_css());
                }
                layer.extend(import.layer.iter().map(|l| l.to_string()));
                let fut = fetch_sheet_in(net.clone(), u, page.clone(), asker.clone(), ctx, (media, layer), depth + 1, load.clone());
                set.spawn(async move { (i, fut.await) });
            }
            // (Sorting keeps the names of layers before what is imported there.)
            before.extend(set.join_all().await);
            before.sort_by_key(|(i, _)| *i);
            out.extend(before.into_iter().flat_map(|(_, parts)| parts.unwrap_or_default()));
        }
        out.push(SheetPart { base: resp.url.to_string(), text: (&*text).into(), media, layer });
        Some(out)
    })
}

/// A control that has a picker of the browser's.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// A drop-down `<select>`.
    Select,
    /// `<input type=file>`: whether it takes several, and its `accept`.
    File {
        many: bool,
        accept: String,
    },
    Color,
    /// `<input type=date>` and the like.
    Date(DateKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateKind {
    Date,
    Month,
    Week,
    Time,
    DateTime,
}

impl Control {
    /// What `node` is, in the browser's copy of the page. `None`: nothing with a picker, or
    /// nothing the user can use.
    pub fn of(page: &Page, node: NodeId) -> Option<Control> {
        let doc = &page.document;
        let e = doc.get_element(node)?;
        if oxide_css::selector::is_disabled(doc, node) || oxide_html::form::is_inert(doc, node) {
            return None;
        }
        if &*e.name == "select" {
            return oxide_html::form::list_rows(doc, node).is_none().then_some(Control::Select);
        }
        if &*e.name != "input" {
            return None;
        }
        let kind = match oxide_html::form::input_type(doc, node).as_deref()? {
            "file" => {
                let accept = e.attr("accept").unwrap_or_default().chars().take(4096).collect();
                return Some(Control::File { many: e.attr("multiple").is_some(), accept });
            }
            "color" => return Some(Control::Color),
            "date" => DateKind::Date,
            "month" => DateKind::Month,
            "week" => DateKind::Week,
            "time" => DateKind::Time,
            "datetime-local" => DateKind::DateTime,
            _ => return None,
        };
        // (Files and colours can't be read-only.)
        e.attr("readonly").is_none().then_some(Control::Date(kind))
    }
}

/// Loads `url` as a top-level document. `progress` receives 0..1.
pub async fn load_page(
    net: &NetClient,
    url: Url,
    media: MediaContext,
    progress: Arc<dyn Fn(f32) + Send + Sync>,
) -> Result<Page, PageError> {
    load_page_with(net, url, None, None, None, media, progress).await
}

/// Like [`load_page`]; `post` sends the document request as a POST form submission,
/// `asked_by` is the site whose page asks for it ([`Page::site`]; `None`: the user), and
/// `frame` loads it in one.
pub async fn load_page_with(
    net: &NetClient,
    url: Url,
    post: Option<crate::PostBody>,
    asked_by: Option<String>,
    frame: Option<FrameLoad>,
    media: MediaContext,
    progress: Arc<dyn Fn(f32) + Send + Sync>,
) -> Result<Page, PageError> {
    let start = Instant::now();
    let mut stats = PageStats::default();

    // 1. Document (0–60% of the bar).
    let p = progress.clone();
    let resp = if let Some(f) = frame.as_ref().filter(|_| url.scheme() == "about") {
        oxide_net::Response::synthetic(url, "text/html;charset=utf-8", f.html.clone().unwrap_or_default().into_bytes())
    } else if url.scheme() == "data" {
        // `data:` documents (handy for tests and demos).
        let (bytes, mime) = crate::image::data_url(url.as_str()).ok_or_else(|| NetError::InvalidUrl(url.to_string()))?;
        let mime = if mime.is_empty() { "text/plain".to_string() } else { mime };
        oxide_net::Response::synthetic(url, &mime, bytes)
    } else {
        let mut req = Request::document(url);
        (req.top_level, req.asked_by) = match &frame {
            Some(f) => (Some(f.around.top.clone()), Some(f.asked_by.clone())),
            None => (None, asked_by),
        };
        req.document = frame.as_ref().map(|f| f.around.document.clone());
        req.referrer = frame.as_ref().map(|f| f.around.referrer).unwrap_or_default();
        if let Some(p) = post {
            req = req.with_body(oxide_net::Method::POST, Some(p.body), Some(&p.content_type));
        }
        let asked = req.clone();
        let got = |got, total: Option<u64>| {
            let f = match total {
                Some(t) if t > 0 => got as f32 / t as f32,
                // Unknown length: creep towards 50% as bytes arrive.
                _ => 1.0 - 1.0 / (1.0 + got as f32 / 65536.0),
            };
            p(0.05 + 0.55 * f.min(1.0));
        };
        match net.fetch_or_open(req, &got, &crate::downloads::is_file).await? {
            oxide_net::Fetched::Page(r) => r,
            oxide_net::Fetched::File(d) => return Err(PageError::File(crate::downloads::Handoff::new(d, asked))),
        }
    };
    stats.fetch = start.elapsed();
    stats.bytes = resp.body.len();
    stats.from_cache = resp.from_cache;
    stats.redirects = resp.redirects;
    let content_type = resp.content_type().unwrap_or("text/html").to_string();
    let ct = content_type.to_ascii_lowercase();
    // Errors keep their own page: a 404 with a picture isn't the picture.
    let file = if resp.status.is_success() { file_document(&ct, &resp.url) } else { None };
    if !resp.is_html() && !is_text(&ct) && file.is_none() {
        return Err(PageError::UnsupportedContent(content_type.split(';').next().unwrap_or("").trim().to_string()));
    }
    let final_url = resp.url.clone();
    // `about:` documents are their creator's: its origin, and its base URL.
    let creator = frame.as_ref().filter(|_| final_url.scheme() == "about").map(|f| &f.creator);
    let loaded_from = creator.map_or_else(|| final_url.clone(), |c| c.1.clone());
    let sandbox = frame.as_ref().map(|f| f.sandbox).unwrap_or_default();
    let depth = frame.as_ref().map_or(0, |f| f.depth);
    let principal = match creator {
        _ if sandbox.opaque => Principal::opaque(),
        Some(c) => c.0.clone(),
        None => Principal::of(&final_url),
    };
    let mut asker = match &frame {
        // In a page of another site, or in a frame of one, it is nobody's.
        Some(f) => {
            let site = if f.around.site == principal.site() { principal.site() } else { String::new() };
            Asker { top: f.around.top.clone(), site, document: loaded_from.clone(), referrer: Default::default() }
        }
        None => Asker { top: final_url.clone(), site: principal.site(), document: final_url.clone(), referrer: Default::default() },
    };
    // (An `about:` document tells what its creator does: nothing says more than the usual.)
    let said = resp.headers.get("referrer-policy").and_then(|v| v.to_str().ok()).and_then(Referrer::parse);
    let status = resp.status.as_u16();
    let http_version = http_version_of(&resp);

    // 2. Decode + parse (blocking pool).
    progress(0.62);
    let t = Instant::now();
    let body = resp.body.clone();
    let html_mode = resp.is_html();
    let document = tokio::task::spawn_blocking(move || {
        if let Some(html) = file {
            return oxide_html::parse(&html);
        }
        let (text, _) = oxide_net::charset::decode(&body, Some(&ct), html_mode);
        if html_mode {
            oxide_html::parse(&text)
        } else {
            // Plain text is shown as a <pre> document, like browsers do.
            let escaped = text.replace('&', "&amp;").replace('<', "&lt;");
            oxide_html::parse(&format!("<pre>{escaped}</pre>"))
        }
    })
    .await
    .unwrap_or_default();
    stats.parse = t.elapsed();
    let title = document.title();
    asker.referrer = referrer_meta(&document).or(said).unwrap_or_default();

    tracing::trace!(url = %final_url, "parsed");

    // 3. Stylesheets, fetched concurrently, kept in document order.
    progress(0.7);
    let t = Instant::now();
    let base = sheets::base_url(&document, &loaded_from);
    crate::ahead::follow(net, crate::ahead::hints(&document, &base, &media), principal.url(), &asker);
    // Scripts are fetched beside them, and run later on the tab's script thread.
    let mut scripts = tokio::task::JoinSet::new();
    if !sandbox.no_scripts {
        scripts.spawn(fetch_scripts(net.clone(), collect_scripts(&document, &base), principal.url().clone(), asker.clone()));
    }
    let store = Arc::new(SheetStore::default());
    let mut set = tokio::task::JoinSet::new();
    let turns = Arc::new(tokio::sync::Semaphore::new(SHEETS_AT_A_TIME));
    for u in store.assemble(&document, &loaded_from, &media).missing.into_iter().take(MAX_STYLESHEETS) {
        let fut = fetch_sheet(
            net.clone(),
            u.clone(),
            principal.url().clone(),
            asker.clone(),
            media,
            SheetLoad::new(store.clone(), turns.clone()),
        );
        let store = store.clone();
        set.spawn(async move {
            let parts = fut.await;
            let size = parts.as_ref().map(|p| p.iter().map(|p| p.text.len()).sum::<usize>());
            let _ = tokio::task::spawn_blocking(move || store.insert(u.as_str(), parts)).await;
            size
        });
    }
    let total_links = set.len().max(1);
    let mut done = 0;
    while let Some(r) = set.join_next().await {
        match r {
            Ok(Some(bytes)) => stats.subresource_bytes += bytes,
            _ => stats.stylesheet_failures += 1,
        }
        done += 1;
        progress(0.7 + 0.2 * done as f32 / total_links as f32);
    }
    let (document, sheets) = {
        let (store, url) = (store.clone(), loaded_from.clone());
        tokio::task::spawn_blocking(move || {
            let sheets = store.assemble(&document, &url, &media).sheets;
            (document, sheets)
        })
        .await
        .map_err(|e| NetError::Http(format!("style task failed: {e}")))?
    };
    stats.subresources = t.elapsed();
    stats.stylesheets = sheets.len();
    stats.style_rules = sheets.iter().map(Stylesheet::style_rule_count).sum();

    tracing::trace!(url = %final_url, "stylesheets are there");
    let scripts = scripts.join_next().await.and_then(Result::ok).unwrap_or_default();
    let scripts = Arc::new(scripts);

    tracing::trace!(url = %final_url, "scripts are there");
    // 4. Cascade (rayon inside, so keep it off the async workers).
    progress(0.92);
    let t = Instant::now();
    let sheets = Arc::new(sheets);
    let hiding = crate::hiding::Hiding::of(net.filters(), &loaded_from, &asker.top).await;
    tracing::trace!(url = %final_url, "what is hidden is known");
    let (sheets_for_style, hides) = (sheets.clone(), hiding.clone());
    let (document, styles) = tokio::task::spawn_blocking(move || {
        let hide = hides.map(|h| h.sheet(&document));
        let refs: Vec<&Stylesheet> = sheets_for_style.iter().chain(hide.as_deref()).collect();
        let styles = compute_styles(&document, &refs, &StyleContext { media, ..Default::default() });
        (document, styles)
    })
    .await
    .map_err(|e| NetError::Http(format!("style task failed: {e}")))?;
    stats.style = t.elapsed();
    stats.nodes = document.len();
    stats.elements = styles.element_count();
    stats.selectors_matched = styles.selectors_matched;
    stats.total = start.elapsed();
    progress(1.0);

    tracing::info!(
        url = %final_url,
        status,
        kb = stats.bytes / 1024,
        sheets = stats.stylesheets,
        rules = stats.style_rules,
        elements = stats.elements,
        fetch_ms = stats.fetch.as_millis() as u64,
        parse_ms = stats.parse.as_millis() as u64,
        css_ms = stats.subresources.as_millis() as u64,
        style_ms = stats.style.as_millis() as u64,
        "page loaded"
    );

    let images = Arc::new(ImageStore::default());
    let sources = Arc::new(crate::image::Sources::of(&document, &base, &media, None, &images));
    Ok(Page {
        url: final_url,
        principal,
        depth,
        no_scripts: sandbox.no_scripts,
        no_downloads: sandbox.no_downloads,
        asker,
        base,
        sources,
        images,
        fonts: Default::default(),
        players: Default::default(),
        hiding,
        sheets,
        media,
        sheet_store: store,
        loaded_from,
        scripts,
        status,
        http_version,
        content_type,
        title,
        document: Arc::new(document),
        styles: Arc::new(styles),
        animations: Arc::default(),
        form: Arc::default(),
        stats,
    })
}

/// Loads a page on a private runtime, for the CLI and tests.
pub fn load_blocking(url: Url, media: MediaContext) -> Result<Page, PageError> {
    oxide_css::style::start_threads();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_stack_size(oxide_css::style::STACK_SIZE)
        .build()
        .map_err(|e| NetError::Http(e.to_string()))?;
    rt.block_on(async {
        let net = NetClient::new(oxide_net::HttpsMode::HttpsOnly);
        load_page(&net, url, media, Arc::new(|_| {})).await
    })
}

impl Page {
    /// The site it is of, for the tabs it opens or takes elsewhere.
    pub fn site(&self) -> String {
        self.principal.site()
    }

    /// Headings (`h1`–`h3`) with their computed font size, for the outline view.
    pub fn outline(&self, limit: usize) -> Vec<(u8, String, NodeId)> {
        let doc = &self.document;
        let mut out = Vec::new();
        for n in doc.descendants(Document::ROOT) {
            let Some(e) = doc.element(n) else { continue };
            let level = match &*e.name {
                "h1" => 1,
                "h2" => 2,
                "h3" => 3,
                _ => continue,
            };
            if self.is_hidden(n) {
                continue;
            }
            let text: String = doc.text_content(n).split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                out.push((level, text, n));
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// The first visible paragraphs' text.
    pub fn text_preview(&self, paragraphs: usize, max_chars: usize) -> Vec<String> {
        let doc = &self.document;
        let mut out = Vec::new();
        for n in doc.elements_by_tag("p") {
            if self.is_hidden(n) {
                continue;
            }
            let text: String = doc.text_content(n).split_whitespace().collect::<Vec<_>>().join(" ");
            if text.chars().count() < 40 {
                continue;
            }
            let truncated: String = text.chars().take(max_chars).collect();
            out.push(if truncated.len() < text.len() { format!("{truncated}…") } else { truncated });
            if out.len() >= paragraphs {
                break;
            }
        }
        out
    }

    /// Whether the element or an ancestor computes to `display: none`.
    pub fn is_hidden(&self, n: NodeId) -> bool {
        std::iter::once(n)
            .chain(self.document.ancestors(n))
            .any(|a| self.styles.get(a).is_some_and(|s| s.display == oxide_css::style::Display::None))
    }
}

impl Page {
    /// A DOM dump annotated with key computed values, for `oxide --dump`.
    pub fn dump(&self, max_lines: usize) -> String {
        use std::fmt::Write as _;
        let doc = &self.document;
        let mut out = String::new();
        let mut lines = 0;
        let mut stack: Vec<(NodeId, usize)> = vec![(Document::ROOT, 0)];
        while let Some((n, depth)) = stack.pop() {
            if lines >= max_lines {
                let _ = writeln!(out, "… (truncated)");
                break;
            }
            let pad = "  ".repeat(depth.saturating_sub(1));
            match &doc.node(n).data {
                oxide_html::NodeData::Element(e) => {
                    let Some(s) = self.styles.get(n) else { continue };
                    if s.display == oxide_css::style::Display::None {
                        continue;
                    }
                    let mut sel = e.name.to_string();
                    if let Some(id) = &e.id {
                        let _ = write!(sel, "#{id}");
                    }
                    for c in e.classes.iter().take(3) {
                        let _ = write!(sel, ".{c}");
                    }
                    let bg = s.background();
                    let _ = writeln!(
                        out,
                        "{pad}<{sel}> {:?} {}px/{} w{} {}{}{}{}",
                        s.display,
                        s.font_size.round(),
                        s.font_weight,
                        s.width,
                        s.color.to_hex(),
                        if bg.a > 0 { format!(" bg {}", bg.to_hex()) } else { String::new() },
                        if s.opacity < 1.0 { format!(" opacity {}", s.opacity) } else { String::new() },
                        if s.visibility != oxide_css::style::Visibility::Visible { format!(" {:?}", s.visibility) } else { String::new() },
                    );
                    lines += 1;
                }
                oxide_html::NodeData::Text(t) => {
                    let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !t.is_empty() {
                        let short: String = t.chars().take(80).collect();
                        let _ = writeln!(out, "{pad}{short:?}");
                        lines += 1;
                    }
                }
                _ => {}
            }
            let children: Vec<NodeId> = doc.children(n).collect();
            for c in children.into_iter().rev() {
                stack.push((c, depth + 1));
            }
        }
        out
    }
}
