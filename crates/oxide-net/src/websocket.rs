//! WebSocket client connections (RFC 6455) for pages.
//!
//! The browser opens and owns every socket; renderers only see messages. A connection
//! follows the same rules as the page's other requests: the HTTPS policy (`ws:` becomes
//! `wss:` under HTTPS-Only), the page's cookies partitioned by its top-level site, an
//! `Origin` header naming the page's real origin, and Oxide's user agent. TLS uses the
//! same provider and roots as the HTTP client; tungstenite only does the framing.

use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;

use crate::{Asker, NetClient, NetError, USER_AGENT};

/// Largest message a page may send or receive.
pub const MAX_MESSAGE: usize = 64 << 20;

/// A byte stream: plain TCP or TLS.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

pub type Socket = WebSocketStream<Pin<Box<dyn Io>>>;

/// An open connection, with what the server agreed to.
pub struct Connection {
    pub socket: Socket,
    /// The subprotocol the server picked (empty: none).
    pub protocol: String,
    /// The extensions the server enabled (`Sec-WebSocket-Extensions`).
    pub extensions: String,
    /// The URL actually connected to (after the HTTPS policy).
    pub url: Url,
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            Arc::new(
                rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .expect("the provider supports the default TLS versions")
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        })
        .clone()
}

/// What the page sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    Text(String),
    Binary(Vec<u8>),
    /// Start the closing handshake (`None`: no status code).
    Close(Option<u16>, String),
}

/// What reaches the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    Text(String),
    Binary(Vec<u8>),
    /// The connection ended: the close code and reason, and whether the closing
    /// handshake completed (`false`: it broke off, code 1006).
    Closed {
        code: u16,
        reason: String,
        clean: bool,
    },
}

impl Connection {
    /// Runs the connection until it closes: messages from `out` are sent, messages
    /// received go to `on_in`, which is told last how it ended. If `out` closes (the
    /// page went away), the connection closes with 1001 "going away". What comes with a
    /// message (`T`) is dropped once it is sent.
    pub async fn pump<T>(self, mut out: tokio::sync::mpsc::UnboundedReceiver<(Outgoing, T)>, mut on_in: impl FnMut(Incoming)) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

        let mut socket = self.socket;
        let mut closing: Option<tokio::time::Instant> = None;
        let close_frame = |code: Option<u16>, reason: String| code.map(|c| CloseFrame { code: CloseCode::from(c), reason: reason.into() });
        loop {
            let deadline = closing.map(|t| t + Duration::from_secs(5));
            tokio::select! {
                cmd = out.recv(), if closing.is_none() => {
                    let (cmd, _held) = cmd.map_or((None, None), |(c, t)| (Some(c), Some(t)));
                    let sent = match cmd {
                        Some(Outgoing::Text(t)) => socket.send(Message::Text(t.into())).await,
                        Some(Outgoing::Binary(b)) => socket.send(Message::Binary(b.into())).await,
                        Some(Outgoing::Close(code, reason)) => {
                            closing = Some(tokio::time::Instant::now());
                            socket.send(Message::Close(close_frame(code, reason))).await
                        }
                        None => {
                            let _ = socket.send(Message::Close(close_frame(Some(1001), String::new()))).await;
                            return;
                        }
                    };
                    if sent.is_err() {
                        on_in(Incoming::Closed { code: 1006, reason: String::new(), clean: false });
                        return;
                    }
                }
                msg = socket.next() => match msg {
                    Some(Ok(Message::Text(t))) => on_in(Incoming::Text(t.to_string())),
                    Some(Ok(Message::Binary(b))) => on_in(Incoming::Binary(b.to_vec())),
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame.map_or((1005, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                        // Answer the server's close (tungstenite queues the reply).
                        let _ = socket.flush().await;
                        on_in(Incoming::Closed { code, reason, clean: true });
                        return;
                    }
                    Some(Ok(_)) => {} // ping/pong (answered by tungstenite), raw frames
                    Some(Err(_)) | None => {
                        on_in(Incoming::Closed { code: 1006, reason: String::new(), clean: false });
                        return;
                    }
                },
                _ = async { tokio::time::sleep_until(deadline.expect("guarded")).await }, if deadline.is_some() => {
                    // The server never answered our close.
                    on_in(Incoming::Closed { code: 1006, reason: String::new(), clean: false });
                    return;
                }
            }
        }
    }
}

/// The `http(s):` URL a `ws(s):` URL stands for (cookies and the HTTPS policy use it).
fn http_equivalent(url: &Url) -> Result<Url, NetError> {
    let mut u = url.clone();
    let scheme = match url.scheme() {
        "ws" | "http" => "http",
        "wss" | "https" => "https",
        other => return Err(NetError::UnsupportedScheme(other.to_string())),
    };
    u.set_scheme(scheme).map_err(|_| NetError::InvalidUrl(url.to_string()))?;
    Ok(u)
}

