//! What sites keep in databases: IndexedDB, and the Cache API, which is made of it.
//!
//! - **On the disk** (`Site Data` in the profile) each database is a SQLite file of its own
//!   ([`file`]), so that nobody waits for another site, and what is deleted is a file that
//!   goes. `index.db` says which there are ([`catalogue`]). Without a profile they are in
//!   a temporary folder.
//! - **In private windows** they are in memory, all of them ([`file::in_memory`]): no file is
//!   ever made, and there are no other windows.
//! - **Whose** a database is, is up to the broker that asks for its page: the page's origin,
//!   within the top-level site it is shown in, as with `localStorage`. A renderer names
//!   connections, transactions and requests, all of them its own, and gets errors for what
//!   isn't there.
//! - **Threads:** one ([`Service`]) decides what happens when; the databases are read and
//!   written on a few others. Nobody who asks ever waits here.
//! - **Transactions** begin in the order they were made, unless one before them has the same
//!   stores and either writes; of those that write, one at a time runs in each database.
//!   Readers see the state they began with.
//! - **Several windows** are several of these on the same files. SQLite keeps their
//!   transactions apart. Who is connected to a database holds its `.lock`, shared; who
//!   changes its version or deletes it must have that alone, and holds its `.gate`
//!   meanwhile, so that nobody else comes in. The system lets go of both however a window
//!   ends. Windows hear of each other's wishes through `index.db` and a [`Bell`].
//! - **Limits:** a top-level site, with the frames in it, may keep [`SITE`] bytes, and all
//!   together [`TOTAL`]; beyond that, sites that weren't used for the longest time lose
//!   theirs. [`FREE`] bytes of the disk stay free.

mod catalogue;
mod file;
mod pool;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use oxide_js::idb::{IdbAsk, IdbError, IdbKind, IdbOp, IdbRange, IdbReply, Schema};
use rusqlite::Connection;

use self::catalogue::{Catalogue, Name, Which};
use self::file::Mode;
use self::pool::{Jobs, Pool};
use crate::guard::Ticket;
use crate::storage::StorageKey;
use crate::windows::nudge::{self, Bell};

/// Bytes everything within one top-level site may take.
const SITE: u64 = if cfg!(test) { 32 << 20 } else { 1 << 30 };
/// Bytes all sites may take together.
const TOTAL: u64 = 10 << 30;
/// Bytes of the disk that sites leave alone.
const FREE: u64 = 1 << 30;
/// Bytes that all sites of a private window may take of the memory.
const IN_MEMORY: u64 = if cfg!(test) { 48 << 20 } else { 512 << 20 };
/// Databases within one top-level site.
const MAX_DATABASES: i64 = 1000;
/// Bytes of a document's operations that may wait for their transactions.
const MAX_WAITING: usize = 256 << 20;
/// The same for all documents together; each may have a little all the same.
const MAX_ALL_WAITING: usize = 1 << 30;
const A_LITTLE: usize = 4 << 20;
/// Connections, and transactions, a document may have (with its workers).
const MAX_CONNECTIONS: usize = 1000;
const MAX_TRANSACTIONS: usize = 50_000;
/// How far the log of a database may grow before it is written back at once: a transaction
/// that goes on and on keeps SQLite from starting it anew.
const MAX_LOG: u64 = 16 << 20;
/// Longest name or key path.
const MAX_NAME: usize = 1 << 20;
/// Transactions that read at the same time in one database.
const READERS: usize = 16;
/// How long until it is tried again what another window keeps from happening.
const AGAIN: Duration = Duration::from_millis(25);
/// How long others have to give up a database before the page hears that they haven't.
const PATIENCE: Duration = Duration::from_millis(400);
/// How long a page has to hear that someone wants another version.
const HEARING: Duration = Duration::from_secs(2);
/// How exactly it is known when a database changed last.
const MARK: Duration = Duration::from_secs(10);

type Answer = Arc<dyn Fn(u32, IdbReply) + Send + Sync>;
/// Whether whoever hears the answers has room for more of them.
type Ready = Arc<dyn Fn() -> bool + Send + Sync>;

/// Every site's databases. Shared by the loader and all brokers.
pub struct SiteData {
    folder: Folder,
    running: Mutex<Option<Running>>,
    next: AtomicU64,
}

struct Running {
    tx: Sender<Cmd>,
    thread: JoinHandle<()>,
}

enum Folder {
    Profile(PathBuf),
    /// Made as it is needed.
    Temporary,
    /// None.
    Memory,
}

/// A document, as far as its databases go. They are closed when it is dropped.
pub(crate) struct Member {
    data: Arc<SiteData>,
    id: u64,
    key: StorageKey,
    ready: Ready,
    send: Answer,
    joined: AtomicBool,
}

/// Who asks: a document, and which of its threads (0: the page itself).
type Who = (u64, u32);

enum Cmd {
    Join {
        id: u64,
        key: StorageKey,
        ready: Ready,
        send: Answer,
    },
    Leave {
        id: u64,
        client: Option<u32>,
    },
    Ask {
        who: Who,
        ask: IdbAsk,
        _held: Option<Ticket>,
    },
    Clear {
        which: Which,
        done: Sender<()>,
    },
    /// Another window has something to say.
    Bell,
    /// A file is open (or not), and what is in it.
    File {
        db: u64,
        conn: Result<(Connection, Schema), IdbError>,
    },
    /// Another window writes: the transaction can't begin yet.
    Busy {
        db: u64,
        tx: u64,
        conn: Option<Connection>,
    },
    /// `schema`: what an upgrade has made of the database.
    Over {
        db: u64,
        tx: u64,
        conn: Option<Connection>,
        error: Option<IdbError>,
        schema: Option<Schema>,
        size: u64,
    },
    Begun {
        db: u64,
        tx: u64,
    },
    /// The page has no room for more answers yet.
    Later {
        db: u64,
        tx: u64,
    },
    /// Connections are closed, so that files can go.
    Closed {
        db: u64,
    },
    /// The same for a database that nobody needed any more.
    Shut {
        id: i64,
    },
    End,
}

impl SiteData {
    pub fn open(profile: Option<&Path>) -> Arc<Self> {
        let folder = profile.map_or(Folder::Temporary, |p| Folder::Profile(p.join("Site Data")));
        Arc::new(Self { folder, running: Mutex::new(None), next: AtomicU64::new(1) })
    }

    /// For a private window: nothing is ever written to the disk, and all is gone with this.
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self { folder: Folder::Memory, running: Mutex::new(None), next: AtomicU64::new(1) })
    }

    fn running(&self) -> MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, cmd: Cmd) {
        let mut running = self.running();
        if running.is_none() {
            let (tx, rx) = channel();
            let dir = match &self.folder {
                Folder::Profile(p) => Some(p.clone()),
                Folder::Temporary => None,
                Folder::Memory => {
                    static NEXT: AtomicU64 = AtomicU64::new(0);
                    Some(file::memory_folder(NEXT.fetch_add(1, Ordering::Relaxed)))
                }
            };
            let mine = tx.clone();
            let thread = std::thread::Builder::new().name("oxide-site-data".into()).spawn(move || Service::run(dir, mine, rx));
            match thread {
                Ok(thread) => *running = Some(Running { tx, thread }),
                Err(e) => return tracing::error!(error = %e, "sites can't keep data"),
            }
        }
        if let Some(r) = &*running {
            let _ = r.tx.send(cmd);
        }
    }

    /// A document whose databases these are.
    pub(crate) fn join(
        self: &Arc<Self>,
        key: StorageKey,
        ready: impl Fn() -> bool + Send + Sync + 'static,
        send: impl Fn(u32, IdbReply) + Send + Sync + 'static,
    ) -> Member {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        Member { data: self.clone(), id, key, ready: Arc::new(ready), send: Arc::new(send), joined: AtomicBool::new(false) }
    }

    /// Deletes databases. What waits for the answer hears when their files are gone, or that
    /// nobody finds them any more and they go as soon as other windows let go of them.
    fn clear(&self, which: Which) -> Receiver<()> {
        let (done, rx) = channel();
        let nothing = match &self.folder {
            Folder::Profile(p) => !p.exists(),
            Folder::Temporary | Folder::Memory => true,
        };
        if !(nothing && self.running().is_none()) {
            self.tell(Cmd::Clear { which, done });
        }
        rx
    }

    /// Deletes everything, or what changed since then. Doesn't wait.
    pub fn clear_since(&self, since: Option<SystemTime>) {
        self.clear(which(since));
    }

    /// The same, and waits (not forever) until it is gone.
    pub fn clear_now(&self, since: Option<SystemTime>, most: Duration) {
        let _ = self.clear(which(since)).recv_timeout(most);
    }

    /// Deletes what a site keeps, and what others keep within its pages.
    pub fn clear_site(&self, site: &str) {
        self.clear(Which::Site(site.to_string()));
    }

    /// Another window has deleted something: it is looked at now.
    pub fn look(&self) {
        if self.running().is_some() {
            self.tell(Cmd::Bell);
        }
    }
}

fn which(since: Option<SystemTime>) -> Which {
    since.map_or(Which::All, |t| Which::Since(crate::profile::since_ms(Some(t)) - MARK.as_millis() as i64))
}

impl Drop for SiteData {
    fn drop(&mut self) {
        if let Some(r) = self.running().take() {
            let _ = r.tx.send(Cmd::End);
            let _ = r.thread.join();
        }
    }
}

