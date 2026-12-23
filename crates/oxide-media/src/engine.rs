//! The renderer's media engine: Media Source Extensions' source buffers, one decode thread
//! per playing element, and the element's state (ready state, buffered ranges, stalls,
//! end of stream). The page thread drives it with [`Command`]s and browser clock reports;
//! it answers the page with [`Event`]s and sends decoded output and [`SinkCmd`]s towards the
//! browser through an [`Output`]. HANDOFF §6f has the architecture.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::buffer::{Ranges, TrackBuffer, intersect};
use crate::decode::{AudioChunk, AudioDecoder, VideoDecoder, VideoFrame};
use crate::mime::{Caps, ContentType};
use crate::mp4::{CodecConfig, Micros, Parsed, Sample, SegmentParser, Track, TrackKind};
use crate::progressive::{Progressive, Step};
use crate::{Container, webm};

pub type PlayerId = u32;

/// How far ahead of the clock the decode thread works.
const VIDEO_AHEAD: Micros = 1_000_000;
const AUDIO_AHEAD: Micros = 2_000_000;
/// Buffered time ahead of the position for `HAVE_FUTURE_DATA` / `HAVE_ENOUGH_DATA`.
const FUTURE: Micros = 500_000;
const ENOUGH: Micros = 2_000_000;
/// Per source buffer, like Chrome (150 MB video, 12 MB audio).
pub(crate) const VIDEO_BUDGET: usize = 150 << 20;
pub(crate) const AUDIO_BUDGET: usize = 12 << 20;

/// What the page asks of the engine (ids are the page's own; times are seconds as in JS).
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Media element `player` (DOM node `node`) uses MediaSource `ms` as its source.
    AttachSource {
        player: PlayerId,
        node: u64,
        ms: u32,
    },
    /// Media element `player` (DOM node `node`) plays a progressive file at `url`.
    AttachUrl {
        player: PlayerId,
        node: u64,
        url: String,
    },
    /// The element dropped its source or went away.
    Detach {
        player: PlayerId,
    },
    AddSourceBuffer {
        ms: u32,
        sb: u32,
        mime: String,
    },
    /// `SourceBuffer.changeType`: what is appended next is of this type.
    ChangeType {
        sb: u32,
        mime: String,
    },
    RemoveSourceBuffer {
        sb: u32,
    },
    Append {
        sb: u32,
        data: Vec<u8>,
    },
    Remove {
        sb: u32,
        start: f64,
        end: f64,
    },
    Abort {
        sb: u32,
    },
    SetTimestampOffset {
        sb: u32,
        offset: f64,
    },
    SetAppendWindow {
        sb: u32,
        start: f64,
        end: f64,
    },
    SetDuration {
        ms: u32,
        duration: f64,
    },
    EndOfStream {
        ms: u32,
    },
    Play {
        player: PlayerId,
    },
    Pause {
        player: PlayerId,
    },
    Seek {
        player: PlayerId,
        time: f64,
    },
    SetVolume {
        player: PlayerId,
        volume: f64,
        muted: bool,
    },
    SetRate {
        player: PlayerId,
        rate: f64,
    },
}

/// What an init segment declared, for the page (`duration` NaN when unknown).
#[derive(Debug, Clone, PartialEq)]
pub struct InitInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub has_video: bool,
    pub has_audio: bool,
}

/// What the engine tells the page.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// An append finished: the buffer's ranges, the init segment it contained, or the
    /// parse/decode error that ends the stream (MSE's append error).
    Appended {
        sb: u32,
        buffered: Vec<(f64, f64)>,
        init: Option<InitInfo>,
        error: Option<String>,
    },
    Removed {
        sb: u32,
        buffered: Vec<(f64, f64)>,
    },
    /// The element's ready state and buffered ranges changed.
    State {
        player: PlayerId,
        ready: u8,
        buffered: Vec<(f64, f64)>,
    },
    /// The intrinsic video size (from decoded pictures).
    Resize {
        player: PlayerId,
        width: u32,
        height: u32,
    },
    /// The browser's clock for the element; `playing`: it is advancing.
    Time {
        player: PlayerId,
        time: f64,
        playing: bool,
    },
    /// A seek finished: the position has data.
    Seeked {
        player: PlayerId,
        time: f64,
    },
    /// Playback reached the end of the stream.
    Ended {
        player: PlayerId,
    },
    /// A decode error (`MEDIA_ERR_DECODE`).
    Error {
        player: PlayerId,
        message: String,
    },
    /// Metadata from a progressive media file (duration, intrinsic size, tracks).
    LoadedMeta {
        player: PlayerId,
        info: InitInfo,
    },
    /// A file that didn't say how long it is ended at this time.
    Duration {
        player: PlayerId,
        duration: f64,
    },
    /// A progressive media URL couldn't be loaded or isn't a supported format
    /// (`MEDIA_ERR_SRC_NOT_SUPPORTED`).
    Unsupported {
        player: PlayerId,
        message: String,
    },
}

