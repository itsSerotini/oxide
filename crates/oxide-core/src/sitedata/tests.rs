use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use oxide_js::Blob;
use oxide_js::idb::*;

use super::*;

/// One thread of a document.
struct Page {
    member: Member,
    rx: Receiver<(u32, IdbReply)>,
    next: std::cell::Cell<u32>,
}

fn key(partition: &str, origin: &str) -> StorageKey {
    StorageKey { partition: partition.into(), origin: origin.into() }
}

fn text(s: &str) -> Blob {
    let mut out = vec![0x30];
    out.extend(s.bytes().map(|b| b + 1));
    out.push(0);
    Blob(out)
}

fn num(n: f64) -> Blob {
    Blob(number_key(n))
}

/// A folder that goes with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("oxide-sitedata-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const WAIT: Duration = Duration::from_secs(20);

impl Page {
    fn new(data: &Arc<SiteData>) -> Self {
        Self::of(data, key("a.test", "https://a.test"))
    }

    fn of(data: &Arc<SiteData>, key: StorageKey) -> Self {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let member = data.join(key, || true, move |client, r| drop(tx.lock().unwrap().send((client, r))));
        Self { member, rx, next: std::cell::Cell::new(1) }
    }

    fn id(&self) -> u32 {
        self.next.replace(self.next.get() + 1)
    }

    fn ask(&self, ask: IdbAsk) {
        self.member.ask(0, ask, None);
    }

    fn hear(&self) -> IdbReply {
        self.rx.recv_timeout(WAIT).expect("an answer").1
    }

    fn silent(&self) {
        let r = self.rx.recv_timeout(Duration::from_millis(150));
        assert!(r.is_err(), "nothing was to come: {r:?}");
    }

    fn open(&self, name: &str, version: Option<u64>) -> u32 {
        let req = self.id();
        self.ask(IdbAsk::Open { req, kind: IdbKind::Database, name: name.into(), version });
        req
    }

    fn act(&self, tx: u32, op: IdbOp) -> u32 {
        let req = self.id();
        self.ask(IdbAsk::Do { tx, req, op });
        req
    }

    /// The operation's answer, which is the next thing to come.
    fn done(&self, tx: u32, op: IdbOp) -> std::result::Result<IdbResult, IdbError> {
        let req = self.act(tx, op);
        match self.hear() {
            IdbReply::Done { tx: t, req: r, result } if (t, r) == (tx, req) => result,
            other => panic!("not an answer to {req}: {other:?}"),
        }
    }

    fn begin(&self, conn: u32, stores: &[u64], write: bool) -> u32 {
        let tx = self.id();
        self.ask(IdbAsk::Begin { conn, tx, stores: stores.to_vec(), write, strict: false });
        tx
    }

    /// The transaction is ended for what the page asked.
    fn ends(&self, tx: u32, why: &str) {
        let r = self.hear();
        assert!(matches!(r, IdbReply::Ended { tx: t, error: Some(_) } if t == tx), "{why}: {r:?}");
    }

    fn commit(&self, tx: u32) {
        self.ask(IdbAsk::Commit { tx });
        assert_eq!(self.hear(), IdbReply::Ended { tx, error: None });
    }

    /// A database with a store (1, which makes up keys) and an index of it (2).
    fn made(&self, name: &str) -> u32 {
        let conn = self.open(name, Some(1));
        assert_eq!(self.hear(), IdbReply::Upgrade { req: conn, schema: Schema::default(), to: 1 });
        self.done(conn, store(1, "s", true)).unwrap();
        self.done(conn, IdbOp::CreateIndex { store: 1, id: 2, name: "i".into(), key_path: "\"x\"".into(), unique: true, multi: false })
            .unwrap();
        self.commit(conn);
        assert!(matches!(self.hear(), IdbReply::Opened { req, .. } if req == conn));
        conn
    }

    fn opened(&self, name: &str) -> (u32, Schema) {
        let conn = self.open(name, None);
        match self.hear() {
            IdbReply::Opened { req, schema } if req == conn => (conn, schema),
            other => panic!("not open: {other:?}"),
        }
    }

    fn all(&self, conn: u32) -> Vec<(Blob, Vec<u8>)> {
        let tx = self.begin(conn, &[1], false);
        let Ok(IdbResult::Records { records, .. }) = self.done(tx, IdbOp::Scan(scan(1))) else { panic!("no records") };
        self.commit(tx);
        records.into_iter().map(|r| (r.primary, r.value.unwrap().0)).collect()
    }
}

