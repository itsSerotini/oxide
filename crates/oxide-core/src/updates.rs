//! New versions of Oxide itself: looking for one, getting it, and making it ready beside the
//! one that runs.
//!
//! - **What is used is what Oxide's makers signed.** A note, signed with a key whose public
//!   half is in this program, names the new version's package and every file in it by their
//!   hashes ([`oxide_setup::release`]). What comes is checked against it, and so is every
//!   file as it is made ready ([`oxide_setup::stage`]) and as it is put in place.
//! - **Only newer versions**: an old note served again changes nothing.
//! - **Nothing is taken from the user.** The new version waits beside this one, and takes its
//!   place when Oxide was closed ([`oxide_setup::start`]). Oxide never restarts by itself:
//!   what is typed into pages would be lost.
//! - **It isn't in the way**: slowly, at the lowest priority, not over connections that cost
//!   by use, in one window at a time; and what was cut short goes on where it stopped.
//!
//! The keys and the note's address are given when Oxide is built (`OXIDE_UPDATE_KEY`,
//! `OXIDE_RESERVE_KEY`, `OXIDE_UPDATE_URL`, `OXIDE_EARLY_URL`). Without them, or if it wasn't
//! installed, it never asks anyone.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aws_lc_rs::digest;
use oxide_net::{Destination, NetClient, Request};
use oxide_setup::release::{Channel, Edition, MAX_EDITION, Piece, Version, built_in_keys, hex};
use oxide_setup::{UPDATES, is_update, stage, start, trial};
use parking_lot::Mutex;
use url::Url;

/// Of this Oxide.
pub use oxide_setup::release::{VERSION, this_version};

/// After the start, between two looks, and after one that failed.
const FIRST: Duration = Duration::from_secs(45);
const OFTEN: Duration = Duration::from_secs(12 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
/// While another window gets it, or this version is still on trial.
const SOON: Duration = Duration::from_secs(60);
/// While the connection costs by use.
const CHEAPER: Duration = Duration::from_secs(20 * 60);
/// How long a server may take to begin.
const WAIT: Duration = Duration::from_secs(60);
/// How long a download may take, before it goes on another time.
const WAIT_ALL: Duration = Duration::from_secs(3600);
/// What came in part and wasn't gone on with is let go after this long.
const LEFT: Duration = Duration::from_secs(14 * 24 * 3600);
/// Bytes a second, while nobody waits for it.
const GENTLE: u64 = 2 << 20;

/// Where it says what is new in a version.
pub fn news_page(v: Version) -> String {
    format!("https://github.com/itsSerotini/oxide/releases/tag/v{v}")
}

/// So long a new version waits before the user hears that there is one.
const PATIENCE: Duration = Duration::from_secs(3 * 24 * 3600);

/// How new versions come (`updates.how`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum How {
    /// By themselves.
    #[default]
    Auto,
    /// They are got when the user says so.
    Ask,
    /// The user hears of them, and that is all.
    Tell,
    /// Nobody looks for them, unless the user does.
    Never,
}

impl How {
    pub fn of(value: &str) -> Self {
        match value {
            "ask" => Self::Ask,
            "tell" => Self::Tell,
            "never" => Self::Never,
            _ => Self::Auto,
        }
    }
}

/// What the user has set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wishes {
    pub how: How,
    /// Also versions that are tried out before all get them.
    pub early: bool,
    /// Also over connections that cost by use.
    pub metered: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// It doesn't look for new versions, and why.
    Off(&'static str),
    #[default]
    Idle,
    Looking,
    /// There is none newer.
    Current,
    /// There is one, and the user says whether it is got.
    Found(Version),
    /// The same, but it was here before, and didn't work.
    Refused(Version),
    /// It isn't got while the connection costs by use.
    Costly(Version),
    /// So many percent of it are there.
    Getting(Version, u8),
    /// Another window is at it.
    Elsewhere,
    /// It takes this one's place once Oxide was closed. `true`: it has waited for days.
    Ready(Version, bool),
    Failed(String),
}

#[derive(Clone)]
pub struct Updates(Arc<Shared>);

/// What the user has just asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
enum Asked {
    #[default]
    Nothing,
    Look,
    Get,
}

struct Shared {
    config: Option<Config>,
    state: Mutex<State>,
    wishes: Mutex<Wishes>,
    asked: Mutex<Asked>,
    /// It looks for new versions.
    started: AtomicBool,
    /// `wishes` or `asked` is another.
    news: tokio::sync::Notify,
}

/// Where new versions are announced, by whom, and where Oxide is.
pub struct Config {
    pub keys: Vec<Vec<u8>>,
    pub url: Url,
    /// Where those are that are tried out.
    pub early: Option<Url>,
    /// Oxide's folder.
    pub dir: PathBuf,
}