/// A byte range of a progressive media file, returned by the browser in answer to
/// [`Output::fetch`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaChunk {
    /// Byte offset in the resource where `data` begins.
    pub offset: u64,
    /// Total length of the resource in bytes, if the server reported it.
    pub total: Option<u64>,
    /// The returned bytes (may be empty at/past EOF).
    pub data: Vec<u8>,
}

/// What the browser's sink for an element must do. Timestamps are microseconds.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SinkCmd {
    /// The element (DOM node `node`) will show frames.
    Open {
        node: u64,
    },
    /// A new position: output of older epochs is dropped; the clock starts at `time`.
    Start {
        epoch: u32,
        time: Micros,
        has_audio: bool,
    },
    Play,
    Pause,
    /// Hold the clock (underrun) or release it.
    Stall(bool),
    Rate(f64),
    /// Effective volume, 0–1 (0 when muted).
    Volume(f32),
    /// No data after `end`: the clock stops there.
    End(Micros),
    Close,
}

/// Where the engine's output goes. `event` reaches the page thread; the others go to the
/// browser process.
pub trait Output: Send + Sync {
    fn event(&self, e: Event);
    fn sink(&self, player: PlayerId, cmd: SinkCmd);
    fn video(&self, player: PlayerId, epoch: u32, frame: VideoFrame);
    fn audio(&self, player: PlayerId, epoch: u32, chunk: AudioChunk);
    /// Requests bytes `[start, end)` of `url` for progressive playback; answered via
    /// [`Engine::media_data`].
    fn fetch(&self, player: PlayerId, id: u32, url: String, start: u64, end: u64) {
        let _ = (player, id, url, start, end);
    }
}

pub(crate) fn secs(t: Micros) -> f64 {
    t as f64 / 1e6
}

fn micros(t: f64) -> Micros {
    if t.is_nan() {
        0
    } else if t >= 9.2e12 {
        Micros::MAX
    } else if t <= -9.2e12 {
        Micros::MIN
    } else {
        (t * 1e6).round() as Micros
    }
}

fn ranges_secs(r: &Ranges) -> Vec<(f64, f64)> {
    r.iter().map(|&(s, e)| (secs(s), secs(e))).collect()
}

/// One track of one source buffer, as the player sees it.
pub(crate) struct Slot {
    pub(crate) sb: u32,
    pub(crate) kind: TrackKind,
    /// Track info of each init segment seen (index = `Sample::config`).
    pub(crate) configs: Vec<Arc<Track>>,
    pub(crate) buf: TrackBuffer,
}

impl Slot {
    /// The track's number in the init segment that frames with this config belong to.
    fn track_of(&self, config: u32) -> Option<u32> {
        self.configs.get((config as usize).checked_sub(1)?).map(|t| t.id)
    }
}

/// A player's state, shared with its decode thread.
pub(crate) struct PState {
    pub(crate) slots: Vec<Slot>,
    /// Source buffers attached that haven't had an init segment yet.
    pub(crate) waiting_init: Vec<u32>,
    pub(crate) paused: bool,
    pub(crate) position: Micros,
    pub(crate) epoch: u32,
    pub(crate) eos: bool,
    pub(crate) closed: bool,
    pub(crate) stalled: bool,
    pub(crate) ended: bool,
    pub(crate) seeking: bool,
    /// How far each kind has been decoded (presentation time), this epoch.
    pub(crate) video_front: Micros,
    pub(crate) audio_front: Micros,
    /// A decode error stops the thread.
    pub(crate) failed: bool,
}

struct Shared {
    m: Mutex<PState>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, PState> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Player {
    ms: Option<u32>,
    progressive: Option<Progressive>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Last state sent to the page.
    ready: u8,
    buffered: Ranges,
}

struct Source {
    player: Option<PlayerId>,
    sbs: Vec<u32>,
}

/// The parser of a source buffer's container.
enum Demuxer {
    Mp4(SegmentParser),
    WebM(Box<webm::Parser>),
}

impl Demuxer {
    fn of(mime: &str) -> Self {
        match ContentType::parse(mime).and_then(|t| t.container()) {
            Some(Container::WebM) => Demuxer::WebM(Box::default()),
            _ => Demuxer::Mp4(SegmentParser::new()),
        }
    }

    fn push(&mut self, data: &[u8]) -> Result<Vec<Parsed>, String> {
        match self {
            Demuxer::Mp4(p) => p.push(data),
            Demuxer::WebM(p) => p.push(data),
        }
        .map_err(|e| e.to_string())
    }