fn store(id: u64, name: &str, auto: bool) -> IdbOp {
    IdbOp::CreateStore { id, name: name.into(), key_path: "null".into(), auto }
}

fn scan(store: u64) -> IdbScan {
    IdbScan {
        store,
        index: None,
        range: IdbRange::default(),
        back: false,
        unique: false,
        after: None,
        to: None,
        skip: 0,
        limit: u32::MAX,
        some: false,
        want: IdbWant::Values,
    }
}

fn put(key: Option<Blob>, value: &str, index: Option<Blob>) -> IdbOp {
    let indexes = index.map(|key| (2, vec![IndexKey { key, hole: None }])).into_iter().collect();
    IdbOp::Put { store: 1, key, value: Blob(value.as_bytes().to_vec()), add: true, indexes }
}

fn failed<T: std::fmt::Debug>(r: std::result::Result<T, IdbError>) -> String {
    r.unwrap_err().name
}

fn files(dir: &Path) -> Vec<String> {
    let all = std::fs::read_dir(dir.join("Site Data")).unwrap().flatten();
    let mut all: Vec<String> = all.map(|f| f.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with("index.db")).collect();
    all.sort();
    all
}

#[test]
fn what_is_kept_is_there_the_next_time() {
    let dir = Scratch::new();
    {
        let data = SiteData::open(Some(&dir.0));
        let page = Page::new(&data);
        let conn = page.made("db");
        let tx = page.begin(conn, &[1], true);
        assert_eq!(page.done(tx, put(None, "one", Some(text("x")))), Ok(IdbResult::Key(num(1.0))));
        assert_eq!(page.done(tx, put(Some(num(7.5)), "seven", Some(text("y")))), Ok(IdbResult::Key(num(7.5))));
        // It goes on after the largest.
        assert_eq!(page.done(tx, put(None, "eight", None)), Ok(IdbResult::Key(num(8.0))));
        page.commit(tx);
        // (Committed with nobody left to hear of it.)
        let tx = page.begin(conn, &[1], true);
        page.act(tx, put(Some(text("late")), "late", None));
        page.ask(IdbAsk::Commit { tx });
    }
    let data = SiteData::open(Some(&dir.0));
    let page = Page::new(&data);
    let (conn, schema) = page.opened("db");
    assert_eq!((schema.version, schema.stores.len(), schema.stores[0].indexes.len()), (1, 1, 1));
    let all = page.all(conn);
    assert_eq!(
        all,
        [(num(1.0), b"one".to_vec()), (num(7.5), b"seven".to_vec()), (num(8.0), b"eight".to_vec()), (text("late"), b"late".to_vec())]
    );
    // By the index, backwards.
    let tx = page.begin(conn, &[1], false);
    let by = IdbScan { index: Some(2), back: true, want: IdbWant::Keys, ..scan(1) };
    let Ok(IdbResult::Records { records, more: false }) = page.done(tx, IdbOp::Scan(by)) else { panic!() };
    let keys: Vec<_> = records.into_iter().map(|r| (r.key, r.primary, r.value)).collect();
    assert_eq!(keys, [(text("y"), num(7.5), None), (text("x"), num(1.0), None)]);
    assert_eq!(
        page.done(tx, IdbOp::Count { store: 1, index: None, range: IdbRange { lower: Some(num(2.0)), ..Default::default() } }),
        Ok(IdbResult::Count(3))
    );
    page.commit(tx);
    page.ask(IdbAsk::List { req: 900 });
    assert_eq!(page.hear(), IdbReply::Listed { req: 900, all: vec![("db".into(), 1)] });
}

#[test]
fn what_is_aborted_never_was() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    let tx = page.begin(conn, &[1], true);
    page.done(tx, put(None, "one", Some(text("x")))).unwrap();
    assert_eq!(failed(page.done(tx, put(Some(num(1.0)), "again", None))), "ConstraintError");
    assert_eq!(failed(page.done(tx, put(Some(num(5.0)), "five", Some(text("x"))))), "ConstraintError");
    // An operation that fails leaves the others.
    assert_eq!(page.done(tx, IdbOp::Count { store: 1, index: None, range: IdbRange::default() }), Ok(IdbResult::Count(1)));
    page.ask(IdbAsk::Abort { tx });
    assert!(matches!(page.hear(), IdbReply::Ended { .. }));
    assert_eq!(page.all(conn), []);
    page.ask(IdbAsk::Close { conn });
    // An upgrade likewise.
    let up = page.open("db", Some(3));
    assert!(matches!(page.hear(), IdbReply::Upgrade { to: 3, .. }));
    page.done(up, IdbOp::DeleteStore { id: 1 }).unwrap();
    page.ask(IdbAsk::Abort { tx: up });
    let r = page.hear();
    assert!(matches!(&r, IdbReply::Ended { tx, error: Some(e) } if *tx == up && e.name == "AbortError"), "{r:?}");
    let (conn, schema) = page.opened("db");
    assert_eq!((schema.version, schema.stores.len()), (1, 1));
    page.ask(IdbAsk::Close { conn });
    // One that is the database's first leaves none.
    let up = page.open("new", Some(1));
    page.hear();
    page.ask(IdbAsk::Abort { tx: up });
    page.hear();
    page.ask(IdbAsk::List { req: 900 });
    assert_eq!(page.hear(), IdbReply::Listed { req: 900, all: vec![("db".into(), 1)] });
    // An older version than there is.
    page.open("db", Some(1));
    page.hear();
    let up = page.open("two", Some(2));
    page.hear();
    page.commit(up);
    page.hear();
    page.open("two", Some(1));
    assert!(matches!(page.hear(), IdbReply::Failed { error, .. } if error.name == "VersionError"));
}

