//! A private window leaves nothing behind. A page does all it can to be remembered, and then
//! every file there is gets searched for it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::profile::Profile;
use oxide_core::script::RendererMode;

/// What the page keeps wherever it can, with `MARK` as a word that is found again.
const PAGE: &str = r#"<title>MARK title</title><link rel=icon href=/MARK-icon.png><script>
(async () => {
  document.cookie = "MARKscript=1; max-age=99999";
  localStorage.setItem("MARK key", "MARK value");
  history.pushState({ a: "MARK state" }, "", "/MARK-pushed");
  const db = await new Promise((ok, no) => {
    const r = indexedDB.open("MARK db", 1);
    r.onupgradeneeded = () => r.result.createObjectStore("s");
    r.onsuccess = () => ok(r.result);
    r.onerror = no;
  });
  await new Promise((ok, no) => {
    const t = db.transaction("s", "readwrite");
    t.objectStore("s").put("MARK record", 1);
    [t.oncomplete, t.onerror] = [ok, no];
  });
  await (await caches.open("MARK cache")).put("/MARK-entry", new Response("MARK answer"));
  await (await fetch("/MARK-cached")).text();
  console.error("MARK log");
  await fetch("/MARK-done?" + localStorage.length + (await caches.keys()).length);
})().catch(e => fetch("/MARK-failed?" + encodeURIComponent(e)));
</script>"#;

/// The heads of the requests that came.
type Asked = Arc<Mutex<Vec<String>>>;

fn server(mark: &'static str) -> (u16, Asked) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let asked = Asked::default();
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut c in server.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0; 4096]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                let (kind, body) = match &*path {
                    p if p.ends_with("-page") => ("text/html\r\nSet-Cookie: MARKserver=1; Max-Age=99999", PAGE),
                    p if p.ends_with("-file") => ("application/zip\r\nContent-Disposition: attachment; filename=plain.zip", "zip"),
                    p if p.ends_with("-endless") => ("application/zip\r\nContent-Disposition: attachment; filename=endless.zip", ""),
                    _ => ("text/plain\r\nCache-Control: max-age=99999", "MARK cached"),
                };
                let (kind, body) = (kind.replace("MARK", mark), body.replace("MARK", mark));
                let n = if path.ends_with("-endless") { 9_000_000 } else { body.len() };
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}");
                log.lock().unwrap().push(head);
                if path.ends_with("-endless") {
                    let _ = c.write_all(mark.repeat(50_000).as_bytes()).and_then(|()| c.flush());
                    std::thread::sleep(Duration::from_secs(60));
                }
            });
        }
    });
    (port, asked)
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("oxide-private-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The files in `dir`, however deep, that have `word` in their name, their contents or their
/// marks, in any of the ways it may be written.
fn with_word(dir: &Path, word: &str) -> Vec<PathBuf> {
    let wide: Vec<u8> = word.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let has = |data: &[u8]| {
        let data = data.to_ascii_lowercase();
        [word.as_bytes(), &wide].iter().any(|w| data.windows(w.len()).any(|d| d == *w))
    };
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let path = e.path();
        if has(e.file_name().to_string_lossy().as_bytes()) {
            found.push(path.clone());
        }
        if path.is_dir() {
            found.extend(with_word(&path, word));
            continue;
        }
        let from = std::fs::read(format!("{}:Zone.Identifier", path.display())).unwrap_or_default();
        // (A file that can't be read would be one that wasn't searched.)
        if has(&std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))) || has(&from) {
            found.push(path);
        }
    }
    found
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The loader of a private window, and its downloads.
#[test]
fn pages_and_downloads_of_a_private_window_stay_in_memory() {
    let folder = Folder::new("loader");
    let (port, asked) = server("qzebrafish");
    let place = folder.0.join("Files");
    let mut loader = Loader::private(oxide_net::HttpsMode::Permissive, Arc::new(|| {})).unwrap();
    loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
    loader.downloads().set_place(Some(place.clone()), false);
    let url = |path: &str| format!("http://127.0.0.1:{port}/qzebrafish{path}").parse::<url::Url>().unwrap();
    loader.start(TabId(1), 1, url("-page"), Default::default());
    let mut page = None;
    wait("the page keeps all it can", || {
        for e in loader.drain() {
            if let LoadEvent::Done { result, .. } = e {
                page = Some(result.expect("the page loads"));
            }
        }
        let all = asked.lock().unwrap();
        assert!(!all.iter().any(|h| h.contains("-failed")), "{all:?}");
        all.iter().any(|h| h.contains("-done?11"))
    });
    let asker = page.unwrap().asker.clone();
    for path in ["-file", "-endless"] {
        loader.downloads().get(url(path), None, &asker, false, true);
    }
    use oxide_core::downloads::State;
    let states = || loader.downloads().items().into_iter().map(|i| i.state).collect::<Vec<_>>();
    wait("one file is there, and another on its way", || {
        let s = states();

        s.contains(&State::Done) && s.contains(&State::Running) && std::fs::read_dir(&place).is_ok_and(|d| d.count() == 2)
    });
    loader.downloads().close_all();
    wait("what isn't finished goes", || std::fs::read_dir(&place).unwrap().count() == 1);
    drop(loader);
    let file = place.join("plain.zip");
    assert_eq!(std::fs::read(&file).unwrap(), b"zip");
    if cfg!(windows) {
        let mark = std::fs::read_to_string(format!("{}:Zone.Identifier", file.display())).unwrap();
        assert!(mark.contains("ZoneId=3") && !mark.contains("127.0.0.1"), "{mark}");
    }
    assert_eq!(with_word(&folder.0, "qzebrafish"), Vec::<PathBuf>::new());
}

