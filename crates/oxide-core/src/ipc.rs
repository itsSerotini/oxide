//! Messages between the browser and a page's renderer, and their wire format.
//!
//! The renderer owns the page's DOM and JavaScript; the browser owns the network, the
//! cookie jar, styling, layout and painting. In single-process mode the same messages
//! travel over in-memory channels; in multi-process mode they're length-prefixed
//! `bincode` frames over the renderer's stdin/stdout.

use std::io::{Read, Write};
use std::sync::Arc;

use oxide_css::ElementState;
use oxide_html::{Document, FormState, NodeId};
use oxide_js::{FetchResponse, KeyInput, LogLevel};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::PostBody;
use crate::page::PageScript;

/// Input and replies for a page (browser → renderer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostMsg {
    /// The pointer is over this element (`None`: outside the page).
    PointerMove(Option<NodeId>),
    /// A button press / release over an element (button 0 is primary).
    PointerDown(Option<NodeId>, u16),
    PointerUp(Option<NodeId>, u16),
    /// A completed click on an element (already hit-tested by the UI).
    Click(NodeId),
    Key {
        down: bool,
        key: KeyInput,
    },
    /// Text to insert into the focused field (paste).
    Text(String),
    Resize(f32, f32),
    FetchDone(u32, Result<FetchResponse, String>),
    ScriptLoaded(NodeId, String, Result<String, String>),
    /// Liveness probe from the broker's watchdog. The page loop answers with
    /// [`FromPage::Pong`] between tasks, so a script stuck in a loop never answers.
    Ping(u64),
}

/// What a renderer starts with: the parsed page and its scripts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageInit {
    pub url: Url,
    pub document: Arc<Document>,
    pub viewport: (f32, f32),
    pub scripts: Arc<Vec<PageScript>>,
}

/// Browser → renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToPage {
    Init(PageInit),
    Host(HostMsg),
    /// The answer to [`FromPage::GetCookie`].
    Cookie(String),
}

/// A script's `fetch()`, as the browser's network side needs it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchRequest {
    pub url: String,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub mode: String,
    pub credentials: String,
}

/// How the renderer process is confined (reported once at startup).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxReport {
    pub low_integrity: bool,
    pub privileges_dropped: bool,
    /// A probe write to the user's temp folder was refused.
    pub writes_blocked: bool,
}

/// Renderer → browser.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FromPage {
    /// The renderer is up; how it's sandboxed.
    Ready(SandboxReport),
    /// The page changed: a new DOM (after mutations) and/or new interaction state. The
    /// browser restyles and lays it out.
    Update {
        document: Option<Arc<Document>>,
        url: Url,
        state: ElementState,
        form: FormState,
    },
    Navigate {
        url: String,
        post: Option<PostBody>,
    },
    Fetch {
        id: u32,
        request: FetchRequest,
    },
    LoadScript {
        node: NodeId,
        url: String,
    },
    /// `document.cookie` read: the browser answers with [`ToPage::Cookie`].
    GetCookie(Url),
    SetCookie(Url, String),
    Log(LogLevel, String),
    ScriptsRan {
        count: usize,
        ms: u64,
    },
    /// The answer to [`HostMsg::Ping`].
    Pong(u64),
}

/// Frames larger than this are refused (a corrupt or hostile length prefix).
const MAX_FRAME: u32 = 512 * 1024 * 1024;

pub fn write_frame<T: Serialize>(w: &mut impl Write, msg: &T) -> std::io::Result<()> {
    let bytes = bincode::serialize(msg).map_err(std::io::Error::other)?;
    let len = u32::try_from(bytes.len()).map_err(|_| std::io::Error::other("frame too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}

/// Reads one frame; `Ok(None)` at a clean end of stream.
pub fn read_frame<T: for<'de> Deserialize<'de>>(r: &mut impl Read) -> std::io::Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME {
        return Err(std::io::Error::other(format!("frame of {len} bytes refused")));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    bincode::deserialize(&buf).map(Some).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let doc = Arc::new(oxide_html::parse("<p id=x>hello</p>"));
        let msg = FromPage::Update {
            document: Some(doc.clone()),
            url: Url::parse("https://example.test/").unwrap(),
            state: ElementState { hover: Some(NodeId(3)), ..Default::default() },
            form: FormState::default(),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).unwrap();
        write_frame(&mut buf, &FromPage::Log(LogLevel::Warn, "w".into())).unwrap();
        let mut r = &buf[..];
        let FromPage::Update { document: Some(d), state, .. } = read_frame::<FromPage>(&mut r).unwrap().unwrap() else { panic!() };
        assert_eq!(Document::serialize(&d, Document::ROOT, false), Document::serialize(&doc, Document::ROOT, false));
        assert_eq!(state.hover, Some(NodeId(3)));
        assert!(matches!(read_frame::<FromPage>(&mut r).unwrap(), Some(FromPage::Log(LogLevel::Warn, _))));
        assert!(read_frame::<FromPage>(&mut r).unwrap().is_none(), "clean end of stream");
        // A hostile length prefix is refused, not allocated.
        let mut bad = &[0xff, 0xff, 0xff, 0xff][..];
        assert!(read_frame::<FromPage>(&mut bad).is_err());
    }
}
