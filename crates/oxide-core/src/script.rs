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
                    let _ = self.events.send(LoadEvent::Navigate { tab: self.tab, nav: self.nav, url });
                    (self.wake)();
                }
                HostRequest::Fetch { id, url, method, body } => {
                    let (net, tx, top) = (self.net.clone(), self.self_tx.clone(), self.page.url.clone());
                    self.rt.spawn(async move {
                        let r = js_fetch(&net, &url, &method, body, &top).await;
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

/// `fetch()` for scripts: GET only for now (the client has no request bodies yet).
async fn js_fetch(net: &NetClient, url: &str, method: &str, body: Option<String>, top: &Url) -> Result<FetchResponse, String> {
    if method != "GET" && method != "HEAD" {
        return Err(format!("{method} requests are not supported yet"));
    }
    let _ = body;
    let url = Url::parse(url).map_err(|e| e.to_string())?;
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
    let req = Request::subresource(url, Destination::Script, top);
    let fetch = net.fetch(req, &|_, _| {});
    let r = tokio::time::timeout(Duration::from_secs(30), fetch).await.map_err(|_| "timeout".to_string())?.map_err(|e| e.to_string())?;
    Ok(FetchResponse {
        status: r.status.as_u16(),
        status_text: r.status.canonical_reason().unwrap_or("").to_string(),
        url: r.url.to_string(),
        body: r.text(),
        headers: r.headers.iter().filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_string()))).collect(),
    })
}
