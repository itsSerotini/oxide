//! A small web server for the tests: the files of the checkout, pages around `.any.js` and
//! `.window.js` tests, and the script that sends a test's results back here.
//!
//! Of what WPT's own server does, the Python handlers, `?pipe=` and other hosts are missing;
//! tests that need them fail.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where results are sent (the current test's token follows).
const REPORT: &str = "/.oxide/report/";

pub struct Server {
    pub port: u16,
    /// The bodies of reports, for the token of the running test.
    pub reports: Receiver<Vec<u8>>,
    token: Arc<Mutex<u64>>,
}

impl Server {
    pub fn start(root: PathBuf) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let (tx, reports) = channel();
        let token = Arc::new(Mutex::new(0));
        let current = token.clone();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                let (root, tx, token) = (root.clone(), tx.clone(), current.clone());
                std::thread::spawn(move || {
                    let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
                    let _ = answer(c, port, &root, &tx, &token);
                });
            }
        });
        Ok(Self { port, reports, token })
    }

    /// Starts a new test: reports of earlier ones no longer count.
    pub fn next_test(&self) {
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        while self.reports.try_recv().is_ok() {}
    }
}

fn answer(stream: TcpStream, port: u16, root: &Path, reports: &Sender<Vec<u8>>, token: &Mutex<u64>) -> std::io::Result<()> {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let target = line.split(' ').nth(1).unwrap_or("/").to_string();
    let mut length = 0;
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = Vec::new();
    r.by_ref().take(length).read_to_end(&mut body)?;
    let mut out = r.into_inner();

    let path = target.split(['?', '#']).next().unwrap_or("/");
    let path = percent_decode(path);
    let current = *token.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = path.strip_prefix(REPORT) {
        if t.parse() == Ok(current) {
            let _ = reports.send(body);
        }
        return respond(&mut out, "200 OK", "text/plain", &[], b"");
    }
    if path == "/resources/testharnessreport.js" {
        let js = include_str!("report.js").replace("REPORT", &format!("{REPORT}{current}"));
        return respond(&mut out, "200 OK", "text/javascript", &[], js.as_bytes());
    }
    if path.split('/').any(|p| p == "..") || path.contains(['\\', ':']) {
        return respond(&mut out, "404 Not Found", "text/plain", &[], b"");
    }
    let file = root.join(path.trim_start_matches('/'));
    let page = [".any.html", ".window.html"].iter().find_map(|s| path.strip_suffix(s).map(|b| (b, s.replace(".html", ".js"))));
    if let Some((base, js)) = page
        && !file.exists()
    {
        let script = format!("{base}{js}");
        let source = std::fs::read_to_string(root.join(script.trim_start_matches('/'))).unwrap_or_default();
        return respond(&mut out, "200 OK", "text/html; charset=utf-8", &[], wrapper(&script, &source).as_bytes());
    }
    let Ok(mut content) = std::fs::read(&file) else { return respond(&mut out, "404 Not Found", "text/plain", &[], b"") };
    let sub = path.contains(".sub.");
    if sub {
        content = substitute(&String::from_utf8_lossy(&content), port).into_bytes();
    }
    let mut mime = mime(&path).to_string();
    let mut headers = Vec::new();
    for l in std::fs::read_to_string(format!("{}.headers", file.display())).unwrap_or_default().lines() {
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-type") {
                mime = v.trim().to_string();
            } else {
                headers.push((k.to_string(), v.trim().to_string()));
            }
        }
    }
    respond(&mut out, "200 OK", &mime, &headers, &content)
}

fn respond(out: &mut TcpStream, status: &str, mime: &str, headers: &[(String, String)], body: &[u8]) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    head += "\r\n";
    out.write_all(head.as_bytes())?;
    out.write_all(body)
}

/// The page WPT's server makes for a test that is only a script.
fn wrapper(script: &str, source: &str) -> String {
    let mut html = String::from("<!doctype html><meta charset=utf-8>");
    let meta = source.lines().map_while(|l| l.strip_prefix("// META: ")).filter_map(|l| l.split_once('='));
    let mut scripts = String::new();
    for (k, v) in meta {
        match k.trim() {
            "script" => scripts += &format!("<script src=\"{}\"></script>", v.trim()),
            "timeout" => html += &format!("<meta name=timeout content={}>", v.trim()),
            "title" => html += &format!("<title>{}</title>", v.trim()),
            _ => {}
        }
    }
    html += "<script>self.GLOBAL = { isWindow: () => true, isWorker: () => false, isShadowRealm: () => false };</script>
        <script src=/resources/testharness.js></script><script src=/resources/testharnessreport.js></script>";
    format!("{html}{scripts}<div id=log></div><script src=\"{script}\"></script>")
}

/// `{{host}}` and the like in `.sub.` files. There's one host, so other names stay as
/// they are.
fn substitute(text: &str, port: u16) -> String {
    text.replace("{{host}}", "127.0.0.1")
        .replace("{{location[host]}}", &format!("127.0.0.1:{port}"))
        .replace("{{location[scheme]}}", "http")
        .replace("{{ports[http][0]}}", &port.to_string())
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "xml" => "application/xml",
        "xhtml" | "xht" => "application/xhtml+xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => "text/plain",
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_around_scripts() {
        let html = wrapper("/a.any.js", "// META: script=/b.js\n// META: timeout=long\ntest();\n// META: script=/no.js");
        assert!(html.contains("<script src=\"/b.js\"></script>") && html.contains("content=long") && !html.contains("no.js"));
        assert!(html.ends_with("<script src=\"/a.any.js\"></script>"));
        assert_eq!(substitute("http://{{host}}:{{ports[http][0]}}/", 8), "http://127.0.0.1:8/");
        assert_eq!(percent_decode("/a%20b%2"), "/a b%2");
    }
}
