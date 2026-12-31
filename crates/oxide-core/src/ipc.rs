//! Messages between the browser and a page's renderer, and their wire format.
//!
//! The renderer owns the page's DOM and JavaScript; the browser owns the network, the
//! cookie jar, styling, layout and painting. In single-process mode the same messages
//! travel over in-memory channels; in multi-process mode they're length-prefixed
//! `postcard` frames over the renderer's stdin/stdout.
//!
//! A renderer runs the documents of one origin: a page, and its same-origin frames. Every
//! message goes with the number of the document it's to or from (`(u64, ToPage)`,
//! `(u64, FromPage)`); the browser only hands out numbers of a renderer's own documents.
//!
//! The browser treats every frame from a renderer as hostile: decoding never panics,
//! a frame is only allocated as its bytes arrive, and trailing bytes are an error.

use std::io::{Read, Write};
use std::sync::Arc;

use oxide_css::ElementState;
use oxide_css::animate::{Control, Effect, MAX_EFFECTS, MAX_SCRIPT_SIZE, MAX_SEEN, MAX_SEEN_SIZE, Part, ScriptEffect, Seen, Target, Val};
use oxide_html::{Document, FormState, NodeId};
pub use oxide_js::Blob;
use oxide_js::{BodyPart, ChosenFile, FileId, HostAnswer, KeyInput, LogLevel, Source};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::page::PageScript;
use crate::picture::{Picture, PictureJob};

/// A text that no log or error shows.
#[derive(Clone, Serialize, Deserialize)]
pub struct Hidden(pub String);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hidden(…)")
    }
}