impl NetClient {
    /// Opens a WebSocket to `url` for a page of `origin` (its serialized origin), the
    /// document `by`, offering `protocols`.
    pub async fn websocket(&self, url: &Url, protocols: &[String], origin: &str, by: &Asker) -> Result<Connection, NetError> {
        let http = self.upgrade(http_equivalent(url)?, Some(&by.top))?;
        let secure = http.scheme() == "https";
        let mut ws_url = http.clone();
        ws_url.set_scheme(if secure { "wss" } else { "ws" }).map_err(|_| NetError::InvalidUrl(url.to_string()))?;
        ws_url.set_fragment(None);
        if let crate::filter::Verdict::Blocked(why) =
            self.judged(&ws_url, crate::Destination::Socket, (Some(&by.top), Some(&by.document)), &http::Method::GET).await
        {
            self.report_blocked(&ws_url, why);
            return Err(NetError::Blocked);
        }
        let host = http.host_str().ok_or_else(|| NetError::InvalidUrl(url.to_string()))?.to_string();
        let port = http.port_or_known_default().unwrap_or(if secure { 443 } else { 80 });

        let tcp = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect((host.trim_matches(['[', ']']), port)))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|e| NetError::Connect(e.to_string()))?;
        let _ = tcp.set_nodelay(true);
        let stream: Pin<Box<dyn Io>> = if secure {
            let name = rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_string())
                .map_err(|e| NetError::InvalidUrl(e.to_string()))?;
            let tls = tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp).await.map_err(|e| NetError::Tls(e.to_string()))?;
            Box::pin(tls)
        } else {
            Box::pin(tcp)
        };

        let mut req = ws_url.as_str().into_client_request().map_err(|e| NetError::InvalidUrl(e.to_string()))?;
        let headers = req.headers_mut();
        let value = |s: &str| HeaderValue::from_str(s).map_err(|e| NetError::Http(e.to_string()));
        headers.insert("user-agent", HeaderValue::from_static(USER_AGENT));
        headers.insert("origin", value(origin)?);
        if !protocols.is_empty() {
            headers.insert("sec-websocket-protocol", value(&protocols.join(", "))?);
        }
        if let Some(c) = self.cookie_header(&http, by) {
            headers.insert("cookie", value(&c)?);
        }
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_MESSAGE);
        config.max_frame_size = Some(MAX_MESSAGE);
        let (socket, resp) =
            tokio::time::timeout(Duration::from_secs(30), tokio_tungstenite::client_async_with_config(req, stream, Some(config)))
                .await
                .map_err(|_| NetError::Timeout)?
                .map_err(|e| NetError::Http(e.to_string()))?;

        for c in resp.headers().get_all("set-cookie") {
            if let Ok(c) = c.to_str() {
                self.store_cookie(&http, by, c);
            }
        }
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_string();
        let protocol = header("sec-websocket-protocol");
        // A server may only pick one of the offered subprotocols (RFC 6455 §4.1).
        if !protocol.is_empty() && !protocols.contains(&protocol) {
            return Err(NetError::Http(format!("the server chose an unrequested subprotocol \"{protocol}\"")));
        }
        Ok(Connection { socket, protocol, extensions: header("sec-websocket-extensions"), url: ws_url })
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::HttpsMode;

    #[tokio::test]
    async fn connects_sends_cookies_and_exchanges_messages() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut seen = (String::new(), String::new());
            let callback = |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                            mut resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                seen = (
                    req.headers().get("origin").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default(),
                    req.headers().get("cookie").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default(),
                );
                resp.headers_mut().insert("sec-websocket-protocol", "chat".parse().unwrap());
                Ok(resp)
            };
            let mut ws = tokio_tungstenite::accept_hdr_async(tcp, callback).await.unwrap();
            while let Some(Ok(m)) = ws.next().await {
                match m {
                    Message::Text(t) => ws.send(Message::Text(format!("echo {t}").into())).await.unwrap(),
                    Message::Binary(b) => ws.send(Message::Binary(b)).await.unwrap(),
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            seen
        });
        let net = NetClient::new(HttpsMode::Permissive);
        let top = Url::parse(&format!("http://{addr}/page")).unwrap();
        let page = Asker::page(&top);
        net.store_cookie(&top, &page, "sid=42; SameSite=Strict");
        let url = Url::parse(&format!("ws://{addr}/socket")).unwrap();
        let mut conn = net.websocket(&url, &["chat".into(), "other".into()], "http://example.test", &page).await.unwrap();
        assert_eq!(conn.protocol, "chat");
        conn.socket.send(Message::Text("hi".into())).await.unwrap();
        assert_eq!(conn.socket.next().await.unwrap().unwrap(), Message::Text("echo hi".into()));
        conn.socket.send(Message::Binary(vec![0, 255, 7].into())).await.unwrap();
        assert_eq!(conn.socket.next().await.unwrap().unwrap(), Message::Binary(vec![0, 255, 7].into()));
        conn.socket.close(None).await.unwrap();
        let (origin, cookie) = server.await.unwrap();
        assert_eq!(origin, "http://example.test");
        assert_eq!(cookie, "sid=42");
    }

    #[tokio::test]
    async fn https_only_upgrades_ws_and_refuses_other_schemes() {
        let net = NetClient::new(HttpsMode::HttpsOnly);
        let top = Asker::page(&Url::parse("https://a.test/").unwrap());
        let bad = net.websocket(&Url::parse("ftp://a.test/").unwrap(), &[], "https://a.test", &top).await;
        assert!(matches!(bad, Err(NetError::UnsupportedScheme(_))));
        assert_eq!(
            net.upgrade(http_equivalent(&Url::parse("ws://a.test:80/x").unwrap()).unwrap(), None).unwrap().as_str(),
            "https://a.test/x"
        );
    }
}
