//! Compiled scripts are kept for the next visit: by the browser, never by a page.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_core::TabId;
use oxide_core::loader::{LoadEvent, Loader};
use oxide_core::script::RendererMode;

/// A server with a page and two large scripts, one of which nobody may keep.
fn server() -> u16 {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in server.incoming().flatten() {
            std::thread::spawn(move || {
                let (mut head, mut buf) = (Vec::new(), [0; 4096]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default();
                let large = |s: &str| format!("{s}\n{}", "function unused(a) { return a.map((x) => x + 1) }\n".repeat(900));
                let (kind, cache, body) = match path {
                    "/kept.js" => ("text/javascript", "max-age=9999", large("document.title += ' kept'")),
                    "/secret.js" => ("text/javascript", "no-store", large("document.title += ' secret'")),
                    _ => (
                        "text/html",
                        "no-store",
                        "<title>page</title><script src=/kept.js></script><script src=/secret.js></script>".into(),
                    ),
                };
                let n = body.len();
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: {cache}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}"
                );
            });
        }
    });
    port
}

fn visit(loader: &mut Loader, nav: u64, port: u16) {
    loader.start(TabId(1), nav, format!("http://127.0.0.1:{port}/").parse().unwrap(), Default::default());
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        for e in loader.drain() {
            if let LoadEvent::Updated { page, nav: n, .. } = e
                && n == nav
                && page.document.title().as_deref() == Some("page kept secret")
            {
                return;
            }
        }
        assert!(Instant::now() < end, "visit {nav} timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_script_is_compiled_for_the_next_visit_and_a_broken_one_is_compiled_again() {
    let dir = std::env::temp_dir().join(format!("oxide-kept-scripts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let port = server();
    let mut loader = Loader::with_profile(oxide_net::HttpsMode::Permissive, Arc::new(|| {}), Some(&dir)).unwrap();
    loader.set_renderer(RendererMode::Process { exe: env!("CARGO_BIN_EXE_oxide").into() });
    visit(&mut loader, 1, port);
    let end = Instant::now() + Duration::from_secs(60);
    let codes = |loader: &Loader| loader.net().with_cache(|c| c.codes());
    while codes(&loader).is_empty() {
        assert!(Instant::now() < end, "nothing is kept");
        std::thread::sleep(Duration::from_millis(50));
    }
    let names = codes(&loader);
    let code = loader.net().with_cache(|c| c.code(&names[0])).unwrap();
    assert!(code.len() > 10_000, "{} bytes", code.len());
    // With it, and with something else in its place, the page is the same.
    visit(&mut loader, 2, port);
    for (nav, broken) in [(3, vec![0; code.len()]), (4, code[..code.len() / 2].to_vec()), (5, Vec::new())] {
        loader.net().with_cache(|c| c.keep_code(&names[0], &broken, c.cleared()));
        visit(&mut loader, nav, port);
    }
    // What nobody may keep isn't kept this way either.
    assert_eq!(codes(&loader), names);
    drop(loader);
    let _ = std::fs::remove_dir_all(dir);
}
