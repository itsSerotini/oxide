//! New versions of Oxide itself: looking for one, getting it, and starting it.
//!
//! - **What runs is what Oxide's makers signed.** A note, signed with a key whose public
//!   half is in this program, names the new version's package by its hash
//!   ([`oxide_setup::release`]). The package is checked against it as it arrives, and
//!   again right before it is started, while nobody can change it.
//! - **Only newer versions**: an old note served again changes nothing.
//! - **The user decides when.** It is got in the background and waits until they say so.
//!
//! The key and the note's address are given when Oxide is built (`OXIDE_UPDATE_KEY`,
//! `OXIDE_UPDATE_URL`). Without them, or if it wasn't installed, it never asks anyone.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aws_lc_rs::digest;
use oxide_net::{Destination, NetClient, Request};
use oxide_setup::release::{MAX_NOTE, Release, Version, this_version, unhex};
use oxide_setup::{SETUP, UPDATES, is_update};
use parking_lot::Mutex;
use url::Url;

/// Of this Oxide.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// After the start, between two looks, and after one that failed.
const FIRST: Duration = Duration::from_secs(30);
const OFTEN: Duration = Duration::from_secs(12 * 3600);
const RETRY: Duration = Duration::from_secs(3600);
/// How long getting the note may take, and the start of the package.
const WAIT: Duration = Duration::from_secs(60);
/// How long all of the package may take.
const WAIT_ALL: Duration = Duration::from_secs(3600);
/// A package that came only in part is from a window that was closed, after this long.
const LEFT: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum State {
    /// It doesn't look for new versions, and why.
    Off(&'static str),
    #[default]
    Idle,
    Looking,
    /// There is none newer.
    Current,
    Getting(Version),
    /// It is there, and can be started.
    Ready(Version),
    Failed(String),
}

#[derive(Clone)]
pub struct Updates(Arc<Shared>);

struct Shared {
    config: Option<Config>,
    state: Mutex<State>,
    ready: Mutex<Option<(PathBuf, Release)>>,
    now: tokio::sync::Notify,
    /// Whether it looks by itself.
    automatic: AtomicBool,
    /// `automatic` is another.
    turned: tokio::sync::Notify,
}

/// Where new versions are announced, by whom, and where Oxide is.
pub struct Config {
    pub key: Vec<u8>,
    pub url: Url,
    /// Oxide's folder.
    pub dir: PathBuf,
}

impl Config {
    fn built_in() -> Result<Self, &'static str> {
        let (Some(key), Some(url)) = (option_env!("OXIDE_UPDATE_KEY"), option_env!("OXIDE_UPDATE_URL")) else {
            return Err("This build of Oxide doesn't look for new versions.");
        };
        let key = unhex(key).filter(|k| k.len() == 32).ok_or("This build of Oxide has no valid key for new versions.")?;
        let url =
            Url::parse(url).ok().filter(|u| u.scheme() == "https").ok_or("This build of Oxide has no valid address for new versions.")?;
        let dir = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf()));
        let dir = dir.filter(|d| d.join(SETUP).exists()).ok_or("Only an installed Oxide looks for new versions.")?;
        Ok(Self { key, url, dir })
    }
}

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
            ready: Mutex::default(),
            now: tokio::sync::Notify::new(),
            automatic: AtomicBool::new(true),
            turned: tokio::sync::Notify::new(),
        }))
    }

    /// Whether it looks for new versions by itself. [`Updates::look`] works either way.
    pub fn set_automatic(&self, on: bool) {
        if self.0.automatic.swap(on, Ordering::SeqCst) != on {
            self.0.turned.notify_one();
        }
    }

    /// Returns when it is time to look: after `wait` by itself, or when it is asked to.
    async fn due(&self, mut wait: Duration) {
        loop {
            let automatic = self.0.automatic.load(Ordering::SeqCst);
            tokio::select! {
                () = self.0.now.notified() => return,
                () = self.0.turned.notified() => wait = wait.min(FIRST),
                () = tokio::time::sleep(wait), if automatic => return,
            }
        }
    }

    pub fn state(&self) -> State {
        self.0.state.lock().clone()
    }

    /// Looks now.
    pub fn look(&self) {
        self.0.now.notify_one();
    }

    /// Looks for new versions from now on. `changed` is called when [`Updates::state`] is new.
    pub fn start(&self, rt: &tokio::runtime::Handle, net: NetClient, changed: Arc<dyn Fn() + Send + Sync>) {
        if self.0.config.is_none() {
            return;
        }
        let me = self.clone();
        rt.spawn(async move {
            let mut wait = FIRST;
            loop {
                me.due(wait).await;
                let set = |s: State| {
                    *me.0.state.lock() = s;
                    changed();
                };
                // One that is ready stays so, whatever comes of this.
                let ready = me.0.ready.lock().as_ref().map(|r| r.1.version);
                if ready.is_none() {
                    set(State::Looking);
                }
                wait = match me.once(&net, &set).await {
                    Ok(Some(v)) => {
                        set(State::Ready(v));
                        OFTEN
                    }
                    Ok(None) => {
                        set(State::Current);
                        OFTEN
                    }
                    Err(why) => {
                        tracing::warn!(why, "no news of a new version");
                        set(ready.map_or(State::Failed(why), State::Ready));
                        RETRY
                    }
                };
            }
        });
    }

    /// Gets the newest version, if it is newer than this one.
    async fn once(&self, net: &NetClient, set: &(dyn Fn(State) + Send + Sync)) -> Result<Option<Version>, String> {
        let Some(c) = &self.0.config else { return Ok(None) };
        let ask = |url: Url, destination| Request {
            credentials: false,
            headers: vec![("cache-control".into(), "no-cache".into())],
            destination,
            ..Request::document(url)
        };
        let r = net.with_timeout(WAIT).fetch(ask(c.url.clone(), Destination::Fetch), &|_, _| {}).await.map_err(|e| e.to_string())?;
        if !r.status.is_success() || r.body.len() > MAX_NOTE {
            return Err(format!("the server answered with {}", r.status.as_u16()));
        }
        let release = Release::read(&r.body, &c.key).map_err(|e| e.to_string())?;
        // An old note, served again, doesn't take back a newer version.
        if let Some(ready) = self.0.ready.lock().as_ref().map(|r| r.1.version).filter(|v| *v > release.version) {
            return Ok(Some(ready));
        }
        let dir = c.dir.join(UPDATES);
        let to = dir.join(format!("oxide-{}.exe", release.version));
        let newer = release.version > this_version();
        // One that is ready is kept until there is another.
        let ready = self.0.ready.lock().as_ref().map(|r| r.0.clone());
        // Those of versions that are installed by now, or that were never used.
        for f in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // Other windows may be getting it just now.
            let age = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
            let coming = f.path().extension().is_some_and(|e| e == "part") && age < LEFT;
            if !coming && (!newer || (f.path() != to && Some(f.path()) != ready)) && f.file_name().to_str().is_some_and(is_update) {
                let _ = std::fs::remove_file(f.path());
            }
        }
        if !newer {
            *self.0.ready.lock() = None;
            return Ok(None);
        }
        let (at, want) = (to.clone(), release.clone());
        let there = tokio::task::spawn_blocking(move || open_checked(&at, &want).is_ok()).await.unwrap_or(false);
        if !there {
            set(State::Getting(release.version));
            let url = Url::parse(&release.url).map_err(|e| e.to_string())?;
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            // Another window may be at it as well.
            let part = dir.join(format!("oxide-{}.{}.part", release.version, std::process::id()));
            let patient = net.with_timeout(WAIT);
            let got = tokio::time::timeout(WAIT_ALL, get(&patient, ask(url, Destination::Download), &release, &part)).await;
            let got = got.unwrap_or_else(|_| Err("the server is too slow".into()));
            let got = got.and_then(|()| std::fs::rename(&part, &to).map_err(|e| e.to_string()));
            if let Err(e) = got {
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
        }
        *self.0.ready.lock() = Some((to, release.clone()));
        Ok(Some(release.version))
    }

    /// Starts the new version's package, which waits for this program to end.
    #[cfg(windows)]
    pub fn install(&self) -> Result<(), String> {
        let (Some((package, release)), Some(c)) = (self.0.ready.lock().clone(), &self.0.config) else {
            return Err("there is no new version".into());
        };
        // Held open, so that it can't be changed between the check and the start; and the
        // package reads what it carries from there, not from what has its name by then.
        let held = open_checked(&package, &release)?;
        let place = oxide_setup::install::Place::of(&c.dir).map_err(|e| e.to_string())?;
        let mut run = std::process::Command::new(&package);
        run.args(["--update", "--wait", &std::process::id().to_string()]);
        if let Some(root) = place.root() {
            run.arg("--root").arg(root);
        }
        // Not Oxide's folder: it would be in use.
        run.current_dir(std::env::temp_dir());
        hand_over(run, held).map_err(|e| e.to_string())
    }

    #[cfg(not(windows))]
    pub fn install(&self) -> Result<(), String> {
        Err("Oxide has no setup program for this system".into())
    }
}