/// Input and replies for a page (browser → renderer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostMsg {
    /// The pointer is over this element (`None`: outside the page).
    PointerMove(Option<NodeId>),
    /// The pointer moved over the page, to this viewport position (CSS px).
    PointerPos(f32, f32),
    /// A button press / release over an element (button 0 is primary).
    PointerDown(Option<NodeId>, u16),
    PointerUp(Option<NodeId>, u16),
    /// A completed click on an element (already hit-tested by the UI).
    Click(NodeId),
    Key {
        down: bool,
        key: KeyInput,
    },
    /// Text to insert into the focused field (committed IME text).
    Text(String),
    /// Another page of the origin changed `localStorage`.
    StorageChanged(crate::storage::StorageChange),
    /// Something came of an [`Ask`], of the document's (0) or of this worker of its.
    Answer(u32, HostAnswer),
    /// The input method's composition (IME pre-edit text; `None`: it ended).
    Composition(Option<String>),
    /// Clipboard text the user pasted (Ctrl+V): a `paste` event, then an insertion.
    Paste(String),
    /// The answer to [`FromPage::Site`], and what the user does with a notification.
    Site(oxide_js::SiteSaid),
    /// The user picked option `index` (among all its options) in a `<select>`'s popup.
    SelectOption {
        node: NodeId,
        index: usize,
    },
    /// What the user chose for an `<input type=file>` (`None`: nothing, they closed the window).
    Files {
        node: NodeId,
        files: Option<Vec<ChosenFile>>,
    },
    /// Files dropped on the page at a viewport position (CSS px), over an element.
    DropFiles {
        node: Option<NodeId>,
        at: (f32, f32),
        files: Vec<ChosenFile>,
    },
    /// The picker of a control: the value it has now (`None`: as before), and whether it is
    /// closed.
    Picked {
        node: NodeId,
        value: Option<String>,
        done: bool,
    },
    /// What the user chose of their user names and passwords, for these fields.
    Fill(Vec<(NodeId, Hidden)>),
    /// A click (or drag, with `extend`) in the focused text field put the caret here.
    Caret {
        node: NodeId,
        caret: usize,
        extend: bool,
    },
    /// The user selected this much of the page's text, outside of fields (`None`: nothing is
    /// selected any more).
    Selection(Option<oxide_js::Ends>),
    /// The size it is shown at, and what the user wants of pages.
    Resize(oxide_css::media::MediaContext),
    Wants(oxide_js::Wants),
    ScriptLoaded(NodeId, String, Result<Source, String>),
    /// One of [`PageInit::scripts`] that wasn't there when the page started.
    PageScript {
        index: usize,
        source: Result<Source, String>,
    },
    /// The answer to [`FromPage::LoadModule`]: a module's URL and source.
    ModuleLoaded(String, Result<Source, String>),
    /// What became of an image a page shows (the answer to [`FromPage::LoadImage`], also
    /// sent for images the page didn't ask about): its intrinsic size, `None` if it failed.
    ImageLoaded {
        url: String,
        size: Option<(f32, f32)>,
        /// Layouts have it from this version of the page's pictures on.
        pictures: u64,
    },
    /// What became of a stylesheet a `<link>` wants (the answer to [`FromPage::LoadSheet`]).
    SheetLoaded {
        url: String,
        ok: bool,
    },
    /// Liveness probe from the broker's watchdog. The page loop answers with
    /// [`FromPage::Pong`] between tasks, so a script stuck in a loop never answers.
    Ping(u64),
    /// The browser laid the page out: where its elements are, and the page size. Geometry
    /// APIs answer from it. `revision` is the document's that was laid out, `pictures` the
    /// version of its pictures.
    Layout {
        revision: u64,
        pictures: u64,
        geometry: Arc<oxide_layout::Geometry>,
        width: f32,
        height: f32,
    },
    /// The page is scrolled to this position (CSS px).
    Scroll(f32, f32),
    /// An element is scrolled to this position (CSS px).
    ElementScroll(NodeId, f32, f32),
    /// The wheel turned over an element. With an `id` the browser waits for the page to
    /// say whether it may scroll ([`FromPage::WheelDone`]).
    Wheel {
        node: Option<NodeId>,
        delta: (f32, f32),
        mods: oxide_js::Modifiers,
        id: Option<u32>,
    },
    /// A `postMessage` from another window. `origin` is the sender's, as the browser
    /// knows it.
    Message {
        data: String,
        origin: String,
        source: oxide_js::MessageSource,
    },
    /// The lines around the caret of a text field, as it shows them, for the key that follows.
    Rows(NodeId, Vec<oxide_js::FieldRow>),
    /// A tab the page has opened is gone; 0: the page that opened this one is.
    WindowClosed(u32),
    /// The frame an `<iframe>` element shows has its document. `remote`: another origin's,
    /// which runs elsewhere (the renderer knows about its own), or none that could be had.
    FrameLoaded {
        node: NodeId,
        remote: bool,
    },
    /// Run code typed into the DevTools console; the renderer answers with
    /// [`FromPage::EvalResult`].
    Eval(String),
    /// The browser's clock for media element `player` in `epoch` (microseconds), and
    /// whether it is advancing.
    MediaClock {
        player: u32,
        epoch: u32,
        time: i64,
        playing: bool,
    },
    /// The answer to [`FromPage::MediaFetch`]: a byte range of a progressive media file.
    MediaData {
        player: u32,
        id: u32,
        result: Result<oxide_media::engine::MediaChunk, String>,
    },
    /// The page's fullscreen element is no longer shown fullscreen (the user left, or the
    /// browser refused the request).
    FullscreenExited,
    /// The user went to another history entry of this document's.
    Traverse(u32),
    /// A transition or animation event is due at `node` (`event` is its type, `name` the
    /// property or animation name, `elapsed` its `elapsedTime` in seconds).
    Motion {
        node: NodeId,
        part: Part,
        event: String,
        name: String,
        elapsed: f32,
    },
    /// The transitions and animations that run in the page, after this many of its updates
    /// (starting times are how long ago).
    Animations {
        after: u64,
        effects: Vec<(Target, Vec<Effect>)>,
    },
}

