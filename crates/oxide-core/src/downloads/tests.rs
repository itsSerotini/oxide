use std::io::Read;

use oxide_net::{Asker, HttpsMode};

use super::*;
use crate::loader::LoadEvent;
use crate::page::PageError;
use crate::{Browser, TabId};

/// A folder that goes away with its test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("oxide-dl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Self(d)
    }

    fn files(&self) -> Vec<String> {
        let all = std::fs::read_dir(&self.0).into_iter().flatten().flatten();
        let mut v: Vec<_> = all.map(|f| f.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A server that sends what `answer` gives, a piece at a time. An empty piece: it goes on
/// holding the connection open and sends no more.
fn server(answer: impl Fn(&str) -> Vec<Vec<u8>> + Send + Sync + 'static) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let (Ok(mut s), answer) = (s, answer.clone()) else { return };
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0; 2048]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend(&buf[..n]),
                        _ => return,
                    }
                }
                let mut pieces = answer(&String::from_utf8_lossy(&head));
                // It answers once and goes, and has to say so: the browser would otherwise ask
                // again on a connection that is about to end.
                if let Some(first) = pieces.first_mut().filter(|p| !String::from_utf8_lossy(p).contains("connection: close"))
                    && let Some(line) = first.windows(2).position(|w| w == b"\r\n")
                {
                    first.splice(line..line, *b"\r\nconnection: close");
                }
                for piece in pieces {
                    if piece.is_empty() {
                        // Until the browser goes.
                        let _ = s.read(&mut buf);
                        return;
                    }
                    if s.write_all(&piece).is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

fn reply(headers: &str, body: &[u8]) -> Vec<Vec<u8>> {
    vec![format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n{headers}\r\n", body.len()).into_bytes(), body.to_vec()]
}

struct Bench {
    list: Downloads,
    net: NetClient,
    folder: Folder,
    rt: tokio::runtime::Runtime,
}

fn bench(name: &str) -> Bench {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let net = {
        let _g = rt.enter();
        NetClient::new(HttpsMode::Permissive)
    };
    let folder = Folder::new(name);
    let list = Downloads::new(Some(folder.0.clone()), net.clone(), rt.handle().clone(), Arc::new(|| {}));
    Bench { list, net, folder, rt }
}

impl Bench {
    fn until(&self, what: &str, ok: impl Fn(&[Item]) -> bool) -> Vec<Item> {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let items = self.list.items();
            if ok(&items) {
                return items;
            }
            assert!(Instant::now() < end, "{what}: {items:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn settled(&self) -> Vec<Item> {
        self.until("all done", |i| !i.iter().any(Item::is_active))
    }

    fn get(&self, port: u16, path: &str) -> bool {
        let page = Url::parse("https://site.example/").unwrap();
        let url = Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
        self.list.get(url, None, &Asker::page(&page), false, true)
    }
}

#[test]
fn files_are_saved_whole_named_and_marked() {
    let b = bench("saved");
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let body = big.clone();
    let port = server(move |head| match head {
        h if h.contains(" /big") => reply("content-disposition: attachment; filename=\"..\\\\..\\\\big file.bin\"\r\n", &body),
        _ => reply("content-type: application/zip\r\n", b"zip"),
    });
    assert!(b.get(port, "/big?token=secret"));
    let items = b.settled();
    assert_eq!((&items[0].state, items[0].name.as_str(), items[0].received), (&State::Done, "big file.bin", 3_000_000));
    let path = b.list.file_of(items[0].id).unwrap();
    assert_eq!((path.parent().unwrap(), std::fs::read(&path).unwrap() == big), (b.folder.0.as_path(), true));
    if cfg!(windows) {
        let mark = std::fs::read_to_string(format!("{}:Zone.Identifier", path.display())).unwrap();
        assert!(mark.contains("ZoneId=3") && mark.contains("HostUrl=http://127.0.0.1") && !mark.contains("secret"), "{mark}");
    }
    // The same name again: each has its own file.
    for _ in 0..3 {
        b.get(port, "/a.zip");
    }
    b.settled();
    assert_eq!(b.folder.files(), ["a (1).zip", "a (2).zip", "a.zip", "big file.bin"]);
    // Forgetting one leaves its file.
    b.list.forget_since(None);
    assert_eq!((b.list.items().len(), b.folder.files().len()), (0, 4));
}

#[test]
fn what_is_not_whole_leaves_nothing() {
    let b = bench("broken");
    let port = server(|head| match head {
        h if h.contains(" /short") => vec![b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nonly this".to_vec()],
        h if h.contains(" /gone") => vec![b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec()],
        _ => vec![b"HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\nstart".to_vec(), Vec::new()],
    });
    b.get(port, "/short.bin");
    b.get(port, "/gone.bin");
    let items = b.settled();
    assert!(items.iter().all(|i| matches!(i.state, State::Failed(_)) && i.can_retry()), "{items:?}");
    assert!(b.folder.files().is_empty(), "{:?}", b.folder.files());

    b.get(port, "/slow.exe");
    let id = b.until("bytes", |i| i[0].received > 0 || i[0].path.is_some())[0].id;
    let files = b.folder.files();
    assert!(files.len() == 1 && files[0].ends_with(".oxide-part"), "not a program yet: {files:?}");
    assert!(b.list.file_of(id).is_none() && !b.list.open(id, true), "nothing opens before it is whole");
    b.list.cancel(id);
    b.until("no file", |i| i[0].state == State::Cancelled && b.folder.files().is_empty());
    // As the browser closes.
    b.list.retry(id);
    b.until("again", |i| i[0].path.is_some());
    b.list.close_all();
    b.until("no file", |_| b.folder.files().is_empty());
    assert_eq!(b.list.active(), 0);
}

#[test]
fn pages_ask_and_only_so_often() {
    let b = bench("asking");
    let page = Url::parse("https://site.example/a").unwrap();
    let save = |by: &str, clicked: bool, n: usize| b.list.save(vec![1; n], "invoice.pdf.exe", "", by, &page, clicked);
    assert!(save("site.example", false, 5) && save("site.example", false, 5) && save("site.example", false, 5));
    assert!(!save("site.example", false, 5), "three of a site wait");
    assert!(save("other.example", false, 5));
    assert!(!save("third.example", false, ASKING_BYTES), "too much data");
    std::thread::sleep(Duration::from_millis(100));
    assert!(b.folder.files().is_empty(), "nothing is written before a yes");
    let items = b.list.items();
    assert!(items.iter().all(|i| i.state == State::Asking && i.program));
    b.list.cancel(items[0].id);
    b.list.allow(items[1].id);
    let done = b.settled();
    assert_eq!((done.len(), b.folder.files()), (3, vec!["invoice.pdf.exe".to_string()]));
    assert!(!b.list.open(items[1].id, false), "a program isn't opened just so");
    // The user's clicks need no answer.
    assert!(save("site.example", true, 5));
    assert_eq!(b.settled().iter().filter(|i| i.state == State::Done).count(), 2);
    for i in 0..20 {
        b.list.save(vec![1], "x", "", &format!("s{i}.example"), &page, false);
    }
    assert_eq!(b.list.items().iter().filter(|i| i.state == State::Asking).count(), ASKING);
}

#[test]
fn a_list_comes_back_without_what_was_not_finished() {
    let b = bench("back");
    std::fs::create_dir_all(&b.folder.0).unwrap();
    let (part, other) = (b.folder.0.join("Unfinished 1.oxide-part"), b.folder.0.join("mine.txt"));
    std::fs::write(&part, "x").unwrap();
    std::fs::write(&other, "x").unwrap();
    let item = |state: State, path: &Path| Item {
        id: DownloadId(0),
        name: "a.txt".into(),
        from: "site.example".into(),
        url: "https://site.example/a.txt".into(),
        path: Some(path.into()),
        received: 1,
        total: None,
        state,
        program: false,
        speed: 0.0,
        finished: None,
        asked: None,
        choose: false,
        part: None,
    };
    let by = |by: Option<&str>, top: Option<&str>| Some(Asked { by: by.map(Into::into), top: top.map(Into::into) });
    let saved = [
        item(State::Running, &part),
        Item { asked: by(None, None), ..item(State::Running, &other) },
        Item { asked: by(Some("other.example"), Some("https://top.example/")), ..item(State::Done, &other) },
    ];
    let mut p = crate::profile::Profile::in_memory().unwrap();
    p.begin(crate::windows::Start::User { restore: true }).unwrap();
    p.save_downloads(&saved).unwrap();
    assert_eq!(p.downloads().unwrap(), saved);
    b.list.restore(p.downloads().unwrap());
    assert_eq!(b.folder.files(), ["mine.txt"], "only our own unfinished files go");
    let items = b.list.items();
    assert!(matches!(items[0].state, State::Failed(_)) && items[0].can_retry());
    assert_eq!(b.list.file_of(items[2].id).as_deref(), Some(other.as_path()));
    // They are asked for again as they were, or without cookies if nobody knows how.
    let l = b.list.0.list.lock();
    let asked = |i: usize| {
        let r = l.entries[i].again.as_ref().unwrap();
        (r.asked_by.as_deref(), r.top_level.as_ref().map(Url::as_str), r.credentials)
    };
    assert_eq!(asked(0), (Some(""), None, false));
    assert_eq!(asked(1), (None, None, true));
    assert_eq!(asked(2), (Some("other.example"), Some("https://top.example/"), true));
}

/// A time that no clock has, as damage may leave one, takes only itself.
#[test]
fn a_damaged_time_is_no_time() {
    let dir = std::env::temp_dir().join(format!("oxide-damaged-time-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut p = crate::profile::Profile::open(&dir).unwrap();
    p.begin(crate::windows::Start::User { restore: true }).unwrap();
    let c = rusqlite::Connection::open(dir.join("browser.db")).unwrap();
    for (pos, t) in [i64::MAX, i64::MIN, 1_700_000_000_000].into_iter().enumerate() {
        c.execute(
            "INSERT INTO downloads (pos, name, origin, url, received, state, finished) VALUES (?1, 'a.txt', '', '', 1, 'done', ?2)",
            [pos as i64, t],
        )
        .unwrap();
    }
    let finished: Vec<bool> = p.downloads().unwrap().iter().map(|i| i.finished.is_some()).collect();
    assert_eq!(finished, [false, true, true]);
    drop((c, p));
    let _ = std::fs::remove_dir_all(&dir);
}

fn load(b: &Bench, url: &str) -> Result<Arc<crate::page::Page>, PageError> {
    let url = Url::parse(url).unwrap();
    let load = crate::page::load_page_with(&b.net, url, None, None, None, Default::default(), Arc::new(|_| {}));
    b.rt.block_on(load).map(Arc::new)
}

/// A link to a file: the tab goes on with its page, and one opened for the file closes.
#[test]
fn a_tab_that_meets_a_file_stays_where_it_is() {
    let b = bench("tab");
    let port = server(|head| match head {
        h if h.contains(" /attached") => reply("content-type: text/html\r\ncontent-disposition: attachment\r\n", b"<p>x"),
        h if h.contains(" /a.zip") => reply("content-type: application/zip\r\n", b"zip"),
        h if h.contains(" /error") => {
            vec![b"HTTP/1.1 500 No\r\ncontent-type: application/zip\r\ncontent-length: 1\r\n\r\nx".to_vec()]
        }
        _ => reply("content-type: text/html\r\n", b"<title>One</title><p>x"),
    });
    let at = |p: &str| format!("http://127.0.0.1:{port}{p}");
    assert!(!matches!(load(&b, &at("/error")), Err(PageError::File(_))), "an error isn't a file");

    let mut browser = Browser::with_demo_session();
    let tab = browser.open_tab(&at("/"));
    let nav = |br: &Browser, t: TabId| br.tab_any(t).unwrap().nav;
    let n = nav(&browser, tab);
    browser.apply_load_event(LoadEvent::Done { tab, nav: n, result: load(&b, &at("/")) });
    let before = browser.tab_any(tab).unwrap().clone();
    for path in ["/attached", "/a.zip"] {
        browser.navigate(tab, &at(path));
        assert_ne!(nav(&browser, tab), n);
        let result = load(&b, &at(path));
        let Err(PageError::File(file)) = &result else { panic!("{path} is a file") };
        assert!(b.list.offer(file, None, false));
        assert!(!b.list.offer(file, None, false), "once");
        let now = nav(&browser, tab);
        browser.apply_load_event(LoadEvent::Done { tab, nav: now, result });
        let t = browser.tab_any(tab).unwrap();
        assert_eq!((t.nav, t.url(), &t.title, t.history.len()), (n, before.url(), &before.title, before.history.len()));
        assert!(matches!(t.load, crate::LoadState::Loaded(_)));
    }
    let new = browser.open_tab(&at("/a.zip"));
    let result = load(&b, &at("/a.zip"));
    let now = nav(&browser, new);
    browser.apply_load_event(LoadEvent::Done { tab: new, nav: now, result });
    assert!(browser.tab_any(new).is_none(), "it had nothing else");
    assert_eq!(browser.active_tab().map(|t| t.id), Some(tab), "back where it came from");
    b.settled();
    assert_eq!(b.folder.files(), ["a.zip", "attached.html"]);
}

/// “Ask where to save”: nothing is written until the user has said where, and what is
/// there already stays.
#[test]
fn the_user_says_where_a_file_goes() {
    let b = bench("where");
    b.list.set_place(Some(b.folder.0.clone()), true);
    let page = Url::parse("https://site.example/a").unwrap();
    let save = || {
        assert!(b.list.save(vec![7; 9], "a.txt", "", "site.example", &page, true));
        let asks = b.until("asks", |i| i.iter().any(|i| i.state == State::Asking));
        let item = asks.into_iter().find(|i| i.state == State::Asking).unwrap();
        assert!(item.choose);
        item.id
    };
    let id = save();
    std::fs::create_dir_all(&b.folder.0).unwrap();
    assert!(b.folder.files().is_empty());
    for bad in [PathBuf::from("b.txt"), b.folder.0.clone(), PathBuf::new()] {
        assert!(!b.list.allow_as(id, &bad, false), "{bad:?}");
    }
    let to = b.folder.0.join("mine.txt");
    assert!(b.list.allow_as(id, &to, false));
    b.settled();
    assert_eq!(std::fs::read(&to).unwrap(), [7; 9]);
    std::fs::write(&to, "kept").unwrap();
    assert!(b.list.allow_as(save(), &to, false));
    b.settled();
    assert_eq!((std::fs::read_to_string(&to).unwrap().as_str(), b.folder.files().len()), ("kept", 2));
    assert!(b.list.allow_as(save(), &to, true));
    b.settled();
    assert_eq!((std::fs::read(&to).unwrap(), b.folder.files().len()), (vec![7; 9], 2), "the user said that it goes");
    b.list.set_place(Some(b.folder.0.join("other")), false);
    assert!(b.list.save(vec![1], "c.txt", "", "site.example", &page, true));
    b.settled();
    assert!(b.folder.0.join("other").join("c.txt").exists(), "another folder counts at once");
}

fn head_of(head: &str, name: &str) -> Option<String> {
    let at = |l: &&str| l.split(':').next().is_some_and(|k| k.eq_ignore_ascii_case(name));
    head.lines().find(at).and_then(|l| Some(l.split_once(':')?.1.trim().to_string()))
}

/// A server with a file of `BIG` bytes that breaks off after `BREAK` of them when it is asked
/// for all. What it says of the rest is up to `rest`, and it notes what it was asked.
const BIG: usize = 300_000;
const BREAK: usize = 100_000;

fn big(seed: usize) -> Vec<u8> {
    (0..BIG).map(|i| ((i / 7 + seed) % 251) as u8).collect()
}

fn breaking(rest: impl Fn(&str, usize) -> Vec<Vec<u8>> + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let port = server(move |head| {
        let range = head_of(head, "range");
        log.lock().push(format!("{} {}", range.as_deref().unwrap_or("all"), head_of(head, "if-range").unwrap_or_default()));
        match range.and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()) {
            Some(from) => rest(head, from),
            None => vec![
                format!("HTTP/1.1 200 OK\r\ncontent-length: {BIG}\r\netag: \"v1\"\r\ncontent-type: application/zip\r\n\r\n").into_bytes(),
                big(0)[..BREAK].to_vec(),
            ],
        }
    });
    (port, asked)
}

fn rest_of(body: &[u8], from: usize, tag: &str) -> Vec<Vec<u8>> {
    let (n, all) = (body.len() - from, body.len());
    let head = format!(
        "HTTP/1.1 206 Partial Content\r\ncontent-length: {n}\r\netag: {tag}\r\ncontent-range: bytes {from}-{}/{all}\r\n\r\n",
        all - 1
    );
    vec![head.into_bytes(), body[from..].to_vec()]
}

fn whole(body: &[u8], tag: &str) -> Vec<Vec<u8>> {
    reply(&format!("etag: {tag}\r\ncontent-type: application/zip\r\n"), body)
}

#[test]
fn what_broke_off_goes_on_where_it_was() {
    let b = bench("resume");
    let (port, asked) = breaking(|_, from| rest_of(&big(0), from, "\"v1\""));
    b.get(port, "/a.zip");
    let items = b.settled();
    let part = items[0].part.clone().expect("it can go on");
    assert_eq!((part.have as usize, part.total, items[0].received as usize), (BREAK, Some(BIG as u64), BREAK));
    assert!(matches!(items[0].state, State::Failed(_)) && b.folder.files().len() == 1, "{items:?}");
    assert!(b.list.file_of(items[0].id).is_none(), "nothing opens before it is whole");
    b.list.retry(items[0].id);
    let items = b.settled();
    assert_eq!((&items[0].state, items[0].received as usize, &items[0].part), (&State::Done, BIG, &None));
    assert!(std::fs::read(b.folder.0.join("a.zip")).unwrap() == big(0));
    assert_eq!(b.folder.files(), ["a.zip"]);
    if cfg!(windows) {
        assert!(std::fs::read_to_string(b.folder.0.join("a.zip:Zone.Identifier")).unwrap().contains("ZoneId=3"));
    }
    assert_eq!(*asked.lock(), ["all ".to_string(), format!("bytes={BREAK}- \"v1\"")]);
}

/// Whatever a server does, the result is one file of its own, never two joined.
#[test]
fn parts_of_two_files_are_never_joined() {
    type Rest = fn(&str, usize) -> Vec<Vec<u8>>;
    let cases: [(&str, Rest); 6] = [
        ("the file changed, and all of the new one comes", |_, _| whole(&big(9), "\"v2\"")),
        ("it knows no ranges", |_, _| whole(&big(9), "\"v1\"")),
        (
            "it ignores the condition",
            |h, from| if h.contains(" /b/") { whole(&big(9), "\"v2\"") } else { rest_of(&big(9), from, "\"v2\"") },
        ),
        ("it sends another part", |_, from| rest_of(&big(9), from + 1, "\"v1\"")),
        ("it is shorter now", |_, from| rest_of(&big(9)[..BIG - 5], from, "\"v1\"")),
        ("there is no such part", |_, _| vec![b"HTTP/1.1 416 No\r\ncontent-length: 0\r\n\r\n".to_vec()]),
    ];
    for (what, rest) in cases {
        let b = bench("changed");
        let first = Arc::new(AtomicBool::new(true));
        let port =
            server(move |head| match head_of(head, "range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()) {
                Some(from) => rest(head, from),
                None if first.swap(false, Ordering::SeqCst) => {
                    vec![format!("HTTP/1.1 200 OK\r\ncontent-length: {BIG}\r\netag: \"v1\"\r\n\r\n").into_bytes(), big(0)[..BREAK].to_vec()]
                }
                None => whole(&big(9), "\"v2\""),
            });
        b.get(port, "/a.zip");
        let id = b.settled()[0].id;
        b.list.retry(id);
        let items = b.settled();
        assert_eq!((&items[0].state, items[0].received as usize), (&State::Done, BIG), "{what}");
        assert_eq!(b.folder.files(), ["a.zip"], "{what}");
        assert!(std::fs::read(b.folder.0.join("a.zip")).unwrap() == big(9), "{what}");
    }
}

/// A server that says nothing of the version, or that never sends ranges, leaves no part.
#[test]
fn what_cannot_go_on_leaves_nothing_and_what_goes_takes_its_part() {
    let b = bench("no-resume");
    let port = server(|h| {
        let more = if h.contains("weak") {
            "etag: W/\"v1\"\r\n"
        } else if h.contains("none") {
            "etag: \"v1\"\r\naccept-ranges: none\r\n"
        } else {
            "etag: \"v1\"\r\n"
        };
        vec![format!("HTTP/1.1 200 OK\r\ncontent-length: 99\r\n{more}\r\n").into_bytes(), vec![1; 50]]
    });
    for path in ["/weak", "/none"] {
        b.get(port, path);
        assert_eq!((b.settled()[0].part.clone(), b.folder.files().len()), (None, 0), "{path}");
    }
    b.get(port, "/good");
    let id = b.settled()[0].id;
    assert_eq!(b.folder.files().len(), 1);
    b.list.forget(id);
    assert!(b.folder.files().is_empty(), "off the list, its part goes");
    b.get(port, "/good");
    b.settled();
    b.list.forget_since(None);
    assert!(b.folder.files().is_empty() && b.list.items().is_empty());
}

/// Closing the browser keeps what came, and the next run goes on with it.
#[test]
fn a_file_goes_on_after_a_restart() {
    let b = bench("restart");
    let body = big(0);
    let port = server(move |head| match head_of(head, "range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()) {
        Some(from) => rest_of(&body, from, "\"v1\""),
        None => vec![
            format!("HTTP/1.1 200 OK\r\ncontent-length: {BIG}\r\netag: \"v1\"\r\n\r\n").into_bytes(),
            body[..BREAK].to_vec(),
            Vec::new(),
        ],
    });
    b.get(port, "/a.bin");
    b.until("begins", |i| i[0].path.is_some());
    std::thread::sleep(Duration::from_millis(300));
    b.list.close_all();
    let items = b.list.items();
    assert_eq!((&items[0].state, items[0].part.as_ref().map(|p| p.have as usize)), (&State::Failed(CLOSED.into()), Some(BREAK)));
    let mut p = crate::profile::Profile::in_memory().unwrap();
    p.begin(crate::windows::Start::User { restore: true }).unwrap();
    p.save_downloads(&items).unwrap();
    // A power cut can leave more in the file than is sure to be right.
    let path = items[0].path.clone().unwrap();
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(&[0; 5000]).unwrap();

    let again = Downloads::new(Some(b.folder.0.clone()), b.net.clone(), b.rt.handle().clone(), Arc::new(|| {}));
    let b = Bench { list: again, ..b };
    // Another one was killed with the program: what is noted counts.
    let mut saved = p.downloads().unwrap();
    assert_eq!(saved, items.iter().map(|i| Item { id: DownloadId(0), finished: saved[0].finished, ..i.clone() }).collect::<Vec<_>>());
    saved[0].state = State::Running;
    b.list.restore(saved);
    assert!(b.list.items()[0].part.is_some());
    b.list.retry(b.list.items()[0].id);
    let items = b.settled();
    assert_eq!(items[0].state, State::Done, "{items:?}");
    assert!(std::fs::read(b.folder.0.join("a.bin")).unwrap() == big(0));
    assert_eq!(b.folder.files(), ["a.bin"]);

    // One cancelled while it goes on is gone.
    let port = server(|head| match head_of(head, "range") {
        Some(_) => {
            vec![b"HTTP/1.1 206 P\r\ncontent-length: 50\r\netag: \"v1\"\r\ncontent-range: bytes 50-99/100\r\n\r\n12".to_vec(), Vec::new()]
        }
        None => vec![b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\netag: \"v1\"\r\n\r\n".to_vec(), vec![1; 50]],
    });
    b.get(port, "/c.bin");
    let id = b.settled()[0].id;
    b.list.retry(id);
    b.until("goes on", |i| i[0].total == Some(100));
    std::thread::sleep(Duration::from_millis(100));
    b.list.cancel(id);
    b.until("no file", |i| i[0].state == State::Cancelled && b.folder.files() == ["a.bin"]);
    // From its start then.
    b.list.retry(id);
    b.until("breaks", |i| matches!(i[0].state, State::Failed(_)) && i[0].received == 50);
}

/// A list that was damaged, or that someone wrote in, deletes and changes no file of others.
#[test]
fn a_part_is_only_a_file_of_ours() {
    let b = bench("ours");
    std::fs::create_dir_all(&b.folder.0).unwrap();
    let (mine, short) = (b.folder.0.join("mine.txt"), b.folder.0.join("Unfinished 2.oxide-part"));
    std::fs::write(&mine, vec![1; 100]).unwrap();
    std::fs::write(&short, vec![1; 10]).unwrap();
    let port = server(|_| whole(&big(1), "\"v1\""));
    b.get(port, "/x");
    let good = b.settled()[0].clone();
    b.list.forget_since(None);
    let part = Partial { validator: oxide_net::resume::Validator::parse("\"v1\"").unwrap(), place: "x".into(), have: 50, total: None };
    let item = |p: &Path| Item { state: State::Failed("x".into()), path: Some(p.into()), part: Some(part.clone()), ..good.clone() };
    b.list.restore(vec![item(&mine), item(&short), item(Path::new("Unfinished 3.oxide-part"))]);
    assert!(b.list.items().iter().all(|i| i.part.is_none()));
    assert!(!short.exists() && std::fs::read(&mine).unwrap() == [1; 100]);
    assert!(Part::reopen(mine.clone(), 50).is_err());
}

/// "Save as": the server is asked first, so that the name is the right one, and nothing is
/// written before the user has said where.
#[test]
fn save_as_asks_once_the_name_is_known() {
    let b = bench("save-as");
    let port = server(|h| match h {
        h if h.contains(" /page") => {
            assert_eq!(head_of(h, "accept").as_deref(), Some(PAGE));
            reply("content-type: text/html\r\n", b"<p>x")
        }
        h if h.contains(" /gone") => vec![b"HTTP/1.1 404 No\r\ncontent-length: 0\r\n\r\n".to_vec()],
        _ => reply("content-disposition: attachment; filename=report.pdf\r\n", b"pdf"),
    });
    let at = |p: &str| Url::parse(&format!("http://127.0.0.1:{port}{p}")).unwrap();
    let asker = Asker::page(&Url::parse("https://site.example/").unwrap());
    let asks = || b.until("asks", |i| i.iter().any(|i| i.state == State::Asking))[0].clone();
    assert!(b.list.get_as(at("/get?id=3"), &asker, false));
    let item = asks();
    assert_eq!((item.name.as_str(), item.choose, b.folder.files().len()), ("report.pdf", true, 0));
    assert_eq!((b.list.take_asks(), b.list.take_asks()), (vec![item.id], vec![]), "once");
    std::fs::create_dir_all(&b.folder.0).unwrap();
    assert!(b.list.allow_as(item.id, &b.folder.0.join("mine.pdf"), true));
    b.settled();
    assert!(b.list.save_page(at("/page"), "News: today / now", true, None));
    let item = asks();
    assert_eq!(item.name, "News_ today - now.html");
    b.list.cancel(item.id);
    assert_eq!((b.list.items().len(), b.folder.files()), (1, vec!["mine.pdf".to_string()]));
    b.list.get_as(at("/gone"), &asker, false);
    assert!(matches!(b.settled()[0].state, State::Failed(_)) && b.list.take_asks().is_empty());
}
