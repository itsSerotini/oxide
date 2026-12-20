//! The page-loading pipeline: fetch → decode → parse HTML → fetch stylesheets (and
//! their `@import`s) concurrently → cascade. Runs on a Tokio runtime; parsing and style
//! run on blocking threads so the network reactor never stalls.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_css::media::{MediaContext, MediaList};
use oxide_css::parser::parse_values;
use oxide_css::parser::{ComponentValue, Rule};
use oxide_css::tokenizer::Token;
use oxide_css::{StyleContext, Styles, Stylesheet, compute_styles, parse_stylesheet};

use crate::image::ImageStore;
use oxide_html::{Document, NodeId};
use oxide_net::{Destination, NetClient, NetError, Request};
use url::Url;

const MAX_STYLESHEETS: usize = 64;
const MAX_IMPORT_DEPTH: usize = 4;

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
    /// The top-level page's URL: requests and cookies are partitioned by its site.
    /// The page's own URL, except in frames.
    pub top: Url,
    /// Base URL for relative references (`<base href>` or the document URL).
    pub base: Url,
    pub status: u16,
    pub http_version: &'static str,
    pub content_type: String,
    pub title: Option<String>,
    pub document: Arc<Document>,
    pub styles: Arc<Styles>,
    /// Typed values, focus and caret (owned by the page thread; empty at load).
    pub form: Arc<oxide_html::FormState>,
    pub stats: PageStats,
    /// Decoded images, filled in after the page is shown. Shared by script snapshots.
    pub images: Arc<ImageStore>,
    /// Web fonts (`@font-face`), loaded after the page is shown like images.
    pub fonts: Arc<crate::fonts::FontStore>,
    /// Media elements' decoded pictures and clocks, shared by script snapshots.
    pub players: Arc<crate::media::MediaHub>,
    /// Author stylesheets in cascade order, kept so script changes can be restyled.
    pub sheets: Arc<Vec<Stylesheet>>,
    pub media: MediaContext,
    /// Parser-inserted classic scripts in document order, already fetched.
    pub scripts: Arc<Vec<PageScript>>,
}

/// A `<script>` element ready to run.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PageScript {
    pub node: NodeId,
    /// URL for external scripts, `inline` otherwise (for error messages).
    pub name: String,
    pub source: Result<String, String>,
    /// `<script type=module>`: runs as a module, after the classic scripts.
    pub module: bool,
    /// An external script (`name` is its URL).
    pub external: bool,
}