/// What a renderer starts with: the parsed page and its scripts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageInit {
    pub url: Url,
    /// The URL that names the document's origin, if that isn't opaque, and the one its
    /// relative URLs resolve against (see [`crate::origin`]).
    pub principal: Option<Url>,
    pub base: Url,
    pub no_scripts: bool,
    /// How many `<iframe>`s deep the page is shown (0: it is a tab's own).
    pub depth: u8,
    /// Another page opened the tab, and calls it this.
    pub opened: Option<String>,
    /// `history.state` of the entry it is loaded into, which its own origin once set there.
    pub state: Option<String>,
    /// The origin's `localStorage` items (`None`: an opaque origin, which gets none).
    pub local_storage: Option<Vec<(String, String)>>,
    pub document: Arc<Document>,
    pub media: oxide_css::media::MediaContext,
    pub wants: oxide_js::Wants,
    pub scripts: Arc<Vec<PageScript>>,
}

/// Browser → renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToPage {
    /// The document this is addressed to. The first one, 0, is what the renderer is for.
    Init(PageInit),
    /// A frame of an `<iframe>` element in document `parent`, of the same origin.
    Open {
        parent: u64,
        node: NodeId,
        init: PageInit,
    },
    /// The document is over.
    Close,
    Host(HostMsg),
    /// The answer to [`FromPage::GetCookie`].
    Cookie(String),
    /// The answer to [`FromPage::LoadScriptSync`] with the same id.
    Script(u64, Result<String, String>),
    /// The answer to [`FromPage::ReadFileSync`] with the same id.
    FileRead(u64, Option<Vec<u8>>),
    /// The answer to [`FromPage::GetSheetSync`]: the sheet's files, if it has loaded.
    Sheet(String, Option<Arc<Vec<oxide_css::sheets::SheetPart>>>),
    /// Something to do with a picture the browser fetched for the document.
    Picture(PictureJob),
    /// The answer to [`FromPage::ReadPictureSync`] with the same id.
    PictureRead(u64, Option<PicturePixels>),
}

/// A picture as a canvas draws it: premultiplied RGBA, the size of these, and the picture's
/// own in CSS px. `clean`: the page may read what it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PicturePixels {
    pub width: u32,
    pub height: u32,
    pub own: (f32, f32),
    pub pixels: Blob,
    pub clean: bool,
}

/// The body of a form a page submits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormPost {
    pub content_type: String,
    pub body: Vec<BodyPart>,
}

/// A script's `fetch()`, as the browser's network side needs it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchRequest {
    pub url: String,
    pub method: String,
    pub body: Option<Vec<BodyPart>>,
    pub headers: Vec<(String, String)>,
    pub mode: String,
    pub credentials: String,
    pub redirect: String,
    pub cache: String,
}

/// What a page or a worker asks of the network and its databases. It names what it asks for
/// by numbers of its own, which come with the [`HostAnswer`]s.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Ask {
    Fetch {
        id: u32,
        request: FetchRequest,
    },
    /// So much of a response has been used, and more may come.
    FetchTook {
        id: u32,
        bytes: u64,
    },
    FetchAbort {
        id: u32,
    },
    /// `new WebSocket(url, protocols)`.
    WsOpen {
        id: u32,
        url: String,
        protocols: Vec<String>,
    },
    WsSend {
        id: u32,
        data: oxide_js::WsData,
    },
    WsClose {
        id: u32,
        code: Option<u16>,
        reason: String,
    },
    Idb(oxide_js::idb::IdbAsk),
}

/// How the renderer process is confined (reported once at startup).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxReport {
    /// It has no network and no access to the user's files.
    pub app_container: bool,
    pub low_integrity: bool,
    pub privileges_dropped: bool,
    /// A probe write to the user's temp folder was refused.
    pub writes_blocked: bool,
}

impl SandboxReport {
    /// Whether the process may be given a page: everything the system offers holds.
    pub fn complete(&self) -> bool {
        !cfg!(windows) || (self.app_container && self.low_integrity && self.privileges_dropped && self.writes_blocked)
    }
}