#[test]
fn transactions_take_turns() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    let first = page.begin(conn, &[1], true);
    let second = page.begin(conn, &[1], true);
    let third = page.begin(conn, &[1], false);
    let late = page.act(second, put(None, "two", None));
    let count = page.act(third, IdbOp::Count { store: 1, index: None, range: IdbRange::default() });
    page.silent();
    page.done(first, put(None, "one", None)).unwrap();
    page.commit(first);
    assert_eq!(page.hear(), IdbReply::Done { tx: second, req: late, result: Ok(IdbResult::Key(num(2.0))) });
    page.silent();
    page.ask(IdbAsk::Commit { tx: second });
    assert_eq!(page.hear(), IdbReply::Ended { tx: second, error: None });
    assert_eq!(page.hear(), IdbReply::Done { tx: third, req: count, result: Ok(IdbResult::Count(2)) });
}

#[test]
fn others_are_asked_to_let_go() {
    let data = SiteData::open(None);
    let (a, b) = (Page::new(&data), Page::new(&data));
    let conn = a.made("db");
    let up = b.open("db", Some(2));
    assert_eq!(a.hear(), IdbReply::VersionChange { conn, old: 1, new: Some(2) });
    a.ask(IdbAsk::Heard { conn });
    assert_eq!(b.hear(), IdbReply::Blocked { req: up, old: 1, new: Some(2) });
    a.ask(IdbAsk::Close { conn });
    assert!(matches!(b.hear(), IdbReply::Upgrade { to: 2, .. }));
    b.commit(up);
    b.hear();
    // A document that goes lets go too.
    let req = a.id();
    a.ask(IdbAsk::Delete { req, name: "db".into() });
    assert_eq!(b.hear(), IdbReply::VersionChange { conn: up, old: 2, new: None });
    drop(b);
    let mut last = a.hear();
    if matches!(last, IdbReply::Blocked { .. }) {
        last = a.hear();
    }
    assert_eq!(last, IdbReply::Deleted { req, old: 2 });
    a.ask(IdbAsk::Delete { req: 901, name: "none".into() });
    assert_eq!(a.hear(), IdbReply::Deleted { req: 901, old: 0 });
}

#[test]
fn a_site_sees_only_its_own() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    page.made("db");
    for (partition, origin) in
        [("b.test", "https://a.test"), ("a.test", "https://b.test"), ("a.test", "http://a.test"), ("a.test", "https://a.test:8443")]
    {
        let other = Page::of(&data, key(partition, origin));
        other.ask(IdbAsk::List { req: 1 });
        assert_eq!(other.hear(), IdbReply::Listed { req: 1, all: vec![] }, "{partition} {origin}");
        other.made("db");
    }
    // Numbers of another document's mean nothing.
    let other = Page::new(&data);
    other.ask(IdbAsk::Begin { conn: 1, tx: 2, stores: vec![1], write: true, strict: false });
    let r = other.hear();
    assert!(matches!(&r, IdbReply::Ended { tx: 2, error: Some(_) }), "{r:?}");
}