    fn reset(&mut self) {
        match self {
            Demuxer::Mp4(p) => p.reset(),
            Demuxer::WebM(p) => p.reset(),
        }
    }
}

struct Buffer {
    ms: u32,
    parser: Demuxer,
    offset: Micros,
    window: (Micros, Micros),
    /// Init segments seen (the config id the next samples get).
    generation: u32,
    /// The last init segment had a single track: whatever a fragment calls it, it is that.
    one_track: bool,
    failed: bool,
}

pub struct Engine {
    caps: Caps,
    out: Arc<dyn Output>,
    sources: HashMap<u32, Source>,
    buffers: HashMap<u32, Buffer>,
    players: HashMap<PlayerId, Player>,
}

impl Engine {
    pub fn new(caps: Caps, out: Arc<dyn Output>) -> Self {
        Engine { caps, out, sources: HashMap::new(), buffers: HashMap::new(), players: HashMap::new() }
    }

    pub fn caps(&self) -> &Caps {
        &self.caps
    }

    pub fn command(&mut self, cmd: Command) {
        match cmd {
            Command::AttachSource { player, node, ms } => self.attach(player, node, ms),
            Command::AttachUrl { player, node, url } => self.attach_url(player, node, url),
            Command::Detach { player } => self.detach(player),
            Command::AddSourceBuffer { ms, sb, mime } => {
                let ok = crate::mime::is_type_supported(&mime, &self.caps) && ContentType::parse(&mime).is_some();
                if !ok {
                    return;
                }
                let src = self.sources.entry(ms).or_insert(Source { player: None, sbs: Vec::new() });
                src.sbs.push(sb);
                self.buffers.insert(
                    sb,
                    Buffer {
                        ms,
                        parser: Demuxer::of(&mime),
                        offset: 0,
                        window: (0, Micros::MAX),
                        generation: 0,
                        one_track: false,
                        failed: false,
                    },
                );
                if let Some(p) = src.player.and_then(|p| self.players.get(&p)) {
                    p.shared.lock().waiting_init.push(sb);
                }
            }
            Command::ChangeType { sb, mime } => {
                self.release_held(|b, _| b == sb);
                self.require_key(sb);
                if let Some(b) = self.buffers.get_mut(&sb)
                    && crate::mime::is_type_supported(&mime, &self.caps)
                {
                    b.parser = Demuxer::of(&mime);
                }
            }
            Command::RemoveSourceBuffer { sb } => {
                if let Some(b) = self.buffers.remove(&sb) {
                    if let Some(src) = self.sources.get_mut(&b.ms) {
                        src.sbs.retain(|&s| s != sb);
                    }
                    if let Some(p) = self.player_of(b.ms) {
                        let mut st = p.shared.lock();
                        st.slots.retain(|s| s.sb != sb);
                        st.waiting_init.retain(|&s| s != sb);
                    }
                }
            }
            Command::Append { sb, data } => self.append(sb, &data),
            Command::Remove { sb, start, end } => {
                let ms = self.buffers.get(&sb).map(|b| b.ms);
                let mut buffered = Vec::new();
                if let Some(p) = ms.and_then(|ms| self.player_of(ms)) {
                    let mut st = p.shared.lock();
                    let mut ranges = None;
                    for s in st.slots.iter_mut().filter(|s| s.sb == sb) {
                        s.buf.remove(micros(start), micros(end));
                        s.buf.require_key();
                        let r = s.buf.buffered();
                        ranges = Some(match ranges {
                            None => r,
                            Some(prev) => intersect(&prev, &r),
                        });
                    }
                    buffered = ranges.unwrap_or_default();
                }
                self.out.event(Event::Removed { sb, buffered: ranges_secs(&buffered) });
                if let Some(ms) = ms {
                    self.refresh_source(ms);
                }
            }
            Command::Abort { sb } => {
                self.release_held(|b, _| b == sb);
                self.require_key(sb);
                if let Some(b) = self.buffers.get_mut(&sb) {
                    b.parser.reset();
                }
            }
            Command::SetTimestampOffset { sb, offset } => {
                // A frame waiting for its end belongs to the old offset.
                if self.buffers.get(&sb).is_some_and(|b| b.offset != micros(offset)) {
                    self.release_held(|b, _| b == sb);
                }
                if let Some(b) = self.buffers.get_mut(&sb) {
                    b.offset = micros(offset);
                }
            }
            Command::SetAppendWindow { sb, start, end } => {
                if let Some(b) = self.buffers.get_mut(&sb) {
                    b.window = (micros(start), if end.is_infinite() { Micros::MAX } else { micros(end) });
                }
            }
            Command::SetDuration { .. } => {}
            Command::EndOfStream { ms } => {
                self.release_held(|_, m| m == ms);
                if let Some(p) = self.player_of(ms) {
                    p.shared.lock().eos = true;
                    p.shared.cv.notify_all();
                }
                self.refresh_source(ms);
            }
            Command::Play { player } => self.set_paused(player, false),
            Command::Pause { player } => self.set_paused(player, true),
            Command::Seek { player, time } => self.seek(player, micros(time.max(0.0))),
            Command::SetVolume { player, volume, muted } => {
                if self.players.contains_key(&player) {
                    let v = if muted { 0.0 } else { volume.clamp(0.0, 1.0) as f32 };
                    self.out.sink(player, SinkCmd::Volume(v));
                }
            }
            Command::SetRate { player, rate } => {
                if self.players.contains_key(&player) && rate.is_finite() {
                    self.out.sink(player, SinkCmd::Rate(rate.clamp(0.0625, 16.0)));
                }
            }
        }
    }

