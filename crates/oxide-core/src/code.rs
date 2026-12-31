//! Compiled scripts, kept for the next visit.
//!
//! V8 runs kept code without a look at it, so this must never come from a page's process:
//! what one page left there would run on the next visit, maybe to another page. Instead the
//! browser has each script compiled once more, later, in a process that gets its text and
//! nothing else, is confined as pages are, and ends after it. The worst a script can do there
//! is to spoil its own code, and that is only for the site that loaded it and for exactly
//! that text ([`name`]): it could as well have been written that way.
//!
//! The code is kept among the responses the scripts came in, if the cache has those, and goes
//! with them. A private window keeps none.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use oxide_js::{Blob, Source};
use oxide_net::cookies::site_of;
use oxide_net::{NetClient, Url};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::ipc::{read_frame, read_sized, write_frame};
use crate::sandbox::{Child, Job};

/// Smaller scripts are compiled faster than it takes to get at what was kept. Larger ones
/// aren't scripts of a page.
const WORTH_IT: std::ops::RangeInclusive<usize> = 24 << 10..=16 << 20;
/// How long after a script came it is compiled, so that the page has loaded by then.
const LATER: Duration = Duration::from_secs(4);
/// The most text that may wait for it. (More isn't kept this time.)
const WAITING: usize = 32 << 20;
/// How long one script may take.
const PATIENCE: Duration = Duration::from_secs(30);
/// The most code made of one.
const MAX_CODE: u32 = 64 << 20;
/// A SHA-256 of the code comes first: a file system may lose what it was given.
const SUM: usize = 32;

fn sha256(parts: &[&[u8]]) -> [u8; SUM] {
    let mut h = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256);
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finish().as_ref().try_into().expect("32 bytes")
}

/// What the code of a script is kept under. It is another one for every site the user is on
/// (none can tell by the time it takes what others have loaded), for every text, and for
/// every V8.
fn name(top: &Url, text: &str, module: bool) -> String {
    let hash = sha256(&[oxide_js::code_fingerprint(), site_of(top).as_bytes(), &[u8::from(module)], text.as_bytes()]);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// The code in what was kept, if that is as it was.
fn open(mut kept: Vec<u8>) -> Option<Blob> {
    let (sum, code) = kept.split_at_checked(SUM)?;
    if sha256(&[code]) != sum {
        return None;
    }
    // (In place: there is no second copy of it.)
    kept.drain(..SUM);
    Some(Blob(kept))
}

fn seal(code: &[u8]) -> Vec<u8> {
    [&sha256(&[code])[..], code].concat()
}

/// The script `text`, which a page whose tab is at `top` loaded, with the code that was kept of
/// it. If there is none, some is made later. `cached`: the cache has the response.
pub async fn with_code(net: &NetClient, top: &Url, text: String, module: bool, cached: bool) -> Source {
    if !cached || !WORTH_IT.contains(&text.len()) || !net.with_cache(|c| c.lasts()) {
        return text.into();
    }
    let (net, top) = (net.clone(), top.clone());
    let source = Source::from(text);
    let fallback = source.clone();
    let look = move || {
        let name = name(&top, &source.text, module);
        let (kept, cleared) = net.with_cache(|c| (c.code(&name), c.cleared()));
        match kept.and_then(open) {
            Some(code) => Source { code: Some(Arc::new(code)), ..source },
            None => {
                let due = Instant::now() + LATER;
                COMPILER.ask(Work { net, name, text: source.text.clone(), module, cleared, due });
                source
            }
        }
    };
    tokio::task::spawn_blocking(look).await.unwrap_or(fallback)
}

struct Work {
    net: NetClient,
    name: String,
    text: Arc<str>,
    module: bool,
    /// See [`oxide_net::cache::HttpCache::keep_code`].
    cleared: u64,
    due: Instant,
}

/// Has scripts compiled, one after the other.
#[derive(Default)]
struct Compiler {
    exe: OnceLock<PathBuf>,
    work: OnceLock<Option<Sender<Work>>>,
    /// The scripts that wait and those that failed, and how many bytes wait.
    known: Mutex<(HashSet<String>, usize)>,
}

static COMPILER: std::sync::LazyLock<Compiler> = std::sync::LazyLock::new(Compiler::default);

/// How many bytes of scripts are still to be compiled for the next visit.
pub fn waiting() -> usize {
    COMPILER.known.lock().1
}

/// Pages run in processes of `exe`, so scripts can be compiled in some, too.
pub fn compile_with(exe: PathBuf) {
    let _ = COMPILER.exe.set(exe);
}

impl Compiler {
    fn ask(&self, work: Work) {
        let Some(exe) = self.exe.get() else { return };
        {
            let mut known = self.known.lock();
            if known.1 + work.text.len() > WAITING || !known.0.insert(work.name.clone()) {
                return;
            }
            known.1 += work.text.len();
        }
        let start = || {
            let (tx, rx) = channel();
            let exe = exe.clone();
            let run = move || COMPILER.run(&exe, &rx);
            std::thread::Builder::new().name("oxide-compile".into()).spawn(run).ok().map(|_| tx)
        };
        if let Some(tx) = self.work.get_or_init(start) {
            let _ = tx.send(work);
        }
    }

    fn run(&self, exe: &std::path::Path, work: &Receiver<Work>) {
        let Some(job) = Job::new() else { return };
        while let Ok(w) = work.recv() {
            std::thread::sleep(w.due.saturating_duration_since(Instant::now()));
            // Another window may have made it meanwhile.
            let wanted = w.net.with_cache(|c| c.cleared() == w.cleared && !c.has_code(&w.name));
            let start = Instant::now();
            let code = if wanted { compile(exe, &job, &w.text, w.module) } else { None };
            if let Some(code) = &code {
                w.net.with_cache(|c| c.keep_code(&w.name, &seal(&code.0), w.cleared));
            }
            let (kb, code_kb) = (w.text.len() >> 10, code.as_ref().map(|c| c.0.len() >> 10));
            tracing::debug!(kb, code_kb, ms = start.elapsed().as_millis() as u64, "compiled a script for the next visit");
            let mut known = self.known.lock();
            known.1 -= w.text.len();
            if code.is_some() || !wanted {
                known.0.remove(&w.name);
            }
        }
    }
}

/// What the browser asks of the process.
#[derive(Serialize, Deserialize)]
struct Ask {
    text: Arc<str>,
    module: bool,
}

/// Has `exe --compile` compile a script.
fn compile(exe: &std::path::Path, job: &Job, text: &Arc<str>, module: bool) -> Option<Blob> {
    let mut child = crate::sandbox::start(exe, &["--compile"], Some(job))
        .inspect_err(|e| tracing::warn!(error = %e, "couldn't start a process to compile in"))
        .ok()?;
    let ask = Ask { text: text.clone(), module };
    let code = talk(&mut child, ask);
    child.kill();
    code
}

fn talk(child: &mut Child, ask: Ask) -> Option<Blob> {
    let (mut stdin, mut stdout) = (child.stdin.take()?, child.stdout.take()?);
    let (tx, rx) = channel();
    let talk = move || {
        let _ = write_frame(&mut stdin, &ask);
        let _ = tx.send(read_sized::<Option<Blob>>(&mut stdout, MAX_CODE));
    };
    // (It ends when the process does.)
    std::thread::Builder::new().name("oxide-compile-talk".into()).spawn(talk).ok()?;
    match rx.recv_timeout(PATIENCE) {
        Ok(Ok(Some((code, _)))) => code,
        Ok(_) => None,
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
            tracing::debug!("a script takes too long to compile");
            None
        }
    }
}

