//! What a document and its workers ask of the network and of their databases: the browser's
//! half of `oxide-js`'s `asks.rs`. [`crate::script`]'s brokers have one of these each.
//!
//! Whoever asks has a number, `client`: 0 is the document, others are its workers. All of
//! them have its origin and are asked for by it, whatever they say. The numbers of their
//! requests, sockets and connections are their own, and name nothing of anybody else's.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oxide_js::idb::{IdbAsk, IdbError};
use oxide_js::{Blob, FetchPart, HostAnswer, LogLevel, WsData};
use oxide_net::websocket::{Incoming, MAX_MESSAGE, Outgoing};
use oxide_net::{Asker, Destination, NetClient};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use url::Url;

use crate::devtools::{ConsoleSource, SharedLog};
use crate::files::Files;
use crate::guard::Ticket;
use crate::ipc::{Ask, HostMsg, ToPage};
use crate::loader::Waker;
use crate::script::{Body, PageSender, js_open};
use crate::sitedata::{self, Member, SiteData};
use crate::storage::StorageKey;

/// Bytes of a response a page may have that it hasn't used; the server waits meanwhile.
const WINDOW: usize = 4 << 20;
/// About how much of it goes at once.
const PART: usize = 256 << 10;
/// Sockets of a document and its workers.
const MAX_SOCKETS: usize = 255;
/// Requests of a document and its workers that aren't over.
const MAX_FETCHES: usize = 2000;
/// How long a response may stand still and keep others from their turn.
const SLOW: Duration = Duration::from_secs(2);

pub(crate) struct Asks {
    pub to_page: PageSender,
    pub net: NetClient,
    pub rt: tokio::runtime::Handle,
    /// Lets so many requests run at a time.
    pub turns: Arc<Semaphore>,
    pub files: Arc<Files>,
    pub log: Option<SharedLog>,
    pub wake: Waker,
    /// The URL that names the document's origin, and that origin.
    pub page: Url,
    pub origin: String,
    pub asker: Asker,
    /// The document's databases (`None`: its origin is opaque, and has none).
    pub databases: Option<Member>,
    fetches: HashMap<u64, Fetch>,
    sockets: HashMap<u64, Socket>,
}

/// A WebSocket. Dropping it closes it, or ends the attempt to connect.
struct Socket {
    tx: UnboundedSender<(Outgoing, Sent)>,
    _wanted: tokio::sync::oneshot::Sender<()>,
}

/// A response under way. Dropping it lets go of the rest, if it has begun; a request is made
/// all the same, as those of a page that closes are.
struct Fetch {
    task: tokio::task::JoinHandle<()>,
    window: Arc<Window>,
}

struct Window {
    room: Semaphore,
    out: AtomicUsize,
    /// Nobody wants the rest.
    over: Notify,
}

impl Window {
    /// Waits until the page has used enough of what it has. `false`: nobody wants the rest.
    async fn take(&self, n: usize) -> bool {
        let Ok(p) = self.room.acquire_many(n.min(WINDOW) as u32).await else { return false };
        p.forget();
        self.out.fetch_add(n.min(WINDOW), Ordering::SeqCst);
        true
    }

    /// The page says that it has used so much, which can't be more than it got.
    fn used(&self, n: u64) {
        let n = usize::try_from(n).unwrap_or(usize::MAX);
        // (Only the broker's thread takes from it.)
        let n = n.min(self.out.load(Ordering::SeqCst));
        self.out.fetch_sub(n, Ordering::SeqCst);
        self.room.add_permits(n);
    }
}

impl Drop for Fetch {
    fn drop(&mut self) {
        self.window.room.close();
        self.window.over.notify_one();
    }
}

/// Goes with a message for a socket, and says so when it is on its way.
struct Sent {
    _held: Option<Ticket>,
    bytes: usize,
    id: u32,
    client: u32,
    to_page: PageSender,
}

impl Drop for Sent {
    fn drop(&mut self) {
        if self.bytes > 0 {
            answer(&self.to_page, self.client, HostAnswer::WsSent { id: self.id, bytes: self.bytes as u64 });
        }
    }
}

fn key(client: u32, id: u32) -> u64 {
    u64::from(client) << 32 | u64::from(id)
}

fn answer(to: &PageSender, client: u32, a: HostAnswer) -> bool {
    to.send(ToPage::Host(HostMsg::Answer(client, a)))
}

/// The databases of a document, and where their answers go.
pub(crate) fn databases(data: &Arc<SiteData>, key: StorageKey, to: PageSender) -> Member {
    // Reading is faster than the way to the renderer.
    let page = to.clone();
    let ready = move || page.has_room();
    data.join(key, ready, move |client, reply| {
        answer(&to, client, HostAnswer::Idb(reply));
    })
}