    fn player_of(&self, ms: u32) -> Option<&Player> {
        self.sources.get(&ms).and_then(|s| s.player).and_then(|p| self.players.get(&p))
    }

    fn attach(&mut self, player: PlayerId, node: u64, ms: u32) {
        self.detach(player);
        let src = self.sources.entry(ms).or_insert(Source { player: None, sbs: Vec::new() });
        src.player = Some(player);
        let waiting_init = src.sbs.clone();
        self.spawn_player(player, node, Some(ms), None, waiting_init);
    }

    fn attach_url(&mut self, player: PlayerId, node: u64, url: String) {
        self.detach(player);
        let mut prog = Progressive::new(url.clone());
        let (id, start, end) = prog.start();
        self.spawn_player(player, node, None, Some(prog), Vec::new());
        self.out.fetch(player, id, url, start, end);
    }

    fn spawn_player(&mut self, player: PlayerId, node: u64, ms: Option<u32>, progressive: Option<Progressive>, waiting_init: Vec<u32>) {
        let st = PState {
            slots: Vec::new(),
            waiting_init,
            paused: true,
            position: 0,
            epoch: 0,
            eos: false,
            closed: false,
            stalled: false,
            ended: false,
            seeking: false,
            video_front: Micros::MIN,
            audio_front: Micros::MIN,
            failed: false,
        };
        let shared = Arc::new(Shared { m: Mutex::new(st), cv: Condvar::new() });
        let thread = {
            let shared = shared.clone();
            let out = self.out.clone();
            std::thread::Builder::new().name(format!("oxide-media-{player}")).spawn(move || decode_loop(player, shared, out)).ok()
        };
        self.out.sink(player, SinkCmd::Open { node });
        self.out.sink(player, SinkCmd::Start { epoch: 0, time: 0, has_audio: false });
        self.players.insert(player, Player { ms, progressive, shared, thread, ready: 0, buffered: Vec::new() });
    }

    fn detach(&mut self, player: PlayerId) {
        if let Some(mut p) = self.players.remove(&player) {
            p.shared.lock().closed = true;
            p.shared.cv.notify_all();
            if let Some(t) = p.thread.take() {
                let _ = t.join();
            }
            if let Some(ms) = p.ms
                && let Some(src) = self.sources.get_mut(&ms)
            {
                src.player = None;
            }
            self.out.sink(player, SinkCmd::Close);
        }
    }

    /// Delivers the browser's answer to a progressive [`Output::fetch`] request.
    pub fn media_data(&mut self, player: PlayerId, id: u32, result: Result<MediaChunk, String>) {
        let step = {
            let Some(p) = self.players.get_mut(&player) else { return };
            let Some(prog) = p.progressive.as_mut() else { return };
            let mut st = p.shared.lock();
            prog.on_data(id, result, &self.caps, &mut st)
        };
        self.apply_step(player, step);
    }

    fn apply_step(&mut self, player: PlayerId, step: Step) {
        let Some(p) = self.players.get(&player) else { return };
        if step.notify {
            p.shared.cv.notify_all();
        }
        let url = p.progressive.as_ref().map(|pr| pr.url.clone());
        if let Some(info) = step.meta {
            self.out.event(Event::LoadedMeta { player, info });
        }
        if let Some(duration) = step.duration {
            self.out.event(Event::Duration { player, duration });
        }
        if let Some(msg) = step.unsupported {
            self.out.event(Event::Unsupported { player, message: msg });
            return;
        }
        if let Some(msg) = step.error {
            self.out.event(Event::Error { player, message: msg });
            return;
        }
        self.refresh(player);
        if let (Some((id, start, end)), Some(url)) = (step.fetch, url) {
            self.out.fetch(player, id, url, start, end);
        }
    }

