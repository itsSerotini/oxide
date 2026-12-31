//! A page's `Link` header is acted on before its body is there.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn a_link_header_is_followed_while_the_body_is_on_its_way() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (asked, early) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let wait = std::sync::Arc::new(std::sync::Mutex::new(wait));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (asked, wait) = (asked.clone(), wait.clone());
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                let first = lines.next().unwrap_or_default();
                lines.take_while(|l| !l.is_empty()).for_each(drop);
                if first.contains("/s.css") {
                    let _ = asked.send(());
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                } else {
                    let body = "<title>t</title>";
                    let head =
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nLink: </s.css>; rel=preload; as=style\r\nConnection: close\r\n";
                    let _ = write!(stream, "{head}Content-Length: {}\r\n\r\n", body.len());
                    let _ = stream.flush();
                    // The body comes only once the style sheet was asked for.
                    let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    let _ = stream.write_all(body.as_bytes());
                }
            });
        }
    });
    let release = std::thread::spawn(move || {
        let came = early.recv_timeout(Duration::from_secs(5)).is_ok();
        let _ = go.send(());
        came
    });
    let url = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let net = oxide_net::NetClient::new(oxide_net::HttpsMode::Permissive);
    let page = rt.block_on(oxide_core::page::load_page(&net, url, Default::default(), std::sync::Arc::new(|_| {}))).unwrap();
    assert_eq!(page.title.as_deref(), Some("t"));
    assert!(release.join().unwrap(), "the style sheet was asked for before the body came");
}