/// Runs the browser outside the screen with a page, until the page is done and the window has
/// had time to save. False if this computer can't show a window at all.
#[cfg(windows)]
fn visit(folder: &Path, private: bool, port: u16, asked: &Asked, mark: &str) -> bool {
    let profile = folder.join("Profile");
    let temp = folder.join("Temp");
    std::fs::create_dir_all(&temp).unwrap();
    // (The test's server has no certificate.)
    let settings = [("privacy.https", "off"), ("blocker.on", "0"), ("blocker.lists", "")];
    Profile::open(&profile).unwrap().save_settings(settings.map(|(k, v)| (None, k, Some(v)))).unwrap();
    let mut run = std::process::Command::new(env!("CARGO_BIN_EXE_oxide"));
    if private {
        run.arg("--private");
    }
    // (All the places where a program may write without being asked.)
    run.env("OXIDE_PROFILE", &profile).env("OXIDE_CAPTURE", folder.join("picture.png")).env("TEMP", &temp).env("TMP", &temp);
    let out = std::fs::File::create(folder.join("log.txt")).unwrap();
    run.stdout(out.try_clone().unwrap()).stderr(out).env("OXIDE_LOG", "debug");
    let mut run = run.arg(format!("http://127.0.0.1:{port}/{mark}-page")).spawn().unwrap();
    let mut gone = false;
    wait("the page keeps all it can", || {
        gone = run.try_wait().unwrap().is_some();
        let all = asked.lock().unwrap();
        assert!(!all.iter().any(|h| h.contains("-failed")), "{all:?}");

        gone || all.iter().any(|h| h.contains("-done?11"))
    });
    if gone {
        return false;
    }
    // (The session is saved every two seconds.)
    std::thread::sleep(Duration::from_millis(2500));
    Profile::open(&profile).unwrap().close_others(Duration::from_secs(20));
    wait("the window closes with all others", || run.try_wait().unwrap().is_some());
    true
}

/// The real window, with its history, session and logs.
#[cfg(windows)]
#[test]
fn a_private_window_leaves_no_trace() {
    let folder = Folder::new("window");
    // Another window is remembered in many places: the search does find what there is.
    let (port, asked) = server("qwolverine");
    if !visit(&folder.0, false, port, &asked, "qwolverine") {
        eprintln!("skipped: no window can be shown here");
        return;
    }
    let profile = folder.0.join("Profile");
    let known = with_word(&profile, "qwolverine");
    for name in ["browser.db", "cookies.db", "Local Storage.db", "http.db"] {
        assert!(known.iter().any(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(name))), "{name}: {known:?}");
    }

    // The private one goes to the same site, and is a stranger there.
    asked.lock().unwrap().clear();
    assert!(visit(&folder.0, true, port, &asked, "qwolverine"));
    let heads = asked.lock().unwrap().clone();
    let first = heads.iter().find(|h| h.contains("qwolverine-page")).unwrap();
    assert!(!first.to_ascii_lowercase().contains("cookie:"), "it brings no cookies: {first}");

    let (port, asked) = server("qzebrafish");
    assert!(visit(&folder.0, true, port, &asked, "qzebrafish"));
    assert_eq!(with_word(&folder.0, "qzebrafish"), Vec::<PathBuf>::new());
    assert_eq!(with_word(&folder.0, &format!("127.0.0.1:{port}")), Vec::<PathBuf>::new());
}