    fn append(&mut self, sb: u32, data: &[u8]) {
        let Some(b) = self.buffers.get_mut(&sb) else {
            self.out.event(Event::Appended { sb, buffered: Vec::new(), init: None, error: Some("no such source buffer".into()) });
            return;
        };
        let parsed = if b.failed { Err("the source buffer failed earlier".to_string()) } else { b.parser.push(data) };
        let (ms, offset, window) = (b.ms, b.offset, b.window);
        let parsed = match parsed {
            Ok(p) => p,
            Err(e) => {
                b.failed = true;
                self.out.event(Event::Appended { sb, buffered: Vec::new(), init: None, error: Some(e) });
                return;
            }
        };
        let mut init = None;
        let mut error = None;
        let player = self.sources.get(&ms).and_then(|s| s.player).and_then(|p| self.players.get(&p).map(|pl| (p, pl.shared.clone())));
        // Samples are buffered even without a player (they wait for an attach).
        let mut generation = b.generation;
        let mut pending_tracks: Vec<(u32, Track)> = Vec::new();
        let mut samples: Vec<Sample> = Vec::new();
        for p in parsed {
            match p {
                Parsed::Init(movie) => {
                    let playable: Vec<&Track> =
                        movie.tracks.iter().filter(|t| t.codec.as_ref().is_some_and(|c| self.caps.can_decode(c.kind))).collect();
                    if playable.is_empty() {
                        error = Some("no playable track in the initialization segment".to_string());
                        break;
                    }
                    generation += 1;
                    let v = playable.iter().find(|t| t.kind == TrackKind::Video);
                    init = Some(InitInfo {
                        duration: movie.duration.or_else(|| playable.iter().filter_map(|t| t.duration).max()).map(secs).unwrap_or(f64::NAN),
                        width: v.map(|t| t.width).unwrap_or(0),
                        height: v.map(|t| t.height).unwrap_or(0),
                        has_video: v.is_some(),
                        has_audio: playable.iter().any(|t| t.kind == TrackKind::Audio),
                    });
                    b.one_track = movie.tracks.len() == 1;
                    // Of several tracks of a kind, the first is played.
                    for kind in [TrackKind::Video, TrackKind::Audio] {
                        pending_tracks.extend(playable.iter().find(|t| t.kind == kind).map(|t| (generation, (*t).clone())));
                    }
                }
                Parsed::Samples(s) => {
                    for mut x in s {
                        x.config = generation;
                        samples.push(x);
                    }
                }
            }
        }
        b.generation = generation;
        let one_track = b.one_track;
        if let Some(e) = error {
            b.failed = true;
            self.out.event(Event::Appended { sb, buffered: Vec::new(), init: None, error: Some(e) });
            return;
        }
        let mut buffered = Vec::new();
        if let Some((_, shared)) = &player {
            let mut st = shared.lock();
            for (generation, t) in pending_tracks {
                let t = Arc::new(t);
                st.waiting_init.retain(|&s| s != sb);
                match st.slots.iter_mut().find(|s| s.sb == sb && s.kind == t.kind) {
                    Some(slot) => {
                        // Config ids are 1-based; keep the list indexable by id - 1.
                        slot.configs.resize(generation as usize - 1, t.clone());
                        slot.configs.push(t);
                    }
                    None => {
                        let kind = t.kind;
                        let configs = vec![t; generation as usize];
                        st.slots.push(Slot { sb, kind, configs, buf: TrackBuffer::new(kind == TrackKind::Video) });
                    }
                }
            }
            let position = st.position;
            // Samples go to the slot of their track's kind in this source buffer.
            let mine: Vec<&Slot> = st.slots.iter().filter(|s| s.sb == sb).collect();
            let mut by_kind: HashMap<TrackKind, Vec<Sample>> = HashMap::new();
            for s in samples {
                let kind = mine.iter().find(|x| x.track_of(s.config) == Some(s.track)).map(|x| x.kind);
                let kind = kind.or_else(|| (one_track && mine.len() == 1).then(|| mine[0].kind));
                if let Some(k) = kind {
                    by_kind.entry(k).or_default().push(s);
                }
            }
            let mut ranges: Option<Ranges> = None;
            for slot in st.slots.iter_mut().filter(|s| s.sb == sb) {
                if let Some(frames) = by_kind.remove(&slot.kind) {
                    slot.buf.append(frames, offset, window);
                    let budget = if slot.kind == TrackKind::Video { VIDEO_BUDGET } else { AUDIO_BUDGET };
                    // Keep a little behind the position for small backward seeks.
                    slot.buf.evict_before(position - 5_000_000, budget);
                }
                let r = slot.buf.buffered();
                ranges = Some(match ranges {
                    None => r,
                    Some(prev) => intersect(&prev, &r),
                });
            }
            buffered = ranges.unwrap_or_default();
            drop(st);
            shared.cv.notify_all();
        }
        self.out.event(Event::Appended { sb, buffered: ranges_secs(&buffered), init, error: None });
        self.refresh_source(ms);
    }