/// What a page tells the window that shows it, about scrolling and the pointer. All of
/// it is untrusted, and only ever affects that page's own view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PointerAsk {
    /// A script scrolled an element, in the document of `revision`.
    ScrollElement { node: NodeId, x: f32, y: f32, revision: u64, smooth: bool },
    /// The elements whose `wheel` listeners may cancel scrolling: the wheel waits for the
    /// page over them, and nowhere else.
    WheelListeners(Vec<NodeId>),
    /// The answer to a [`HostMsg::Wheel`] with this id: whether the browser scrolls.
    WheelDone { id: u32, scroll: bool },
    /// The page handles the press itself: it selects no text.
    PressTaken,
    /// A script selected this much of the page's text (`None`: nothing is selected).
    Select(Option<oxide_js::Ends>),
}

/// What the lists among them take.
fn size_of_values(seen: &Seen) -> usize {
    seen.iter().flat_map(|(_, values)| values).map(|(_, v)| v.size()).sum()
}

/// What an update says about animations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MotionUpdate {
    /// Values scripts have seen since the last update: transitions start from there.
    pub seen: Seen,
    /// Everything `element.animate()` runs, if that changed.
    pub scripts: Option<Vec<ScriptEffect>>,
    /// What scripts did to transitions and CSS animations.
    pub controls: Vec<Control>,
}

impl MotionUpdate {
    /// Adds what an update before this one said, which nobody has acted on.
    pub fn follow(&mut self, before: MotionUpdate) {
        self.scripts = self.scripts.take().or(before.scripts);
        let after = std::mem::replace(&mut self.controls, before.controls);
        self.controls.extend(after);
        // (Of a flood of updates, the first do without.)
        self.controls.drain(..self.controls.len().saturating_sub(MAX_EFFECTS));
        if before.seen.is_empty() {
            return;
        }
        // What was seen first is where transitions start.
        let mut size = size_of_values(&self.seen);
        let mut seen: std::collections::HashMap<_, _> = std::mem::take(&mut self.seen).into_iter().collect();
        for (node, values) in before.seen {
            // Of a flood of updates, some do without: see [`Self::check`].
            size += values.iter().map(|(_, v)| v.size()).sum::<usize>();
            if size > 4 * MAX_SEEN_SIZE || seen.len() >= 4 * MAX_SEEN {
                break;
            }
            let known: &mut Vec<_> = seen.entry(node).or_default();
            known.retain(|(p, _)| !values.iter().any(|v| v.0 == *p));
            known.extend(values);
        }
        self.seen = seen.into_iter().collect();
    }