impl Asks {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        to_page: PageSender,
        net: NetClient,
        rt: tokio::runtime::Handle,
        turns: Arc<Semaphore>,
        files: Arc<Files>,
        log: Option<SharedLog>,
        wake: Waker,
        page: &crate::page::Page,
        databases: Option<Member>,
    ) -> Self {
        let (url, origin, asker) = (page.principal.url().clone(), page.principal.to_string(), page.asker.clone());
        Self {
            to_page,
            net,
            rt,
            turns,
            files,
            log,
            wake,
            page: url,
            origin,
            asker,
            databases,
            fetches: HashMap::new(),
            sockets: HashMap::new(),
        }
    }

    /// Whether the user lets the document's origin keep anything.
    pub fn may_keep(&self) -> bool {
        self.net.policy().keeps_data(&self.page, &self.asker.top)
    }

    pub fn ask(&mut self, client: u32, ask: Ask, held: Option<Ticket>) {
        match ask {
            Ask::Fetch { id, request } => self.fetch(client, id, request, held),
            Ask::FetchTook { id, bytes } => {
                if let Some(f) = self.fetches.get(&key(client, id)) {
                    f.window.used(bytes);
                }
            }
            Ask::FetchAbort { id } => {
                if let Some(f) = self.fetches.remove(&key(client, id)) {
                    f.task.abort();
                }
            }
            Ask::WsOpen { id, url, protocols } => self.ws_open(client, id, &url, protocols),
            Ask::WsSend { id, data } => {
                let bytes = match &data {
                    WsData::Text(t) => t.len(),
                    WsData::Binary(b) => b.len(),
                };
                let msg = match data {
                    // Too big: close the socket with "message too big", as a server would.
                    _ if bytes > MAX_MESSAGE => Outgoing::Close(Some(1009), String::new()),
                    WsData::Text(t) => Outgoing::Text(t),
                    WsData::Binary(b) => Outgoing::Binary(b),
                };
                self.ws_send(client, id, msg, bytes, held);
            }
            Ask::WsClose { id, code, reason } => {
                let code = code.filter(|c| *c == 1000 || (3000..=4999).contains(c));
                self.ws_send(client, id, Outgoing::Close(code, reason.chars().take(123).collect()), 0, held);
            }
            Ask::Idb(ask) => self.database(client, ask, held),
        }
    }

    /// A worker has ended: nothing it asked for goes on.
    pub fn left(&mut self, client: u32) {
        // (The document itself is over when its broker is.)
        if client == 0 {
            return;
        }
        let its = |k: &u64| (k >> 32) as u32 == client;
        self.fetches.retain(|k, f| {
            if its(k) {
                f.task.abort();
            }
            !its(k)
        });
        self.sockets.retain(|k, _| !its(k));
        if let Some(d) = &self.databases {
            d.leave(client);
        }
    }

    fn database(&self, client: u32, ask: IdbAsk, held: Option<Ticket>) {
        match &self.databases {
            // Closing and the like go on: what was begun ends.
            Some(d)
                if self.may_keep()
                    || matches!(ask, IdbAsk::Close { .. } | IdbAsk::Heard { .. } | IdbAsk::Commit { .. } | IdbAsk::Abort { .. }) =>
            {
                d.ask(client, ask, held);
            }
            d => {
                if let (Some(d), IdbAsk::Do { tx, .. }) = (d, &ask) {
                    return d.ask(client, IdbAsk::Abort { tx: *tx }, held);
                }
                let error = IdbError { name: "SecurityError".into(), message: "This document may not keep anything.".into() };
                if let Some(r) = sitedata::refusal(&ask, error) {
                    answer(&self.to_page, client, HostAnswer::Idb(r));
                }
            }
        }
    }

    fn fetch(&mut self, client: u32, id: u32, mut request: crate::ipc::FetchRequest, held: Option<Ticket>) {
        let key = key(client, id);
        if self.fetches.len() >= 64 {
            self.fetches.retain(|_, f| !f.task.is_finished());
        }
        let to = self.to_page.clone();
        let part = move |part| answer(&to, client, HostAnswer::Fetch { id, part });
        if self.fetches.get(&key).is_some_and(|f| !f.task.is_finished()) {
            return; // (Ours never asks twice with a number.)
        }
        if self.fetches.len() >= MAX_FETCHES {
            part(FetchPart::End(Some("too many requests at a time".into())));
            return;
        }
        let body = request.body.take().map(|b| self.files.upload(b)).transpose();
        let (net, page, asker, turns) = (self.net.clone(), self.page.clone(), self.asker.clone(), self.turns.clone());
        let (log, wake) = (self.log.clone(), self.wake.clone());
        let window = Arc::new(Window { room: Semaphore::new(WINDOW), out: AtomicUsize::new(0), over: Notify::new() });
        let flow = window.clone();
        let task = self.rt.spawn(async move {
            let turn = turns.acquire_owned().await.ok();
            let opened = match body {
                Ok(body) => js_open(&net, request, body, Destination::Fetch, &page, &asker).await,
                Err(e) => Err(e),
            };
            drop(held);
            let (head, body) = match opened {
                Ok(r) => r,
                Err(e) => {
                    // Requests the same-origin policy blocked, as browsers report them.
                    if let Some(log) = log.filter(|_| e.contains("CORS")) {
                        log.lock().console(LogLevel::Error, ConsoleSource::Browser, &e);
                        wake();
                    }
                    part(FetchPart::End(Some(e)));
                    return;
                }
            };
            if !part(FetchPart::Head(head)) {
                return;
            }
            let end = pass_on(body, &flow, turn, &part).await;
            if let Some(end) = end {
                part(FetchPart::End(end));
            }
        });
        self.fetches.insert(key, Fetch { task, window });
    }

    /// Opens a WebSocket on the shared runtime.
    fn ws_open(&mut self, client: u32, id: u32, url: &str, protocols: Vec<String>) {
        let to = self.to_page.clone();
        let tell = move |a| answer(&to, client, a);
        let failed = HostAnswer::WsClosed { id, code: 1006, reason: String::new(), clean: false, error: true };
        self.sockets.retain(|_, s| !s.tx.is_closed());
        let url = Url::parse(url).ok();
        let Some(url) =
            url.filter(|_| !self.sockets.contains_key(&key(client, id)) && self.sockets.len() < MAX_SOCKETS && protocols.len() <= 64)
        else {
            tell(failed);
            return;
        };
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (wanted, unwanted) = tokio::sync::oneshot::channel();
        self.sockets.insert(key(client, id), Socket { tx, _wanted: wanted });
        let (net, asker, origin) = (self.net.clone(), self.asker.clone(), self.origin.clone());
        let (log, wake) = (self.log.clone(), self.wake.clone());
        self.rt.spawn(async move {
            let conn = tokio::select! {
                c = net.websocket(&url, &protocols, &origin, &asker) => c,
                _ = unwanted => return,
            };
            let conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    if let Some(log) = &log {
                        log.lock().console(LogLevel::Error, ConsoleSource::Browser, &format!("WebSocket connection to {url} failed: {e}"));
                        wake();
                    }
                    tell(failed);
                    return;
                }
            };
            tell(HostAnswer::WsOpened { id, protocol: conn.protocol.clone(), extensions: conn.extensions.clone() });
            conn.pump(rx, |msg| {
                tell(match msg {
                    Incoming::Text(t) => HostAnswer::WsMessage { id, data: WsData::Text(t) },
                    Incoming::Binary(b) => HostAnswer::WsMessage { id, data: WsData::Binary(b) },
                    Incoming::Closed { code, reason, clean } => HostAnswer::WsClosed { id, code, reason, clean, error: !clean },
                });
            })
            .await;
        });
    }

    fn ws_send(&self, client: u32, id: u32, msg: Outgoing, bytes: usize, held: Option<Ticket>) {
        if let Some(s) = self.sockets.get(&key(client, id)) {
            let _ = s.tx.send((msg, Sent { _held: held, bytes, id, client, to_page: self.to_page.clone() }));
        }
    }
}

