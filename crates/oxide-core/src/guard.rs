//! What a renderer that has been taken over may make the browser hold, do or read.
//!
//! [`crate::script`] checks what each message asks for; the parts here are about how much
//! of it there is: messages wait for room ([`Budget`]) instead of piling up, on the way in
//! and on to the window, and a renderer that stops reading ends ([`Outbox`]).

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use oxide_js::HistoryChange;
use oxide_net::Response;
use url::Url;

use crate::loader::LoadEvent;

/// Bytes of a renderer's messages that may wait to be handled.
pub(crate) const INBOUND: usize = 64 << 20;
/// Bytes of a page's events that may wait for the window.
const EVENTS: usize = 64 << 20;
/// Bytes that may wait for a renderer to read them.
const OUTBOUND: usize = 256 << 20;
/// Requests one document may have under way; more wait their turn.
pub(crate) const REQUESTS: usize = 256;
/// Longest address a page can go to or take on.
pub(crate) const MAX_URL: usize = 256 << 10;

/// Room for so many bytes of things that wait.
pub struct Budget {
    used: Mutex<usize>,
    freed: Condvar,
    room: usize,
}

/// A place in a [`Budget`], given back when dropped.
pub struct Ticket {
    budget: Arc<Budget>,
    bytes: usize,
}

impl Budget {
    pub fn new(room: usize) -> Arc<Self> {
        Arc::new(Self { used: Mutex::new(0), freed: Condvar::new(), room })
    }

    /// Waits until `bytes` fit (one thing larger than all the room goes alone). `None` if
    /// `over` is set meanwhile.
    pub fn take(self: &Arc<Self>, bytes: usize, over: &AtomicBool) -> Option<Ticket> {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        while *used > 0 && used.saturating_add(bytes) > self.room {
            if over.load(Ordering::SeqCst) {
                return None;
            }
            used = self.freed.wait_timeout(used, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
        *used += bytes;
        Some(Ticket { budget: self.clone(), bytes })
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        *self.budget.used.lock().unwrap_or_else(|e| e.into_inner()) -= self.bytes;
        self.budget.freed.notify_all();
    }
}

/// An event, with its place among those of its page that wait for the window.
pub type Queued = (LoadEvent, Option<Ticket>);

/// Where a page's broker sends its events. It waits while the window is behind.
#[derive(Clone)]
pub(crate) struct Events {
    tx: Sender<Queued>,
    budget: Arc<Budget>,
    /// The page is closing: nobody needs to wait any more.
    over: Arc<AtomicBool>,
}

impl Events {
    pub fn new(tx: Sender<Queued>, over: Arc<AtomicBool>) -> Self {
        Self { tx, budget: Budget::new(EVENTS), over }
    }

    pub fn send(&self, e: LoadEvent) {
        let bytes = match &e {
            LoadEvent::PostMessage { data, .. } => data.len(),
            LoadEvent::History {
                change: HistoryChange::Push { state: Some(s), .. } | HistoryChange::Replace { state: Some(s), .. },
                ..
            } => s.len(),
            LoadEvent::Copy { text, .. } => text.len(),
            LoadEvent::SaveData { data, .. } => data.len(),
            LoadEvent::Navigate { post: Some(p), .. } | LoadEvent::OpenTab { post: Some(p), .. } => p.body.held(),
            // Holds a document of its own.
            LoadEvent::Updated { .. } => 4 << 20,
            _ => 0,
        };
        if let Some(t) = self.budget.take(bytes + (64 << 10), &self.over) {
            let _ = self.tx.send((e, Some(t)));
        }
    }

    /// Sends without waiting: for the network's threads, and for few events only.
    pub fn send_now(&self, e: LoadEvent) {
        let _ = self.tx.send((e, None));
    }
}

/// Writes to a renderer from a thread of its own, so that nobody waits for a renderer
/// that doesn't read. One that is too far behind gets nothing more, and is stopped.
pub(crate) struct Outbox {
    tx: Sender<Vec<u8>>,
    waiting: Arc<AtomicUsize>,
    broken: Arc<AtomicBool>,
    on_broken: Box<dyn Fn() + Send + Sync>,
}

impl Outbox {
    pub fn new(name: String, mut to: impl Write + Send + 'static, on_broken: impl Fn() + Send + Sync + 'static) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Vec<u8>>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = waiting.clone();
        let broken = Arc::new(AtomicBool::new(false));
        let gone = broken.clone();
        std::thread::Builder::new().name(name).spawn(move || {
            for frame in rx {
                if to.write_all(&frame).and_then(|()| to.flush()).is_err() {
                    gone.store(true, Ordering::SeqCst);
                    return;
                }
                left.fetch_sub(frame.len(), Ordering::SeqCst);
            }
        })?;
        Ok(Self { tx, waiting, broken, on_broken: Box::new(on_broken) })
    }

    /// Waits while much waits already: for threads that others don't wait for. A renderer that
    /// doesn't read for so long is stopped.
    pub fn wait_for_room(&self, most: Duration) {
        let until = Instant::now() + most;
        while self.waiting.load(Ordering::SeqCst) > OUTBOUND / 2 && !self.broken.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.waiting.load(Ordering::SeqCst) > OUTBOUND / 2 {
            self.stop();
        }
    }

    fn stop(&self) {
        if !self.broken.swap(true, Ordering::SeqCst) {
            (self.on_broken)();
        }
    }

    pub fn send(&self, frame: Vec<u8>) -> bool {
        if self.broken.load(Ordering::SeqCst) {
            return false;
        }
        let before = self.waiting.fetch_add(frame.len(), Ordering::SeqCst);
        if before > 0 && before.saturating_add(frame.len()) > OUTBOUND {
            self.stop();
            return false;
        }
        self.tx.send(frame).is_ok()
    }
}

/// At most so many of something in a stretch of time.
pub(crate) struct Rate {
    most: usize,
    within: Duration,
    at: VecDeque<Instant>,
}

impl Rate {
    pub fn new(most: usize, within: Duration) -> Self {
        Self { most, within, at: VecDeque::new() }
    }