    /// Whether a page of `nodes` nodes can mean it (another process says so).
    pub fn check(&self, nodes: usize) -> Result<(), String> {
        let known = |n: NodeId| n.index() < nodes;
        let props = oxide_css::animate::Prop::ALL.len();
        let sound =
            |(n, values): &(NodeId, Vec<_>)| known(*n) && values.len() <= props && values.iter().all(|(_, v): &(_, Val)| v.is_sound());
        if self.seen.len() > 4 * MAX_SEEN || size_of_values(&self.seen) > 4 * MAX_SEEN_SIZE || !self.seen.iter().all(sound) {
            return Err("impossible values".into());
        }
        let scripts = self.scripts.as_deref().unwrap_or(&[]);
        let size: usize = scripts.iter().map(ScriptEffect::size).sum();
        if scripts.len() > MAX_EFFECTS || size > MAX_SCRIPT_SIZE || !scripts.iter().all(|s| known(s.node) && s.is_valid()) {
            return Err("impossible animations".into());
        }
        let controls = &self.controls;
        if controls.len() > MAX_EFFECTS || !controls.iter().all(|c| known(c.target.node) && c.is_valid()) {
            return Err("impossible times".into());
        }
        Ok(())
    }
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
        motion: MotionUpdate,
    },
    Navigate {
        url: String,
        post: Option<FormPost>,
        /// In place of the current history entry.
        replace: bool,
        /// The `sandbox` attribute of the frame's element, when the renderer has that too:
        /// the page may have set it just before navigating the frame.
        sandbox: Option<String>,
    },
    History(oxide_js::HistoryChange),
    /// `window.open()`, a link or form with a `target`.
    OpenTab(oxide_js::OpenTab),
    /// Something else for another window.
    TellWindow {
        target: oxide_js::MessageTarget,
        ask: oxide_js::WindowAsk,
    },
    /// A link with `download`: save what it leads to. `name`: what the page calls it.
    Download {
        url: String,
        name: String,
    },
    /// Save something the page made itself (a `blob:` or `data:` link with `download`).
    SaveData {
        name: String,
        mime: String,
        data: Vec<u8>,
    },
    /// The user clicked the page with the secondary button, and the page had no menu of its
    /// own for that: the addresses of the link and the picture there.
    Menu {
        link: Option<String>,
        image: Option<String>,
    },
    /// The document (0) or a worker of its asks for something: answered with
    /// [`HostMsg::Answer`]s.
    Ask(u32, Ask),
    /// This worker has ended.
    ClientLeft(u32),
    LoadScript {
        node: NodeId,
        url: String,
    },
    /// A module a `<script type=module>` graph imports: answered with
    /// [`HostMsg::ModuleLoaded`].
    LoadModule {
        url: String,
    },
    /// A script a worker needs now (its main script, `importScripts`, and modules): the
    /// asking thread blocks until [`ToPage::Script`] with the same id. Page and worker
    /// threads may ask at the same time, hence the ids.
    LoadScriptSync {
        id: u64,
        url: Url,
        module: bool,
        /// The one a worker begins with.
        main: bool,
    },
    /// An `<img>` shows this URL: fetch it and answer with [`HostMsg::ImageLoaded`].
    LoadImage(String),
    /// A `<link>` wants this stylesheet: fetch it and answer with [`HostMsg::SheetLoaded`].
    LoadSheet(String),
    /// The text of a stylesheet that has loaded, for `getComputedStyle` and `cssRules`:
    /// the renderer blocks until [`ToPage::Sheet`].
    GetSheetSync(String),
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
    /// The page's scripts used up the memory a page may have; the renderer has stopped.
    OutOfMemory,
    /// `scrollTo` / `scrollIntoView`: scroll the page to this position (CSS px).
    ScrollTo {
        x: f32,
        y: f32,
        smooth: bool,
    },
    /// Something about scrolling and the pointer that the browser's window handles.
    Pointer(PointerAsk),
    /// The value of a [`HostMsg::Eval`] (`Err`: what it threw).
    EvalResult(Result<String, String>),
    /// The user copied or cut text in the page: put it on the clipboard.
    Copy(String),
    /// Something that takes a click, or the user's yes.
    Site(oxide_js::SiteAsk),
    /// Show the picker of this control: a `<select>`'s options, a colour, a date, or the
    /// file window.
    OpenPicker(NodeId),
    /// Say at this field what is wrong with it.
    Complain {
        node: NodeId,
        text: String,
    },
    /// A piece of a file the user gave to one of the renderer's documents: the asking
    /// thread blocks until [`ToPage::FileRead`] with the same id.
    ReadFileSync {
        id: u64,
        file: FileId,
        start: u64,
        len: u64,
    },
    /// A `localStorage` write (`None` key: `clear()`; `None` value: removal).
    Storage {
        key: Option<String>,
        value: Option<String>,
    },
    /// Show this element fullscreen (`None`: leave fullscreen). Untrusted: the browser
    /// checks the node and requires a recent user gesture.
    Fullscreen(Option<NodeId>),
    /// What the browser's sink for media element `player` must do.
    MediaSink {
        player: u32,
        cmd: oxide_media::engine::SinkCmd,
    },
    /// A decoded picture for media element `player` (dropped unless `epoch` is current).
    MediaVideo {
        player: u32,
        epoch: u32,
        frame: oxide_media::decode::VideoFrame,
    },
    /// Decoded audio for media element `player`.
    MediaAudio {
        player: u32,
        epoch: u32,
        chunk: oxide_media::decode::AudioChunk,
    },
    /// Byte-range fetch `[start, end)` for progressive `<video src>` / `<audio src>`.
    /// Untrusted: the browser validates the URL scheme and caps the byte count.
    MediaFetch {
        player: u32,
        id: u32,
        url: String,
        start: u64,
        end: u64,
    },
    /// A `<canvas>` bitmap changed: premultiplied RGBA, `width * height * 4` bytes.
    Canvas {
        node: NodeId,
        width: u32,
        height: u32,
        pixels: Blob,
    },
    /// The answer to [`PictureJob::Decode`] with the same number (`None`: it is no picture).
    Picture(u64, Option<Box<Picture>>),
    /// A frame of a moving picture (the answer to [`PictureJob::Frames`]): premultiplied RGBA
    /// of the picture's size, shown for `delay` ms.
    Frame {
        id: u64,
        index: u32,
        delay: u32,
        pixels: Blob,
    },
    /// There are only so many (0: it is gone).
    FrameEnd {
        id: u64,
        total: u32,
    },
    /// The pixels of a picture the page shows, for a canvas (`url` as in
    /// [`FromPage::LoadImage`]): the asking thread blocks until [`ToPage::PictureRead`].
    ReadPictureSync {
        id: u64,
        url: String,
    },
    /// `postMessage` to another window: routed (and origin-checked) by the browser.
    PostMessage {
        target: oxide_js::MessageTarget,
        data: String,
        target_origin: String,
    },
}

