//! The browser side of media playback: one sink per playing element, holding the decoded
//! pictures a renderer sent, the element's clock, and the picture to show now. The UI asks
//! for that picture while painting (so frames follow the display), and the broker reports
//! the clock back to the renderer. HANDOFF §6f has the architecture.
//!
//! Everything here comes from a renderer and is checked: unknown players, wrong epochs,
//! odd sizes and oversized queues are dropped.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oxide_html::NodeId;
use oxide_media::Micros;
use oxide_media::decode::{AudioChunk, VideoFrame};
use oxide_media::engine::SinkCmd;
use parking_lot::Mutex;

use crate::guard::Rate;
use crate::image::{DecodedImage, new_image_id};

/// Pictures waiting to be shown, per element (the decoder runs ~1 s ahead).
const MAX_QUEUED_FRAMES: usize = 90;
/// Bytes of pictures queued at most, for all of a page's players.
const MAX_QUEUED_BYTES: usize = 1536 << 20;
/// Largest picture accepted from a renderer.
const MAX_SIDE: u32 = 4096;
/// How long a player counts as playing sound after the last of it: music has rests.
const REST: Micros = 2_000_000;
/// Samples below this are silence (−80 dB).
const SILENCE: f32 = 1e-4;
/// How often the renderer hears the clock while it runs.
const CLOCK_INTERVAL: Duration = Duration::from_millis(100);

/// Whether media plays sound in this process (`oxide --dump` turns it off).
pub static AUDIO_OUTPUT: AtomicBool = AtomicBool::new(true);

/// A media clock: a position that advances with wall time × rate while running.
#[derive(Debug, Clone)]
struct Clock {
    base: Micros,
    since: Instant,
    playing: bool,
    stalled: bool,
    rate: f64,
    /// No data beyond this point (end of stream).
    end: Option<Micros>,
}

impl Clock {
    fn running(&self) -> bool {
        self.playing && !self.stalled
    }

    fn now(&self, at: Instant) -> Micros {
        let mut t = self.base;
        if self.running() {
            t = t.saturating_add((at.saturating_duration_since(self.since).as_secs_f64() * self.rate * 1e6) as Micros);
        }
        match self.end {
            Some(e) => t.min(e.max(self.base)),
            None => t,
        }
    }
}

struct Sink {
    node: NodeId,
    epoch: u32,
    clock: Clock,
    frames: VecDeque<VideoFrame>,
    /// The picture on screen and its timestamp.
    shown: Option<(Micros, Arc<DecodedImage>)>,
    image_id: u64,
    version: u64,
    /// The size of the pictures last received.
    size: (u32, u32),
    volume: f32,
    /// The sound device stream, opened with the first audio; while it plays at rate 1 its
    /// position is the clock.
    audio: Option<oxide_media::audio::AudioOut>,
    /// Opening a stream failed: don't retry for this element.
    audio_failed: bool,
    /// The media time of the last sound received that isn't silence.
    sound: Option<Micros>,
    /// When the renderer last heard the clock, and what it heard.
    reported: Option<(Instant, Micros, bool)>,
}

/// All sinks of one page (shared by the broker and every snapshot of the page).
#[derive(Default)]
pub struct MediaHub {
    sinks: Mutex<HashMap<u32, Sink>>,
    /// Players that got something of another origin's: the page mustn't read their pictures.
    /// Too many: all of them.
    foreign: Mutex<std::collections::HashSet<u32>>,
    /// Sound streams opened lately.
    opened: Mutex<Option<Rate>>,
    /// The user muted the tab. The page isn't told, and plays on.
    muted: AtomicBool,
}

impl std::fmt::Debug for MediaHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MediaHub({} sinks)", self.sinks.lock().len())
    }
}

/// Most players told apart in [`MediaHub::foreign`].
const MAX_FOREIGN: usize = 4096;