#[test]
fn a_page_cannot_do_what_it_may_not() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    // Nothing for one that reads: it ends.
    for op in [
        put(None, "x", None),
        IdbOp::Clear { store: 1 },
        IdbOp::Delete { store: 1, range: IdbRange::default() },
        store(9, "t", false),
        IdbOp::DeleteStore { id: 1 },
        IdbOp::DeleteIndex { id: 2 },
        IdbOp::Count { store: 5, index: None, range: IdbRange::default() },
        IdbOp::Scan(scan(u64::MAX)),
        IdbOp::Scan(IdbScan { range: IdbRange { lower: Some(Blob(vec![1, 2, 3])), ..Default::default() }, ..scan(1) }),
        IdbOp::FillIndex { index: 2, records: vec![(num(1.0), vec![num(1.0)])] },
    ] {
        let was = format!("{op:?}");
        let tx = page.begin(conn, &[1], false);
        page.act(tx, op);
        page.ends(tx, &was);
    }
    let bad = [vec![], vec![0], vec![0x30], vec![0x30, 1], vec![0x50, 0x50], vec![0x10; 4], vec![0xff], vec![0x30, 0, 0]];
    for b in bad {
        for op in [put(Some(Blob(b.clone())), "x", None), put(Some(num(1.0)), "x", Some(Blob(b.clone())))] {
            let tx = page.begin(conn, &[1], true);
            page.act(tx, op);
            page.ends(tx, &format!("{b:?}"));
        }
    }
    // A hole that isn't in its key.
    for hole in [0, 1, 9, 10, 500, u32::MAX] {
        let tx = page.begin(conn, &[1], true);
        page.act(
            tx,
            IdbOp::Put {
                store: 1,
                key: None,
                value: Blob(vec![]),
                add: true,
                indexes: vec![(2, vec![IndexKey { key: text("k"), hole: Some(hole) }])],
            },
        );
        page.ends(tx, &hole.to_string());
    }
    assert_eq!(page.all(conn), []);
    let tx = page.begin(conn, &[1], true);
    // Things that aren't there, and numbers that are taken.
    page.ask(IdbAsk::Commit { tx: 5000 });
    page.ask(IdbAsk::Abort { tx: 5000 });
    page.ask(IdbAsk::Close { conn: 5000 });
    page.ask(IdbAsk::Heard { conn: 5000 });
    page.ask(IdbAsk::Do { tx: 5000, req: 1, op: IdbOp::Clear { store: 1 } });
    page.ask(IdbAsk::Begin { conn, tx, stores: vec![1], write: true, strict: false });
    page.ask(IdbAsk::Open { req: conn, kind: IdbKind::Database, name: "db".into(), version: None });
    page.ask(IdbAsk::Begin { conn, tx: 6000, stores: vec![], write: true, strict: false });
    page.ask(IdbAsk::Begin { conn, tx: 6001, stores: vec![404], write: true, strict: false });
    page.ask(IdbAsk::Open { req: 6002, kind: IdbKind::Database, name: "z".repeat(MAX_NAME + 1), version: Some(1) });
    page.ask(IdbAsk::Open { req: 6003, kind: IdbKind::Database, name: "z".into(), version: Some(u64::MAX) });
    // And it all still works.
    let after = page.act(tx, put(None, "fine", None));
    loop {
        if let IdbReply::Done { req, result, .. } = page.hear()
            && req == after
        {
            assert!(result.is_ok(), "{result:?}");
            break;
        }
    }
}

#[test]
fn two_windows_share_databases() {
    let dir = Scratch::new();
    let (one, two) = (SiteData::open(Some(&dir.0)), SiteData::open(Some(&dir.0)));
    let (a, b) = (Page::new(&one), Page::new(&two));
    let ca = a.made("db");
    let (cb, _) = b.opened("db");
    // They write by turns.
    let ta = a.begin(ca, &[1], true);
    a.done(ta, put(None, "a", None)).unwrap();
    let tb = b.begin(cb, &[1], true);
    let rb = b.act(tb, put(None, "b", None));
    b.silent();
    a.commit(ta);
    assert_eq!(b.hear(), IdbReply::Done { tx: tb, req: rb, result: Ok(IdbResult::Key(num(2.0))) });
    b.commit(tb);
    assert_eq!(a.all(ca).len(), 2);
    // A new version waits for the other window.
    let up = b.id();
    b.ask(IdbAsk::Close { conn: cb });
    b.ask(IdbAsk::Open { req: up, kind: IdbKind::Database, name: "db".into(), version: Some(2) });
    assert_eq!(a.hear(), IdbReply::VersionChange { conn: ca, old: 1, new: Some(2) });
    a.ask(IdbAsk::Close { conn: ca });
    let mut r = b.hear();
    if matches!(r, IdbReply::Blocked { .. }) {
        r = b.hear();
    }
    assert!(matches!(r, IdbReply::Upgrade { to: 2, .. }), "{r:?}");
    b.done(up, store(3, "t", false)).unwrap();
    // Meanwhile nobody else comes in.
    let ca = a.open("db", None);
    a.silent();
    b.commit(up);
    b.hear();
    let r = a.hear();
    assert!(matches!(&r, IdbReply::Opened { req, schema } if *req == ca && schema.version == 2 && schema.stores.len() == 2), "{r:?}");
    // Both have one of the same name made at once. (Either may be the first; the other waits.)
    let mut left = vec![(&a, a.open("both", Some(1))), (&b, b.open("both", Some(1)))];
    let start = std::time::Instant::now();
    while !left.is_empty() {
        assert!(start.elapsed() < WAIT, "{} still wait", left.len());
        left.retain(|(p, up)| match p.rx.recv_timeout(Duration::from_millis(10)).map(|r| r.1) {
            Ok(IdbReply::Upgrade { .. }) => {
                p.done(*up, store(1, "s", true)).unwrap();
                p.commit(*up);
                true
            }
            Ok(IdbReply::Opened { schema, .. }) => {
                assert_eq!(schema.stores.len(), 1);
                false
            }
            Ok(other) => panic!("{other:?}"),
            Err(_) => true,
        });
    }
}