/// Frames larger than this are refused (a corrupt or hostile length prefix).
const MAX_FRAME: u32 = 512 * 1024 * 1024;
/// The same for what a renderer sends. The largest thing it has to is a canvas's pixels.
pub(crate) const MAX_FROM_PAGE: u32 = 128 * 1024 * 1024;

/// `msg` with its length in front.
pub(crate) fn frame<T: Serialize>(msg: &T) -> std::io::Result<Vec<u8>> {
    let mut bytes = postcard::to_extend(msg, vec![0; 4]).map_err(std::io::Error::other)?;
    let len = u32::try_from(bytes.len() - 4).map_err(|_| std::io::Error::other("frame too large"))?;
    bytes[..4].copy_from_slice(&len.to_le_bytes());
    Ok(bytes)
}

pub fn write_frame<T: Serialize>(w: &mut impl Write, msg: &T) -> std::io::Result<()> {
    w.write_all(&frame(msg)?)?;
    w.flush()
}

/// Reads one frame; `Ok(None)` at a clean end of stream.
pub fn read_frame<T: for<'de> Deserialize<'de>>(r: &mut impl Read) -> std::io::Result<Option<T>> {
    Ok(read_sized(r, MAX_FRAME)?.map(|(msg, _)| msg))
}

/// [`read_frame`], at most `most` bytes; also says how many there were.
pub(crate) fn read_sized<T: for<'de> Deserialize<'de>>(r: &mut impl Read, most: u32) -> std::io::Result<Option<(T, usize)>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len);
    if len > most {
        return Err(std::io::Error::other(format!("frame of {len} bytes refused")));
    }
    // Grow with the data actually sent, so a large length prefix alone allocates nothing.
    let mut buf = Vec::new();
    r.take(u64::from(len)).read_to_end(&mut buf)?;
    if buf.len() != len as usize {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated frame"));
    }
    decode(&buf).map(|msg| Some((msg, buf.len())))
}

