//! Headless Edge, spoken to through its DevTools protocol: just enough of a WebSocket to
//! open a page, scroll it and get pictures.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};

/// Edge without a window, with a profile of its own that goes when it ends.
pub struct Edge {
    child: Child,
    port: u16,
    profile: PathBuf,
}

impl Edge {
    pub fn start(program: &Path, profile: PathBuf) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&profile)?;
        let mut data = std::ffi::OsString::from("--user-data-dir=");
        data.push(&profile);
        let child = Command::new(program)
            .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check", "--mute-audio"])
            .args(["--lang=en-US", "--hide-scrollbars", "--window-size=1400,1000"])
            // Edge signs even a new profile in to the Windows account, and fetches its passwords.
            .args(["--inprivate", "--disable-sync", "--disable-extensions", "--disable-features=msImplicitSignin"])
            .arg(data)
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Edge didn't start")?;
        let mut edge = Self { child, port: 0, profile };
        let told = edge.profile.join("DevToolsActivePort");
        let since = Instant::now();
        while edge.port == 0 {
            ensure!(since.elapsed() < Duration::from_secs(30), "Edge didn't say where it listens");
            std::thread::sleep(Duration::from_millis(100));
            let text = std::fs::read_to_string(&told).unwrap_or_default();
            edge.port = text.lines().next().and_then(|l| l.parse().ok()).unwrap_or(0);
        }
        Ok(edge)
    }

    /// A new tab in a private context of its own: no cookies, no accounts and no saved passwords.
    /// It is closed when it is let go.
    pub fn tab(&self) -> anyhow::Result<Tab> {
        let mut browser = Tab { ws: browser_socket(self.port, &self.profile)?, id: 0 };
        let context = browser.call("Target.createBrowserContext", json!({}))?["browserContextId"].clone();
        let made = browser.call("Target.createTarget", json!({ "url": "about:blank", "browserContextId": context }))?;
        let id = made["targetId"].as_str().context("a tab without a name")?.to_string();
        let mut tab = Tab { ws: Socket::connect(self.port, &format!("/devtools/page/{id}"))?, id: 0 };
        tab.call("Page.enable", json!({}))?;
        tab.call("Emulation.setDeviceMetricsOverride", json!({ "width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": false }))?;
        tab.call("Emulation.setEmulatedMedia", json!({ "features": [{ "name": "prefers-color-scheme", "value": "light" }] }))?;
        Ok(tab)
    }
}

impl Drop for Edge {
    fn drop(&mut self) {
        if let Ok(mut ws) = browser_socket(self.port, &self.profile) {
            let _ = ws.send(&json!({ "id": 1, "method": "Browser.close" }).to_string());
        }
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(5) && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

fn browser_socket(port: u16, profile: &Path) -> anyhow::Result<Socket> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort"))?;
    Socket::connect(port, text.lines().nth(1).context("no address")?)
}

pub struct Tab {
    ws: Socket,
    id: u64,
}

impl Tab {
    fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.id += 1;
        self.ws.send(&json!({ "id": self.id, "method": method, "params": params }).to_string())?;
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(60) {
            let mut v: Value = serde_json::from_slice(&self.ws.receive()?)?;
            if v["id"] == self.id {
                ensure!(v["error"].is_null(), "{method}: {}", v["error"]);
                return Ok(v["result"].take());
            }
        }
        bail!("no answer to {method}")
    }

    pub fn open(&mut self, url: &str) -> anyhow::Result<()> {
        self.call("Page.navigate", json!({ "url": url })).map(drop)
    }

    pub fn scroll(&mut self, y: f32) -> anyhow::Result<()> {
        let to = format!("window.scrollTo({{ top: {y}, behavior: 'instant' }})");
        self.call("Runtime.evaluate", json!({ "expression": to })).map(drop)
    }

    pub fn picture(&mut self) -> anyhow::Result<image::RgbaImage> {
        let v = self.call("Page.captureScreenshot", json!({ "format": "png" }))?;
        let png = base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().context("no picture")?)?;
        Ok(image::load_from_memory(&png)?.to_rgba8())
    }

    pub fn close(mut self) {
        let _ = self.call("Page.close", json!({}));
    }
}

/// A WebSocket to a program on this computer: text only, no encryption.
struct Socket(BufReader<TcpStream>);

impl Socket {
    fn connect(port: u16, path: &str) -> anyhow::Result<Self> {
        let mut s = TcpStream::connect(("127.0.0.1", port))?;
        s.set_read_timeout(Some(Duration::from_secs(60)))?;
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: b3hpZGUtc2l0ZXMtdG9vbA==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )?;
        let mut r = BufReader::new(s);
        let mut line = String::new();
        r.read_line(&mut line)?;
        ensure!(line.contains(" 101 "), "no WebSocket: {line}");
        while line.trim() != "" {
            line.clear();
            r.read_line(&mut line)?;
        }
        Ok(Self(r))
    }

    fn send(&mut self, text: &str) -> anyhow::Result<()> {
        self.frame(1, text.as_bytes())
    }

    fn frame(&mut self, kind: u8, data: &[u8]) -> anyhow::Result<()> {
        let mut out = vec![0x80 | kind];
        // The mask is there because it has to be; it hides nothing between two programs here.
        match data.len() {
            n @ 0..126 => out.push(0x80 | n as u8),
            n @ 126..65536 => {
                out.push(0x80 | 126);
                out.extend((n as u16).to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend((n as u64).to_be_bytes());
            }
        }
        out.extend([0; 4]);
        out.extend(data);
        Ok(self.0.get_mut().write_all(&out)?)
    }

    /// The next message, whole.
    fn receive(&mut self) -> anyhow::Result<Vec<u8>> {
        let mut all = Vec::new();
        loop {
            let mut head = [0; 2];
            self.0.read_exact(&mut head)?;
            let mut n = u64::from(head[1] & 0x7f);
            if n == 126 {
                let mut b = [0; 2];
                self.0.read_exact(&mut b)?;
                n = u64::from(u16::from_be_bytes(b));
            } else if n == 127 {
                let mut b = [0; 8];
                self.0.read_exact(&mut b)?;
                n = u64::from_be_bytes(b);
            }
            ensure!(n < 1 << 28, "a message of {n} bytes");
            let mut data = vec![0; n as usize];
            self.0.read_exact(&mut data)?;
            match head[0] & 0x0f {
                8 => bail!("Edge hung up"),
                9 => self.frame(10, &data)?,
                10 => {}
                _ => {
                    all.extend(data);
                    if head[0] & 0x80 != 0 {
                        return Ok(all);
                    }
                }
            }
        }
    }
}