#[test]
fn what_is_cleared_leaves_the_disk() {
    let dir = Scratch::new();
    let (one, two) = (SiteData::open(Some(&dir.0)), SiteData::open(Some(&dir.0)));
    let (a, b, c) = (Page::new(&one), Page::new(&two), Page::of(&one, key("c.test", "https://c.test")));
    let ca = a.made("db");
    let (cb, _) = b.opened("db");
    let cc = c.made("db");
    assert!(files(&dir.0).len() >= 4);
    // One site, here and in the other window.
    one.clear_site("a.test");
    assert_eq!(a.hear(), IdbReply::Closed { conn: ca });
    assert_eq!(b.hear(), IdbReply::Closed { conn: cb });
    a.ask(IdbAsk::List { req: 1 });
    assert_eq!(a.hear(), IdbReply::Listed { req: 1, all: vec![] });
    assert_eq!(c.all(cc), []);
    // Nothing is older than an hour.
    one.clear_now(Some(SystemTime::now() + Duration::from_secs(3600)), WAIT);
    c.ask(IdbAsk::List { req: 2 });
    assert_eq!(c.hear(), IdbReply::Listed { req: 2, all: vec![("db".into(), 1)] });
    one.clear_now(None, WAIT);
    assert_eq!(c.hear(), IdbReply::Closed { conn: cc });
    let until = std::time::Instant::now() + WAIT;
    while !files(&dir.0).is_empty() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(files(&dir.0), Vec::<String>::new());
    // And there is room for new ones.
    a.made("db");
}

#[test]
fn a_site_gets_no_more_than_its_share() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    let tx = page.begin(conn, &[1], true);
    let much = Blob(vec![7; 3 << 20]);
    let mut kept = 0;
    let refused = loop {
        let r = page.done(tx, IdbOp::Put { store: 1, key: None, value: much.clone(), add: true, indexes: vec![] });
        match r {
            Ok(_) => kept += much.0.len() as u64,
            Err(e) => break e,
        }
        assert!(kept <= SITE + much.0.len() as u64);
    };
    assert_eq!(refused.name, "QuotaExceededError");
    page.ask(IdbAsk::Abort { tx });
    page.hear();
    let tx = page.begin(conn, &[1], true);
    page.done(tx, put(None, "little", None)).unwrap();
    page.commit(tx);
    page.ask(IdbAsk::Estimate { req: 1 });
    let r = page.hear();
    assert!(matches!(r, IdbReply::Estimated { usage, quota, .. } if usage > 0 && usage < quota && quota <= SITE), "{r:?}");
}