impl Member {
    /// Takes what thread `client` of the document asks; the answers go to `send`.
    pub fn ask(&self, client: u32, ask: IdbAsk, held: Option<Ticket>) {
        if !self.joined.swap(true, Ordering::SeqCst) {
            let (ready, send) = (self.ready.clone(), self.send.clone());
            self.data.tell(Cmd::Join { id: self.id, key: self.key.clone(), ready, send });
        }
        self.data.tell(Cmd::Ask { who: (self.id, client), ask, _held: held });
    }

    /// A thread of the document has ended.
    pub fn leave(&self, client: u32) {
        if self.joined.load(Ordering::SeqCst) {
            self.data.tell(Cmd::Leave { id: self.id, client: Some(client) });
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        if self.joined.load(Ordering::SeqCst) {
            self.data.tell(Cmd::Leave { id: self.id, client: None });
        }
    }
}

struct Joined {
    key: StorageKey,
    ready: Ready,
    send: Answer,
    waiting: Arc<Waiting>,
    connections: usize,
    transactions: usize,
    /// Its document is gone; it stays for what is still being written.
    left: bool,
}

/// Bytes of a document's operations that wait, and of everybody's.
struct Waiting {
    mine: AtomicUsize,
    all: Arc<AtomicUsize>,
}

impl Waiting {
    /// Counts so many more, if there is room for them.
    fn add(&self, n: usize) -> bool {
        let mine = self.mine.load(Ordering::SeqCst).saturating_add(n);
        let all = self.all.load(Ordering::SeqCst).saturating_add(n);
        if mine > MAX_WAITING || mine > A_LITTLE && all > MAX_ALL_WAITING {
            return false;
        }
        self.mine.fetch_add(n, Ordering::SeqCst);
        self.all.fetch_add(n, Ordering::SeqCst);
        true
    }

    fn sub(&self, n: usize) {
        self.mine.fetch_sub(n, Ordering::SeqCst);
        self.all.fetch_sub(n, Ordering::SeqCst);
    }
}

/// A database that is in use here.
struct Db {
    name: Name,
    /// The top-level site it is kept within.
    site: Arc<str>,
    /// Its row in the catalogue, and the name of its file.
    id: i64,
    locks: Locks,
    schema: Schema,
    /// The file has been opened, and `schema` is what it says.
    open: bool,
    conns: Vec<Conn>,
    /// Those that aren't over, in the order they were made.
    txs: Vec<Tx>,
    /// SQLite's connections nobody uses just now.
    spare: Vec<Connection>,
    /// Requests to open or delete it. The first one is under way.
    queue: VecDeque<Want>,
    step: Step,
    /// Its data was deleted: it goes as soon as nothing runs any more.
    dead: bool,
    /// When it was last noted that it changes.
    marked: Option<Instant>,
    size: u64,
}

#[derive(Default)]
struct Locks {
    /// Held by those that are connected; alone by who changes the version.
    shared: Option<Latch>,
    alone: bool,
    gate: Option<Latch>,
}

/// A file that is locked. (`None`: what is in memory has no other window to be kept from.)
struct Latch(Option<std::fs::File>);

impl Latch {
    fn lock(&self) -> Result<(), std::fs::TryLockError> {
        self.0.as_ref().map_or(Ok(()), std::fs::File::try_lock)
    }

    fn share(&self) -> Result<(), std::fs::TryLockError> {
        self.0.as_ref().map_or(Ok(()), std::fs::File::try_lock_shared)
    }

    fn unlock(&self) {
        let _ = self.0.as_ref().map(std::fs::File::unlock);
    }
}

struct Conn {
    who: Who,
    id: u32,
    /// It takes no more transactions, and goes with its last one.
    closing: bool,
    /// The wish (by when it was made) it has been told of, and until when it may listen.
    told: Option<i64>,
    listens: Option<Instant>,
}

struct Want {
    who: Who,
    req: u32,
    /// `None`: delete it.
    open: Option<Option<u64>>,
    gone: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// The first request hasn't been looked at.
    Idle,
    /// The file is being opened.
    Opening,
    /// The request needs the database for itself.
    Alone { since: Instant, blocked: bool, asked: bool },
    /// SQLite's connections are being closed before the file is deleted.
    Closing,
    /// The upgrade is running.
    Upgrading,
}

struct Tx {
    who: Who,
    id: u32,
    /// Its number here.
    serial: u64,
    conn: u32,
    stores: Vec<u64>,
    mode: Mode,
    begun: bool,
    /// An upgrade: the page has heard that it runs.
    told: bool,
    /// An upgrade: the page has closed the new connection already.
    closing: bool,
    /// Why it ends, if it is ended from outside.
    why: Option<IdbError>,
    /// Counted among what its document has waiting.
    bytes: usize,
    /// When to try again to begin.
    again: Option<Instant>,
    shared: Arc<Shared>,
}

/// What the service and the threads that run a transaction both look at.
struct Shared {
    queue: Mutex<Queue>,
    /// The transaction is over, whatever it is doing.
    stop: Arc<AtomicBool>,
    /// Bytes it has added to the database, or to the log beside it, if that is more.
    grown: AtomicI64,
    /// How long the two were as it began.
    from: OnceLock<(u64, u64)>,
}

#[derive(Default)]
struct Queue {
    ops: VecDeque<(u32, IdbOp, usize)>,
    /// No more operations come. (`stop` says whether it is kept.)
    end: bool,
    /// A thread is at it, or it is in the pool's queue.
    busy: bool,
    conn: Option<Connection>,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Room for what is written, over all transactions that run.
#[derive(Default)]
struct Growth {
    /// By top-level site, and of all.
    added: Mutex<(HashMap<Arc<str>, Added>, Added)>,
}

#[derive(Default, Clone, Copy)]
struct Added {
    /// Bytes added by transactions that aren't over.
    running: i64,
    /// Bytes added by those that are, since the browser began.
    settled: i64,
}

impl Growth {
    fn of(&self, site: &str) -> (Added, Added) {
        let a = self.added.lock().unwrap_or_else(|e| e.into_inner());
        (a.0.get(site).copied().unwrap_or_default(), a.1)
    }

    /// In one step, so that nobody sees room in between that isn't there.
    fn add(&self, site: &Arc<str>, running: i64, settled: i64) {
        let mut a = self.added.lock().unwrap_or_else(|e| e.into_inner());
        let (sites, all) = &mut *a;
        for a in [sites.entry(site.clone()).or_default(), all] {
            a.running += running;
            a.settled += settled;
        }
    }
}

/// What a transaction that writes may add.
#[derive(Clone)]
struct Room {
    growth: Arc<Growth>,
    /// Up to where what is added may go. (It may be a while since this was found out: what
    /// others have added since counts.)
    site: i64,
    total: i64,
}

impl Room {
    fn left(&self, site: &str) -> u64 {
        let (site, all) = self.growth.of(site);
        (self.site - site.running - site.settled).min(self.total - all.running - all.settled).max(0) as u64
    }
}

fn free_on_disk(dir: &Path) -> u64 {
    if file::in_memory(dir) {
        return FREE + IN_MEMORY;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: the name ends with a zero, and the number is written to `free`.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                name.as_ptr(),
                &raw mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            return free;
        }
    }
    let _ = dir;
    u64::MAX >> 1
}

fn op_size(op: &IdbOp) -> usize {
    let range = |r: &IdbRange| [&r.lower, &r.upper].into_iter().flatten().map(|k| k.0.len()).sum::<usize>();
    let more = match op {
        IdbOp::Put { key, value, indexes, .. } => {
            value.0.len()
                + indexes.len() * 32
                + key.as_ref().map_or(0, |k| k.0.len())
                + indexes.iter().flat_map(|(_, k)| k).map(|k| k.key.0.len() + 32).sum::<usize>()
        }
        IdbOp::FillIndex { records, .. } => {
            records.iter().map(|(k, keys)| k.0.len() + 64 + keys.iter().map(|k| k.0.len() + 24).sum::<usize>()).sum()
        }
        IdbOp::CreateStore { name, key_path, .. } | IdbOp::CreateIndex { name, key_path, .. } => name.len() + key_path.len(),
        IdbOp::RenameStore { name, .. } | IdbOp::RenameIndex { name, .. } => name.len(),
        IdbOp::Delete { range: r, .. } | IdbOp::Count { range: r, .. } => range(r),
        IdbOp::Scan(s) => {
            let after = s.after.as_ref().map_or(0, |(a, b)| a.0.len() + b.0.len());
            range(&s.range) + after + s.to.as_ref().map_or(0, |(a, b)| a.0.len() + b.as_ref().map_or(0, |b| b.0.len()))
        }
        _ => 0,
    };
    more + 256
}

struct Service {
    catalogue: Catalogue,
    /// The folder goes when this ends.
    temporary: Option<std::fs::File>,
    tx: Sender<Cmd>,
    jobs: Jobs,
    members: HashMap<u64, Joined>,
    dbs: HashMap<u64, Db>,
    names: HashMap<Name, u64>,
    /// Where connections and transactions are.
    conns: HashMap<(Who, u32), u64>,
    txs: HashMap<(Who, u32), u64>,
    serial: u64,
    growth: Arc<Growth>,
    waiting: Arc<AtomicUsize>,
    /// When to look at a database again.
    timers: Vec<(Instant, u64)>,
    /// When to go on with transactions whose page had no room for answers.
    later: Vec<(Instant, u64, u64)>,
    /// Files (by their database's row) that are being closed.
    closing: Vec<i64>,
    /// When to try again to delete what other windows had open.
    sweep: Option<(Instant, u32)>,
    /// Who waits for something to be gone: until none of these are left.
    clearing: Vec<(HashSet<i64>, Sender<()>)>,
    me: i64,
    lasts: bool,
}

/// Makes a folder for databases that end with the browser, and deletes those of browsers that
/// ended otherwise.
fn temporary_folder() -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let all = std::env::temp_dir().join("Oxide Site Data");
    std::fs::create_dir_all(&all)?;
    for old in std::fs::read_dir(&all)?.flatten() {
        // (One that was just made has no such file yet, or hasn't locked it.)
        let age = old.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_none_or(|t| t < Duration::from_secs(60)) {
            continue;
        }
        let alive = std::fs::OpenOptions::new().read(true).write(true).open(old.path().join("alive"));
        match alive {
            Ok(f) if f.try_lock().is_ok() => drop(f),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => continue,
        }
        let _ = std::fs::remove_dir_all(old.path());
    }
    let dir = all.join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir)?;
    let alive = std::fs::File::create(dir.join("alive"))?;
    alive.try_lock().map_err(std::io::Error::from)?;
    Ok((dir, alive))
}