/// Gives a page the body of a response, as fast as it uses it. How it ended; `None`: nobody
/// wants the rest.
///
/// `turn`: what keeps others from asking. It is given up where the server or the page takes
/// its time: some responses never end, and some nobody ever reads.
async fn pass_on(
    body: Body,
    flow: &Window,
    mut turn: Option<OwnedSemaphorePermit>,
    part: &impl Fn(FetchPart) -> bool,
) -> Option<Option<String>> {
    let mut d = match body {
        Body::Whole(b) => {
            if !b.is_empty() && !(flow.take(b.len()).await && part(FetchPart::Data(Blob(b)))) {
                return None;
            }
            return Some(None);
        }
        Body::Net(d) => d,
    };
    let mut over = None;
    while over.is_none() {
        let mut data = Vec::new();
        // What is there already goes together, but never waits for more.
        loop {
            let next = if data.is_empty() {
                loop {
                    tokio::select! {
                        next = d.chunk() => break next,
                        () = flow.over.notified() => return None,
                        () = tokio::time::sleep(SLOW), if turn.is_some() => turn = None,
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    next = d.chunk() => next,
                    () = std::future::ready(()) => break,
                }
            };
            match next {
                Ok(Some(b)) => data.extend_from_slice(&b),
                Ok(None) => over = Some(None),
                Err(e) => over = Some(Some(e.to_string())),
            }
            if over.is_some() || data.len() >= PART {
                break;
            }
        }
        // (Something small can stand for a lot.)
        for piece in data.chunks(WINDOW) {
            // (What stands for a lot stays one of a few.)
            let taken = if turn.is_some() && data.len() <= 2 * PART {
                let taken = tokio::time::timeout(SLOW, flow.take(piece.len())).await;
                if taken.is_err() {
                    turn = None;
                    d.forget();
                }
                taken.ok()
            } else {
                None
            };
            let taken = match taken {
                Some(t) => t,
                None => flow.take(piece.len()).await,
            };
            if !(taken && part(FetchPart::Data(Blob(piece.to_vec())))) {
                return None;
            }
        }
    }
    over
}