/// A page may go on after an operation that failed: nothing of that one is left.
#[test]
fn half_an_operation_is_none() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.open("db", Some(1));
    page.hear();
    page.done(conn, store(1, "s", false)).unwrap();
    page.done(conn, IdbOp::CreateIndex { store: 1, id: 2, name: "i".into(), key_path: "\"x\"".into(), unique: false, multi: true })
        .unwrap();
    page.done(conn, store(5, "other", false)).unwrap();
    page.done(conn, put(Some(num(1.0)), "old", Some(text("a")))).unwrap();
    // The second index isn't one of this store: the record stays as it was, in the first too.
    let keys = |k: &str| vec![IndexKey { key: text(k), hole: None }];
    let op = IdbOp::Put {
        store: 1,
        key: Some(num(1.0)),
        value: Blob(b"new".to_vec()),
        add: false,
        indexes: vec![(2, keys("b")), (77, keys("b"))],
    };
    assert_eq!(failed(page.done(conn, op)), "DataError");
    // An entry may not name what isn't there, and the first of two that are filled in goes again.
    let twice = IdbOp::CreateIndex { store: 1, id: 3, name: "u".into(), key_path: "\"y\"".into(), unique: true, multi: false };
    page.done(conn, twice).unwrap();
    page.done(conn, put(Some(num(2.0)), "two", None)).unwrap();
    let fill = IdbOp::FillIndex { index: 3, records: vec![(num(1.0), vec![num(7.0)]), (num(2.0), vec![num(7.0)])] };
    assert_eq!(failed(page.done(conn, fill)), "ConstraintError");
    let count = |index| IdbOp::Count { store: 1, index: Some(index), range: IdbRange::default() };
    assert_eq!(page.done(conn, count(3)), Ok(IdbResult::Count(0)));
    assert_eq!(page.done(conn, count(2)), Ok(IdbResult::Count(1)));
    page.commit(conn);
    page.hear();
    assert_eq!(page.all(conn)[0], (num(1.0), b"old".to_vec()));
}

/// A schema is told to everyone who opens the database: there is an end to how long it gets.
#[test]
fn a_database_has_only_so_many_stores() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.open("db", Some(1));
    page.hear();
    let made = (1..=5000u64).map(|i| page.done(conn, store(i, &format!("s{i}"), false))).take_while(|r| r.is_ok()).count();
    assert_eq!(made, 2000);
    page.done(conn, IdbOp::DeleteStore { id: 1 }).unwrap();
    let long = |id| IdbOp::RenameStore { id, name: "n".repeat(MAX_NAME) };
    let renamed = (2..20u64).map(|i| page.done(conn, long(i))).take_while(|r| r.is_ok()).count();
    assert!((3..=4).contains(&renamed), "{renamed}");
}

/// An upgrade that ends before the page has heard of it is a request to open that failed.
#[test]
fn an_upgrade_that_never_begins_is_answered() {
    let dir = Scratch::new();
    let (one, two) = (SiteData::open(Some(&dir.0)), SiteData::open(Some(&dir.0)));
    let (a, b) = (Page::new(&one), Page::new(&two));
    let conn = a.made("db");
    // The other window waits for this one, and its data goes meanwhile.
    let req = b.open("db", Some(2));
    assert!(matches!(a.hear(), IdbReply::VersionChange { conn: c, .. } if c == conn));
    one.clear_now(None, WAIT);
    loop {
        match b.hear() {
            IdbReply::Blocked { .. } | IdbReply::Closed { .. } => {}
            // (It gets a new one.)
            IdbReply::Upgrade { req: r, schema, to: 2 } if r == req => {
                assert_eq!(schema, Schema::default());
                break;
            }
            IdbReply::Failed { req: r, .. } if r == req => break,
            other => panic!("{other:?}"),
        }
    }
}

/// While someone reads, what others write goes to the end of the log: it counts, too.
#[test]
fn what_is_written_again_and_again_has_an_end() {
    let dir = Scratch::new();
    let data = SiteData::open(Some(&dir.0));
    let page = Page::new(&data);
    let conn = page.made("db");
    let much = |n: u8| IdbOp::Put { store: 1, key: Some(num(1.0)), value: Blob(vec![n; 8 << 20]), add: false, indexes: vec![] };
    for n in 0..12 {
        let tx = page.begin(conn, &[1], true);
        page.done(tx, much(n)).unwrap();
        page.commit(tx);
    }
    let log =
        std::fs::read_dir(dir.0.join("Site Data")).unwrap().map(|f| f.unwrap().path()).filter(|f| f.to_string_lossy().ends_with("db-wal"));
    let longest = log.map(|f| std::fs::metadata(f).unwrap().len()).max().unwrap();
    assert!(longest <= MAX_LOG + (10 << 20), "{longest}");
}

#[test]
fn many_operations_are_quick() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    let start = std::time::Instant::now();
    let tx = page.begin(conn, &[1], true);
    for i in 0..20_000 {
        page.act(tx, put(None, "a value of some length, as they are", Some(num(i as f64))));
    }
    for _ in 0..20_000 {
        page.hear();
    }
    page.commit(tx);
    // (A second here, on a machine with nothing else to do.)
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
}