    /// A WebM frame lasts until the next: at the end of the stream the last ones come out.
    /// So do those of a source buffer whose parser starts afresh. `which` gets the source
    /// buffer and its media source.
    fn release_held(&mut self, which: impl Fn(u32, u32) -> bool) {
        for (&sb, b) in self.buffers.iter_mut().filter(|(sb, b)| which(**sb, b.ms) && !b.failed) {
            let player = self.sources.get(&b.ms).and_then(|s| s.player).and_then(|p| self.players.get(&p));
            let Some(shared) = player.map(|p| p.shared.clone()) else { continue };
            let Demuxer::WebM(p) = &mut b.parser else { continue };
            for mut s in p.finish() {
                s.config = b.generation;
                let mut st = shared.lock();
                let slot = st.slots.iter_mut().find(|x| x.sb == sb && x.track_of(s.config) == Some(s.track));
                if let Some(slot) = slot {
                    slot.buf.append(vec![s], b.offset, b.window);
                }
            }
        }
    }

    /// The next frame of a source buffer has to be a keyframe.
    fn require_key(&mut self, sb: u32) {
        let Some(p) = self.buffers.get(&sb).map(|b| b.ms).and_then(|ms| self.player_of(ms)) else { return };
        for s in p.shared.lock().slots.iter_mut().filter(|s| s.sb == sb) {
            s.buf.require_key();
        }
    }

    fn set_paused(&mut self, player: PlayerId, paused: bool) {
        let Some(p) = self.players.get(&player) else { return };
        {
            let mut st = p.shared.lock();
            st.paused = paused;
            if !paused && st.ended {
                // Playing again after the end starts over (the page seeks first in practice).
                st.ended = false;
            }
        }
        p.shared.cv.notify_all();
        self.out.sink(player, if paused { SinkCmd::Pause } else { SinkCmd::Play });
        self.refresh(player);
    }

    fn seek(&mut self, player: PlayerId, t: Micros) {
        let (epoch, has_audio, paused, step) = {
            let Some(p) = self.players.get_mut(&player) else { return };
            let mut st = p.shared.lock();
            st.epoch += 1;
            st.position = t;
            st.ended = false;
            st.seeking = true;
            st.video_front = Micros::MIN;
            st.audio_front = Micros::MIN;
            let step = p.progressive.as_mut().map(|prog| prog.on_seek(t, &mut st));
            let res = (st.epoch, st.slots.iter().any(|s| s.kind == TrackKind::Audio), st.paused, step);
            drop(st);
            p.shared.cv.notify_all();
            res
        };
        self.out.sink(player, SinkCmd::Start { epoch, time: t, has_audio });
        self.out.sink(player, if paused { SinkCmd::Pause } else { SinkCmd::Play });
        if let Some(step) = step {
            self.apply_step(player, step);
        } else {
            self.refresh(player);
        }
    }

    /// The browser's clock for `player` in `epoch` (older epochs are ignored).
    pub fn clock(&mut self, player: PlayerId, epoch: u32, time: Micros, playing: bool) {
        let step = {
            let Some(p) = self.players.get_mut(&player) else { return };
            let mut st = p.shared.lock();
            if st.epoch != epoch || st.seeking {
                return;
            }
            st.position = time;
            let step = p.progressive.as_mut().map(|prog| prog.pump(&mut st, None));
            drop(st);
            p.shared.cv.notify_all();
            step
        };
        self.out.event(Event::Time { player, time: secs(time), playing });
        if let Some(step) = step {
            self.apply_step(player, step);
        } else {
            self.refresh(player);
        }
    }

    fn refresh_source(&mut self, ms: u32) {
        if let Some(p) = self.sources.get(&ms).and_then(|s| s.player) {
            self.refresh(p);
        }
    }

