//! The per-tab page thread: owns the page's JavaScript runtime, a mutable copy of its
//! DOM and its interaction state (hover/active/focus, typed values, caret). Every loaded
//! page gets one, with or without scripts, because input is handled here too.
//!
//! Event loop, per iteration:
//! 1. wait for a message (pointer, key, fetch/script result, resize) or the next timer;
//! 2. run due timers (microtasks run after every task inside the runtime);
//! 3. hand network requests to the shared Tokio runtime, whose results come back as
//!    messages;
//! 4. publish a new [`Page`] snapshot: after DOM changes, a full restyle of a cloned DOM;
//!    after hover/focus/typing only, an incremental restyle that reuses the document.
//!
//! Snapshots are coalesced naturally: everything queued is processed before the next
//! restyle. A slow or looping script stalls only this thread, never the UI. Dropping the
//! [`ScriptHandle`] ends the thread.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use oxide_css::{StyleContext, Stylesheet, compute_styles, restyle_for_state};
use oxide_html::NodeId;
use oxide_js::{FetchResponse, HostRequest, LogLevel, Runtime};
pub use oxide_js::{KeyInput, Modifiers};
use oxide_net::{Destination, NetClient, Request};
use url::Url;

use crate::TabId;
use crate::loader::{LoadEvent, Waker};
use crate::page::{Page, fetch_script_text};

#[derive(Debug)]
pub enum HostMsg {
    /// The pointer is over this element (`None`: outside the page).
    PointerMove(Option<NodeId>),
    /// A button press / release over an element (button 0 is primary).
    PointerDown(Option<NodeId>, u16),
    PointerUp(Option<NodeId>, u16),
    /// A completed click on an element (already hit-tested by the UI).
    Click(NodeId),
    Key { down: bool, key: KeyInput },
    /// Text to insert into the focused field (paste).
    Text(String),
    Resize(f32, f32),
    FetchDone(u32, Result<FetchResponse, String>),
    ScriptLoaded(NodeId, String, Result<String, String>),
}

/// Owned by the loader; dropping it stops the script thread.
pub struct ScriptHandle {
    tx: Sender<HostMsg>,
}

impl ScriptHandle {
    pub fn send(&self, msg: HostMsg) -> bool {
        self.tx.send(msg).is_ok()
    }
}

struct Host {
    tab: TabId,
    nav: u64,
    page: Arc<Page>,
    events: Sender<LoadEvent>,
    wake: Waker,
    net: NetClient,
    rt: tokio::runtime::Handle,
    self_tx: Sender<HostMsg>,
    url: Url,
}

/// Starts the page thread for `page`. `None` only if the thread can't be created.
pub fn spawn(
    page: Arc<Page>,
    tab: TabId,
    nav: u64,
    events: Sender<LoadEvent>,
    wake: Waker,
    net: NetClient,
    rt: tokio::runtime::Handle,
) -> Option<ScriptHandle> {
    let (tx, rx) = channel();
    let self_tx = tx.clone();
    let url = page.url.clone();
    let host = Host { tab, nav, page, events, wake, net, rt, self_tx, url };
    std::thread::Builder::new()
        .name(format!("oxide-js-{}", tab.0))
        // Deeply recursive scripts need room; Boa also enforces a recursion limit.
        .stack_size(16 * 1024 * 1024)
        .spawn(move || host.run(rx))
        .ok()?;
    Some(ScriptHandle { tx })
}

