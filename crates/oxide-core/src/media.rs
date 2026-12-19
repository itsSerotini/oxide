//! The browser side of media playback: one sink per playing element, holding the decoded
//! pictures a renderer sent, the element's clock, and the picture to show now. The UI asks
//! for that picture while painting (so frames follow the display), and the broker reports
//! the clock back to the renderer. HANDOFF §6f has the architecture.
//!
//! Everything here comes from a renderer and is checked: unknown players, wrong epochs,
//! odd sizes and oversized queues are dropped.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oxide_html::NodeId;
use oxide_media::Micros;
use oxide_media::decode::{AudioChunk, VideoFrame};
use oxide_media::engine::SinkCmd;
use parking_lot::Mutex;

use crate::image::{DecodedImage, new_image_id};

/// Pictures waiting to be shown, per element (the decoder runs ~1 s ahead).
const MAX_QUEUED_FRAMES: usize = 90;
/// Largest picture accepted from a renderer.
const MAX_SIDE: u32 = 4096;
/// How often the renderer hears the clock while it runs.
const CLOCK_INTERVAL: Duration = Duration::from_millis(100);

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
            t += (at.saturating_duration_since(self.since).as_secs_f64() * self.rate * 1e6) as Micros;
        }
        match self.end {
            Some(e) => t.min(e.max(self.base)),
            None => t,
        }
    }

    /// Changes something that affects the rate of advance: rebase first.
    fn rebase(&mut self, at: Instant) {
        self.base = self.now(at);
        self.since = at;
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
    /// When the renderer last heard the clock, and what it heard.
    reported: Option<(Instant, Micros, bool)>,
}

/// All sinks of one page (shared by the broker and every snapshot of the page).
#[derive(Default)]
pub struct MediaHub {
    sinks: Mutex<HashMap<u32, Sink>>,
}

impl std::fmt::Debug for MediaHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MediaHub({} sinks)", self.sinks.lock().len())
    }
}

impl MediaHub {
    /// A sink command from the renderer. `is_media` says whether a node is a `<video>` or
    /// `<audio>` element of the page (checked before a sink is opened for it).
    pub fn command(&self, player: u32, cmd: SinkCmd, is_media: impl Fn(NodeId) -> bool) {
        let now = Instant::now();
        let mut sinks = self.sinks.lock();
        if let SinkCmd::Open { node } = cmd {
            let node = NodeId(u32::try_from(node).unwrap_or(u32::MAX));
            if is_media(node) && sinks.len() < 64 {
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
        match cmd {
            SinkCmd::Open { .. } | SinkCmd::Close => {}
            SinkCmd::Start { epoch, time, has_audio: _ } => {
                s.epoch = epoch;
                s.frames.clear();
                s.clock.base = time;
                s.clock.since = now;
                s.clock.end = None;
                s.reported = None;
            }
            SinkCmd::Play => {
                s.clock.rebase(now);
                s.clock.playing = true;
            }
            SinkCmd::Pause => {
                s.clock.rebase(now);
                s.clock.playing = false;
                s.reported = None;
            }
            SinkCmd::Stall(on) => {
                s.clock.rebase(now);
                s.clock.stalled = on;
                s.reported = None;
            }
            SinkCmd::Rate(r) if r.is_finite() && r > 0.0 => {
                s.clock.rebase(now);
                s.clock.rate = r.clamp(0.0625, 16.0);
            }
            SinkCmd::Rate(_) => {}
            SinkCmd::Volume(v) => s.volume = v.clamp(0.0, 1.0),
            SinkCmd::End(e) => s.clock.end = Some(e),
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
        changed
    }

    /// Decoded audio for `player` (played from the next commit on; dropped for now).
    pub fn audio(&self, _player: u32, _epoch: u32, _chunk: AudioChunk) {}

    /// The picture element `node` shows now, converting the newest due frame if it changed.
    pub fn frame_for(&self, node: NodeId) -> Option<Arc<DecodedImage>> {
        let now = Instant::now();
        let mut sinks = self.sinks.lock();
        let s = sinks.values_mut().find(|s| s.node == node)?;
        let t = s.clock.now(now);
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
                };
                s.shown = Some((f.pts, Arc::new(img)));
            }
        }
        s.shown.as_ref().map(|(_, img)| img.clone())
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
            let t = s.clock.now(now);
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

    #[test]
    fn the_clock_stops_at_the_end() {
        let mut c = Clock { base: 0, since: Instant::now() - Duration::from_secs(5), playing: true, stalled: false, rate: 2.0, end: None };
        assert!(c.now(Instant::now()) >= 10_000_000);
        c.end = Some(3_000_000);
        assert_eq!(c.now(Instant::now()), 3_000_000);
    }
}
