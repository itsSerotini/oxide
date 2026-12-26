//! Files the user gives to pages, end to end: with the page in a thread, and in a
//! sandboxed process that has no access to the disk.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::frames::FrameTree;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::page::Page;
use oxide_core::script::RendererMode;
use oxide_html::{Document, NodeId};

/// What was sent: the path, the type and the body.
type Sent = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

struct Bench {
    loader: Loader,
    frames: FrameTree,
    page: Option<Arc<Page>>,
    sent: Sent,
    dir: PathBuf,
}

const TAB: TabId = TabId(1);

impl Bench {
    /// A server has `outer` at `/` and `inner` at `/inner`, where `OTHER` is another site.
    fn new(name: &str, process: bool, outer: &'static str, inner: &'static str) -> Self {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let sent = Sent::default();
        let log = sent.clone();
        std::thread::spawn(move || {
            for mut c in server.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || {
                    let (mut data, mut buf) = (Vec::new(), vec![0; 1 << 16]);
                    let mut more = |data: &mut Vec<u8>| match c.read(&mut buf) {
                        Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
                        _ => panic!("the request ended"),
                    };
                    let end = loop {
                        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                        more(&mut data);
                    };
                    let head = String::from_utf8_lossy(&data[..end]).into_owned();
                    let of = |name: &str| {
                        let line = head.lines().find(|l| l.to_ascii_lowercase().starts_with(name));
                        line.and_then(|l| l.split_once(':')).map(|(_, v)| v.trim().to_string()).unwrap_or_default()
                    };
                    let len = end + of("content-length").parse().unwrap_or(0);
                    while data.len() < len {
                        more(&mut data);
                    }
                    let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                    let body = match &*path {
                        "/" => outer,
                        "/inner" => inner,
                        _ => "<title>thanks</title>",
                    };
                    if head.starts_with("POST") {
                        log.lock().unwrap().push((path, of("content-type"), data[end..].to_vec()));
                    }
                    let body = body.replace("OTHER", &format!("http://localhost:{port}"));
                    let n = body.len();
                    let _ = write!(
                        c,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}"
                    );
                });
            }
        });
        let dir = std::env::temp_dir().join(format!("oxide-uploads-{name}-{process}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut loader = Loader::new(oxide_net::HttpsMode::Permissive, Arc::new(|| {})).unwrap();
        if process {
            loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
        }
        loader.start(TAB, 1, format!("http://127.0.0.1:{port}/").parse().unwrap(), Default::default());
        let mut b = Self { loader, frames: FrameTree::default(), page: None, sent, dir };
        b.until(|b| b.page.is_some());
        b
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(Instant::now() < end, "timed out: title {:?}, {} sent", self.title(), self.sent.lock().unwrap().len());
            for ev in self.loader.drain() {
                let page = self.page.clone();
                match self.frames.dispatch(ev, &mut self.loader, &|_| page.clone().map(|p| (1, p))) {
                    Some(LoadEvent::Done { result, .. }) => self.show(result.expect("the page loads")),
                    Some(LoadEvent::Updated { page, .. }) => self.show(page),
                    Some(LoadEvent::Navigate { url, post, .. }) => {
                        let page = self.page.as_ref().unwrap();
                        let url = page.url.join(&url).unwrap();
                        self.loader.start_with(TabId(2), 1, url, post, None, Default::default());
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn show(&mut self, page: Arc<Page>) {
        self.frames.sync(TAB, 1, &page, &mut self.loader);
        self.page = Some(page);
    }

    fn title(&self) -> String {
        self.page.as_ref().and_then(|p| p.title.clone()).unwrap_or_default()
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.dir.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }

    fn choose(&self, tab: TabId, doc: &Document, paths: Option<Vec<PathBuf>>) {
        self.loader.host(tab).unwrap().choose_files(input(doc), paths);
    }

    fn doc(&self) -> Arc<Document> {
        self.page.as_ref().unwrap().document.clone()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn input(doc: &Document) -> NodeId {
    let file = |n: &NodeId| doc.element(*n).is_some_and(|e| e.attr("type") == Some("file"));
    doc.descendants(Document::ROOT).find(file).expect("a file input")
}

fn has(body: &[u8], part: &[u8]) -> bool {
    body.windows(part.len()).any(|w| w == part)
}

#[test]
fn a_form_sends_the_files_that_were_chosen() {
    const PAGE: &str =
        "<form action=/up method=post enctype=multipart/form-data><input name=who value=me><input type=file name=f multiple></form>
        <script>
        const i = document.querySelector('[type=file]');
        i.oncancel = () => { document.title = 'none' };
        i.onchange = async () => {
            const texts = await Promise.all([...i.files].map((f) => f.slice(0, 5).text()));
            document.title = i.value + '|' + [...i.files].map((f) => f.name + ':' + f.size + ':' + f.type) + '|' + texts;
            i.form.submit();
        };
        </script>";
    for process in [false, true] {
        let mut b = Bench::new("form", process, PAGE, "");
        b.choose(TAB, &b.doc(), None);
        b.until(|b| b.title() == "none");
        // Larger than what is read or sent at once.
        let big: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
        let (one, two) = (b.file("one.txt", b"hello world"), b.file("zwei ü.bin", &big));
        b.choose(TAB, &b.doc(), Some(vec![one, two]));
        b.until(|b| b.title().starts_with("C:"));
        let title = b.title();
        assert!(title.starts_with("C:\\fakepath\\one.txt|one.txt:11:text/plain,zwei ü.bin:20000000:|hello,"), "{title}");
        assert!(!title.contains("oxide-uploads"), "where it is stays here");
        b.until(|b| !b.sent.lock().unwrap().is_empty());
        let sent = b.sent.lock().unwrap();
        let (path, kind, body) = &sent[0];
        let boundary = kind.strip_prefix("multipart/form-data; boundary=").expect(kind);
        assert_eq!(path, "/up");
        assert!(
            has(body, b"name=\"who\"\r\n\r\nme\r\n")
                && has(body, b"filename=\"one.txt\"\r\nContent-Type: text/plain\r\n\r\nhello world\r\n")
        );
        assert!(has(body, "filename=\"zwei ü.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n".as_bytes()));
        assert!(body.ends_with(format!("\r\n--{boundary}--\r\n").as_bytes()));
        let at = body.len() - boundary.len() - 8 - big.len();
        assert!(body[at..at + big.len()] == big, "every byte arrived");
        assert!(!has(body, b"oxide-uploads"));
    }
}

#[test]
fn scripts_send_files_and_drops_reach_the_page() {
    const PAGE: &str = "<input type=file><script>
        const i = document.querySelector('input'), send = (path, body) => fetch(path, { method: 'POST', body });
        i.onchange = async () => {
            const f = new FormData();
            f.append('a', i.files[0]);
            f.append('b', new Blob([i.files[0].slice(1, 3), '!']), 'part.txt');
            await send('/form', f);
            await send('/file', i.files[0]);
            document.title = 'sent';
        };
        ondragover = (e) => e.preventDefault();
        ondrop = async (e) => { e.preventDefault(); document.title = 'dropped ' + await e.dataTransfer.files[0].text(); };
        </script>";
    for process in [false, true] {
        let mut b = Bench::new("fetch", process, PAGE, "");
        let path = b.file("a.txt", b"abcdef");
        b.choose(TAB, &b.doc(), Some(vec![path.clone()]));
        b.until(|b| b.title() == "sent");
        {
            let sent = b.sent.lock().unwrap();
            assert!(has(&sent[0].2, b"filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nabcdef\r\n"));
            assert!(has(&sent[0].2, b"filename=\"part.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nbc!\r\n"));
            assert_eq!((&*sent[1].1, &*sent[1].2), ("text/plain", &b"abcdef"[..]));
        }
        b.loader.host(TAB).unwrap().drop_files(None, (5.0, 5.0), vec![path]);
        b.until(|b| b.title() == "dropped abcdef");
    }
}

/// What is sent is what the user chose, not what is there by then.
#[test]
fn a_file_that_has_changed_is_not_sent() {
    const PAGE: &str = "<input type=file><script>
        const i = document.querySelector('input');
        i.onchange = () => { document.title = 'chosen' };
        addEventListener('hashchange', async () => {
            const read = await i.files[0].text().catch((e) => e.name);
            const sent = await fetch('/up', { method: 'POST', body: i.files[0] }).then(() => 'sent', (e) => e.name);
            document.title = read + ' ' + sent;
        });
        </script>";
    let mut b = Bench::new("changed", false, PAGE, "");
    let path = b.file("a.txt", b"abcdef");
    b.choose(TAB, &b.doc(), Some(vec![path.clone()]));
    b.until(|b| b.title() == "chosen");
    std::fs::write(&path, b"a secret").unwrap();
    b.loader.eval(TAB, "location.hash = 'x'");
    b.until(|b| b.title() != "chosen");
    assert_eq!(b.title(), "NotReadableError TypeError");
}

/// A frame of another site has nothing of its parent's files, and sends its own.
#[test]
fn frames_have_files_of_their_own() {
    const OUTER: &str = "<input type=file><iframe src=OTHER/inner></iframe><script>
        const i = document.querySelector('input');
        onmessage = (e) => { document.title += ' ' + e.data };
        i.onchange = () => frames[0].postMessage(i.files, '*');
        </script>";
    const INNER: &str = "<form action=/up method=post enctype=multipart/form-data><input type=file name=f></form><script>
        const i = document.querySelector('input');
        onmessage = async (e) => {
            const read = e.data && e.data[0] && e.data[0].text ? await e.data[0].text().catch((x) => x.name) : 'nothing';
            parent.postMessage(read, '*');
        };
        i.onchange = () => i.form.submit();
        </script>";
    let mut b = Bench::new("frames", true, OUTER, INNER);
    b.until(|b| b.frames.all().any(|f| f.page().is_some()));
    let path = b.file("a.txt", b"mine");
    b.choose(TAB, &b.doc(), Some(vec![path.clone()]));
    b.until(|b| !b.title().is_empty());
    assert!(!b.title().contains("mine"), "{}", b.title());
    // The user gives it one.
    let (id, doc) = b.frames.all().map(|f| (f.id, f.page().unwrap().document.clone())).next().unwrap();
    b.choose(id, &doc, Some(vec![path]));
    b.until(|b| !b.sent.lock().unwrap().is_empty());
    assert!(has(&b.sent.lock().unwrap()[0].2, b"\r\n\r\nmine\r\n"));
}