impl Default for Updates {
    fn default() -> Self {
        Self::new()
    }
}

/// Saves a package, and checks that it is the one of the note.
async fn get(net: &NetClient, req: Request, release: &Release, to: &Path) -> Result<(), String> {
    use std::io::Write;
    let mut d = net.download(req).await.map_err(|e| e.to_string())?;
    if !d.head.status.is_success() {
        return Err(format!("the server answered with {}", d.head.status.as_u16()));
    }
    let mut f = std::fs::File::create(to).map_err(|e| e.to_string())?;
    let (mut hash, mut got) = (digest::Context::new(&digest::SHA256), 0);
    while let Some(b) = d.chunk().await.map_err(|e| e.to_string())? {
        got += b.len() as u64;
        if got > release.size {
            break;
        }
        hash.update(&b);
        f.write_all(&b).map_err(|e| e.to_string())?;
    }
    if got != release.size || hash.finish().as_ref() != release.sha256 {
        return Err("the new version isn't what its makers signed".into());
    }
    f.sync_all().map_err(|e| e.to_string())
}

/// Starts a setup program that gets `package` as it is open here.
#[cfg(windows)]
fn hand_over(mut run: std::process::Command, package: std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let h = package.as_raw_handle();
    // (A page's process that starts just now gets none of it: those are given what they get.)
    // SAFETY: the handle is open for as long as this function runs.
    if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    run.arg("--package").arg((h as usize).to_string()).spawn()?;
    Ok(())
}