/// Over HTTPS, or from this computer, where new versions are tried out.
fn address(s: &str) -> Option<Url> {
    Url::parse(s).ok().filter(|u| u.scheme() == "https" || (u.scheme() == "http" && u.host_str() == Some("127.0.0.1")))
}

impl Config {
    fn built_in() -> Result<Self, &'static str> {
        let (Some(_), Some(url)) = (option_env!("OXIDE_UPDATE_KEY"), option_env!("OXIDE_UPDATE_URL")) else {
            return Err("This build of Oxide doesn't look for new versions.");
        };
        let keys = built_in_keys();
        if keys.is_empty() {
            return Err("This build of Oxide has no valid key for new versions.");
        }
        let url = address(url).ok_or("This build of Oxide has no valid address for new versions.")?;
        let early = option_env!("OXIDE_EARLY_URL").and_then(address);
        let dir = start::installed_in().ok_or("Only an installed Oxide looks for new versions.")?;
        Ok(Self { keys, url, early, dir })
    }
}

/// What came of a look, and when the next one is.
type Look = Result<(State, Duration), String>;

impl Updates {
    pub fn new() -> Self {
        match Config::built_in() {
            Ok(c) => Self::with(Some(c), State::Idle),
            Err(why) => Self::with(None, State::Off(why)),
        }
    }

    fn with(config: Option<Config>, state: State) -> Self {
        Self(Arc::new(Shared {
            config,
            state: Mutex::new(state),
            wishes: Mutex::default(),
            asked: Mutex::default(),
            started: AtomicBool::new(false),
            news: tokio::sync::Notify::new(),
        }))
    }

    pub fn set_wishes(&self, w: Wishes) {
        let had = std::mem::replace(&mut *self.0.wishes.lock(), w);
        if had != w {
            // Who wants no more new versions doesn't get the one that waits either. (One they got
            // by hand since then stays: this isn't the start.)
            if w.how == How::Never && self.0.started.load(Ordering::SeqCst) {
                self.let_go();
            }
            self.0.news.notify_one();
        }
    }

    fn let_go(&self) {
        if let Some(c) = &self.0.config
            && !start::on_trial()
            && stage::clear(&c.dir).is_ok()
        {
            *self.0.state.lock() = State::Idle;
        }
    }

    pub fn wishes(&self) -> Wishes {
        *self.0.wishes.lock()
    }

    /// Returns what the user has asked for, or that it is time to look by itself, after `wait`.
    async fn due(&self, wait: Duration) -> Asked {
        let mut until = tokio::time::Instant::now() + wait;
        loop {
            let asked = std::mem::take(&mut *self.0.asked.lock());
            if asked != Asked::Nothing {
                return asked;
            }
            let before = self.wishes();
            tokio::select! {
                () = self.0.news.notified() => {
                    if self.wishes() != before {
                        until = until.min(tokio::time::Instant::now() + Duration::from_secs(5));
                    }
                }
                () = tokio::time::sleep_until(until), if before.how != How::Never => return Asked::Nothing,
            }
        }
    }

    pub fn state(&self) -> State {
        self.0.state.lock().clone()
    }

    fn ask(&self, what: Asked) {
        let mut asked = self.0.asked.lock();
        *asked = what.max(*asked);
        self.0.news.notify_one();
    }

    /// Looks now, as the user wants to know.
    pub fn look(&self) {
        self.ask(Asked::Look);
    }

    /// Gets the one that was found, whatever is set.
    pub fn get(&self) {
        self.ask(Asked::Get);
    }

    /// Looks for new versions from now on. `changed` is called when [`Updates::state`] is new.
    pub fn start(&self, rt: &tokio::runtime::Handle, net: NetClient, changed: Arc<dyn Fn() + Send + Sync>) {
        if self.0.config.is_none() {
            return;
        }
        self.0.started.store(true, Ordering::SeqCst);
        let me = self.clone();
        rt.spawn(async move {
            let mut wait = FIRST;
            loop {
                let asked = me.due(wait).await;
                let set = |s: State| {
                    let had = std::mem::replace(&mut *me.0.state.lock(), s.clone());
                    if had != s {
                        changed();
                    }
                };
                // One that is ready stays so, whatever comes of this.
                let ready = match me.state() {
                    s @ State::Ready(..) => Some(s),
                    _ => None,
                };
                if ready.is_none() {
                    set(State::Looking);
                }
                let look = me.once(&net, asked, &set).await;
                (_, wait) = match look {
                    Ok((s, next)) => (set(s), next),
                    Err(why) => {
                        tracing::warn!(why, "no news of a new version");
                        (set(ready.unwrap_or(State::Failed(why))), RETRY)
                    }
                };
            }
        });
    }