/// Decodes one frame body; the whole body must be one message.
fn decode<T: for<'de> Deserialize<'de>>(buf: &[u8]) -> std::io::Result<T> {
    let (msg, rest) = postcard::take_from_bytes(buf).map_err(std::io::Error::other)?;
    if !rest.is_empty() {
        return Err(std::io::Error::other(format!("{} unexpected bytes after the message", rest.len())));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use oxide_js::idb::{IdbAsk, IdbOp};

    use super::*;

    #[test]
    fn frames_round_trip() {
        let doc = Arc::new(oxide_html::parse("<p id=x>hello</p>"));
        let msg = FromPage::Update {
            document: Some(doc.clone()),
            url: Url::parse("https://example.test/").unwrap(),
            state: ElementState { hover: Some(NodeId(3)), ..Default::default() },
            form: FormState::default(),
            motion: MotionUpdate::default(),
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

    /// A tiny deterministic PRNG (xorshift64*), so failures reproduce.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    /// Whatever a compromised renderer sends, the browser's decoder returns an error
    /// or a message: it never panics and never trusts a length it wasn't given bytes for.
    #[test]
    fn hostile_frames_are_rejected_without_panicking() {
        let doc = Arc::new(oxide_html::parse("<ul><li class=a>one<li>two</ul><script>x()</script>"));
        let samples = [
            FromPage::Update {
                document: Some(doc),
                motion: MotionUpdate::default(),
                url: Url::parse("https://example.test/a?b#c").unwrap(),
                state: ElementState { hover: Some(NodeId(4)), ..Default::default() },
                form: FormState::default(),
            },
            FromPage::Ask(
                2,
                Ask::Fetch {
                    id: 7,
                    request: FetchRequest {
                        url: "https://api.example.test/".into(),
                        method: "POST".into(),
                        body: Some(vec![BodyPart::Bytes(vec![1, 2, 3]), BodyPart::File { id: FileId(9), start: 1, len: 2 }]),
                        headers: vec![("x-a".into(), "b".into())],
                        mode: "cors".into(),
                        credentials: "include".into(),
                        redirect: "follow".into(),
                        cache: "default".into(),
                    },
                },
            ),
            FromPage::Ask(0, Ask::Idb(IdbAsk::Do { tx: 1, req: 2, op: IdbOp::Clear { store: 3 } })),
            FromPage::Log(LogLevel::Error, "boom".into()),
            FromPage::Pong(u64::MAX),
        ];
        let valid: Vec<Vec<u8>> = samples.iter().map(|m| postcard::to_stdvec(m).unwrap()).collect();
        let mut rng = Rng(0x0DDB_1A5E_5BAD_5EED);
        let mut accepted = 0;
        for round in 0..20_000 {
            let base = &valid[round % valid.len()];
            let mut body = base.clone();
            match rng.below(4) {
                // Flip a few bytes.
                0 => {
                    for _ in 0..1 + rng.below(4) {
                        let i = rng.below(body.len());
                        body[i] ^= 1 << rng.below(8);
                    }
                }
                // Truncate.
                1 => body.truncate(rng.below(body.len())),
                // Append junk.
                2 => body.extend((0..1 + rng.below(8)).map(|_| rng.next() as u8)),
                // Pure noise.
                _ => body = (0..rng.below(64)).map(|_| rng.next() as u8).collect(),
            }
            let frame = framed(&body);
            if let Ok(Some(_)) = read_frame::<FromPage>(&mut &frame[..]) {
                accepted += 1;
            }
            // A length prefix that promises more than is sent is an error, not a hang.
            let mut short = framed(&body);
            short[..4].copy_from_slice(&(body.len() as u32 + 1 + rng.below(1 << 20) as u32).to_le_bytes());
            assert!(read_frame::<FromPage>(&mut &short[..]).is_err());
        }
        // Some mutations still decode (flipping a byte inside a string is a valid message);
        // the point is that none panicked.
        assert!(accepted < 20_000);
        // Trailing bytes after a valid message are refused.
        let mut extra = valid[2].clone();
        extra.push(0);
        assert!(read_frame::<FromPage>(&mut &framed(&extra)[..]).is_err());
    }
}