    /// Whether one more may happen `now` (it is counted if so).
    pub fn allow(&mut self, now: Instant) -> bool {
        while self.at.front().is_some_and(|t| now.saturating_duration_since(*t) >= self.within) {
            self.at.pop_front();
        }
        let ok = self.at.len() < self.most;
        if ok {
            self.at.push_back(now);
        }
        ok
    }
}

fn essence(r: &Response) -> String {
    r.content_type().unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// Whether text is a document or data, which no script can start like.
fn is_no_script(body: &[u8]) -> bool {
    let mut b = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body).trim_ascii_start();
    // Comments may come first, in HTML and (oddly) in scripts.
    while let Some(rest) = b.strip_prefix(b"<!--") {
        let Some(end) = rest.windows(3).position(|w| w == b"-->") else { return false };
        b = rest[end + 3..].trim_ascii_start();
    }
    if b.first() == Some(&b'<') || b.starts_with(b")]}'") {
        return true;
    }
    // JSON: an object that starts with a name.
    let Some(rest) = b.strip_prefix(b"{").map(<[u8]>::trim_ascii_start).and_then(|b| b.strip_prefix(b"\"")) else { return false };
    let mut escaped = false;
    let end = rest.iter().take(4096).position(|&c| {
        let end = c == b'"' && !escaped;
        escaped = c == b'\\' && !escaped;
        end
    });
    end.is_some_and(|e| rest[e + 1..].trim_ascii_start().first() == Some(&b':'))
}

/// The text of another origin's response a page wants to run as a script. The renderer
/// gets to read it, so it must be one: pages, JSON and the like come out empty, as in
/// other browsers ("opaque response blocking").
pub(crate) fn may_run(r: &Response, page: &Url) -> Result<bool, String> {
    if r.url.origin() == page.origin() {
        return Ok(true);
    }
    let mime = essence(r);
    let nosniff = nosniff(r);
    let never = ["image/", "audio/", "video/"].iter().any(|t| mime.starts_with(t)) || mime == "text/csv";
    if never || (nosniff && !mime.is_empty() && !crate::script::is_javascript_mime(&mime)) {
        return Err(format!("refused to run {} as a script: it is \"{mime}\"", r.url));
    }
    let data = matches!(mime.as_str(), "application/json" | "text/json") || mime.ends_with("+json");
    let list = data && r.body.trim_ascii_start().first() == Some(&b'[');
    Ok(!list && !is_no_script(&r.body))
}

fn nosniff(r: &Response) -> bool {
    r.headers.get("x-content-type-options").and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"))
}

/// Whether a response may be used as a stylesheet, whose text the renderer gets to read.
/// Another origin's must say that it is one, or say nothing and look like one.
pub(crate) fn may_style(r: &Response, page: &Url) -> bool {
    let looks = || {
        let b = r.body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&r.body).trim_ascii_start();
        // `[` starts selectors too, but not with a value after it.
        let list = b.strip_prefix(b"[").map(<[u8]>::trim_ascii_start).is_some_and(|b| {
            let literal = [&b"true"[..], b"false", b"null"].iter().any(|l| b.starts_with(l));
            literal
                || b.first().is_some_and(|c| b"\"{[]0123456789".contains(c))
                || (b.first() == Some(&b'-') && b.get(1).is_some_and(u8::is_ascii_digit))
        });
        let rules = b.contains(&b'{') || b.starts_with(b"@") || b.is_empty();
        rules && !list && !is_no_script(b)
    };
    r.url.origin() == page.origin()
        || match essence(r).as_str() {
            "text/css" => true,
            "" => !nosniff(r) && looks(),
            _ => false,
        }
}