    /// The newest edition there is for this user, and its note.
    async fn newest(&self, c: &Config, net: &NetClient, early: bool) -> Result<(Edition, Vec<u8>), String> {
        let one = async |url: &Url, early: bool| -> Result<(Edition, Vec<u8>), String> {
            let r = client(net, url).fetch(request(url.clone(), Destination::Fetch), &|_, _| {}).await.map_err(|e| e.to_string())?;
            if !r.status.is_success() || r.body.len() > MAX_EDITION {
                return Err(format!("the server answered with {}", r.status.as_u16()));
            }
            let e = Edition::read(&r.body, &c.keys).map_err(|e| e.to_string())?;
            // (One that is only to be tried out isn't for everyone, wherever it is served.)
            if e.channel == Channel::Early && !early {
                return Err("the version there is to be tried out first".into());
            }
            Ok((e, r.body.to_vec()))
        };
        let stable = one(&c.url, early).await;
        let Some(url) = c.early.as_ref().filter(|_| early) else { return stable };
        // (Often there is none.)
        let Ok(first) = one(url, true).await else { return stable };
        Ok(stable.ok().filter(|s| s.0.version >= first.0.version).unwrap_or(first))
    }

    /// Looks for the newest version, and makes it ready if that is wanted.
    async fn once(&self, net: &NetClient, asked: Asked, set: &(dyn Fn(State) + Send + Sync)) -> Look {
        let Some(c) = &self.0.config else { return Ok((State::Idle, OFTEN)) };
        // This one has to prove itself first: until then there is something to go back to.
        if start::on_trial() {
            return Ok((if asked == Asked::Nothing { State::Idle } else { State::Looking }, SOON));
        }
        let wishes = self.wishes();
        let found = self.newest(c, net, wishes.early).await;
        let ready = stage::ready(&c.dir, &c.keys).map(|r| r.0.version).filter(|v| *v > this_version());
        let (edition, note) = match (found, ready) {
            (Ok(f), _) => f,
            (Err(_), Some(v)) => return Ok((is_ready(&c.dir, v), RETRY)),
            (Err(e), None) => return Err(e),
        };
        let v = edition.version;
        // An old note, served again, takes nothing back.
        if let Some(there) = ready.filter(|r| *r >= v) {
            return Ok((is_ready(&c.dir, there), OFTEN));
        }
        if v <= this_version() {
            clear(&c.dir, None);
            return Ok((State::Current, OFTEN));
        }
        if asked != Asked::Get {
            if trial::refused(&c.dir) == Some(v) {
                return Ok((State::Refused(v), OFTEN));
            }
            if wishes.how != How::Auto {
                return Ok((State::Found(v), OFTEN));
            }
            if !wishes.metered && tokio::task::spawn_blocking(oxide_setup::metered::now).await.unwrap_or(false) {
                return Ok((State::Costly(v), CHEAPER));
            }
        }
        let updates = c.dir.join(UPDATES);
        std::fs::create_dir_all(&updates).map_err(|e| e.to_string())?;
        // One window at a time.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(updates.join(GETTING));
        let lock = lock.map_err(|e| e.to_string())?;
        if lock.try_lock().is_err() {
            return Ok((State::Elsewhere, if asked == Asked::Nothing { SOON } else { Duration::from_secs(5) }));
        }
        if let Some((e, _)) = stage::ready(&c.dir, &c.keys).filter(|e| e.0.version >= v) {
            return Ok((is_ready(&c.dir, e.version), OFTEN));
        }
        // Nobody waits for it: it takes its time.
        let gentle = asked == Asked::Nothing;
        let quiet = |percent: u8| set(State::Getting(v, if gentle { 0 } else { percent }));
        quiet(0);
        let edition = Arc::new(edition);
        let patch = edition.patches.iter().find(|p| p.from == this_version() && p.piece.size < edition.package.size);
        let mut done = Err(String::new());
        if let Some(p) = patch.filter(|p| stage::is_base(&c.dir, &p.base)) {
            done = self.take(c, net, &p.piece, true, &edition, &note, gentle, &quiet).await;
            if let Err(why) = &done {
                tracing::warn!(why, "the patch to the new version is of no use");
            }
        }
        if done.is_err() {
            done = self.take(c, net, &edition.package, false, &edition, &note, gentle, &quiet).await;
        }
        done?;
        clear(&c.dir, None);
        // (Turned off while it came.)
        if gentle && self.wishes().how == How::Never {
            self.let_go();
            return Ok((State::Idle, OFTEN));
        }
        Ok((is_ready(&c.dir, v), OFTEN))
    }