impl MediaHub {
    /// Whether the page is heard at all, whatever volume it asks for.
    pub fn set_muted(&self, muted: bool) {
        if self.muted.swap(muted, Ordering::SeqCst) != muted {
            for s in self.sinks.lock().values() {
                if let Some(a) = &s.audio {
                    a.set_volume(self.loudness(s.volume));
                }
            }
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// How loud a sound stream plays for the volume its page gave it.
    fn loudness(&self, volume: f32) -> f32 {
        if self.is_muted() { 0.0 } else { volume }
    }

    /// Player `player` is about to get something of another origin's.
    pub fn taint(&self, player: u32) {
        let mut foreign = self.foreign.lock();
        if foreign.len() < MAX_FOREIGN {
            foreign.insert(player);
        }
    }

    /// A sink command from the renderer. `is_media` says whether a node is a `<video>` or
    /// `<audio>` element of the page (checked before a sink is opened for it).
    pub fn command(&self, player: u32, cmd: SinkCmd, is_media: impl Fn(NodeId) -> bool) {
        let now = Instant::now();
        let mut sinks = self.sinks.lock();
        if let SinkCmd::Open { node } = cmd {
            let node = NodeId(u32::try_from(node).unwrap_or(u32::MAX));
            if is_media(node) && (sinks.len() < 64 || sinks.contains_key(&player)) {
                // An element shows one player's pictures: the newest's.
                sinks.retain(|_, s| s.node != node);
                sinks.insert(
                    player,
                    Sink {
                        node,
                        epoch: 0,
                        clock: Clock { base: 0, since: now, playing: false, stalled: false, rate: 1.0, end: None },
                        frames: VecDeque::new(),
                        shown: None,
                        image_id: new_image_id(),
                        version: 0,
                        size: (0, 0),
                        volume: 1.0,
                        audio: None,
                        audio_failed: false,
                        sound: None,
                        reported: None,
                    },
                );
            }
            return;
        }
        if cmd == SinkCmd::Close {
            sinks.remove(&player);
            return;
        }
        let Some(s) = sinks.get_mut(&player) else { return };
        // Changes to how the clock advances start from where it is now.
        s.sync(now);
        match cmd {
            SinkCmd::Open { .. } | SinkCmd::Close => {}
            SinkCmd::Start { epoch, time, has_audio: _ } => {
                s.epoch = epoch;
                s.frames.clear();
                s.clock.base = time;
                s.clock.since = now;
                s.clock.end = None;
                s.sound = None;
                s.reported = None;
                if let Some(a) = &s.audio {
                    a.flush();
                }
            }
            SinkCmd::Play => s.clock.playing = true,
            SinkCmd::Pause => {
                s.clock.playing = false;
                s.reported = None;
            }
            SinkCmd::Stall(on) => {
                s.clock.stalled = on;
                s.reported = None;
            }
            SinkCmd::Rate(r) if r.is_finite() && r > 0.0 => {
                let r = r.clamp(0.0625, 16.0);
                if (r == 1.0) != (s.clock.rate == 1.0)
                    && let Some(a) = &s.audio
                {
                    // Sound only plays at the normal rate (no time stretching yet): other
                    // rates run on the wall clock, muted; the queue restarts either way.
                    a.flush();
                }
                s.clock.rate = r;
            }
            SinkCmd::Rate(_) => {}
            SinkCmd::Volume(v) if v.is_nan() => {}
            SinkCmd::Volume(v) => {
                s.volume = v.clamp(0.0, 1.0);
                if let Some(a) = &s.audio {
                    a.set_volume(self.loudness(s.volume));
                }
            }
            SinkCmd::End(e) => s.clock.end = Some(e),
        }
        if let Some(a) = &s.audio {
            a.set_playing(s.clock.running());
        }
    }

    /// A decoded picture for `player` (dropped unless it belongs to the current epoch and
    /// is well formed). Returns whether the pictures' size changed (layout depends on it).
    pub fn video(&self, player: u32, epoch: u32, frame: VideoFrame) -> bool {
        let ok = frame.width > 0
            && frame.height > 0
            && frame.width <= MAX_SIDE
            && frame.height <= MAX_SIDE
            && frame.width.is_multiple_of(2)
            && frame.height.is_multiple_of(2)
            && frame.nv12.len() == frame.width as usize * frame.height as usize * 3 / 2;
        if !ok {
            return false;
        }
        let mut sinks = self.sinks.lock();
        let Some(s) = sinks.get_mut(&player) else { return false };
        if s.epoch != epoch {
            return false;
        }
        let changed = s.size != (frame.width, frame.height);
        s.size = (frame.width, frame.height);
        let at = frame.pts;
        let pos = s.queue_pos(at);
        s.frames.insert(pos, frame);
        while s.frames.len() > MAX_QUEUED_FRAMES {
            s.frames.pop_front();
        }
        let all = |sinks: &HashMap<u32, Sink>| sinks.values().flat_map(|s| &s.frames).map(|f| f.nv12.len()).sum::<usize>();
        while all(&sinks) > MAX_QUEUED_BYTES {
            // The newest of this player's go: a page that plays what it shows never gets here.
            if sinks.get_mut(&player).and_then(|s| s.frames.pop_back()).is_none() {
                break;
            }
        }
        changed
    }

    /// Decoded audio for `player`: queued on its sound stream (opened on first use).
    pub fn audio(&self, player: u32, epoch: u32, chunk: AudioChunk) {
        let ch = chunk.channels as usize;
        let ok = (1..=8).contains(&ch)
            && (8000..=192_000).contains(&chunk.rate)
            && chunk.samples.len().is_multiple_of(ch)
            && chunk.samples.len() <= chunk.rate as usize * ch * 2;
        if !ok || !AUDIO_OUTPUT.load(Ordering::Relaxed) {
            return;
        }
        let mut sinks = self.sinks.lock();
        let Some(s) = sinks.get_mut(&player) else { return };
        if s.epoch != epoch || s.clock.rate != 1.0 || s.audio_failed {
            return;
        }
        let format = (chunk.rate, chunk.channels);
        if s.audio.as_ref().is_none_or(|a| a.format() != format || a.failed()) {
            let old = s.audio.take();
            // Opening one can take a while: the window mustn't wait for the lock, nor a page
            // open them without end.
            drop(sinks);
            drop(old);
            let now = Instant::now();
            let opened = if self.opened.lock().get_or_insert_with(|| Rate::new(32, Duration::from_secs(10))).allow(now) {
                oxide_media::audio::AudioOut::new(chunk.rate, chunk.channels)
            } else {
                Err("too many streams".into())
            };
            sinks = self.sinks.lock();
            let Some(s) = sinks.get_mut(&player).filter(|s| s.epoch == epoch) else { return };
            match opened {
                Ok(a) => {
                    tracing::info!(player, rate = chunk.rate, channels = chunk.channels, "sound stream opened");
                    a.set_volume(self.loudness(s.volume));
                    a.set_playing(s.clock.running());
                    s.audio = Some(a);
                }
                Err(e) => {
                    tracing::warn!("no sound: {e}");
                    s.audio_failed = true;
                    return;
                }
            }
        }
        if let Some(s) = sinks.get_mut(&player) {
            s.note_sound(&chunk);
            if let Some(a) = &s.audio {
                a.push(chunk.pts, &chunk.samples);
            }
        }
    }

    /// Whether the page plays sound now, whether or not the user muted it.
    pub fn is_audible(&self) -> bool {
        let now = Instant::now();
        let heard = |s: &Sink| s.audio.as_ref().is_some_and(|a| !a.failed()) && s.sounds(now);
        self.sinks.lock().values().any(heard)
    }

    /// The picture element `node` shows now, converting the newest due frame if it changed.
    pub fn frame_for(&self, node: NodeId) -> Option<Arc<DecodedImage>> {
        let now = Instant::now();
        let mut sinks = self.sinks.lock();
        let (player, s) = sinks.iter_mut().find(|(_, s)| s.node == node)?;
        let clean = {
            let foreign = self.foreign.lock();
            foreign.len() < MAX_FOREIGN && !foreign.contains(player)
        };
        let t = s.time(now);
        // The newest picture that is due; keep the first one even before it is due, so a
        // paused element shows its first frame.
        let mut pick = None;
        while let Some(f) = s.frames.front() {
            let due = f.pts <= t || (s.shown.is_none() && pick.is_none());
            if !due {
                break;
            }
            pick = s.frames.pop_front();
        }
        if let Some(f) = pick {
            let matrix = oxide_media::yuv::Matrix::for_height(f.height);
            if let Some(rgba) = oxide_media::yuv::nv12_to_rgba(&f.nv12, f.width, f.height, matrix) {
                s.version += 1;
                let img = DecodedImage {
                    id: s.image_id,
                    version: s.version,
                    width: f.width as f32,
                    height: f.height as f32,
                    raster_width: f.width,
                    raster_height: f.height,
                    pixels: rgba.into(),
                    clean,
                    shape_only: false,
                };
                s.shown = Some((f.pts, Arc::new(img)));
            }
        }
        let (_, img) = s.shown.as_mut()?;
        if img.clean && !clean {
            // (It was the page's own until now.)
            *img = Arc::new(DecodedImage { clean, pixels: img.pixels.clone(), ..**img });
        }
        Some(img.clone())
    }

    /// The intrinsic size of the picture `node` shows, if any.
    pub fn size_of(&self, node: NodeId) -> Option<(f32, f32)> {
        let sinks = self.sinks.lock();
        let s = sinks.values().find(|s| s.node == node)?;
        (s.size.0 > 0).then_some((s.size.0 as f32, s.size.1 as f32))
    }

    /// Whether some element's clock is running (the UI keeps repainting meanwhile).
    pub fn animating(&self) -> bool {
        self.sinks.lock().values().any(|s| s.clock.running() || (s.shown.is_none() && !s.frames.is_empty()))
    }

    pub fn is_empty(&self) -> bool {
        self.sinks.lock().is_empty()
    }

    /// Clock reports due for the renderer: `(player, epoch, time, running)` for clocks that
    /// run (every [`CLOCK_INTERVAL`]) or whose state changed since the last report.
    pub fn due_reports(&self) -> Vec<(u32, u32, Micros, bool)> {
        let now = Instant::now();
        let mut out = Vec::new();
        for (&p, s) in self.sinks.lock().iter_mut() {
            let t = s.time(now);
            let running = s.clock.running() && s.clock.end.is_none_or(|e| t < e);
            let due = match s.reported {
                None => true,
                Some((at, last, was)) => (running && now.duration_since(at) >= CLOCK_INTERVAL) || was != running || (!running && last != t),
            };
            if due {
                s.reported = Some((now, t, running));
                out.push((p, s.epoch, t, running));
            }
        }
        out
    }
}

impl Sink {
    /// The element's media time: the sound device's position while it plays at the
    /// normal rate, else the wall clock.
    fn time(&self, at: Instant) -> Micros {
        if let Some(a) = &self.audio
            && self.clock.rate == 1.0
            && !a.failed()
            && let Some(p) = a.position()
        {
            return match self.clock.end {
                Some(e) => p.min(e.max(self.clock.base)),
                None => p,
            };
        }
        self.clock.now(at)
    }

    /// Remembers when `chunk` was last more than silence.
    fn note_sound(&mut self, chunk: &AudioChunk) {
        if let Some(i) = chunk.samples.iter().rposition(|v| v.abs() > SILENCE) {
            let frames = i as i64 / i64::from(chunk.channels.max(1));
            let at = chunk.pts.saturating_add(frames * 1_000_000 / i64::from(chunk.rate.max(1)));
            self.sound = self.sound.max(Some(at));
        }
    }

    /// Whether what plays at `at` is to be heard, going by the page's own volume.
    fn sounds(&self, at: Instant) -> bool {
        let t = self.time(at);
        self.clock.running()
            && self.clock.rate == 1.0
            && self.volume > 0.0
            && self.clock.end.is_none_or(|e| t < e)
            && self.sound.is_some_and(|s| t < s.saturating_add(REST))
    }

    /// Rebases the wall clock on the current time (before its rate or state changes).
    fn sync(&mut self, at: Instant) {
        self.clock.base = self.time(at);
        self.clock.since = at;
    }

    /// Where a picture with timestamp `at` goes in the queue (kept in presentation order).
    fn queue_pos(&self, at: Micros) -> usize {
        self.frames.partition_point(|f| f.pts <= at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pts: Micros) -> VideoFrame {
        VideoFrame { pts, duration: 40_000, width: 4, height: 2, nv12: vec![128; 12] }
    }

    #[test]
    fn shows_the_frame_for_the_clock_and_reports_it() {
        let hub = MediaHub::default();
        let media = |n: NodeId| n == NodeId(7);
        hub.command(1, SinkCmd::Open { node: 3 }, media);
        assert!(hub.is_empty(), "only media elements get a sink");
        hub.command(1, SinkCmd::Open { node: 7 }, media);
        hub.command(1, SinkCmd::Start { epoch: 1, time: 0, has_audio: false }, media);
        hub.video(1, 0, frame(0)); // old epoch: dropped
        hub.video(1, 1, VideoFrame { width: 3, ..frame(0) }); // malformed: dropped
        assert!(hub.frame_for(NodeId(7)).is_none());
        for i in (0..10).rev() {
            hub.video(1, 1, frame(i * 40_000));
        }
        // Paused: the first frame shows.
        let a = hub.frame_for(NodeId(7)).unwrap();
        assert_eq!((a.raster_width, a.version), (4, 1));
        assert!(!hub.animating());
        // Running from 0.2 s: the frame for 0.2 s shows, same id, newer version.
        hub.command(1, SinkCmd::Start { epoch: 2, time: 200_000, has_audio: false }, media);
        for i in 0..10 {
            hub.video(1, 2, frame(i * 40_000));
        }
        hub.command(1, SinkCmd::Play, media);
        assert!(hub.animating());
        let b = hub.frame_for(NodeId(7)).unwrap();
        assert_eq!((b.id, b.version), (a.id, 2));
        let reports = hub.due_reports();
        assert_eq!(reports.len(), 1);
        assert!(reports[0].2 >= 200_000 && reports[0].3);
        assert!(hub.due_reports().is_empty(), "not again before the interval");
        // A stall holds the clock and is reported at once.
        hub.command(1, SinkCmd::Stall(true), media);
        let r = hub.due_reports();
        assert_eq!(r.len(), 1);
        assert!(!r[0].3);
        hub.command(1, SinkCmd::Close, media);
        assert!(hub.is_empty());
    }

    /// Also the frame that shows already.
    #[test]
    fn a_video_from_elsewhere_isnt_the_pages_to_read() {
        let hub = MediaHub::default();
        let media = |n: NodeId| n == NodeId(7);
        hub.command(1, SinkCmd::Open { node: 7 }, media);
        hub.command(1, SinkCmd::Start { epoch: 1, time: 0, has_audio: false }, media);
        hub.video(1, 1, frame(0));
        assert!(hub.frame_for(NodeId(7)).unwrap().clean);
        hub.taint(2);
        assert!(hub.frame_for(NodeId(7)).unwrap().clean);
        hub.taint(1);
        assert!(!hub.frame_for(NodeId(7)).unwrap().clean);
        hub.command(1, SinkCmd::Start { epoch: 2, time: 0, has_audio: false }, media);
        hub.video(1, 2, frame(0));
        assert!(!hub.frame_for(NodeId(7)).unwrap().clean);
    }

    #[test]
    fn a_muted_tab_is_silent_at_any_volume() {
        let hub = MediaHub::default();
        assert_eq!(hub.loudness(0.7), 0.7);
        hub.set_muted(true);
        assert_eq!(hub.loudness(0.7), 0.0);
        hub.set_muted(false);
        assert_eq!(hub.loudness(0.7), 0.7);
    }

    #[test]
    fn a_page_plays_sound_while_there_is_some_to_hear() {
        let hub = MediaHub::default();
        // (Nobody is to hear the test.)
        hub.set_muted(true);
        let media = |_: NodeId| true;
        let send = |cmd| hub.command(1, cmd, media);
        let note = |pts, v: f32| AudioChunk { pts, rate: 48_000, channels: 2, samples: vec![v; 9600] };
        let sounds = || hub.sinks.lock()[&1].sounds(Instant::now());
        let hear = |c: AudioChunk| hub.sinks.lock().get_mut(&1).unwrap().note_sound(&c);
        send(SinkCmd::Open { node: 7 });
        send(SinkCmd::Start { epoch: 1, time: 0, has_audio: true });
        send(SinkCmd::Play);
        assert!(!sounds(), "nothing came yet");
        hear(note(0, 0.0));
        hear(note(100_000, f32::NAN));
        assert!(!sounds(), "a silent track");
        hear(note(200_000, 0.5));
        assert!(sounds());
        for (off, on) in [
            (SinkCmd::Pause, SinkCmd::Play),
            (SinkCmd::Stall(true), SinkCmd::Stall(false)),
            (SinkCmd::Volume(0.0), SinkCmd::Volume(0.3)),
            (SinkCmd::Rate(2.0), SinkCmd::Rate(1.0)),
            (SinkCmd::End(0), SinkCmd::End(9_000_000)),
        ] {
            send(off.clone());
            assert!(!sounds(), "{off:?}");
            send(on.clone());
            assert!(sounds(), "{on:?}");
        }
        // Long after the last sound.
        send(SinkCmd::Start { epoch: 2, time: 60_000_000, has_audio: true });
        hear(note(0, 0.5));
        assert!(!sounds());
        // The user's muting changes nothing; without a sound device there is no sound.
        send(SinkCmd::Start { epoch: 3, time: 0, has_audio: true });
        hub.audio(1, 3, note(0, 0.5));
        let device = hub.sinks.lock()[&1].audio.is_some();
        assert_eq!(hub.is_audible(), device);
    }

    #[test]
    fn the_clock_stops_at_the_end() {
        let mut c = Clock { base: 0, since: Instant::now() - Duration::from_secs(5), playing: true, stalled: false, rate: 2.0, end: None };
        assert!(c.now(Instant::now()) >= 10_000_000);
        c.end = Some(3_000_000);
        assert_eq!(c.now(Instant::now()), 3_000_000);
    }
}