/// A connection closed before its upgrade is over doesn't stay, and keeps nobody waiting.
#[test]
fn a_connection_can_be_closed_while_it_is_made() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.open("db", Some(1));
    assert!(matches!(page.hear(), IdbReply::Upgrade { .. }));
    page.done(conn, store(1, "s", true)).unwrap();
    page.ask(IdbAsk::Close { conn });
    page.commit(conn);
    assert!(matches!(page.hear(), IdbReply::Opened { .. }));
    let next = page.open("db", Some(2));
    let r = page.hear();
    assert!(matches!(&r, IdbReply::Upgrade { req, schema, to: 2 } if *req == next && schema.stores.len() == 1), "{r:?}");
}

/// Whoever comes while another window waits for the database has their turn after it.
#[test]
fn who_comes_later_waits_for_the_other_window() {
    let dir = Scratch::new();
    let (one, two) = (SiteData::open(Some(&dir.0)), SiteData::open(Some(&dir.0)));
    let (a, late, b) = (Page::new(&one), Page::new(&one), Page::new(&two));
    let conn = a.made("db");
    let req = b.open("db", Some(2));
    assert!(matches!(a.hear(), IdbReply::VersionChange { conn: c, .. } if c == conn));
    let second = late.open("db", None);
    late.silent();
    a.ask(IdbAsk::Close { conn });
    let r = loop {
        match b.hear() {
            IdbReply::Blocked { .. } => {}
            r => break r,
        }
    };
    assert!(matches!(r, IdbReply::Upgrade { req: r, to: 2, .. } if r == req), "{r:?}");
    b.commit(req);
    let r = late.hear();
    assert!(matches!(&r, IdbReply::Opened { req, schema } if *req == second && schema.version == 2), "{r:?}");
}

/// While someone reads, what others write over and over makes the log longer: it has an end,
/// whether it is kept or not.
#[test]
fn the_log_counts_while_someone_reads() {
    let dir = Scratch::new();
    let data = SiteData::open(Some(&dir.0));
    let page = Page::new(&data);
    let conn = page.open("db", Some(1));
    page.hear();
    for id in [1, 5] {
        page.done(conn, store(id, &id.to_string(), true)).unwrap();
    }
    page.commit(conn);
    page.hear();
    let reads = page.begin(conn, &[5], false);
    page.done(reads, IdbOp::Count { store: 5, index: None, range: IdbRange::default() }).unwrap();
    let mut refused = 0;
    for n in 0..30u8 {
        let tx = page.begin(conn, &[1], true);
        // (SQLite writes nothing for bytes that stay the same.)
        let much = IdbOp::Put { store: 1, key: Some(num(1.0)), value: Blob(vec![n; 4 << 20]), add: false, indexes: vec![] };
        if let Err(e) = page.done(tx, much) {
            assert_eq!(e.name, "QuotaExceededError");
            refused += 1;
        }
        if n % 3 == 0 {
            page.ask(IdbAsk::Abort { tx });
            assert!(matches!(page.hear(), IdbReply::Ended { .. }));
        } else {
            page.commit(tx);
        }
    }
    let all = std::fs::read_dir(dir.0.join("Site Data")).unwrap().map(|f| f.unwrap().path());
    let logs = all.filter(|f| f.to_string_lossy().ends_with("db-wal"));
    let longest = logs.map(|f| std::fs::metadata(f).unwrap().len()).max().unwrap();
    assert!(refused > 0 && longest <= SITE + MAX_LOG, "{refused} {longest}");
    // Once nobody reads there is room again.
    page.commit(reads);
    let tx = page.begin(conn, &[1], true);
    page.commit(tx);
    let tx = page.begin(conn, &[1], true);
    page.done(tx, put(None, "little", None)).unwrap();
}

/// What the page hears is why its transaction was ended.
#[test]
fn a_transaction_says_why_it_ended() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let conn = page.made("db");
    let tx = page.begin(conn, &[1], true);
    page.done(tx, put(None, "a", None)).unwrap();
    page.act(tx, IdbOp::Clear { store: 9 });
    let r = page.hear();
    assert!(matches!(&r, IdbReply::Ended { error: Some(e), .. } if e.name == "DataError"), "{r:?}");
    // An index belongs to its store.
    let next = page.open("db", Some(2));
    assert!(matches!(page.hear(), IdbReply::VersionChange { .. }));
    page.ask(IdbAsk::Close { conn });
    assert!(matches!(page.hear(), IdbReply::Upgrade { .. }));
    page.done(next, store(5, "t", false)).unwrap();
    page.commit(next);
    page.hear();
    let tx = page.begin(next, &[5], false);
    let of_another = IdbOp::Count { store: 5, index: Some(2), range: IdbRange::default() };
    assert_eq!(failed(page.done(tx, of_another)), "DataError");
    assert_eq!(failed(page.done(tx, IdbOp::Scan(IdbScan { index: Some(2), ..scan(5) }))), "DataError");
}