    /// Gets one piece, and makes the version ready with it.
    #[allow(clippy::too_many_arguments)]
    async fn take(
        &self,
        c: &Config,
        net: &NetClient,
        piece: &Piece,
        patch: bool,
        edition: &Arc<Edition>,
        note: &[u8],
        gentle: bool,
        percent: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<(), String> {
        // Its hash is in the name, so that the parts of two different ones never mix.
        let kind = if patch { "patch" } else { "part" };
        let to = c.dir.join(UPDATES).join(format!("oxide-{}-{}.{kind}", edition.version, &hex(&piece.sha256)[..16]));
        clear(&c.dir, Some(&to));
        let url = address(&piece.url).ok_or("the new version has no valid address")?;
        let net = client(net, &url);
        let pace = gentle.then_some(GENTLE);
        let got = tokio::time::timeout(WAIT_ALL, get(&net, url, piece, &to, pace, percent)).await;
        let file = got.unwrap_or_else(|_| Err("the server is too slow".into()))?;
        let (dir, edition, note) = (c.dir.clone(), edition.clone(), note.to_vec());
        let made = tokio::task::spawn_blocking(move || {
            let _low = gentle.then(Background::begin);
            match patch {
                true => stage::from_patch(&dir, &note, &edition, &file),
                false => stage::from_package(&dir, &note, &edition, &file),
            }
        });
        let made = made.await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"));
        let _ = std::fs::remove_file(&to);
        made
    }
}

impl Default for Updates {
    fn default() -> Self {
        Self::new()
    }
}

/// The lock of the window that gets a new version.
const GETTING: &str = oxide_setup::GETTING;

fn is_ready(dir: &Path, v: Version) -> State {
    let since = std::fs::metadata(stage::next(dir).join(oxide_setup::NOTE)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    State::Ready(v, since.is_some_and(|s| s > PATIENCE))
}

/// Lets go of what was downloaded, but for `keep`, and for other parts that may be gone on with.
fn clear(dir: &Path, keep: Option<&Path>) {
    for f in std::fs::read_dir(dir.join(UPDATES)).into_iter().flatten().flatten() {
        let age = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
        let wanted = keep.is_some_and(|k| f.path() == k || age < LEFT && f.path().extension() != k.extension());
        if !wanted && f.file_name().to_str().is_some_and(is_update) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// How `url` is asked, whatever is set for sites: over HTTPS on every hop, unless it is on this
/// computer ([`address`]).
fn client(net: &NetClient, url: &Url) -> NetClient {
    let net = net.with_timeout(WAIT);
    if url.scheme() == "http" { net.as_written() } else { net.always_secure() }
}

fn request(url: Url, destination: Destination) -> Request {
    let headers = vec![("cache-control".into(), "no-cache".into())];
    Request { credentials: false, headers, destination, ..Request::document(url) }
}

/// A thread that gives way to all others, on the disk too.
struct Background;

impl Background {
    fn begin() -> Self {
        Self::set(true);
        Self
    }

    fn set(on: bool) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
            };
            // SAFETY: a plain call, about this very thread.
            unsafe { SetThreadPriority(GetCurrentThread(), if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END }) };
        }
        #[cfg(not(windows))]
        let _ = on;
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        Self::set(false);
    }
}

/// Gets a piece, going on with what of it is in `to` already, and checks that it is the one of
/// the note. Nobody else can change the file from the check on. `pace`: the most bytes a second.
async fn get(
    net: &NetClient,
    url: Url,
    piece: &Piece,
    to: &Path,
    pace: Option<u64>,
    percent: &(dyn Fn(u8) + Send + Sync),
) -> Result<std::fs::File, String> {
    let text = |e: std::io::Error| e.to_string();
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        // FILE_SHARE_READ: nobody else can write, move or delete it.
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1);
    }
    let file = o.open(to).map_err(text)?;
    let r = fill(net, url, piece, &file, pace, percent).await;
    if let Err(Trouble::Wrong(_) | Trouble::NoRoom(_)) = &r {
        // Going on with it would be of no use.
        drop(file);
        let _ = std::fs::remove_file(to);
        return Err(r.unwrap_err().text());
    }
    r.map(|()| file).map_err(Trouble::text)
}

enum Trouble {
    /// It may go on another time.
    Later(String),
    /// What came isn't what was signed.
    Wrong(String),
    NoRoom(String),
}

impl Trouble {
    fn text(self) -> String {
        match self {
            Trouble::Later(s) | Trouble::Wrong(s) | Trouble::NoRoom(s) => s,
        }
    }

    fn of(e: &std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::StorageFull => Trouble::NoRoom("there isn't enough room for it on the disk".into()),
            _ => Trouble::Later(e.to_string()),
        }
    }
}