/// Entry point of `oxide --compile`: reads one script, writes what V8 makes of it, and is done.
pub fn main() -> i32 {
    let report = crate::sandbox::lower_current_process();
    if !report.complete() {
        tracing::error!(?report, "not confined: no script is read here");
        return 3;
    }
    crate::sandbox::lower_priority();
    let Ok(Some(Ask { text, module })) = read_frame::<Ask>(&mut std::io::stdin().lock()) else { return 2 };
    let run = move || oxide_js::precompile(&text, module).map(Blob);
    // (Deeply nested scripts need as much stack here as in a page.)
    let made = std::thread::Builder::new().stack_size(16 << 20).spawn(run).ok().and_then(|t| t.join().ok());
    let Some(code) = made else { return 1 };
    write_frame(&mut std::io::stdout().lock(), &code).map_or(1, |()| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_for_one_text_at_one_site() {
        let url = |s: &str| Url::parse(s).unwrap();
        let own = name(&url("https://a.example/x"), "one()", false);
        assert_eq!(own, name(&url("https://www.a.example/y"), "one()", false), "the same site");
        assert_ne!(own, name(&url("https://b.example/x"), "one()", false));
        assert_ne!(own, name(&url("https://a.example/x"), "two()", false));
        assert_ne!(own, name(&url("https://a.example/x"), "one()", true));
    }

    #[test]
    fn spoiled_code_is_not_used() {
        let kept = seal(b"some code");
        assert_eq!(open(kept.clone()).unwrap().0, b"some code");
        for i in [0, 31, 32, kept.len() - 1] {
            let mut bad = kept.clone();
            bad[i] ^= 1;
            assert!(open(bad).is_none(), "byte {i}");
        }
        assert!(open(kept[..20].to_vec()).is_none());
        assert!(open(kept[..kept.len() - 1].to_vec()).is_none());
        assert!(open(Vec::new()).is_none());
    }
}