impl Host {
    fn run(mut self, rx: Receiver<HostMsg>) {
        let start = Instant::now();
        let viewport = (self.page.media.width, self.page.media.height);
        let mut rt = Runtime::new((*self.page.document).clone(), self.page.url.clone(), viewport);
        rt.set_cookie_store(Arc::new(JarAccess(self.net.clone())));

        let scripts = self.page.scripts.clone();
        for s in scripts.iter() {
            rt.mark_script(s.node);
            match &s.source {
                Ok(src) => rt.run_script(Some(s.node), src, &s.name),
                Err(e) => tracing::warn!(script = %s.name, error = %e, "script failed to load"),
            }
            self.service(&mut rt);
        }
        rt.lifecycle("interactive");
        rt.lifecycle("complete");
        self.service(&mut rt);
        self.publish(&mut rt);
        tracing::info!(url = %self.page.url, scripts = scripts.len(), ms = start.elapsed().as_millis() as u64, "scripts ran");

        loop {
            let msg = match rt.next_deadline() {
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            // Handle everything already queued before restyling once.
            let mut batch: Vec<HostMsg> = msg.into_iter().collect();
            batch.extend(rx.try_iter());
            for m in batch {
                self.handle(&mut rt, m);
            }
            rt.run_timers(Instant::now());
            self.service(&mut rt);
            self.publish(&mut rt);
        }
        tracing::debug!(tab = self.tab.0, "script thread ended");
    }

    fn handle(&mut self, rt: &mut Runtime, msg: HostMsg) {
        match msg {
            HostMsg::PointerMove(n) => rt.pointer_move(n),
            HostMsg::PointerDown(n, b) => rt.pointer_down(n, b),
            HostMsg::PointerUp(n, b) => rt.pointer_up(n, b),
            HostMsg::Click(node) => rt.click(node),
            HostMsg::Key { down: true, key } => rt.key_down(&key),
            HostMsg::Key { down: false, key } => rt.key_up(&key),
            HostMsg::Text(t) => rt.insert_text(&t),
            HostMsg::Resize(w, h) => rt.set_viewport(w, h),
            HostMsg::FetchDone(id, r) => rt.complete_fetch(id, r),
            HostMsg::ScriptLoaded(node, url, r) => rt.run_loaded_script(node, r, &url),
        }
    }

    /// Forwards console output and turns runtime requests into work.
    fn service(&mut self, rt: &mut Runtime) {
        for (level, msg) in rt.take_console() {
            let msg: String = msg.chars().take(500).collect();
            match level {
                LogLevel::Error => tracing::warn!(target: "js", url = %self.url, "{msg}"),
                LogLevel::Warn => tracing::info!(target: "js", "{msg}"),
                LogLevel::Log | LogLevel::Debug => tracing::debug!(target: "js", "{msg}"),
            }
        }
        for req in rt.take_requests() {
            match req {
                HostRequest::Navigate(url) => {
                    let _ = self.events.send(LoadEvent::Navigate { tab: self.tab, nav: self.nav, url, post: None });
                    (self.wake)();
                }
                HostRequest::Submit { url, content_type, body } => {
                    let post = Some(crate::PostBody { content_type, body });
                    let _ = self.events.send(LoadEvent::Navigate { tab: self.tab, nav: self.nav, url, post });
                    (self.wake)();
                }
                HostRequest::Fetch { id, url, method, body, headers, mode, credentials } => {
                    let (net, tx, top) = (self.net.clone(), self.self_tx.clone(), self.page.url.clone());
                    self.rt.spawn(async move {
                        let req = JsFetch { url, method, body, headers, mode, credentials };
                        let r = js_fetch(&net, req, &top).await;
                        let _ = tx.send(HostMsg::FetchDone(id, r));
                    });
                }
                HostRequest::LoadScript { node, url } => {
                    let (net, tx, top) = (self.net.clone(), self.self_tx.clone(), self.page.url.clone());
                    self.rt.spawn(async move {
                        let r = match Url::parse(&url) {
                            Ok(u) => fetch_script_text(&net, u, &top).await,
                            Err(e) => Err(e.to_string()),
                        };
                        let _ = tx.send(HostMsg::ScriptLoaded(node, url, r));
                    });
                }
            }
        }
    }

    /// Sends a new page snapshot to the UI if anything visible changed. `self.page` is
    /// always the latest snapshot (sent or not), so state diffs are against it.
    fn publish(&mut self, rt: &mut Runtime) {
        let dom = rt.take_dirty();
        let interaction = rt.take_interaction_dirty();
        if !dom && !interaction {
            return;
        }
        let t = Instant::now();
        let p = self.page.clone();
        let refs: Vec<&Stylesheet> = p.sheets.iter().collect();
        let ctx = StyleContext { media: p.media, state: rt.element_state() };
        let form = rt.form_state();
        let (document, styles, restyled) = if dom {
            let document = Arc::new(rt.with_document(|d| d.clone()));
            let styles = compute_styles(&document, &refs, &ctx);
            (document, Arc::new(styles), None)
        } else {
            let mut styles = (*p.styles).clone();
            let n = restyle_for_state(&p.document, &refs, &ctx, &mut styles);
            (p.document.clone(), Arc::new(styles), Some(n))
        };
        // Hovering things no rule styles changes nothing on screen.
        let visible = restyled != Some(0) || form != *p.form;
        let snapshot = Arc::new(Page {
            url: rt.url(),
            base: p.base.clone(),
            status: p.status,
            http_version: p.http_version,
            content_type: p.content_type.clone(),
            title: if dom { document.title() } else { p.title.clone() },
            document,
            styles,
            form: if form == *p.form { p.form.clone() } else { Arc::new(form) },
            stats: p.stats.clone(),
            images: p.images.clone(),
            sheets: p.sheets.clone(),
            media: p.media,
            // Already executed: snapshots never rerun scripts.
            scripts: Arc::new(Vec::new()),
        });
        self.page = snapshot.clone();
        if !visible {
            return;
        }
        tracing::debug!(tab = self.tab.0, dom, restyled = ?restyled, ms = t.elapsed().as_secs_f32() * 1000.0, "page snapshot");
        let _ = self.events.send(LoadEvent::Updated { tab: self.tab, nav: self.nav, page: snapshot });
        (self.wake)();
    }
}

/// `document.cookie` backed by the browser's cookie jar.
struct JarAccess(NetClient);

impl oxide_js::CookieStore for JarAccess {
    fn get(&self, url: &Url) -> String {
        self.0.document_cookie(url)
    }