    /// Recomputes the element's ready state, stall and end, and tells whoever must know.
    fn refresh(&mut self, player: PlayerId) {
        let Some(p) = self.players.get_mut(&player) else { return };
        let mut st = p.shared.lock();
        let have_init = st.waiting_init.is_empty() && !st.slots.is_empty();
        let mut buffered: Option<Ranges> = None;
        for s in &st.slots {
            let r = s.buf.buffered();
            buffered = Some(match buffered {
                None => r,
                Some(prev) => intersect(&prev, &r),
            });
        }
        let buffered = buffered.unwrap_or_default();
        let pos = st.position;
        let end = buffered.last().map(|r| r.1);
        // The range holding the position (at the very end of the stream, the last one).
        let range =
            buffered.iter().find(|&&(s, e)| s <= pos + 100_000 && (pos < e || (st.eos && Some(e) == end && pos <= e + 100_000))).copied();
        let ahead = range.map(|(_, e)| e - pos);
        let at_end = st.eos && range.is_some_and(|r| Some(r.1) == end);
        let ready = if !have_init {
            0
        } else {
            match ahead {
                None => 1,
                Some(a) if a >= ENOUGH || at_end => 4,
                Some(a) if a >= FUTURE => 3,
                Some(_) => 2,
            }
        };
        let mut cmds = Vec::new();
        let mut events = Vec::new();
        if st.seeking && ready >= 2 {
            st.seeking = false;
            events.push(Event::Seeked { player, time: secs(pos) });
        }
        // Underrun: playing, and less than the future threshold left (unless the stream ends).
        let stalled = !st.paused && !st.ended && ready < 3;
        if stalled != st.stalled {
            st.stalled = stalled;
            cmds.push(SinkCmd::Stall(stalled));
        }
        if st.eos
            && let Some(e) = end
        {
            cmds.push(SinkCmd::End(e));
            if !st.ended && !st.seeking && pos >= e - 50_000 {
                st.ended = true;
                events.push(Event::Ended { player });
            }
        }
        drop(st);
        if ready != p.ready || buffered != p.buffered {
            p.ready = ready;
            p.buffered = buffered.clone();
            self.out.event(Event::State { player, ready, buffered: ranges_secs(&buffered) });
        }
        for e in events {
            self.out.event(e);
        }
        for c in cmds {
            self.out.sink(player, c);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let ids: Vec<PlayerId> = self.players.keys().copied().collect();
        for p in ids {
            self.detach(p);
        }
    }
}

/// The next sample of `kind` to decode: after `cursor` (a dts), or from the seek index for
/// `position` when there's no cursor yet. Returns the sample and its track config.
fn next_sample(st: &PState, kind: TrackKind, cursor: Option<Micros>) -> Option<(Sample, Track)> {
    let slot = st.slots.iter().find(|s| s.kind == kind)?;
    let s = match cursor {
        Some(dts) => slot.buf.next_after(dts)?,
        None => slot.buf.get(slot.buf.seek_index(st.position)?)?,
    };
    let cfg = slot.configs.get((s.config as usize).saturating_sub(1)).or(slot.configs.last())?;
    Some((s.clone(), (**cfg).clone()))
}

/// A decoder and where it is.
struct Lane<D> {
    dec: Option<(D, u32, CodecConfig)>,
    /// Decode time of the last sample fed this epoch.
    cursor: Option<Micros>,
    /// Held-back output was flushed out at the end of the stream.
    drained: bool,
}

impl<D> Default for Lane<D> {
    fn default() -> Self {
        Lane { dec: None, cursor: None, drained: false }
    }
}

enum Job {
    Decode(TrackKind, Sample, Track),
    /// End of stream: get the pictures and audio the decoder still holds.
    Drain(TrackKind),
}

fn decode_loop(player: PlayerId, shared: Arc<Shared>, out: Arc<dyn Output>) {
    let mut video: Lane<VideoDecoder> = Lane::default();
    let mut audio: Lane<AudioDecoder> = Lane::default();
    let mut epoch = u32::MAX;
    let mut size = (0, 0);
    loop {
        // Pick the work under the lock, decode outside it.
        let (job, pos, job_epoch) = {
            let mut st = shared.lock();
            loop {
                if st.closed || st.failed {
                    return;
                }
                if st.epoch != epoch {
                    epoch = st.epoch;
                    for (cursor, drained) in [(&mut video.cursor, &mut video.drained), (&mut audio.cursor, &mut audio.drained)] {
                        *cursor = None;
                        *drained = false;
                    }
                    if let Some((d, _, _)) = &mut video.dec {
                        d.flush();
                    }
                    if let Some((d, _, _)) = &mut audio.dec {
                        d.flush();
                    }
                }
                let pos = st.position;
                // Fronts advance with output, so a decoder that holds pictures back keeps
                // being fed until they come out.
                let want_video = st.video_front < pos + VIDEO_AHEAD;
                let want_audio = st.audio_front < pos + AUDIO_AHEAD;
                let v = if want_video { next_sample(&st, TrackKind::Video, video.cursor) } else { None };
                let a = if want_audio { next_sample(&st, TrackKind::Audio, audio.cursor) } else { None };
                // The lane that is furthest behind its target goes first.
                let job = match (v, a) {
                    (Some((s, t)), Some(_)) if st.audio_front.saturating_sub(st.video_front) >= AUDIO_AHEAD - VIDEO_AHEAD => {
                        Some(Job::Decode(TrackKind::Video, s, t))
                    }
                    (_, Some((s, t))) => Some(Job::Decode(TrackKind::Audio, s, t)),
                    (Some((s, t)), None) => Some(Job::Decode(TrackKind::Video, s, t)),
                    (None, None) if st.eos && video.cursor.is_some() && !video.drained => Some(Job::Drain(TrackKind::Video)),
                    (None, None) if st.eos && audio.cursor.is_some() && !audio.drained => Some(Job::Drain(TrackKind::Audio)),
                    (None, None) => None,
                };
                if let Some(job) = job {
                    break (job, pos, st.epoch);
                }
                st = shared.cv.wait_timeout(st, Duration::from_millis(200)).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
            }
        };
        let mut emit_video = |frames: Vec<VideoFrame>| {
            let mut front = None;
            for f in frames {
                front = Some(f.pts + f.duration.max(1));
                if (f.width, f.height) != size {
                    size = (f.width, f.height);
                    out.event(Event::Resize { player, width: f.width, height: f.height });
                }
                // Pictures before the position (decoded from the keyframe) aren't shown.
                if f.pts + f.duration.max(1) > pos {
                    out.video(player, job_epoch, f);
                }
            }
            front
        };
        let emit_audio = |chunks: Vec<AudioChunk>| {
            let mut front = None;
            for mut c in chunks {
                let frames = c.samples.len() as i64 / c.channels.max(1) as i64;
                let end = c.pts + frames * 1_000_000 / c.rate.max(1) as i64;
                front = Some(end);
                if end <= pos {
                    continue;
                }
                if c.pts < pos {
                    // Trim the part before the position.
                    let skip = ((pos - c.pts) * c.rate as i64 / 1_000_000) as usize * c.channels as usize;
                    c.samples.drain(..skip.min(c.samples.len()));
                    c.pts = pos;
                }
                out.audio(player, job_epoch, c);
            }
            front
        };
        let (kind, result, dts) = match job {
            Job::Decode(TrackKind::Video, s, t) => (TrackKind::Video, decode_video(&mut video, &s, &t).map(&mut emit_video), Some(s.dts)),
            Job::Decode(TrackKind::Audio, s, t) => (TrackKind::Audio, decode_audio(&mut audio, &s, &t).map(emit_audio), Some(s.dts)),
            Job::Drain(TrackKind::Video) => {
                video.drained = true;
                let r = video.dec.as_mut().map(|(d, _, _)| d.drain().map_err(|e| e.to_string())).unwrap_or(Ok(Vec::new()));
                (TrackKind::Video, r.map(&mut emit_video), None)
            }
            Job::Drain(TrackKind::Audio) => {
                audio.drained = true;
                let r = audio.dec.as_mut().map(|(d, _, _)| d.drain().map_err(|e| e.to_string())).unwrap_or(Ok(Vec::new()));
                (TrackKind::Audio, r.map(emit_audio), None)
            }
        };
        let mut st = shared.lock();
        if st.epoch != job_epoch {
            continue;
        }
        match result {
            Ok(front) => {
                let (lane_front, lane) = match kind {
                    TrackKind::Video => (&mut st.video_front, (&mut video.cursor, &mut video.drained)),
                    TrackKind::Audio => (&mut st.audio_front, (&mut audio.cursor, &mut audio.drained)),
                };
                if let Some(d) = dts {
                    *lane.0 = Some(d);
                    *lane.1 = false;
                }
                if let Some(f) = front {
                    *lane_front = (*lane_front).max(f);
                }
            }
            Err(e) => {
                st.failed = true;
                drop(st);
                out.event(Event::Error { player, message: e });
                return;
            }
        }
    }
}

fn decode_video(lane: &mut Lane<VideoDecoder>, s: &Sample, t: &Track) -> Result<Vec<VideoFrame>, String> {
    let cfg = t.codec.clone().ok_or("no codec")?;
    let mut out = Vec::new();
    if lane.dec.as_ref().is_none_or(|(_, g, c)| *g != s.config && *c != cfg) {
        // What the one before still holds.
        if let Some((mut old, ..)) = lane.dec.take() {
            out = old.drain().unwrap_or_default();
        }
        lane.dec = Some((VideoDecoder::new(&cfg, t).map_err(|e| e.to_string())?, s.config, cfg));
    }
    let (d, _, _) = lane.dec.as_mut().ok_or("no decoder")?;
    out.extend(d.push(s).map_err(|e| e.to_string())?);
    Ok(out)
}

fn decode_audio(lane: &mut Lane<AudioDecoder>, s: &Sample, t: &Track) -> Result<Vec<AudioChunk>, String> {
    let cfg = t.codec.clone().ok_or("no codec")?;
    let mut out = Vec::new();
    if lane.dec.as_ref().is_none_or(|(_, g, c)| *g != s.config && *c != cfg) {
        if let Some((mut old, ..)) = lane.dec.take() {
            out = old.drain().unwrap_or_default();
        }
        lane.dec = Some((AudioDecoder::new(&cfg, t).map_err(|e| e.to_string())?, s.config, cfg));
    }
    let (d, _, _) = lane.dec.as_mut().ok_or("no decoder")?;
    out.extend(d.push(s).map_err(|e| e.to_string())?);
    Ok(out)
}

#[cfg(test)]
mod tests;