/// Whether another origin's response may go to a page's media player, which reads it.
pub(crate) fn may_play(r: &Response, page: &Url) -> bool {
    let mime = essence(r);
    let data =
        ["json", "xml", "html", "javascript"].iter().any(|t| mime.contains(t)) || mime.starts_with("text/") || mime.ends_with("/pdf");
    r.url.origin() == page.origin() || !data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(mime: &str, body: &str) -> Response {
        Response::synthetic(Url::parse("https://other.example/x").unwrap(), mime, body.as_bytes().to_vec())
    }

    #[test]
    fn only_scripts_of_other_origins_reach_a_page() {
        let page = Url::parse("https://site.example/").unwrap();
        let runs = |mime: &str, body: &str| may_run(&resp(mime, body), &page);
        for (mime, body) in [
            ("text/javascript", "let a = 1"),
            ("text/plain", "{ let a = '<html>' }"),
            ("text/html", "<!-- old habit\nalert(1)"),
            ("application/json", "callback({\"a\": 1})"),
            ("text/javascript", "{\"use strict\"; f()}"),
            ("", "[1, 2].map(f)"),
            ("text/javascript", ""),
        ] {
            assert_eq!(runs(mime, body), Ok(true), "{mime} {body}");
        }
        for (mime, body) in [
            ("text/html", "<!doctype html><p>private"),
            ("text/plain", " \n<html>private"),
            ("text/html", "<!-- a --> <p>private"),
            ("application/json", "{\"name\": \"private\"}"),
            ("text/plain", "{ \"a\\\"b\" : 1}"),
            ("application/json", "[\"private\"]"),
            ("application/json", ")]}'\n{\"a\":1}"),
            ("image/svg+xml", "<svg>"),
            ("text/csv", "name,private"),
        ] {
            assert_ne!(runs(mime, body), Ok(true), "{mime} {body}");
        }
        let mut r = resp("text/plain", "name=private");
        r.headers.insert("x-content-type-options", "nosniff".parse().unwrap());
        assert!(may_run(&r, &page).is_err());
        // A page's own files are its own business.
        assert_eq!(may_run(&r, &Url::parse("https://other.example/").unwrap()), Ok(true));
        assert!(!may_play(&resp("application/json", "{}"), &page));
        assert!(may_play(&resp("video/mp4", ""), &page) && may_play(&resp("application/octet-stream", ""), &page));
        // An opaque origin has nothing of its own.
        assert!(!may_play(&resp("text/plain", ""), &Url::parse("data:,").unwrap()));
    }

    #[test]
    fn only_style_sheets_of_other_origins_reach_a_page() {
        let page = Url::parse("https://site.example/").unwrap();
        let styles = |mime: &str, body: &str| may_style(&resp(mime, body), &page);
        for (mime, body) in [
            ("Text/CSS; charset=utf-8", "{\"a\": 1}"),
            ("", "p { color: red }"),
            ("", "[hidden] { x: y }"),
            ("", "\u{feff}@import 'a'"),
            ("", "[-x-a] { x: y }"),
            ("", ""),
        ] {
            assert!(styles(mime, body), "{mime} {body}");
        }
        for (mime, body) in [
            ("text/html", "p { color: red }"),
            ("application/json", "{}"),
            ("", "<!doctype html><style>p {}</style>"),
            ("", "{\"name\": \"private\"}"),
            ("", "[{\"name\": \"private\"}]"),
            ("", "name=private"),
            ("", "\u{feff}[{\"name\": \"private\"}]"),
            ("", "[null, {\"name\": \"private\"}]"),
            ("", "[-1, {\"name\": \"private\"}]"),
        ] {
            assert!(!styles(mime, body), "{mime} {body}");
        }
        let mut r = resp("", "p { color: red }");
        r.headers.insert("x-content-type-options", "nosniff".parse().unwrap());
        assert!(!may_style(&r, &page) && may_style(&r, &Url::parse("https://other.example/").unwrap()));
    }

    #[test]
    fn what_waits_is_bounded() {
        let (budget, over) = (Budget::new(100), AtomicBool::new(false));
        let a = budget.take(60, &over).unwrap();
        let _b = budget.take(40, &over).unwrap();
        over.store(true, Ordering::SeqCst);
        assert!(budget.take(1, &over).is_none(), "full");
        over.store(false, Ordering::SeqCst);
        std::thread::scope(|s| {
            let waits = s.spawn(|| budget.take(50, &over).is_some());
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waits.is_finished());
            drop(a);
            assert!(waits.join().unwrap());
        });
        let mut rate = Rate::new(2, Duration::from_secs(10));
        let t = Instant::now();
        assert!(rate.allow(t) && rate.allow(t) && !rate.allow(t));
        assert!(rate.allow(t + Duration::from_secs(11)));
    }

    /// A renderer that doesn't read its input never makes the browser wait.
    #[test]
    fn a_reader_that_stops_is_given_up() {
        struct Stuck;
        impl Write for Stuck {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_secs(60));
                Ok(0)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let gave_up = Arc::new(AtomicUsize::new(0));
        let g = gave_up.clone();
        let out = Outbox::new("stuck".into(), Stuck, move || {
            g.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        let started = Instant::now();
        assert_eq!((0..40).filter(|_| out.send(vec![0; 16 << 20])).count(), OUTBOUND / (16 << 20));
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(gave_up.load(Ordering::SeqCst), 1);
    }
}