impl Service {
    fn run(dir: Option<PathBuf>, tx: Sender<Cmd>, rx: Receiver<Cmd>) {
        static PEERS: AtomicI64 = AtomicI64::new(0);
        let mut private = false;
        let kept = dir.and_then(|d| {
            let failed = |e: &dyn std::fmt::Display| tracing::warn!(dir = %d.display(), error = %e, "what sites keep won't last");
            let made = Catalogue::open(&d).map_err(|e| failed(&e)).ok();
            // (What is private doesn't go to a folder instead.)
            private = file::in_memory(&d);
            made
        });
        let (catalogue, temporary) = match kept {
            Some(c) => (c, None),
            None if private => return nothing_works("there is no memory for it", &rx),
            None => {
                let made = temporary_folder()
                    .map_err(|e| e.to_string())
                    .and_then(|(dir, alive)| Catalogue::open(&dir).map(|c| (c, Some(alive))).map_err(|e| e.to_string()));
                match made {
                    Ok(m) => m,
                    Err(e) => return nothing_works(&e, &rx),
                }
            }
        };
        let (mut pool, jobs) = Pool::new();
        let me = i64::from(std::process::id()) << 20 | (PEERS.fetch_add(1, Ordering::Relaxed) & 0xf_ffff);
        let lasts = temporary.is_none() && !private;
        let over = Arc::new(AtomicBool::new(false));
        if lasts {
            let (dir, tx, over) = (catalogue.dir.clone(), tx.clone(), over.clone());
            if let Some(bell) = Bell::new(&dir, me) {
                let _ = std::thread::Builder::new().name("oxide-site-data-bell".into()).spawn(move || {
                    while bell.wait(Duration::from_secs(3600)) && !over.load(Ordering::SeqCst) {
                        let _ = tx.send(Cmd::Bell);
                    }
                });
            }
            // (Who finds no bell takes it off the list again.)
            let _ = catalogue.arrive(me);
        }
        let mut s = Self {
            catalogue,
            temporary,
            tx,
            jobs,
            members: HashMap::new(),
            dbs: HashMap::new(),
            names: HashMap::new(),
            conns: HashMap::new(),
            txs: HashMap::new(),
            serial: 0,
            growth: Arc::default(),
            waiting: Arc::default(),
            timers: Vec::new(),
            later: Vec::new(),
            closing: Vec::new(),
            sweep: Some((Instant::now() + Duration::from_secs(1), 3)),
            clearing: Vec::new(),
            me,
            lasts,
        };
        s.serve(&rx);
        over.store(true, Ordering::SeqCst);
        if s.lasts {
            s.catalogue.leave(me);
            nudge::wake(&s.catalogue.dir, me);
        }
        for tx in s.dbs.values().flat_map(|d| &d.txs) {
            tx.shared.stop.store(true, Ordering::SeqCst);
        }
        // What runs ends, and nobody hears of it. (Commits that have begun are done.)
        let dir = s.temporary.take().map(|alive| (s.catalogue.dir.clone(), alive));
        let memory = private.then(|| s.catalogue.dir.clone());
        drop(s);
        drop(rx);
        pool.end();
        if let Some(dir) = memory {
            file::forget_memory(&dir);
        }
        if let Some((dir, alive)) = dir {
            drop(alive);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    fn serve(&mut self, rx: &Receiver<Cmd>) {
        loop {
            let next = self.timers.iter().map(|t| t.0).chain(self.later.iter().map(|t| t.0)).chain(self.sweep.map(|s| s.0)).min();
            let cmd = match next {
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            };
            match cmd {
                Ok(Cmd::End) | Err(RecvTimeoutError::Disconnected) => return self.end(rx),
                Ok(cmd) => self.take(cmd),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.due(Instant::now());
        }
    }

    /// Does what was put off until now.
    fn due(&mut self, now: Instant) {
        let due: HashSet<u64> = self.timers.iter().filter(|t| t.0 <= now).map(|t| t.1).collect();
        self.timers.retain(|t| t.0 > now);
        for db in due {
            self.go_on(db);
        }
        for (_, db, tx) in self.later.extract_if(.., |t| t.0 <= now).collect::<Vec<_>>() {
            if let Some(t) = self.dbs.get(&db).and_then(|d| d.txs.iter().find(|t| t.serial == tx)) {
                self.go(db, t);
            }
        }
        if let Some((_, left)) = self.sweep.take_if(|s| s.0 <= now) {
            self.sweep(left);
        }
    }

    /// The browser ends: what pages have committed is still written, if that takes no time.
    fn end(&mut self, rx: &Receiver<Cmd>) {
        for id in self.members.keys().copied().collect::<Vec<_>>() {
            self.leave(id, None);
        }
        let until = Instant::now() + Duration::from_secs(3);
        while !(self.txs.is_empty() && self.clearing.is_empty()) {
            let cmd = rx.recv_timeout(until.saturating_duration_since(Instant::now()).min(AGAIN));
            self.due(Instant::now());
            match cmd {
                Ok(cmd) => self.take(cmd),
                Err(_) if Instant::now() < until => {
                    for db in self.dbs.keys().copied().collect::<Vec<_>>() {
                        self.go_on(db);
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn reply(&self, who: Who, reply: IdbReply) {
        if let Some(m) = self.members.get(&who.0) {
            (m.send)(who.1, reply);
        }
    }

    fn take(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Join { id, key, ready, send } => {
                let waiting = Arc::new(Waiting { mine: AtomicUsize::new(0), all: self.waiting.clone() });
                self.members.insert(id, Joined { key, ready, send, waiting, connections: 0, transactions: 0, left: false });
            }
            Cmd::Leave { id, client } => self.leave(id, client),
            Cmd::Ask { who, ask, .. } => self.ask(who, ask),
            Cmd::Clear { which, done } => self.clear(&which, done),
            Cmd::Bell => self.listen(),
            Cmd::File { db, conn } => self.opened(db, conn),
            Cmd::Busy { db, tx, conn } => {
                let Some(d) = self.dbs.get_mut(&db) else { return };
                d.spare.extend(conn);
                if let Some(at) = d.txs.iter().position(|t| t.serial == tx) {
                    let t = &mut d.txs[at];
                    if t.shared.stop.load(Ordering::SeqCst) {
                        return self.never(db, at, IdbError::new("AbortError", "The transaction was aborted."));
                    }
                    t.begun = false;
                    t.again = Some(Instant::now() + AGAIN);
                    self.timers.push((Instant::now() + AGAIN, db));
                }
                self.go_on(db);
            }
            Cmd::Begun { db, tx } => {
                let Some(d) = self.dbs.get_mut(&db) else { return };
                if let (Some(t), Some(want)) = (d.txs.iter_mut().find(|t| t.serial == tx), d.queue.front())
                    && let Mode::Upgrade(to) = t.mode
                    && !want.gone
                {
                    t.told = true;
                    let (d, want) = (&self.dbs[&db], &self.dbs[&db].queue[0]);
                    self.reply(want.who, IdbReply::Upgrade { req: want.req, schema: d.schema.clone(), to });
                }
            }
            Cmd::Later { db, tx } => self.later.push((Instant::now() + AGAIN, db, tx)),
            Cmd::Shut { id } => {
                if let Some(at) = self.closing.iter().position(|c| *c == id) {
                    self.closing.swap_remove(at);
                }
                if self.clearing.iter().any(|c| c.0.contains(&id)) {
                    self.sweep(10);
                    self.cleared(id);
                }
            }
            Cmd::Over { db, tx, conn, error, schema, size } => self.over(db, tx, conn, error, schema, size),
            Cmd::Closed { db } => {
                let Some(d) = self.dbs.get_mut(&db) else { return };
                if d.dead {
                    self.delete(db);
                } else if d.step == Step::Closing {
                    self.deleted(db);
                }
            }
            Cmd::End => {}
        }
    }

    // -----------------------------------------------------------------------------------
    // What pages ask

    fn ask(&mut self, who: Who, ask: IdbAsk) {
        let Some(m) = self.members.get(&who.0) else { return };
        let failed = |e: rusqlite::Error| {
            tracing::warn!(error = %e, "the list of sites' databases failed");
            IdbError::new("UnknownError", "The databases could not be read.")
        };
        match ask {
            IdbAsk::Open { req, name, .. } | IdbAsk::Delete { req, name } if name.len() > MAX_NAME => {
                self.reply(who, IdbReply::Failed { req, error: IdbError::new("UnknownError", "The name is too long.") });
            }
            IdbAsk::Open { req, kind, name, version } => {
                let key = m.key.clone();
                self.want(Name { key, kind, name }, Want { who, req, open: Some(version), gone: false });
            }
            IdbAsk::Delete { req, name } => {
                let name = Name { key: m.key.clone(), kind: IdbKind::Database, name };
                self.want(name, Want { who, req, open: None, gone: false });
            }
            IdbAsk::List { req } => {
                let all = self.catalogue.list(&m.key).map_err(failed);
                self.reply(who, all.map_or_else(|error| IdbReply::Failed { req, error }, |all| IdbReply::Listed { req, all }));
            }
            IdbAsk::Estimate { req } => {
                let usage = self.catalogue.used_by(&m.key).unwrap_or(0);
                self.reply(who, IdbReply::Estimated { req, usage, quota: SITE });
            }
            IdbAsk::Close { conn } => {
                // (While its upgrade runs it isn't one yet.)
                if let Some(d) = self.txs.get(&(who, conn)).and_then(|db| self.dbs.get_mut(db))
                    && let Some(t) = d.txs.iter_mut().find(|t| t.who == who && t.id == conn && matches!(t.mode, Mode::Upgrade(_)))
                {
                    t.closing = true;
                }
                let Some(&db) = self.conns.get(&(who, conn)) else { return };
                if let Some(c) = self.dbs.get_mut(&db).and_then(|d| d.conns.iter_mut().find(|c| c.who == who && c.id == conn)) {
                    c.closing = true;
                }
                self.go_on(db);
            }
            IdbAsk::Heard { conn } => {
                let Some(&db) = self.conns.get(&(who, conn)) else { return };
                if let Some(c) = self.dbs.get_mut(&db).and_then(|d| d.conns.iter_mut().find(|c| c.who == who && c.id == conn)) {
                    c.listens = None;
                }
                self.go_on(db);
            }
            IdbAsk::Begin { conn, tx, stores, write, strict } => self.begin(who, conn, tx, stores, write, strict),
            IdbAsk::Do { tx, req, op } => self.operate(who, tx, req, op),
            IdbAsk::Commit { tx } => self.finish(who, tx, None),
            IdbAsk::Abort { tx } => self.finish(who, tx, Some(IdbError::new("AbortError", "The transaction was aborted."))),
        }
    }

    fn want(&mut self, name: Name, want: Want) {
        let (who, req) = (want.who, want.req);
        let refuse = |s: &Self, name: &str, why: &str| s.reply(who, IdbReply::Failed { req, error: IdbError::new(name, why) });
        if want.open.is_some_and(|v| v.is_some_and(|v| v == 0 || v > 1 << 53)) {
            return refuse(self, "VersionError", "There is no such version.");
        }
        let taken = self.conns.contains_key(&(who, req)) || self.txs.contains_key(&(who, req));
        let Some(m) = self.members.get_mut(&who.0) else { return };
        if taken || m.connections >= MAX_CONNECTIONS {
            return refuse(self, "UnknownError", "The page has too many databases open.");
        }
        m.connections += 1;
        if let Some(&db) = self.names.get(&name) {
            if let Some(d) = self.dbs.get_mut(&db) {
                d.queue.push_back(want);
            }
            return self.go_on(db);
        }
        let found = if want.open.is_some() { self.catalogue.find_or_add(&name, MAX_DATABASES) } else { self.catalogue.find(&name) };
        let id = match found {
            Ok(Some(id)) => id,
            Ok(None) => {
                self.lost(who.0);
                return match want.open {
                    None => self.reply(who, IdbReply::Deleted { req, old: 0 }),
                    Some(_) => refuse(self, "QuotaExceededError", "The site has too many databases."),
                };
            }
            Err(e) => {
                tracing::warn!(error = %e, "the list of sites' databases failed");
                self.lost(who.0);
                return refuse(self, "UnknownError", "The database could not be opened.");
            }
        };
        self.serial += 1;
        let db = self.serial;
        let new = Db {
            name: name.clone(),
            site: name.key.partition.as_str().into(),
            id,
            locks: Locks::default(),
            schema: Schema::default(),
            open: false,
            conns: Vec::new(),
            txs: Vec::new(),
            spare: Vec::new(),
            queue: VecDeque::from([want]),
            step: Step::Idle,
            dead: false,
            marked: None,
            size: 0,
        };
        self.dbs.insert(db, new);
        self.names.insert(name, db);
        self.go_on(db);
    }

    /// A request to connect, or a connection, of this document is no more.
    fn lost(&mut self, member: u64) {
        if let Some(m) = self.members.get_mut(&member) {
            m.connections = m.connections.saturating_sub(1);
        }
    }

    fn begin(&mut self, who: Who, conn: u32, tx: u32, mut stores: Vec<u64>, write: bool, strict: bool) {
        stores.sort_unstable();
        stores.dedup();
        let refuse = |s: &Self| {
            s.reply(
                who,
                IdbReply::Ended { tx, error: Some(IdbError::new("AbortError", "The connection is closed, or has too much to do.")) },
            );
        };
        if self.txs.contains_key(&(who, tx)) || self.conns.contains_key(&(who, tx)) {
            return;
        }
        let Some(&db) = self.conns.get(&(who, conn)) else { return refuse(self) };
        let (Some(d), Some(m)) = (self.dbs.get_mut(&db), self.members.get_mut(&who.0)) else { return refuse(self) };
        let open = d.conns.iter().any(|c| c.who == who && c.id == conn && !c.closing);
        let there: HashSet<u64> = d.schema.stores.iter().map(|s| s.id).collect();
        let known = !stores.is_empty() && stores.iter().all(|s| there.contains(s));
        if d.dead || !open || !known || m.transactions >= MAX_TRANSACTIONS || !m.waiting.add(stores.len() * 8) {
            return refuse(self);
        }
        m.transactions += 1;
        self.serial += 1;
        let mode = if write { Mode::Write { strict } } else { Mode::Read };
        d.txs.push(Tx::new(who, tx, self.serial, conn, stores, mode));
        self.txs.insert((who, tx), db);
        self.go_on(db);
    }

    fn operate(&mut self, who: Who, tx: u32, req: u32, op: IdbOp) {
        let Some(&db) = self.txs.get(&(who, tx)) else { return };
        let (Some(d), Some(m)) = (self.dbs.get(&db), self.members.get(&who.0)) else { return };
        let Some(t) = d.txs.iter().find(|t| t.who == who && t.id == tx) else { return };
        let upgrade = matches!(t.mode, Mode::Upgrade(_));
        let names = match &op {
            IdbOp::CreateStore { name, key_path, .. } | IdbOp::CreateIndex { name, key_path, .. } => name.len().max(key_path.len()),
            IdbOp::RenameStore { name, .. } | IdbOp::RenameIndex { name, .. } => name.len(),
            _ => 0,
        };
        if names > MAX_NAME || !file::check(&op, t.mode != Mode::Read, upgrade, |s| upgrade || t.stores.contains(&s)) {
            return self.finish(who, tx, Some(IdbError::new("DataError", "The request makes no sense.")));
        }
        let size = op_size(&op);
        let mut q = t.shared.queue();
        if q.end {
            return;
        }
        if !m.waiting.add(size) {
            drop(q);
            return self.finish(who, tx, Some(IdbError::new("QuotaExceededError", "The page writes more than can wait.")));
        }
        q.ops.push_back((req, op, size));
        if q.conn.is_some() && !q.busy {
            q.busy = true;
            drop(q);
            self.go(db, t);
        }
    }

    /// Hands a transaction to the threads.
    fn go(&self, db: u64, t: &Tx) {
        let Some((site, run)) = self.run_of(db, t) else { return };
        self.jobs.run(site, move || run.go_on());
    }

    fn run_of(&self, db: u64, t: &Tx) -> Option<(Arc<str>, Run)> {
        let (m, d) = (self.members.get(&t.who.0)?, self.dbs.get(&db)?);
        let run = Run {
            db,
            serial: t.serial,
            who: t.who,
            tx: t.id,
            mode: t.mode,
            shared: t.shared.clone(),
            ready: m.ready.clone(),
            send: m.send.clone(),
            waiting: m.waiting.clone(),
            back: self.tx.clone(),
            jobs: self.jobs.clone(),
            site: d.site.clone(),
            room: (t.mode != Mode::Read).then(|| self.room(&d.site)),
        };
        Some((d.site.clone(), run))
    }

    fn room(&self, site: &str) -> Room {
        let (here, all) = self.catalogue.used(site).unwrap_or((SITE, TOTAL));
        let free = free_on_disk(&self.catalogue.dir).saturating_sub(FREE);
        let (added, all_added) = self.growth.of(site);
        // (What transactions have added so far is off the disk already.)
        let total = TOTAL.saturating_sub(all).min(free.saturating_add(all_added.running.max(0) as u64));
        Room {
            growth: self.growth.clone(),
            site: SITE.saturating_sub(here) as i64 + added.settled,
            total: total.min(i64::MAX as u64 >> 1) as i64 + all_added.settled,
        }
    }

    /// A transaction has all it will do (`None`), or ends with what it did undone.
    fn finish(&mut self, who: Who, tx: u32, error: Option<IdbError>) {
        let Some(&db) = self.txs.get(&(who, tx)) else { return };
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let Some(at) = d.txs.iter().position(|t| t.who == who && t.id == tx) else { return };
        let t = &mut d.txs[at];
        if let Some(e) = error {
            t.shared.stop.store(true, Ordering::SeqCst);
            t.shared.queue().end = true;
            if !t.begun {
                return self.never(db, at, e);
            }
            t.why.get_or_insert(e);
        }
        let mut q = t.shared.queue();
        q.end = true;
        if q.conn.is_some() && !q.busy {
            q.busy = true;
            drop(q);
            let t = &self.dbs[&db].txs[at];
            self.go(db, t);
        }
    }

    /// Ends a transaction that hasn't begun.
    fn never(&mut self, db: u64, at: usize, error: IdbError) {
        let Some(d) = self.dbs.get(&db) else { return };
        let t = &d.txs[at];
        match t.mode {
            // (The request to open it ends as well.)
            Mode::Upgrade(_) => self.over(db, t.serial, None, Some(error), None, d.size),
            _ => self.gone(db, at, Some(error), None),
        }
    }

    /// Takes a transaction that is over off the list.
    /// `opened`: what an upgrade has made, for the page that asked for it.
    fn gone(&mut self, db: u64, at: usize, error: Option<IdbError>, opened: Option<Schema>) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let t = d.txs.remove(at);
        self.txs.remove(&(t.who, t.id));
        let left = t.bytes + t.shared.queue().ops.drain(..).map(|o| o.2).sum::<usize>();
        if let Some(m) = self.members.get_mut(&t.who.0) {
            m.waiting.sub(left);
            m.transactions = m.transactions.saturating_sub(1);
        }
        if self.members.get(&t.who.0).is_some_and(|m| m.left && m.transactions == 0) {
            self.members.remove(&t.who.0);
        }
        match error {
            // The page has heard of no transaction yet, only its request to open waits.
            Some(error) if matches!(t.mode, Mode::Upgrade(_)) && !t.told => {
                self.reply(t.who, IdbReply::Failed { req: t.id, error });
            }
            error => self.reply(t.who, IdbReply::Ended { tx: t.id, error }),
        }
        // (Before others want something of the new connection.)
        if let Some(schema) = opened {
            self.reply(t.who, IdbReply::Opened { req: t.id, schema });
        }
        self.go_on(db);
    }

    fn over(&mut self, db: u64, serial: u64, conn: Option<Connection>, error: Option<IdbError>, schema: Option<Schema>, size: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        if d.spare.len() < 4 {
            d.spare.extend(conn);
        }
        let Some(at) = d.txs.iter().position(|t| t.serial == serial) else { return };
        let dead = d.dead.then(|| IdbError::new("AbortError", "What the site keeps was deleted."));
        let t = &mut d.txs[at];
        // (What the page is told is why it was ended, not that it was.)
        let error = error.map(|e| t.why.take().unwrap_or(e)).or(dead);
        let (mode, who, id, closing) = (t.mode, t.who, t.id, t.closing);
        let grown = t.shared.grown.load(Ordering::SeqCst);
        let upgraded = matches!(mode, Mode::Upgrade(_));
        if let Some(s) = schema {
            d.schema = s;
        }
        // (What was undone may have made the log longer. 0: nobody knows.)
        let size = if size == 0 { d.size } else { size };
        if mode != Mode::Read {
            self.growth.add(&d.site, -grown, size as i64 - d.size as i64);
            if d.size != size || upgraded && error.is_none() {
                d.size = size;
                let _ = self.catalogue.is_now(d.id, d.schema.version, size);
            }
        }
        // (It may have taken a while since it began.)
        if mode != Mode::Read && error.is_none() && d.marked.is_none_or(|m| m.elapsed() > MARK / 2) {
            d.marked = Some(Instant::now());
            let _ = self.catalogue.changes(d.id);
        }
        if upgraded {
            let want = d.queue.pop_front();
            d.step = Step::Idle;
            if d.dead {
                // (Whatever it was, there is nothing left of it.)
                self.lost(who.0);
            } else if error.is_none() && want.is_some_and(|w| !w.gone) {
                d.conns.push(Conn { who, id, closing, told: None, listens: None });
                self.conns.insert((who, id), db);
                d.locks.share();
            } else {
                self.lost(who.0);
                let d = self.dbs.get_mut(&db).expect("it is there");
                if d.schema.version == 0 {
                    // It never was one.
                    d.step = Step::Closing;
                    d.queue.push_front(Want { who: (0, 0), req: 0, open: None, gone: true });
                    self.close_files(db);
                } else {
                    d.locks.share();
                }
            }
            let schema = error.is_none().then(|| self.dbs[&db].schema.clone());
            return self.gone(db, at, error, schema);
        }
        self.gone(db, at, error, None);
    }

    fn leave(&mut self, id: u64, client: Option<u32>) {
        let mine = |w: Who| w.0 == id && client.is_none_or(|c| c == w.1);
        let mut touched = Vec::new();
        for (&n, d) in &mut self.dbs {
            let mut any = false;
            for c in d.conns.iter_mut().filter(|c| mine(c.who)) {
                (c.closing, any) = (true, true);
            }
            for w in d.queue.iter_mut().filter(|w| mine(w.who)) {
                (w.gone, any) = (true, true);
            }
            for t in d.txs.iter().filter(|t| mine(t.who)) {
                any = true;
                // (What was committed and only waits is still done.)
                let mut q = t.shared.queue();
                if !q.end {
                    q.end = true;
                    t.shared.stop.store(true, Ordering::SeqCst);
                }
            }
            if any {
                touched.push(n);
            }
        }
        let ended: Vec<(Who, u32)> = self.txs.keys().filter(|(w, _)| mine(*w)).copied().collect();
        for (who, tx) in ended {
            // (Gives those a push that nobody is at.)
            let stopped = self
                .txs
                .get(&(who, tx))
                .and_then(|db| self.dbs.get(db))
                .is_some_and(|d| d.txs.iter().any(|t| t.who == who && t.id == tx && t.shared.stop.load(Ordering::SeqCst)));
            self.finish(who, tx, stopped.then(|| IdbError::new("AbortError", "The page is gone.")));
        }
        if client.is_none() {
            // Nobody hears the answers to what still runs.
            if let Some(m) = self.members.get_mut(&id) {
                m.send = Arc::new(|_, _| {});
                m.ready = Arc::new(|| true);
                m.left = true;
            }
        }
        for db in touched {
            self.go_on(db);
        }
        if client.is_none() {
            self.members.retain(|&m, j| m != id || j.transactions > 0);
        }
    }

    // -----------------------------------------------------------------------------------
    // Going on

    /// Does what can be done next with a database. (May be called at any time.)
    fn go_on(&mut self, db: u64) {
        self.drop_closed(db);
        self.start_transactions(db);
        while self.next_step(db) {}
    }

    /// Connections that are closed go once their transactions are over.
    fn drop_closed(&mut self, db: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let mut gone = Vec::new();
        let txs = &d.txs;
        d.conns.retain(|c| {
            let stays = !c.closing || txs.iter().any(|t| t.who == c.who && t.conn == c.id);
            if !stays {
                gone.push((c.who, c.id));
            }
            stays
        });
        for g in gone {
            self.conns.remove(&g);
            self.lost(g.0.0);
        }
    }

    fn start_transactions(&mut self, db: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let now = Instant::now();
        let mut start = Vec::new();
        // (SQLite keeps no old state for those that read in memory: who writes is alone.)
        let one_state = file::in_memory(&self.catalogue.dir);
        let (mut reads, mut writes, mut writing, mut readers) = (HashSet::<u64>::new(), HashSet::<u64>::new(), false, 0);
        let mut waiting = 0;
        for (n, t) in d.txs.iter().enumerate() {
            let write = t.mode != Mode::Read;
            if t.begun {
                readers += usize::from(!write);
            } else {
                waiting += 1;
                // (With so many before them, they needn't be looked at yet.)
                if waiting > 256 {
                    break;
                }
                let free = t.stores.iter().all(|s| !writes.contains(s) && !(write && reads.contains(s)));
                let turn = if write { !writing } else { readers < READERS } && !(one_state && (writing || write && n > 0));
                if free && turn && t.again.is_none_or(|a| a <= now) && !d.dead {
                    readers += usize::from(!write);
                    start.push(n);
                }
            }
            writing |= write;
            if write { writes.extend(&t.stores) } else { reads.extend(&t.stores) }
        }
        for n in start {
            self.start(db, n);
        }
    }

    fn start(&mut self, db: u64, n: usize) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let t = &mut d.txs[n];
        t.begun = true;
        t.again = None;
        let mode = t.mode;
        if mode != Mode::Read && d.marked.is_none_or(|m| m.elapsed() > MARK / 2) {
            d.marked = Some(Instant::now());
            let _ = self.catalogue.changes(d.id);
        }
        let conn = d.spare.pop();
        let path = self.catalogue.path(d.id, "db");
        if mode != Mode::Read {
            self.make_room(db);
        }
        let Some(d) = self.dbs.get(&db) else { return };
        let Some((site, run)) = self.run_of(db, &d.txs[n]) else { return };
        self.jobs.run(site, move || run.begin(conn, &path));
    }

    /// Deletes what sites kept that weren't used for the longest time, if all of them
    /// together take nearly as much as they may.
    fn make_room(&mut self, db: u64) {
        let Some(d) = self.dbs.get(&db) else { return };
        let mine = d.name.key.partition.clone();
        let Ok(mut total) = self.catalogue.kept() else { return };
        let most = TOTAL - SITE;
        if total <= most {
            return;
        }
        let in_use: HashSet<&str> = self.dbs.values().map(|d| &d.name.key.partition[..]).collect();
        let old = self.catalogue.oldest_sites().unwrap_or_default();
        let old: Vec<(String, u64)> = old.into_iter().filter(|(p, _)| *p != mine && !in_use.contains(&p[..])).collect();
        for (site, size) in old {
            if total <= most {
                break;
            }
            tracing::info!(site, size, "what a site kept makes room for others");
            total = total.saturating_sub(size);
            // (Only what it has as a top-level site; another window may have it open, and
            // loses it then.)
            let _ = self.catalogue.doom_partition(&site);
        }
        self.catalogue.wake_peers(self.me);
        self.sweep = Some((Instant::now(), 3));
    }

    fn sql_failed(e: &dyn std::fmt::Display) -> IdbError {
        tracing::warn!(error = %e, "a site's database failed");
        IdbError::new("UnknownError", "The database could not be opened.")
    }

    /// Goes on with the first request to open or delete a database. True if there may be
    /// more to do at once.
    fn next_step(&mut self, db: u64) -> bool {
        let Some(d) = self.dbs.get_mut(&db) else { return false };
        if d.dead {
            if d.txs.is_empty() && d.step != Step::Closing && d.step != Step::Opening {
                d.step = Step::Closing;
                self.close_files(db);
            }
            return false;
        }
        let Some(want) = d.queue.front() else {
            if d.step == Step::Idle && d.conns.is_empty() && d.txs.is_empty() {
                // Nobody needs it now.
                let mut d = self.dbs.remove(&db).expect("it is there");
                self.names.remove(&d.name);
                let (spare, locks) = (std::mem::take(&mut d.spare), std::mem::take(&mut d.locks));
                // (Closing the last connection tidies the file up, which can take a while.)
                self.closing.push(d.id);
                let (id, back) = (d.id, self.tx.clone());
                self.jobs.run(d.site.clone(), move || {
                    drop(spare);
                    drop(locks);
                    let _ = back.send(Cmd::Shut { id });
                });
            }
            return false;
        };
        let (who, req, open) = (want.who, want.req, want.open);
        match d.step {
            Step::Opening | Step::Upgrading | Step::Closing => false,
            Step::Idle if want.gone => {
                d.queue.pop_front();
                d.locks.gate = None;
                self.lost(who.0);
                true
            }
            Step::Idle if !d.open => {
                let (lock, gate) = (self.catalogue.path(d.id, "lock"), self.catalogue.path(d.id, "gate"));
                match d.locks.enter(&lock, &gate) {
                    Ok(true) => {
                        d.step = Step::Opening;
                        // (Another window may have deleted it, before its files were locked.)
                        let is_there = self.catalogue.find(&d.name).ok().flatten() == Some(d.id);
                        if !is_there {
                            return self.start_over(db);
                        }
                        let (path, back) = (self.catalogue.path(d.id, "db"), self.tx.clone());
                        self.jobs.run(d.site.clone(), move || {
                            let _ = back.send(Cmd::File { db, conn: open_file(&path) });
                        });
                        false
                    }
                    Ok(false) => {
                        self.timers.push((Instant::now() + AGAIN, db));
                        false
                    }
                    Err(e) => {
                        let error = Self::sql_failed(&e);
                        self.refused(db, error)
                    }
                }
            }
            Step::Idle => {
                let old = d.schema.version;
                match open {
                    Some(v) => {
                        let new = v.unwrap_or(old.max(1));
                        if new < old {
                            let why = format!("The database has version {old}, which is newer than {new}.");
                            return self.refused(db, IdbError::new("VersionError", why));
                        }
                        if self.conns.contains_key(&(who, req)) || self.txs.contains_key(&(who, req)) {
                            return self.refused(db, IdbError::new("UnknownError", "The page mixes up its requests."));
                        }
                        if new == old {
                            // (Another window may wait for this one to let go of the
                            // database: whoever comes now has its turn afterwards.)
                            let gate = self.catalogue.path(d.id, "gate");
                            if d.locks.gate.is_none() && !d.locks.take_gate(&gate).unwrap_or(true) {
                                if d.conns.is_empty() && d.txs.is_empty() {
                                    d.let_go();
                                }
                                self.timers.push((Instant::now() + AGAIN, db));
                                return false;
                            }
                            d.queue.pop_front();
                            d.locks.gate = None;
                            d.conns.push(Conn { who, id: req, closing: false, told: None, listens: None });
                            self.conns.insert((who, req), db);
                            let schema = d.schema.clone();
                            self.reply(who, IdbReply::Opened { req, schema });
                            return true;
                        }
                        self.alone(db);
                    }
                    None => self.alone(db),
                }
                true
            }
            Step::Alone { .. } => self.wait_alone(db),
        }
    }

    /// The first request can't be done.
    fn refused(&mut self, db: u64, error: IdbError) -> bool {
        let Some(d) = self.dbs.get_mut(&db) else { return false };
        d.step = Step::Idle;
        d.locks.share();
        if let Some(w) = d.queue.pop_front() {
            self.lost(w.who.0);
            self.reply(w.who, IdbReply::Failed { req: w.req, error });
        }
        true
    }

    /// The database went before it was ours: its requests go to one that is there.
    fn start_over(&mut self, db: u64) -> bool {
        let Some(mut d) = self.dbs.remove(&db) else { return false };
        self.names.remove(&d.name);
        d.locks = Locks::default();
        for e in ["lock", "gate"] {
            let _ = file::remove(&self.catalogue.path(d.id, e));
        }
        for w in std::mem::take(&mut d.queue) {
            self.lost(w.who.0);
            if !w.gone {
                self.want(d.name.clone(), w);
            }
        }
        false
    }

    fn opened(&mut self, db: u64, conn: Result<(Connection, Schema), IdbError>) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        d.step = Step::Idle;
        match conn {
            Ok((conn, schema)) => {
                d.size = file::size(&conn);
                d.spare.push(conn);
                d.schema = schema;
                d.open = true;
            }
            Err(e) if !d.dead => {
                self.refused(db, e);
            }
            Err(_) => {}
        }
        self.go_on(db);
    }

    /// The first request needs the database for itself: others hear about it.
    fn alone(&mut self, db: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        d.step = Step::Alone { since: Instant::now(), blocked: false, asked: false };
        let (old, new) = (d.schema.version, new_version(d));
        self.serial += 1;
        self.tell_connected(db, old, new, -(self.serial as i64));
    }

    /// Tells those that are connected that someone wants another version.
    fn tell_connected(&mut self, db: u64, old: u64, new: Option<u64>, wish: i64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let mut tell = Vec::new();
        for c in d.conns.iter_mut().filter(|c| !c.closing && c.told != Some(wish)) {
            c.told = Some(wish);
            c.listens = Some(Instant::now() + HEARING);
            tell.push((c.who, c.id));
        }
        if !tell.is_empty() {
            self.timers.push((Instant::now() + HEARING, db));
        }
        for (who, conn) in tell {
            self.reply(who, IdbReply::VersionChange { conn, old, new });
        }
    }

    fn wait_alone(&mut self, db: u64) -> bool {
        let Some(d) = self.dbs.get_mut(&db) else { return false };
        let Step::Alone { since, blocked, asked } = d.step else { return false };
        let Some(want) = d.queue.front() else { return false };
        let (who, req, gone) = (want.who, want.req, want.gone);
        let now = Instant::now();
        if gone {
            d.step = Step::Idle;
            d.locks.share();
            let id = d.id;
            if asked {
                let _ = self.catalogue.asked(id);
            }
            return true;
        }
        let (old, new) = (d.schema.version, new_version(d));
        let gate = self.catalogue.path(d.id, "gate");
        let has_gate = d.locks.gate.is_some() || d.locks.take_gate(&gate).unwrap_or(false);
        let mut wait = AGAIN;
        if d.conns.is_empty() {
            if !has_gate {
                // Whoever has it may be waiting for this one to let go.
                d.let_go();
                self.timers.push((now + AGAIN, db));
                return false;
            }
            if d.txs.is_empty() && d.locks.be_alone() {
                let id = d.id;
                if asked {
                    let _ = self.catalogue.asked(id);
                }
                return self.is_alone(db, who, req);
            }
            let others = !d.locks.alone;
            if others && !asked {
                let id = d.id;
                d.step = Step::Alone { since: now, blocked, asked: true };
                let _ = self.catalogue.ask(id, old, new);
                self.catalogue.wake_peers(self.me);
            } else if others && !blocked && now >= since + PATIENCE {
                d.step = Step::Alone { since, blocked: true, asked };
                self.reply(who, IdbReply::Blocked { req, old, new });
            }
        } else {
            // Once they have all heard and are still there, the page hears that.
            let listening = d.conns.iter().any(|c| c.listens.is_some_and(|t| t > now) && !c.closing);
            if !listening && !blocked && d.conns.iter().any(|c| !c.closing) {
                d.step = Step::Alone { since, blocked: true, asked };
                self.reply(who, IdbReply::Blocked { req, old, new });
            }
            // (They say so when they close. Only the gate may be had at any time.)
            wait = if has_gate { Duration::from_secs(1) } else { Duration::from_millis(100) };
        }
        self.timers.retain(|t| t.1 != db);
        self.timers.push((now + wait, db));
        false
    }

    /// Nobody else has the database: the first request is done.
    fn is_alone(&mut self, db: u64, who: Who, req: u32) -> bool {
        let Some(d) = self.dbs.get_mut(&db) else { return false };
        let Some(to) = new_version(d) else {
            d.step = Step::Closing;
            self.close_files(db);
            return false;
        };
        if self.txs.contains_key(&(who, req)) || self.conns.contains_key(&(who, req)) {
            return self.refused(db, IdbError::new("UnknownError", "The page mixes up its transactions."));
        }
        d.step = Step::Upgrading;
        self.serial += 1;
        d.txs.push(Tx::new(who, req, self.serial, req, Vec::new(), Mode::Upgrade(to)));
        if let Some(m) = self.members.get_mut(&who.0) {
            m.transactions += 1;
        }
        self.txs.insert((who, req), db);
        self.start_transactions(db);
        false
    }

    /// Closes SQLite's connections, on another thread; [`Cmd::Closed`] follows.
    fn close_files(&mut self, db: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let (spare, back) = (std::mem::take(&mut d.spare), self.tx.clone());
        self.jobs.run(d.site.clone(), move || {
            drop(spare);
            let _ = back.send(Cmd::Closed { db });
        });
    }

    /// The first request was to delete the database, and nobody has it open.
    fn deleted(&mut self, db: u64) {
        let Some(d) = self.dbs.get_mut(&db) else { return };
        let (id, old) = (d.id, d.schema.version);
        let want = d.queue.pop_front();
        let _ = self.catalogue.doom_one(id);
        let mut d = self.dbs.remove(&db).expect("it is there");
        self.names.remove(&d.name);
        if !self.remove_files(id, std::mem::take(&mut d.locks)) {
            self.sweep_soon();
        }
        if let Some(w) = &want {
            self.lost(w.who.0);
        }
        if let Some(w) = want.filter(|w| !w.gone) {
            self.reply(w.who, IdbReply::Deleted { req: w.req, old });
        }
        for w in std::mem::take(&mut d.queue) {
            self.lost(w.who.0);
            if !w.gone {
                self.want(d.name.clone(), w);
            }
        }
    }

    /// False if something looks at them just now: then they go later, at the next start at last.
    fn remove_files(&self, id: i64, locks: Locks) -> bool {
        let gone = ["db-wal", "db-shm", "db-journal", "db"].iter().all(|e| match file::remove(&self.catalogue.path(id, e)) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        });
        drop(locks);
        if gone {
            for e in ["lock", "gate"] {
                let _ = file::remove(&self.catalogue.path(id, e));
            }
            let _ = self.catalogue.forget(id);
        }
        gone
    }

    fn sweep_soon(&mut self) {
        self.sweep = Some((Instant::now() + Duration::from_secs(1), 10));
    }

    // -----------------------------------------------------------------------------------
    // Deleting what sites keep

    fn clear(&mut self, which: &Which, done: Sender<()>) {
        if let Err(e) = self.catalogue.doom(which) {
            tracing::error!(error = %e, "what sites keep couldn't be deleted");
            return;
        }
        let dying = self.end_doomed();
        self.sweep(10);
        self.catalogue.wake_peers(self.me);
        if dying.is_empty() {
            self.catalogue.settle();
            let _ = done.send(());
        } else {
            self.clearing.push((dying, done));
        }
    }

    /// Ends all that goes on in databases whose data is deleted. Returns those whose files are
    /// still open here.
    fn end_doomed(&mut self) -> HashSet<i64> {
        let doomed: HashSet<i64> = self.catalogue.doomed().unwrap_or_default().into_iter().collect();
        // (Those a page deletes just now go anyway.)
        let dying: HashSet<u64> = self.dbs.iter().filter(|(_, d)| doomed.contains(&d.id)).map(|(&n, _)| n).collect();
        for &db in &dying {
            let Some(d) = self.dbs.get_mut(&db).filter(|d| !d.dead) else { continue };
            d.dead = true;
            self.names.remove(&d.name);
            let name = d.name.clone();
            let conns: Vec<(Who, u32)> = d.conns.drain(..).map(|c| (c.who, c.id)).collect();
            let txs: Vec<(Who, u32)> = d.txs.iter().map(|t| (t.who, t.id)).collect();
            // An upgrade under way fails; the other requests get a new database.
            let upgrades = d.step == Step::Upgrading;
            let mut queue = std::mem::take(&mut d.queue);
            if upgrades {
                d.queue.extend(queue.pop_front());
            }
            for (who, tx) in txs {
                self.finish(who, tx, Some(IdbError::new("AbortError", "What the site keeps was deleted.")));
            }
            for (who, conn) in conns {
                self.conns.remove(&(who, conn));
                self.lost(who.0);
                self.reply(who, IdbReply::Closed { conn });
            }
            for w in queue {
                self.lost(w.who.0);
                if !w.gone {
                    self.want(name.clone(), w);
                }
            }
            self.go_on(db);
        }
        let open = dying.iter().filter_map(|db| self.dbs.get(db)).map(|d| d.id);
        open.chain(self.closing.iter().copied().filter(|id| doomed.contains(id))).collect()
    }

    /// A dead database has nothing open here any more.
    fn delete(&mut self, db: u64) {
        let Some(mut d) = self.dbs.remove(&db) else { return };
        let mut locks = std::mem::take(&mut d.locks);
        // (Whether other windows have it: the last one deletes it.)
        let (lock, gate) = (self.catalogue.path(d.id, "lock"), self.catalogue.path(d.id, "gate"));
        let ours = match locks.shared {
            None => locks.enter(&lock, &gate).unwrap_or(false),
            Some(_) => locks.gate.is_some() || locks.take_gate(&gate).unwrap_or(false),
        };
        if !(ours && locks.be_alone() && self.remove_files(d.id, locks)) {
            self.sweep_soon();
        }
        self.cleared(d.id);
    }

    /// Whoever waited for these files hears that they are gone.
    fn cleared(&mut self, id: i64) {
        for (left, done) in &mut self.clearing {
            left.remove(&id);
            if left.is_empty() {
                let _ = done.send(());
            }
        }
        self.clearing.retain(|c| !c.0.is_empty());
        self.catalogue.settle();
    }

    /// Deletes the files of what was deleted that nobody has open. Tries again so often.
    fn sweep(&mut self, left: u32) {
        let here: HashSet<i64> = self.dbs.values().map(|d| d.id).collect();
        let mut more = false;
        for id in self.catalogue.doomed().unwrap_or_default().into_iter().filter(|id| !here.contains(id)) {
            let mut locks = Locks::default();
            match locks.enter(&self.catalogue.path(id, "lock"), &self.catalogue.path(id, "gate")) {
                Ok(true) if locks.be_alone() => more |= !self.remove_files(id, locks),
                _ => more = true,
            }
        }
        self.sweep = (more && left > 0).then(|| (Instant::now() + Duration::from_secs(1), left - 1));
    }

    /// Hears what other windows want.
    fn listen(&mut self) {
        self.end_doomed();
        let here: HashMap<i64, u64> = self.dbs.iter().filter(|(_, d)| !d.dead).map(|(&n, d)| (d.id, n)).collect();
        for w in self.catalogue.wanted().unwrap_or_default() {
            // (One's own wish isn't news.)
            let Some(&db) = here.get(&w.db) else { continue };
            let d = &self.dbs[&db];
            if !matches!(d.step, Step::Alone { asked: true, .. }) {
                // (Who wants it is at its gate, or is gone.)
                let gone = d.locks.gate.is_some() || Locks::default().take_gate(&self.catalogue.path(w.db, "gate")).unwrap_or(false);
                if gone {
                    let _ = self.catalogue.asked(w.db);
                    continue;
                }
                self.tell_connected(db, w.old, w.new, w.at);
            }
        }
    }
}

impl Db {
    /// Another window may have it. It is opened again when that is done.
    fn let_go(&mut self) {
        // (The files first.)
        self.spare.clear();
        self.locks = Locks::default();
        (self.open, self.step) = (false, Step::Idle);
    }
}

/// The version the first request makes of the database.
fn new_version(d: &Db) -> Option<u64> {
    d.queue.front().and_then(|w| w.open).map(|v| v.unwrap_or(d.schema.version.max(1)))
}

/// Without a place to keep anything, all requests fail.
fn nothing_works(why: &str, rx: &Receiver<Cmd>) {
    tracing::error!(error = why, "sites can't keep data");
    let mut members: HashMap<u64, Answer> = HashMap::new();
    for cmd in rx {
        match cmd {
            Cmd::Join { id, send, .. } => drop(members.insert(id, send)),
            Cmd::Leave { id, client: None } => drop(members.remove(&id)),
            Cmd::Ask { who, ask, .. } => {
                if let (Some(send), Some(no)) = (members.get(&who.0), refusal(&ask, IdbError::new("UnknownError", "Nothing can be kept.")))
                {
                    send(who.1, no);
                }
            }
            Cmd::End => return,
            _ => {}
        }
    }
}

/// What a page hears that may keep nothing.
pub(crate) fn refusal(ask: &IdbAsk, error: IdbError) -> Option<IdbReply> {
    match ask {
        IdbAsk::Open { req, .. } | IdbAsk::Delete { req, .. } | IdbAsk::List { req } | IdbAsk::Estimate { req } => {
            Some(IdbReply::Failed { req: *req, error })
        }
        IdbAsk::Begin { tx, .. } => Some(IdbReply::Ended { tx: *tx, error: Some(error) }),
        _ => None,
    }
}

fn open_file(path: &Path) -> Result<(Connection, Schema), IdbError> {
    let open = || {
        let conn = file::open(path)?;
        let schema = file::read_schema(&conn)?;
        Ok::<_, oxide_net::schema::SchemaError>((conn, schema))
    };
    let made = open().or_else(|e| {
        if !file::is_broken(&e) {
            return Err(e);
        }
        // Nothing can be read from it: the site begins anew, as after its data was deleted.
        tracing::warn!(path = %path.display(), error = %e, "a site's database is broken; it starts empty");
        // (Not if another window has it open.)
        if file::remove(path).is_ok() {
            for ending in ["db-wal", "db-shm"] {
                let _ = file::remove(&path.with_extension(ending));
            }
        }
        open()
    });
    made.map_err(|e| Service::sql_failed(&e))
}

impl Locks {
    fn file(path: &Path) -> std::io::Result<Latch> {
        if file::in_memory(path) {
            return Ok(Latch(None));
        }
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map(|f| Latch(Some(f)))
    }

    fn take_gate(&mut self, path: &Path) -> std::io::Result<bool> {
        let f = Self::file(path)?;
        match f.lock() {
            Ok(()) => {
                self.gate = Some(f);
                Ok(true)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Takes the gate, and a place among those that are connected. False if someone else
    /// is at the gate.
    fn enter(&mut self, lock: &Path, gate: &Path) -> std::io::Result<bool> {
        if self.gate.is_none() && !self.take_gate(gate)? {
            return Ok(false);
        }
        let locked = Self::file(lock).and_then(|f| match f.share() {
            Ok(()) => Ok(Some(f)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        });
        match locked {
            Ok(Some(f)) => {
                self.shared = Some(f);
                Ok(true)
            }
            // (Whoever has it may need the gate to let go of it.)
            r => {
                self.gate = None;
                r.map(|_| false)
            }
        }
    }

    /// Whether nobody else is connected. (The gate must be held: nobody comes meanwhile.)
    fn be_alone(&mut self) -> bool {
        if !self.alone && self.gate.is_some() {
            let Some(f) = &self.shared else { return false };
            f.unlock();
            self.alone = f.lock().is_ok();
            if !self.alone {
                let _ = f.share();
            }
        }
        self.alone
    }

    /// Others may come again.
    fn share(&mut self) {
        if let (true, Some(f)) = (self.alone, &self.shared) {
            f.unlock();
            let _ = f.share();
        }
        self.alone = false;
        self.gate = None;
    }
}

impl Tx {
    fn new(who: Who, id: u32, serial: u64, conn: u32, stores: Vec<u64>, mode: Mode) -> Self {
        let shared = Arc::new(Shared { queue: Mutex::default(), stop: Arc::default(), grown: AtomicI64::new(0), from: OnceLock::new() });
        let bytes = stores.len() * 8;
        Self { who, id, serial, conn, stores, mode, begun: false, told: false, closing: false, why: None, bytes, again: None, shared }
    }
}

/// A transaction, on the threads that run it.
struct Run {
    db: u64,
    serial: u64,
    who: Who,
    tx: u32,
    mode: Mode,
    shared: Arc<Shared>,
    ready: Ready,
    send: Answer,
    waiting: Arc<Waiting>,
    back: Sender<Cmd>,
    jobs: Jobs,
    site: Arc<str>,
    /// How much it may add, if it writes.
    room: Option<Room>,
}

/// How long one transaction goes on before others have their turn.
const TURN: Duration = Duration::from_millis(8);
/// How much is written before it is looked how long the log is, and what a record changes
/// besides its own bytes.
const LOOK: usize = 1 << 20;
const PAGES: usize = 16 << 10;

impl Run {
    fn begin(self, conn: Option<Connection>, path: &Path) {
        let (db, tx) = (self.db, self.serial);
        let conn = conn.map_or_else(|| file::open(path).map_err(|e| Service::sql_failed(&e)), Ok);
        let begun = conn.and_then(|c| match self.make_ready(&c).and_then(|()| file::begin(&c, self.mode)) {
            Ok(begun) => Ok((c, begun)),
            Err(e) => Err(file::error(&e)),
        });
        match begun {
            Err(error) => {
                self.shared.queue().end = true;
                let _ = self.back.send(Cmd::Over { db, tx, conn: None, error: Some(error), schema: None, size: 0 });
            }
            Ok((conn, false)) => {
                let _ = self.back.send(Cmd::Busy { db, tx, conn: Some(conn) });
            }
            Ok((mut conn, true)) => {
                file::watch(&mut conn, self.shared.stop.clone());
                let _ = self.shared.from.set((file::size(&conn), file::log(&conn)));
                let _ = self.back.send(Cmd::Begun { db, tx });
                {
                    let mut q = self.shared.queue();
                    q.conn = Some(conn);
                    q.busy = true;
                }
                self.go_on();
            }
        }
    }

    /// Before a transaction that writes: a log that is long is written back, and the
    /// connection may have had another limit.
    fn make_ready(&self, conn: &Connection) -> rusqlite::Result<()> {
        if let Some(room) = &self.room {
            file::shorten_log(conn, MAX_LOG);
            file::limit(conn, file::size(conn).saturating_add(room.left(&self.site)));
        }
        Ok(())
    }

    /// Does what waits, for a while.
    fn go_on(self) {
        let started = Instant::now();
        let Some(conn) = self.shared.queue().conn.take() else { return };
        let (mut limit, mut unseen) = (0, 0);
        // A log that can't start anew takes room, too: what is written over and over makes it
        // longer, but not the database.
        let mut log = if self.room.is_some() { file::log(&conn) } else { 0 };
        let stopped = || self.shared.stop.load(Ordering::SeqCst);
        loop {
            // (Another thread doesn't wait for the page: there are few of them.)
            if !stopped() && !(self.ready)() {
                self.shared.queue().conn = Some(conn);
                let _ = self.back.send(Cmd::Later { db: self.db, tx: self.serial });
                return;
            }
            let next = {
                let mut q = self.shared.queue();
                match q.ops.pop_front() {
                    Some(op) => Some(op),
                    None if q.end || stopped() => None,
                    None => {
                        q.busy = false;
                        q.conn = Some(conn);
                        return;
                    }
                }
            };
            let Some((req, op, bytes)) = next else { break };
            self.waiting.sub(bytes);
            if stopped() {
                continue;
            }
            if let Some(room) = &self.room {
                let left = room.left(&self.site);
                if left == 0 && log > MAX_LOG && matches!(op, IdbOp::Put { .. } | IdbOp::FillIndex { .. }) {
                    let full = IdbError::new("QuotaExceededError", "The site has no more room for its data.");
                    (self.send)(self.who.1, IdbReply::Done { tx: self.tx, req, result: Err(full) });
                    continue;
                }
                let most = file::size(&conn).saturating_add(left);
                if most != limit {
                    file::limit(&conn, most);
                    limit = most;
                }
            }
            unseen += if matches!(op, IdbOp::Put { .. }) { bytes + PAGES } else { LOOK };
            let result = file::run(&conn, op);
            // SQLite undoes everything after some errors: nothing more can be done then.
            let undone = conn.is_autocommit();
            let error = result.as_ref().err().cloned();
            if !stopped() {
                (self.send)(self.who.1, IdbReply::Done { tx: self.tx, req, result });
            }
            if let Some(room) = &self.room {
                if unseen >= LOOK {
                    (log, unseen) = (file::log(&conn), 0);
                }
                let (size0, log0) = self.shared.from.get().copied().unwrap_or_default();
                let now = (file::size(&conn) as i64 - size0 as i64).max(log as i64 - log0 as i64);
                let by = now - self.shared.grown.swap(now, Ordering::SeqCst);
                if by != 0 {
                    room.growth.add(&self.site, by, 0);
                }
            }
            if undone {
                return self.end(conn, error);
            }
            if started.elapsed() > TURN {
                self.shared.queue().conn = Some(conn);
                let (jobs, site) = (self.jobs.clone(), self.site.clone());
                return jobs.run(site, move || self.go_on());
            }
        }
        let error = stopped().then(|| IdbError::new("AbortError", "The transaction was aborted."));
        self.end(conn, error);
    }

    fn end(self, mut conn: Connection, error: Option<IdbError>) {
        // (Nothing may stop what tidies up.)
        let _ = conn.progress_handler(0, None::<fn() -> bool>);
        self.shared.queue().end = true;
        let mut error = error;
        let mut conn = Some(conn);
        if let Some(c) = &conn {
            if error.is_none()
                && let Err(e) = c.execute_batch("COMMIT")
            {
                error = Some(file::error(&e));
            }
            if !c.is_autocommit() && c.execute_batch("ROLLBACK").is_err() {
                conn = None;
            }
        }
        let (mut schema, mut size) = (None, 0);
        if let Some(c) = &conn {
            if matches!(self.mode, Mode::Upgrade(_)) {
                schema = file::read_schema(c).ok();
            }
            size = file::size(c);
            if self.mode != Mode::Read {
                file::shorten_log(c, MAX_LOG);
                // (What others keep from being written back counts among what the site has.)
                size += file::log(c).saturating_sub(MAX_LOG);
            }
        }
        let _ = self.back.send(Cmd::Over { db: self.db, tx: self.serial, conn, error, schema, size });
    }
}