    fn set(&self, url: &Url, value: &str) {
        self.0.set_document_cookie(url, value);
    }
}

/// A script's `fetch()` / XHR request.
struct JsFetch {
    url: String,
    method: String,
    body: Option<Vec<u8>>,
    headers: Vec<(String, String)>,
    /// `cors`, `no-cors` or `same-origin`.
    mode: String,
    /// `omit`, `same-origin` or `include`.
    credentials: String,
}

/// Headers a page may send cross-origin without a preflight (Fetch §2.2.2, simplified).
fn cors_safelisted(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!(essence.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        _ => false,
    }
}

fn header<'a>(r: &'a oxide_net::Response, name: &str) -> Option<&'a str> {
    r.headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// Whether a cross-origin response may be shown to the page (Fetch §4.9 CORS check).
fn cors_allows(r: &oxide_net::Response, origin: &str, credentials: bool) -> bool {
    match header(r, "access-control-allow-origin") {
        Some("*") => !credentials,
        Some(o) if o == origin => !credentials || header(r, "access-control-allow-credentials") == Some("true"),
        _ => false,
    }
}

/// `fetch()` for scripts, enforcing the same-origin policy:
/// - same-origin requests send cookies unless `credentials: 'omit'`;
/// - cross-origin requests carry `Origin`, send cookies only with `credentials: 'include'`,
///   need an approving `OPTIONS` preflight unless they're "simple", and their responses
///   are only exposed with a matching `Access-Control-Allow-Origin`;
/// - `no-cors` requests get an opaque response (status 0, no body or headers).
async fn js_fetch(net: &NetClient, req: JsFetch, top: &Url) -> Result<FetchResponse, String> {
    let url = Url::parse(&req.url).map_err(|e| e.to_string())?;
    if url.scheme() == "data" {
        let (b, mime) = crate::image::data_url(url.as_str()).ok_or("invalid data: URL")?;
        return Ok(FetchResponse {
            status: 200,
            status_text: "OK".into(),
            url: url.to_string(),
            body: String::from_utf8_lossy(&b).into_owned(),
            headers: vec![("content-type".into(), mime)],
        });
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{}: URL scheme is not supported", url.scheme()));
    }
    let method = oxide_net::Method::from_bytes(req.method.as_bytes()).map_err(|_| format!("invalid method {}", req.method))?;
    let origin = top.origin().ascii_serialization();
    let same_origin = url.origin() == top.origin();
    if !same_origin && req.mode == "same-origin" {
        return Err("cross-origin request in same-origin mode".into());
    }
    let opaque = !same_origin && req.mode == "no-cors";
    if opaque && !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
        return Err(format!("{method} is not allowed in no-cors mode"));
    }
    let credentials = match req.credentials.as_str() {
        "omit" => false,
        "include" => true,
        _ => same_origin,
    };
    let simple = matches!(method.as_str(), "GET" | "HEAD" | "POST") && req.headers.iter().all(|(k, v)| cors_safelisted(k, v));

    // CORS preflight for non-simple cross-origin requests.
    if !same_origin && !opaque && !simple {
        let mut pre = Request::subresource(url.clone(), Destination::Script, top).with_body(oxide_net::Method::OPTIONS, None, None);
        pre.credentials = false;
        let unsafe_headers: Vec<String> = req.headers.iter().filter(|(k, v)| !cors_safelisted(k, v)).map(|(k, _)| k.to_ascii_lowercase()).collect();
        pre.browser_headers.push(("origin".into(), origin.clone()));
        pre.browser_headers.push(("access-control-request-method".into(), method.to_string()));
        if !unsafe_headers.is_empty() {
            pre.browser_headers.push(("access-control-request-headers".into(), unsafe_headers.join(",")));
        }
        let r = tokio::time::timeout(Duration::from_secs(30), net.fetch(pre, &|_, _| {}))
            .await
            .map_err(|_| "preflight timeout".to_string())?
            .map_err(|e| e.to_string())?;
        let list = |name: &str| -> Vec<String> { header(&r, name).unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect() };
        let methods = list("access-control-allow-methods");
        let allowed_headers = list("access-control-allow-headers");
        let wildcard = !credentials;
        let method_ok = matches!(method.as_str(), "GET" | "HEAD" | "POST")
            || methods.iter().any(|m| m.eq_ignore_ascii_case(method.as_str()))
            || (wildcard && methods.iter().any(|m| m == "*"));
        let headers_ok = unsafe_headers.iter().all(|h| allowed_headers.contains(h) || (wildcard && allowed_headers.iter().any(|a| a == "*")));
        if !r.status.is_success() || !cors_allows(&r, &origin, credentials) || !method_ok || !headers_ok {
            return Err(format!("CORS preflight for {url} was not approved"));
        }
    }

    let mut request = Request::subresource(url.clone(), Destination::Script, top).with_body(method, req.body.map(Into::into), None);
    request.headers = req.headers;
    request.credentials = credentials;
    if !same_origin || !matches!(request.method.as_str(), "GET" | "HEAD") {
        request.browser_headers.push(("origin".into(), origin.clone()));
    }
    let fetch = net.fetch(request, &|_, _| {});
    let r = tokio::time::timeout(Duration::from_secs(30), fetch).await.map_err(|_| "timeout".to_string())?.map_err(|e| e.to_string())?;
    if opaque {
        return Ok(FetchResponse { status: 0, status_text: String::new(), url: String::new(), body: String::new(), headers: Vec::new() });
    }
    if !same_origin && !cors_allows(&r, &origin, credentials) {
        return Err(format!("CORS: {url} did not allow access from {origin}"));
    }
    // Cross-origin responses expose only safelisted headers and those the server lists.
    let exposed: Vec<String> = header(&r, "access-control-expose-headers").unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
    let visible = |k: &str| {
        same_origin
            || matches!(k, "cache-control" | "content-language" | "content-length" | "content-type" | "expires" | "last-modified" | "pragma")
            || exposed.iter().any(|e| e == k || (e == "*" && !credentials))
    };
    Ok(FetchResponse {
        status: r.status.as_u16(),
        status_text: r.status.canonical_reason().unwrap_or("").to_string(),
        url: r.url.to_string(),
        body: r.text(),
        headers: r
            .headers
            .iter()
            .filter(|(k, _)| k.as_str() != "set-cookie" && k.as_str() != "set-cookie2" && visible(k.as_str()))
            .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string())))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(headers: &[(&str, &str)]) -> oxide_net::Response {
        let mut r = oxide_net::Response::synthetic(Url::parse("https://api.example.org/x").unwrap(), "text/plain", Vec::new());
        for (k, v) in headers {
            r.headers.insert(http_name(k), v.parse().unwrap());
        }
        r
    }

    fn http_name(k: &str) -> oxide_net::HeaderName {
        oxide_net::HeaderName::from_bytes(k.as_bytes()).unwrap()
    }

    #[test]
    fn cors_checks() {
        let o = "https://site.example";
        assert!(cors_allows(&resp(&[("access-control-allow-origin", "*")]), o, false));
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", "*")]), o, true), "no wildcard with credentials");
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", "https://other.example")]), o, false));
        assert!(!cors_allows(&resp(&[("access-control-allow-origin", o)]), o, true), "credentials need allow-credentials");
        assert!(cors_allows(&resp(&[("access-control-allow-origin", o), ("access-control-allow-credentials", "true")]), o, true));
        assert!(!cors_allows(&resp(&[]), o, false));
        assert!(cors_safelisted("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8"));
        assert!(!cors_safelisted("Content-Type", "application/json"));
        assert!(!cors_safelisted("X-Token", "1"));
    }
}