/// Opens a package so that nobody can change it, and checks it.
fn open_checked(p: &Path, release: &Release) -> Result<std::fs::File, String> {
    use std::io::Read;
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        // FILE_SHARE_READ: it can be read and started, but not written, moved or deleted.
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1);
    }
    let mut f = o.open(p).map_err(|e| e.to_string())?;
    let (mut hash, mut got, mut buf) = (digest::Context::new(&digest::SHA256), 0, vec![0; 256 << 10]);
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        got += n as u64;
        hash.update(&buf[..n]);
    }
    if got != release.size || hash.finish().as_ref() != release.sha256 {
        return Err("the new version isn't what its makers signed".into());
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use oxide_net::HttpsMode;
    use oxide_setup::release::hex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// Serves `note` at `/note` and `package` elsewhere, both after a redirect, as where
    /// releases are kept does.
    async fn serve(note: Arc<Mutex<Vec<u8>>>, package: Vec<u8>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let mut b = [0; 4096];
                let n = c.read(&mut b).await.unwrap_or(0);
                if !b[..n].starts_with(b"GET /kept/") {
                    let path = String::from_utf8_lossy(&b[..n]).split(' ').nth(1).unwrap_or_default().to_string();
                    let to = format!("HTTP/1.1 302 Found\r\nLocation: /kept{path}?sig=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = c.write_all(to.as_bytes()).await;
                    continue;
                }
                let body = if b[..n].starts_with(b"GET /kept/note") { note.lock().clone() } else { package.clone() };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nCache-Control: max-age=9999\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = c.write_all(head.as_bytes()).await;
                let _ = c.write_all(&body).await;
            }
        });
        at
    }

    #[tokio::test]
    async fn it_looks_by_itself_only_if_the_user_wants() {
        let up = Updates::with(None, State::Idle);
        let soon = async |wait| tokio::time::timeout(Duration::from_millis(60), up.due(wait)).await.is_ok();
        assert!(soon(Duration::ZERO).await);
        up.set_automatic(false);
        assert!(!soon(Duration::ZERO).await);
        up.look();
        assert!(soon(OFTEN).await, "asked by hand");
        assert!(!soon(Duration::ZERO).await);
        up.set_automatic(true);
        assert!(soon(Duration::ZERO).await);
    }

    /// The setup program reads what was checked, and nobody can put something else there
    /// while it does.
    #[cfg(windows)]
    #[test]
    fn what_was_checked_is_what_is_installed() {
        let dir = std::env::temp_dir().join(format!("oxide-hand-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let [package, script, out, go] = ["package", "setup.ps1", "out", "go"].map(|n| dir.join(n));
        std::fs::write(&package, "checked").unwrap();
        let read = r"$h = New-Object Microsoft.Win32.SafeHandles.SafeFileHandle([IntPtr][long]$args[1], $true)
            $f = New-Object IO.FileStream($h, 'Read')
            while (!(Test-Path go)) { Start-Sleep -Milliseconds 20 }
            $f.Position = 0; $b = New-Object byte[] 99; $n = $f.Read($b, 0, 99); $f.Close()
            [IO.File]::WriteAllBytes((Join-Path $pwd 'part'), $b[0..($n - 1)]); Rename-Item part out";
        std::fs::write(&script, read).unwrap();
        let size = 7;
        let sha256 = digest::digest(&digest::SHA256, b"checked").as_ref().try_into().unwrap();
        let held = open_checked(&package, &Release { version: Version(9, 0, 0), size, sha256, url: String::new() }).unwrap();
        let mut run = std::process::Command::new("powershell");
        run.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).current_dir(&dir);
        hand_over(run, held).unwrap();
        let other = dir.join("other");
        std::fs::write(&other, "swapped").unwrap();
        assert!(std::fs::rename(&other, &package).is_err() && std::fs::write(&package, "swapped").is_err());
        std::fs::write(&go, "").unwrap();
        for _ in 0..1000 {
            if out.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read(&out).unwrap(), b"checked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn only_what_is_signed_and_newer_is_got() {
        let key = Ed25519KeyPair::generate().unwrap();
        let dir = std::env::temp_dir().join(format!("oxide-updates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let package = b"a package".to_vec();
        let sha256: [u8; 32] = digest::digest(&digest::SHA256, &package).as_ref().try_into().unwrap();
        let note = Arc::new(Mutex::new(Vec::new()));
        let at = serve(note.clone(), package.clone()).await;
        let good = Release { version: Version(99, 0, 0), size: 9, sha256, url: format!("{at}/p") };
        let sign = |r: &Release| format!("{}signature {}\n", r.text(), hex(key.sign(r.text().as_bytes()).as_ref())).into_bytes();
        let url = Url::parse(&format!("{at}/note")).unwrap();
        let config = Config { key: key.public_key().as_ref().to_vec(), url, dir: dir.clone() };
        let up = Updates::with(Some(config), State::Idle);
        let net = NetClient::new(HttpsMode::Permissive);
        let look = async |n: Vec<u8>| {
            *note.lock() = n;
            up.once(&net, &|_| {}).await
        };
        let files = || std::fs::read_dir(dir.join(UPDATES)).map_or(0, Iterator::count);

        assert!(look(good.text().into_bytes()).await.is_err(), "not signed");
        assert_eq!(look(sign(&Release { version: this_version(), ..good.clone() })).await, Ok(None));
        assert_eq!(look(sign(&Release { version: Version(0, 0, 1), ..good.clone() })).await, Ok(None));
        for bad in [Release { sha256: [1; 32], ..good.clone() }, Release { size: 8, ..good.clone() }, Release { size: 10, ..good.clone() }]
        {
            assert!(look(sign(&bad)).await.is_err());
            assert!(up.0.ready.lock().is_none() && files() == 0, "nothing stays of it");
        }
        assert_eq!(look(sign(&good)).await, Ok(Some(good.version)), "and the note isn't taken from the cache");
        let (path, _) = up.0.ready.lock().clone().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), package);

        // Changed after it was got: it isn't started, and got anew.
        std::fs::write(&path, b"A package").unwrap();
        assert!(up.install().is_err());
        assert_eq!(look(sign(&good)).await, Ok(Some(good.version)));
        {
            let held = open_checked(&path, &good).unwrap();
            assert!(cfg!(not(windows)) || std::fs::write(&path, b"A package").is_err(), "nobody can change it now");
            drop(held);
        }
        // A newer one that can't be had leaves it as it is.
        let next = Release { version: Version(100, 0, 0), sha256: [1; 32], ..good.clone() };
        assert!(look(sign(&next)).await.is_err());
        assert!(path.exists());
        // An old note doesn't take it back.
        let old = sign(&Release { version: Version(98, 0, 0), ..good.clone() });
        assert_eq!(look(old).await, Ok(Some(good.version)));
        // Once it is installed, it goes.
        *up.0.ready.lock() = None;
        assert_eq!(look(sign(&Release { version: this_version(), ..good })).await, Ok(None));
        assert_eq!(files(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