async fn fill(
    net: &NetClient,
    url: Url,
    piece: &Piece,
    mut file: &std::fs::File,
    pace: Option<u64>,
    percent: &(dyn Fn(u8) + Send + Sync),
) -> Result<(), Trouble> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let io = |e: std::io::Error| Trouble::of(&e);
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut got = file.metadata().map_err(io)?.len();
    if got > piece.size {
        got = 0;
    }
    file.rewind().map_err(io)?;
    let (mut left, mut buf) = (got, vec![0; 256 << 10]);
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n]).map_err(io)?;
        hash.update(&buf[..n]);
        left -= n as u64;
        tokio::task::yield_now().await;
    }
    if got < piece.size {
        let mut req = request(url, Destination::Download);
        if got > 0 {
            req.headers.push(("range".into(), format!("bytes={got}-")));
        }
        let mut d = net.download(req).await.map_err(|e| Trouble::Later(e.to_string()))?;
        let status = d.head.status.as_u16();
        let from = d.head.headers.get("content-range").and_then(|r| r.to_str().ok()).unwrap_or_default().to_string();
        if status == 206 && from.starts_with(&format!("bytes {got}-")) {
            tracing::info!(got, "going on with the new version");
        } else if status == 200 {
            // From the beginning. (The server can't do otherwise.)
            (got, hash) = (0, digest::Context::new(&digest::SHA256));
        } else if got > 0 {
            return Err(Trouble::Wrong(format!("the server answered with {status}")));
        } else {
            return Err(Trouble::Later(format!("the server answered with {status}")));
        }
        file.set_len(got).map_err(io)?;
        file.seek(SeekFrom::Start(got)).map_err(io)?;
        let (begun, first) = (tokio::time::Instant::now(), got);
        while let Some(b) = d.chunk().await.map_err(|e| Trouble::Later(e.to_string()))? {
            got += b.len() as u64;
            if got > piece.size {
                break;
            }
            hash.update(&b);
            file.write_all(&b).map_err(io)?;
            percent((got * 100 / piece.size.max(1)) as u8);
            if let Some(pace) = pace {
                tokio::time::sleep_until(begun + Duration::from_secs_f64((got - first) as f64 / pace as f64)).await;
            }
        }
        if got < piece.size {
            file.sync_all().map_err(io)?;
            return Err(Trouble::Later("the download was cut short".into()));
        }
    }
    if got != piece.size || hash.finish().as_ref() != piece.sha256 {
        return Err(Trouble::Wrong("the new version isn't what its makers signed".into()));
    }
    file.sync_all().map_err(io)?;
    file.rewind().map_err(io)
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use oxide_net::HttpsMode;
    use oxide_setup::package;
    use oxide_setup::release::{Installed, Patch};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// What a server has, and how it behaves.
    #[derive(Default)]
    struct Served {
        files: std::collections::HashMap<String, Vec<u8>>,
        /// The connection breaks after so many bytes of a file.
        cut: Option<usize>,
        /// It knows no ranges.
        plain: bool,
        /// Path and range of what was asked for.
        asked: Vec<(String, Option<usize>)>,
    }

    /// Serves it after a redirect, as where releases are kept does.
    async fn serve() -> (String, Arc<Mutex<Served>>) {
        let served = Arc::new(Mutex::new(Served::default()));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let all = served.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let mut b = [0; 4096];
                let n = c.read(&mut b).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&b[..n]).to_ascii_lowercase();
                let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                let Some(name) = path.strip_prefix("/kept/").and_then(|p| p.split('?').next()) else {
                    let to = format!("HTTP/1.1 302 Found\r\nLocation: /kept{path}?sig=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = c.write_all(to.as_bytes()).await;
                    continue;
                };
                let from = head.split("range: bytes=").nth(1).and_then(|r| r.split('-').next()?.parse::<usize>().ok());
                let (answer, body) = {
                    let mut s = all.lock();
                    s.asked.push((name.to_string(), from));
                    match s.files.get(name) {
                        None => ("404 Not Found".to_string(), Vec::new()),
                        Some(f) => match from.filter(|_| !s.plain) {
                            Some(n) => {
                                (format!("206 Partial Content\r\nContent-Range: bytes {n}-{}/{}", f.len() - 1, f.len()), f[n..].to_vec())
                            }
                            None => ("200 OK".into(), f.clone()),
                        },
                    }
                };
                let head = format!(
                    "HTTP/1.1 {answer}\r\nCache-Control: max-age=9999\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let cut = all.lock().cut.filter(|_| name != "note").unwrap_or(body.len()).min(body.len());
                let _ = c.write_all(head.as_bytes()).await;
                let _ = c.write_all(&body[..cut]).await;
            }
        });
        (at, served)
    }

    struct Maker {
        key: Ed25519KeyPair,
        at: String,
        served: Arc<Mutex<Served>>,
        dir: PathBuf,
        up: Updates,
        net: NetClient,
    }

    fn sha(b: &[u8]) -> [u8; 32] {
        digest::digest(&digest::SHA256, b).as_ref().try_into().unwrap()
    }

    fn noise(seed: u32) -> Vec<u8> {
        (0..40_000u32).flat_map(|i| ((i ^ seed).wrapping_mul(2_654_435_761) >> 5).to_le_bytes()).collect()
    }

    /// The least that is a program, with the files behind it.
    fn package(v: Version, files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut p = vec![0u8; 144];
        p[..2].copy_from_slice(b"MZ");
        p[60] = 64;
        p[64..72].copy_from_slice(b"PE\0\0\x64\x86\x01\0");
        (p[88 + 16], p[88 + 20]) = (16, 128);
        let mut out = Vec::new();
        package::write(&p, v, files, &mut out).unwrap();
        out
    }

    impl Maker {
        async fn new(name: &str) -> Self {
            let key = Ed25519KeyPair::generate().unwrap();
            let dir = std::env::temp_dir().join(format!("oxide-updates-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("oxide.exe"), noise(0)).unwrap();
            let (at, served) = serve().await;
            let url = |n: &str| Url::parse(&format!("{at}/{n}")).unwrap();
            let config =
                Config { keys: vec![key.public_key().as_ref().to_vec()], url: url("note"), early: Some(url("early")), dir: dir.clone() };
            let up = Updates::with(Some(config), State::Idle);
            Self { key, at, served, dir, up, net: NetClient::new(HttpsMode::HttpsOnly) }
        }

        fn files(v: Version) -> Vec<(&'static str, Vec<u8>)> {
            vec![("setup.exe", format!("setup of {v}").into_bytes()), ("oxide.exe", noise(v.2))]
        }

        fn edition(&self, v: Version, channel: Channel) -> Edition {
            let files = Self::files(v);
            let p = package(v, &files);
            let name = format!("{v}.exe");
            let package = Piece { size: p.len() as u64, sha256: sha(&p), url: format!("{}/{name}", self.at) };
            self.served.lock().files.insert(name, p);
            let files = files.iter().map(|(n, b)| Installed { name: n.to_string(), size: b.len() as u64, sha256: sha(b) }).collect();
            Edition { version: v, channel, package, files, patches: vec![] }
        }

        fn announce(&self, name: &str, e: &Edition) {
            let t = e.text();
            let note = format!("{t}signature {}\n", hex(self.key.sign(t.as_bytes()).as_ref()));
            self.served.lock().files.insert(name.into(), note.into_bytes());
        }

        async fn look(&self, asked: Asked) -> Result<State, String> {
            self.up.once(&self.net, asked, &|_| {}).await.map(|r| r.0)
        }

        fn wish(&self, how: How, early: bool) {
            // (Whatever connection the tests have.)
            self.up.set_wishes(Wishes { how, early, metered: true });
        }

        fn is_ready(&self, v: Version) {
            let there = stage::ready(&self.dir, &self.up.0.config.as_ref().unwrap().keys).unwrap().0;
            assert_eq!(there.version, v);
            for (n, b) in Self::files(v) {
                assert!(std::fs::read(stage::next(&self.dir).join(n)).unwrap() == b);
            }
            assert_eq!(self.left(), ["getting.lock"]);
        }

        fn left(&self) -> Vec<String> {
            let f = std::fs::read_dir(self.dir.join(UPDATES)).into_iter().flatten().flatten();
            f.map(|f| f.file_name().into_string().unwrap()).collect()
        }

        fn asked(&self) -> Vec<(String, Option<usize>)> {
            std::mem::take(&mut self.served.lock().asked)
        }
    }

    impl Drop for Maker {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const NEW: Version = Version(99, 0, 1);

    #[tokio::test]
    async fn it_looks_by_itself_only_if_the_user_wants() {
        let up = Updates::with(None, State::Idle);
        let how = |how| up.set_wishes(Wishes { how, ..Default::default() });
        let soon = async |wait| tokio::time::timeout(Duration::from_millis(60), up.due(wait)).await.ok();
        assert_eq!(soon(Duration::ZERO).await, Some(Asked::Nothing));
        how(How::Never);
        assert_eq!(soon(Duration::ZERO).await, None);
        up.look();
        assert_eq!(soon(OFTEN).await, Some(Asked::Look), "asked by hand");
        up.get();
        up.look();
        assert_eq!(soon(OFTEN).await, Some(Asked::Get), "the one isn't lost over the other");
        assert_eq!(soon(Duration::ZERO).await, None);
        for h in [How::Auto, How::Ask, How::Tell] {
            how(h);
            assert_eq!(soon(Duration::ZERO).await, Some(Asked::Nothing));
        }
    }

    #[tokio::test]
    async fn only_what_is_signed_and_newer_is_made_ready() {
        let m = Maker::new("signed").await;
        m.wish(How::Auto, false);
        assert!(m.look(Asked::Nothing).await.is_err(), "there is no note");
        let good = m.edition(NEW, Channel::Stable);
        m.served.lock().files.insert("note".into(), good.text().into_bytes());
        assert!(m.look(Asked::Nothing).await.is_err(), "not signed");
        for old in [this_version(), Version(0, 0, 1)] {
            m.announce("note", &m.edition(old, Channel::Stable));
            assert_eq!(m.look(Asked::Get).await, Ok(State::Current));
        }
        // What comes isn't what the note says: of the package, or of a file in it.
        let mut bad = vec![good.clone(); 4];
        bad[0].package.sha256 = [1; 32];
        bad[1].package.size -= 1;
        bad[2].package.size += 1;
        bad[3].files[1].sha256 = [1; 32];
        for (i, b) in bad.iter().enumerate() {
            m.announce("note", b);
            assert!(m.look(Asked::Nothing).await.is_err(), "{i}");
            assert!(!stage::next(&m.dir).exists(), "{i}");
            // (One that is longer than what there is could still come.)
            assert!(m.left().len() <= 1 + usize::from(i == 2), "{i}: {:?}", m.left());
        }
        m.announce("note", &good);
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)), "and the note isn't taken from the cache");
        m.is_ready(NEW);

        // A newer one that can't be had leaves it as it is, and so does an old note, or none.
        let next = m.edition(Version(99, 0, 2), Channel::Stable);
        let mut broken = next.clone();
        broken.package.sha256 = [1; 32];
        m.announce("note", &broken);
        assert!(m.look(Asked::Nothing).await.is_err());
        m.is_ready(NEW);
        m.announce("note", &m.edition(Version(98, 0, 0), Channel::Stable));
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)));
        m.served.lock().files.remove("note");
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)));
        m.announce("note", &next);
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(next.version, false)));
        m.is_ready(next.version);
    }

    #[tokio::test]
    async fn a_download_goes_on_where_it_stopped() {
        let m = Maker::new("resume").await;
        m.wish(How::Auto, false);
        let e = m.edition(NEW, Channel::Stable);
        m.announce("note", &e);
        m.served.lock().cut = Some(50_000);
        for got in [0, 50_000] {
            m.asked();
            assert!(m.look(Asked::Nothing).await.is_err());
            assert_eq!(m.asked().last().unwrap().1, (got > 0).then_some(got));
        }
        let part = m.left().into_iter().find(|f| f.ends_with(".part")).unwrap();
        let part = m.dir.join(UPDATES).join(part);
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 100_000);
        m.served.lock().cut = None;
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)));
        assert_eq!(m.asked().last().unwrap().1, Some(100_000));
        m.is_ready(NEW);

        // A server that begins anew, a part that isn't of it, and one that is whole already.
        let whole = m.served.lock().files[&format!("{NEW}.exe")].clone();
        for (start, plain, tries) in [(&whole[..70_000], true, 1), (&[7; 70_000][..], false, 2), (&whole[..], false, 1)] {
            stage::clear(&m.dir).unwrap();
            std::fs::write(&part, start).unwrap();
            m.served.lock().plain = plain;
            let mut last = Err(String::new());
            for _ in 0..tries {
                assert!(last.is_err());
                last = m.look(Asked::Nothing).await;
            }
            assert_eq!(last, Ok(State::Ready(NEW, false)));
            m.is_ready(NEW);
        }
    }

    #[tokio::test]
    async fn a_patch_is_enough_if_it_fits() {
        let m = Maker::new("patch").await;
        m.wish(How::Auto, false);
        let mut e = m.edition(NEW, Channel::Stable);
        let mut steps = Vec::new();
        // (As `bsdiff` writes them: nothing added to the old, all of it new.)
        let new = &Maker::files(NEW)[1].1;
        steps.extend_from_slice(&[0u8; 8]);
        steps.extend_from_slice(&(new.len() as u64).to_le_bytes());
        steps.extend_from_slice(&[0u8; 8]);
        steps.extend_from_slice(new);
        let mut patch = Vec::new();
        let files = [("oxide.exe.bsd", steps), ("setup.exe", Maker::files(NEW)[0].1.clone())];
        package::write_bare(NEW, &files, &mut patch).unwrap();
        // (It is no smaller here, which the note has to say it is.)
        let url = format!("{}/patch", m.at);
        let piece = Piece { size: patch.len() as u64, sha256: sha(&patch), url };
        m.served.lock().files.insert("patch".into(), patch.clone());
        e.package.size = MAX;
        e.patches = vec![Patch { from: this_version(), base: sha(&noise(0)), piece }];
        m.announce("note", &e);
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)));
        m.is_ready(NEW);
        assert_eq!(m.asked().last().unwrap().0, "patch");

        // For another program, or damaged: the whole package.
        let right = m.edition(NEW, Channel::Stable);
        for (base, sha256) in [([1; 32], e.patches[0].piece.sha256), (e.patches[0].base, [1; 32])] {
            stage::clear(&m.dir).unwrap();
            let mut e = Edition { package: right.package.clone(), ..e.clone() };
            (e.patches[0].base, e.patches[0].piece.sha256) = (base, sha256);
            e.patches[0].piece.size = 1000;
            m.announce("note", &e);
            assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(NEW, false)));
            m.is_ready(NEW);
            assert_eq!(m.asked().last().unwrap().0, format!("{NEW}.exe"));
        }
    }

    const MAX: u64 = 100 << 20;

    #[tokio::test]
    async fn the_user_decides_what_comes() {
        let m = Maker::new("wishes").await;
        m.announce("note", &m.edition(NEW, Channel::Stable));
        for how in [How::Ask, How::Tell, How::Never] {
            m.wish(how, false);
            assert_eq!(m.look(Asked::Look).await, Ok(State::Found(NEW)));
            assert!(!stage::next(&m.dir).exists());
        }
        assert_eq!(m.look(Asked::Get).await, Ok(State::Ready(NEW, false)));
        // One that didn't work here isn't taken again by itself.
        stage::clear(&m.dir).unwrap();
        trial::refuse(&m.dir, NEW).unwrap();
        m.wish(How::Auto, false);
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Refused(NEW)));
        assert_eq!(m.look(Asked::Get).await, Ok(State::Ready(NEW, false)));
        stage::clear(&m.dir).unwrap();
        m.announce("note", &m.edition(Version(99, 0, 2), Channel::Stable));
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Ready(Version(99, 0, 2), false)), "the one after it is");
        // Turned off, the one that waits goes. At the start, it is one that was asked for.
        m.wish(How::Never, false);
        assert!(stage::next(&m.dir).exists());
        m.wish(How::Auto, false);
        m.up.0.started.store(true, Ordering::SeqCst);
        m.wish(How::Never, false);
        assert!(!stage::next(&m.dir).exists());
        m.wish(How::Auto, false);
        // Another window is at it.
        stage::clear(&m.dir).unwrap();
        let other = std::fs::File::create(m.dir.join(UPDATES).join(GETTING)).unwrap();
        other.lock().unwrap();
        assert_eq!(m.look(Asked::Nothing).await, Ok(State::Elsewhere));
    }

    #[tokio::test]
    async fn versions_to_try_out_come_to_those_who_want_them() {
        let m = Maker::new("early").await;
        let (stable, early) = (Version(99, 0, 1), Version(99, 1, 0));
        m.announce("note", &m.edition(stable, Channel::Stable));
        m.wish(How::Ask, true);
        assert_eq!(m.look(Asked::Look).await, Ok(State::Found(stable)), "there is none");
        m.announce("early", &m.edition(early, Channel::Early));
        assert_eq!(m.look(Asked::Look).await, Ok(State::Found(early)));
        m.wish(How::Ask, false);
        assert_eq!(m.look(Asked::Look).await, Ok(State::Found(stable)));
        // Served in the place of the others, it still isn't for all.
        m.announce("note", &m.edition(early, Channel::Early));
        assert!(m.look(Asked::Get).await.is_err());
        // An old one to try out, forgotten there.
        m.wish(How::Ask, true);
        m.announce("note", &m.edition(Version(99, 2, 0), Channel::Stable));
        assert_eq!(m.look(Asked::Look).await, Ok(State::Found(Version(99, 2, 0))));
    }

    #[test]
    fn it_asks_over_https() {
        assert!(address("http://example.com/n").is_none() && address("http://localhost/n").is_none());
        let net = NetClient::new(HttpsMode::Permissive);
        let (real, tried) = (address("https://a.test/n").unwrap(), address("http://127.0.0.1:1/n").unwrap());
        // (Where a server sends it on to.)
        let other = Url::parse("http://b.test/n").unwrap();
        assert!(client(&net, &real).is_upgraded(&other, None));
        assert!(!client(&NetClient::new(HttpsMode::HttpsOnly), &tried).is_upgraded(&tried, None));
    }

    #[tokio::test]
    async fn it_takes_its_time() {
        let m = Maker::new("pace").await;
        let e = m.edition(NEW, Channel::Stable);
        let to = m.dir.join("piece");
        let url = Url::parse(&e.package.url).unwrap();
        for (pace, least) in [(Some(e.package.size * 4), 230), (None, 0)] {
            let began = std::time::Instant::now();
            get(&client(&m.net, &url), url.clone(), &e.package, &to, pace, &|_| {}).await.unwrap();
            assert!(began.elapsed() >= Duration::from_millis(least), "{:?}", began.elapsed());
            std::fs::remove_file(&to).unwrap();
        }
    }
}