/// Databases that were just closed are gone, too, when it is said so.
#[test]
fn what_is_cleared_is_gone_when_it_is_said() {
    let dir = Scratch::new();
    let data = SiteData::open(Some(&dir.0));
    for _ in 0..10 {
        let page = Page::new(&data);
        for name in ["a", "b", "c"] {
            page.made(name);
        }
        drop(page);
        data.clear_now(None, WAIT);
        assert_eq!(files(&dir.0), Vec::<String>::new());
    }
}

/// A page that takes no answers has nobody wait for it.
#[test]
fn who_does_not_listen_holds_nobody_up() {
    let data = SiteData::open(None);
    let page = Page::new(&data);
    let (conn, open) = (page.made("db"), Arc::new(AtomicBool::new(true)));
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    let is_open = open.clone();
    let deaf = Page {
        member: data.join(
            key("b.test", "https://b.test"),
            move || is_open.load(Ordering::SeqCst),
            move |c, r| drop(tx.lock().unwrap().send((c, r))),
        ),
        rx,
        next: std::cell::Cell::new(1),
    };
    let its = deaf.made("db");
    open.store(false, Ordering::SeqCst);
    let txs: Vec<u32> = (0..8).map(|_| deaf.begin(its, &[1], false)).collect();
    for tx in &txs {
        deaf.act(*tx, IdbOp::Scan(scan(1)));
    }
    deaf.silent();
    assert_eq!(page.all(conn), []);
    open.store(true, Ordering::SeqCst);
    for _ in &txs {
        assert!(matches!(deaf.hear(), IdbReply::Done { .. }));
    }
}

/// A private window: the same databases, and no file of them anywhere.
#[test]
fn what_is_private_is_in_memory_only() {
    let folders = || {
        let all = std::env::temp_dir().join("Oxide Site Data");
        std::fs::read_dir(all).map_or(0, |d| d.flatten().filter(|d| d.file_name().to_string_lossy().contains("oxide-memory")).count())
    };
    let data = SiteData::in_memory();
    let (page, other) = (Page::new(&data), Page::new(&data));
    let conn = page.made("db");
    let tx = page.begin(conn, &[1], true);
    page.done(tx, put(None, "one", Some(text("x")))).unwrap();
    page.commit(tx);
    // Those that read go side by side. Who writes waits for them, and those after it for it.
    let (theirs, _) = other.opened("db");
    let (a, b) = (page.begin(conn, &[1], false), other.begin(theirs, &[1], false));
    let count = IdbOp::Count { store: 1, index: None, range: IdbRange::default() };
    assert_eq!(page.done(a, count.clone()), Ok(IdbResult::Count(1)));
    assert_eq!(other.done(b, count.clone()), Ok(IdbResult::Count(1)));
    let w = page.begin(conn, &[1], true);
    let req = page.act(w, put(None, "two", None));
    page.silent();
    page.ask(IdbAsk::Commit { tx: a });
    assert_eq!(page.hear(), IdbReply::Ended { tx: a, error: None });
    other.commit(b);
    assert_eq!(page.hear(), IdbReply::Done { tx: w, req, result: Ok(IdbResult::Key(num(2.0))) });
    page.commit(w);
    // It is still there when nobody has it open.
    page.ask(IdbAsk::Close { conn });
    other.ask(IdbAsk::Close { conn: theirs });
    std::thread::sleep(Duration::from_millis(200));
    let (conn, _) = page.opened("db");
    assert_eq!(page.all(conn).len(), 2);
    // Another private window has nothing of it.
    let elsewhere = SiteData::in_memory();
    let stranger = Page::new(&elsewhere);
    stranger.ask(IdbAsk::List { req: 1 });
    assert_eq!(stranger.hear(), IdbReply::Listed { req: 1, all: vec![] });
    stranger.made("db");
    assert_eq!(folders(), 0);
    assert!(!Path::new(":oxide-memory-0").exists());
    // It can be cleared, and too much is refused.
    data.clear_now(None, WAIT);
    assert_eq!(page.hear(), IdbReply::Closed { conn });
    let conn = page.made("db");
    assert_eq!(page.all(conn), []);
    let tx = page.begin(conn, &[1], true);
    let much = Blob(vec![7; 3 << 20]);
    let refused = (0..40)
        .find_map(|_| page.done(tx, IdbOp::Put { store: 1, key: None, value: much.clone(), add: true, indexes: vec![] }).err())
        .expect("there is an end to it");
    assert_eq!(refused.name, "QuotaExceededError");
}