/// Parser-inserted scripts to run, in document order: classic scripts and module
/// scripts. `nomodule` fallbacks are skipped, since modules are supported.
fn collect_scripts(doc: &Document, base: &Url) -> Vec<(NodeId, Option<Url>, String, bool)> {
    let mut out = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        if &*e.name != "script" {
            continue;
        }
        let ty = e.attr("type").map(|t| t.trim().to_ascii_lowercase());
        let module = ty.as_deref() == Some("module");
        if !module && (!oxide_js::is_classic_script(ty.as_deref()) || e.attr("nomodule").is_some()) {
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
    out
}

/// Fetches external scripts concurrently; results stay in document order.
async fn fetch_scripts(net: &NetClient, doc: &Document, base: &Url, page: &Url, top: &Url) -> Vec<PageScript> {
    let found = collect_scripts(doc, base);
    let mut set = tokio::task::JoinSet::new();
    let mut out: Vec<Option<PageScript>> = vec![None; found.len()];
    for (i, (node, url, inline, module)) in found.into_iter().enumerate() {
        match url {
            None => out[i] = Some(PageScript { node, name: "inline".into(), source: Ok(inline), module, external: false }),
            Some(u) => {
                let net = net.clone();
                let top = top.clone();
                let page = page.clone();
                set.spawn(async move {
                    let name = u.to_string();
                    let source = if module {
                        crate::script::fetch_module(&net, &u, &page, &top).await
                    } else {
                        fetch_script_text(&net, u, &top).await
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

/// Fetches one script as text (used for parser and dynamically inserted scripts).
pub async fn fetch_script_text(net: &NetClient, url: Url, top: &Url) -> Result<String, String> {
    if url.scheme() == "data" {
        return crate::image::data_url(url.as_str())
            .map(|(b, _)| String::from_utf8_lossy(&b).into_owned())
            .ok_or_else(|| "invalid data: URL".to_string());
    }
    let req = Request::subresource(url, Destination::Script, top);
    match net.fetch(req, &|_, _| {}).await {
        Ok(r) if r.status.is_success() => Ok(oxide_net::charset::decode(&r.body, r.content_type(), false).0),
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
}

impl PageError {
    pub fn title(&self) -> &'static str {
        match self {
            PageError::Net(e) => e.title(),
            PageError::UnsupportedContent(_) => "Can't display this file",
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

/// Where a stylesheet comes from, in document order.
/// Each with the media conditions it applies under (kept, so a resize can re-evaluate them).
enum SheetSource {
    Inline(String, Vec<MediaList>),
    Link(Url, Vec<MediaList>),
}

fn base_url(doc: &Document, url: &Url) -> Url {
    doc.find_element("base")
        .and_then(|b| doc.element(b)?.attr("href").map(str::to_string))
        .and_then(|h| url.join(&h).ok())
        .unwrap_or_else(|| url.clone())
}

/// Whether a media list could match on a screen of some size: sheets that can't
/// (`media=print`) aren't fetched at all; the rest are kept with their condition.
fn could_match(list: &MediaList, ctx: &MediaContext) -> bool {
    let sizes = [(ctx.width, ctx.height), (320.0, 568.0), (3840.0, 2160.0)];
    sizes.iter().any(|&(width, height)| list.matches(&MediaContext { width, height, ..*ctx }))
}

/// An element's `media` attribute as conditions (`None`: it can never match).
fn media_conditions(media: Option<&str>, ctx: &MediaContext) -> Option<Vec<MediaList>> {
    match media.map(|m| MediaList::parse(&parse_values(m))) {
        None => Some(Vec::new()),
        Some(list) if could_match(&list, ctx) => Some(vec![list]),
        Some(_) => None,
    }
}

fn collect_sheets(doc: &Document, base: &Url, media: &MediaContext) -> Vec<SheetSource> {
    let mut out = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        match &*e.name {
            "style" => {
                if let Some(cond) = media_conditions(e.attr("media"), media) {
                    out.push(SheetSource::Inline(doc.text_content(n), cond));
                }
            }
            "link" => {
                let rel = e.attr("rel").unwrap_or("").to_ascii_lowercase();
                let is_sheet = rel.split_ascii_whitespace().any(|r| r == "stylesheet");
                let alternate = rel.split_ascii_whitespace().any(|r| r == "alternate");
                if is_sheet
                    && !alternate
                    && e.attr("disabled").is_none()
                    && let Some(cond) = media_conditions(e.attr("media"), media)
                    && let Some(u) = e.attr("href").and_then(|h| base.join(h.trim()).ok())
                {
                    out.push(SheetSource::Link(u, cond));
                }
            }
            _ => {}
        }
        if out.len() >= MAX_STYLESHEETS {
            break;
        }
    }
    out
}

struct Fetched {
    sheets: Vec<Stylesheet>,
    bytes: usize,
    failures: usize,
}

/// Fetches a stylesheet and, recursively, its `@import`s; returns them in cascade order.
fn fetch_sheet(
    net: NetClient,
    url: Url,
    top: Url,
    media: MediaContext,
    conditions: Vec<MediaList>,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Fetched> + Send>> {
    Box::pin(async move {
        let req = Request::subresource(url.clone(), Destination::Style, &top);
        let resp = match net.fetch(req, &|_, _| {}).await {
            Ok(r) if r.status.is_success() => r,
            Ok(r) => {
                tracing::debug!(url = %url, status = %r.status, "stylesheet HTTP error");
                return Fetched { sheets: Vec::new(), bytes: 0, failures: 1 };
            }
            Err(e) => {
                tracing::debug!(url = %url, error = %e, "stylesheet failed");
                return Fetched { sheets: Vec::new(), bytes: 0, failures: 1 };
            }
        };
        let bytes = resp.body.len();
        let text = oxide_net::charset::decode(&resp.body, resp.content_type(), false).0;
        let sheet_url = resp.url.clone();
        let sheet = tokio::task::spawn_blocking(move || {
            let mut s = parse_stylesheet(&text);
            absolutize(&mut s, &sheet_url);
            s
        })
        .await
        .unwrap_or_default();
        let mut out = Fetched { sheets: Vec::new(), bytes, failures: 0 };
        if depth < MAX_IMPORT_DEPTH {
            let imports: Vec<(Url, MediaList)> = sheet
                .imports()
                .filter(|(_, m)| could_match(m, &media))
                .filter_map(|(u, m)| Some((resp.url.join(u).ok()?, m.clone())))
                .collect();
            let mut set = tokio::task::JoinSet::new();
            for (i, (u, m)) in imports.into_iter().enumerate() {
                let mut cond = conditions.clone();
                if !m.is_empty() {
                    cond.push(m);
                }
                let fut = fetch_sheet(net.clone(), u, top.clone(), media, cond, depth + 1);
                set.spawn(async move { (i, fut.await) });
            }
            let mut results: Vec<(usize, Fetched)> = set.join_all().await;
            results.sort_by_key(|(i, _)| *i);
            for (_, f) in results {
                out.sheets.extend(f.sheets);
                out.bytes += f.bytes;
                out.failures += f.failures;
            }
        }
        let mut sheet = sheet;
        sheet.conditions = conditions;
        out.sheets.push(sheet);
        out
    })
}

/// Loads `url` as a top-level document. `progress` receives 0..1.
pub async fn load_page(
    net: &NetClient,
    url: Url,
    media: MediaContext,
    progress: Arc<dyn Fn(f32) + Send + Sync>,
) -> Result<Page, PageError> {
    load_page_with(net, url, None, None, media, progress).await
}

/// Like [`load_page`]; `post` sends the document request as a POST form submission,
/// and `top` loads it as a frame of the top-level page at that URL.
pub async fn load_page_with(
    net: &NetClient,
    url: Url,
    post: Option<crate::PostBody>,
    top: Option<Url>,
    media: MediaContext,
    progress: Arc<dyn Fn(f32) + Send + Sync>,
) -> Result<Page, PageError> {
    let start = Instant::now();
    let mut stats = PageStats::default();

    // 1. Document (0–60% of the bar).
    let p = progress.clone();
    let resp = if url.scheme() == "data" {
        // `data:` documents (handy for tests and demos).
        let (bytes, mime) = crate::image::data_url(url.as_str()).ok_or_else(|| NetError::InvalidUrl(url.to_string()))?;
        let mime = if mime.is_empty() { "text/plain".to_string() } else { mime };
        oxide_net::Response::synthetic(url, &mime, bytes)
    } else {
        let mut req = Request::document(url);
        req.top_level = top.clone();
        if let Some(p) = post {
            req = req.with_body(oxide_net::Method::POST, Some(p.body.into()), Some(&p.content_type));
        }
        net.fetch(req, &move |got, total| {
            let f = match total {
                Some(t) if t > 0 => got as f32 / t as f32,
                // Unknown length: creep towards 50% as bytes arrive.
                _ => 1.0 - 1.0 / (1.0 + got as f32 / 65536.0),
            };
            p(0.05 + 0.55 * f.min(1.0));
        })
        .await?
    };
    stats.fetch = start.elapsed();
    stats.bytes = resp.body.len();
    stats.from_cache = resp.from_cache;
    stats.redirects = resp.redirects;
    let content_type = resp.content_type().unwrap_or("text/html").to_string();
    let ct = content_type.to_ascii_lowercase();
    let is_text =
        ct.starts_with("text/plain") || ct.starts_with("text/css") || ct.starts_with("application/json") || ct.contains("javascript");
    if !resp.is_html() && !is_text {
        return Err(PageError::UnsupportedContent(content_type.split(';').next().unwrap_or("").trim().to_string()));
    }
    let final_url = resp.url.clone();
    let top = top.unwrap_or_else(|| final_url.clone());
    let status = resp.status.as_u16();
    let http_version = http_version_of(&resp);

    // 2. Decode + parse (blocking pool).
    progress(0.62);
    let t = Instant::now();
    let body = resp.body.clone();
    let html_mode = resp.is_html();
    let document = tokio::task::spawn_blocking(move || {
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

    // 3. Stylesheets, fetched concurrently, kept in document order.
    progress(0.7);
    let t = Instant::now();
    let base = base_url(&document, &final_url);
    let sources = collect_sheets(&document, &base, &media);
    let mut set = tokio::task::JoinSet::new();
    let mut inline: Vec<(usize, String, Vec<MediaList>)> = Vec::new();
    for (i, s) in sources.into_iter().enumerate() {
        match s {
            SheetSource::Inline(css, cond) => inline.push((i, css, cond)),
            SheetSource::Link(u, cond) => {
                let fut = fetch_sheet(net.clone(), u, top.clone(), media, cond, 0);
                set.spawn(async move { (i, fut.await) });
            }
        }
    }
    let total_links = set.len().max(1);
    let mut fetched: Vec<(usize, Fetched)> = Vec::new();
    while let Some(r) = set.join_next().await {
        if let Ok(r) = r {
            fetched.push(r);
        }
        progress(0.7 + 0.2 * fetched.len() as f32 / total_links as f32);
    }
    for (i, css, cond) in inline {
        let b = base.clone();
        let sheet = tokio::task::spawn_blocking(move || {
            let mut s = parse_stylesheet(&css);
            absolutize(&mut s, &b);
            s.conditions = cond;
            s
        })
        .await
        .unwrap_or_default();
        fetched.push((i, Fetched { sheets: vec![sheet], bytes: 0, failures: 0 }));
    }
    fetched.sort_by_key(|(i, _)| *i);
    let mut sheets: Vec<Stylesheet> = Vec::new();
    for (_, f) in fetched {
        stats.subresource_bytes += f.bytes;
        stats.stylesheet_failures += f.failures;
        sheets.extend(f.sheets);
    }
    stats.subresources = t.elapsed();
    stats.stylesheets = sheets.len();
    stats.style_rules = sheets.iter().map(Stylesheet::style_rule_count).sum();

    // Scripts are fetched now and run later on the tab's script thread.
    let scripts = Arc::new(fetch_scripts(net, &document, &base, &final_url, &top).await);

    // 4. Cascade (rayon inside, so keep it off the async workers).
    progress(0.92);
    let t = Instant::now();
    let sheets = Arc::new(sheets);
    let sheets_for_style = sheets.clone();
    let (document, styles) = tokio::task::spawn_blocking(move || {
        let refs: Vec<&Stylesheet> = sheets_for_style.iter().collect();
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

    Ok(Page {
        url: final_url,
        top,
        base,
        images: Arc::new(ImageStore::default()),
        fonts: Default::default(),
        players: Default::default(),
        sheets,
        media,
        scripts,
        status,
        http_version,
        content_type,
        title,
        document: Arc::new(document),
        styles: Arc::new(styles),
        form: Arc::default(),
        stats,
    })
}

/// Loads a page on a private runtime, for the CLI and tests.
pub fn load_blocking(url: Url, media: MediaContext) -> Result<Page, PageError> {
    let rt =
        tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().map_err(|e| NetError::Http(e.to_string()))?;
    rt.block_on(async {
        let net = NetClient::new(oxide_net::HttpsMode::HttpsOnly);
        load_page(&net, url, media, Arc::new(|_| {})).await
    })
}

impl Page {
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

/// Resolves every `url()` in a stylesheet against the sheet's own URL (CSS Values §4.5),
/// so later lookups don't need to know which sheet a value came from.
fn absolutize(sheet: &mut Stylesheet, base: &Url) {
    fn values(v: &mut [ComponentValue], base: &Url) {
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
                ComponentValue::Function { args, .. } => values(args, base),
                ComponentValue::Block { contents, .. } => values(contents, base),
                _ => {}
            }
        }
    }
    fn rules(rs: &mut [Rule], base: &Url) {
        for r in rs {
            match r {
                Rule::Style(s) => {
                    for d in &mut s.declarations {
                        values(&mut d.value, base);
                    }
                }
                Rule::Media { rules: inner, .. } => rules(inner, base),
                Rule::FontFace(decls) => {
                    for d in decls {
                        values(&mut d.value, base);
                    }
                }
                Rule::Import { .. } | Rule::Keyframes(_) => {}
            }
        }
    }
    rules(&mut sheet.rules, base);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_urls_resolve_against_the_sheet() {
        let mut s = parse_stylesheet("a { background: url(img/x.png) } @media screen { b { mask-image: url('/m.svg') } }");
        absolutize(&mut s, &Url::parse("https://cdn.example/css/site.css").unwrap());
        let css = format!("{s:?}");
        assert!(css.contains("https://cdn.example/css/img/x.png"), "{css}");
        assert!(css.contains("https://cdn.example/m.svg"), "{css}");
    }
}
