use super::*;
use crate::mime::{CodecKind, Container};
use crate::mp4::tests::{fragment, init_segment, init_segment_with, media_segment};
use std::time::Instant;

#[derive(Default)]
struct Rec {
    events: Mutex<Vec<Event>>,
    sinks: Mutex<Vec<(PlayerId, SinkCmd)>>,
    frames: Mutex<Vec<(u32, Micros, u32, u32)>>,
    audio: Mutex<Vec<(u32, Micros, usize)>>,
}

impl Output for Rec {
    fn event(&self, e: Event) {
        self.events.lock().unwrap().push(e);
    }
    fn sink(&self, p: PlayerId, c: SinkCmd) {
        self.sinks.lock().unwrap().push((p, c));
    }
    fn video(&self, _: PlayerId, epoch: u32, f: VideoFrame) {
        self.frames.lock().unwrap().push((epoch, f.pts, f.width, f.height));
    }
    fn audio(&self, _: PlayerId, epoch: u32, c: AudioChunk) {
        self.audio.lock().unwrap().push((epoch, c.pts, c.samples.len()));
    }
}

impl Rec {
    fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn wait(&self, what: &str, f: impl Fn(&Rec) -> bool) {
        let start = Instant::now();
        while !f(self) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}: {} frames, {} audio chunks, events {:?}",
                self.frames.lock().unwrap().len(),
                self.audio.lock().unwrap().len(),
                self.events.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn caps() -> Caps {
    Caps { codecs: vec![CodecKind::H264, CodecKind::Aac], containers: vec![Container::Mp4] }
}

const VIDEO: &str = r#"video/mp4; codecs="avc1.4d401e""#;

fn appended(events: &[Event]) -> Vec<&Event> {
    events.iter().filter(|e| matches!(e, Event::Appended { .. })).collect()
}

#[test]
fn source_buffer_appends_report_ranges_and_ready_states() {
    let rec = Arc::new(Rec::default());
    let mut e = Engine::new(caps(), rec.clone());
    e.command(Command::AddSourceBuffer { ms: 1, sb: 10, mime: VIDEO.into() });
    e.command(Command::AttachSource { player: 1, node: 5, ms: 1 });
    // Not playable data ends in an append error.
    e.command(Command::AddSourceBuffer { ms: 1, sb: 11, mime: "video/webm".into() });
    e.command(Command::Append { sb: 11, data: vec![1, 2, 3] });
    let ev = rec.take_events();
    assert!(matches!(appended(&ev)[0], Event::Appended { sb: 11, error: Some(_), .. }), "{ev:?}");
    // An init segment, then two seconds of (fake) video in two appends; decoding is paused
    // so the decode thread's errors on fake data don't matter here.
    e.command(Command::Append { sb: 10, data: init_segment() });
    let ev = rec.take_events();
    let Event::Appended { init: Some(info), error: None, .. } = appended(&ev)[0] else { panic!("{ev:?}") };
    assert_eq!((info.width, info.height, info.has_video, info.has_audio), (640, 360, true, true));
    assert!(ev.iter().any(|e| matches!(e, Event::State { ready: 1, .. })), "metadata: {ev:?}");
    e.command(Command::Append { sb: 10, data: media_segment(1, 0, 30, 10, true) });
    let ev = rec.take_events();
    // A muxed source buffer's ranges are its tracks' intersection: nothing without audio.
    let Event::Appended { buffered, .. } = appended(&ev)[0] else { panic!() };
    assert!(buffered.is_empty(), "{buffered:?}");
    assert!(!ev.iter().any(|e| matches!(e, Event::State { ready: 2.., .. })), "{ev:?}");
    e.command(Command::Append { sb: 10, data: media_segment(2, 0, 50, 10, true) });
    let ev = rec.take_events();
    let Event::Appended { buffered, .. } = appended(&ev)[0] else { panic!() };
    assert_eq!(buffered.len(), 1);
    assert!((buffered[0].1 - 1.0).abs() < 0.01, "{buffered:?}");
    assert!(ev.iter().any(|e| matches!(e, Event::State { ready: 3, .. })), "{ev:?}");
    // Timestamp offset moves what follows.
    e.command(Command::SetTimestampOffset { sb: 10, offset: 10.0 });
    e.command(Command::Append { sb: 10, data: media_segment(1, 0, 30, 10, true) });
    let ev = rec.take_events();
    let Event::Appended { buffered, .. } = appended(&ev)[0] else { panic!() };
    assert_eq!(buffered.len(), 1, "the audio ranges cap the intersection: {buffered:?}");
    // remove() drops video, which empties the intersection.
    e.command(Command::Remove { sb: 10, start: 0.0, end: 100.0 });
    let ev = rec.take_events();
    assert!(matches!(&ev[0], Event::Removed { sb: 10, buffered } if buffered.is_empty()), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, Event::State { ready: 1, .. })), "{ev:?}");
    e.command(Command::Detach { player: 1 });
    assert!(rec.sinks.lock().unwrap().iter().any(|(_, c)| *c == SinkCmd::Close));
}

#[cfg(windows)]
#[test]
fn plays_real_h264_and_aac_through_the_decode_thread() {
    use crate::decode::mf_tests::{encode_aac, encode_h264};
    let (Some((avcc, vs)), Some((asc, aus))) = (encode_h264(60), encode_aac(2.0)) else {
        eprintln!("no Media Foundation encoders: skipped");
        return;
    };
    let rec = Arc::new(Rec::default());
    let mut e = Engine::new(caps(), rec.clone());
    e.command(Command::AttachSource { player: 3, node: 9, ms: 2 });
    e.command(Command::AddSourceBuffer { ms: 2, sb: 1, mime: VIDEO.into() });
    e.command(Command::Append { sb: 1, data: init_segment_with(&avcc, &asc) });
    let audio: Vec<Sample> = aus.iter().map(|s| Sample { track: 2, ..s.clone() }).collect();
    e.command(Command::Append { sb: 1, data: [fragment(1, 15360, &vs[..30]), fragment(2, 44100, &audio)].concat() });
    // Paused: the first second of pictures and two of audio are decoded ahead.
    rec.wait("preroll", |r| r.frames.lock().unwrap().len() >= 25 && !r.audio.lock().unwrap().is_empty());
    let first = rec.frames.lock().unwrap()[0];
    // The encoder starts its timestamps one frame in.
    assert_eq!((first.0, first.2, first.3), (0, 320, 240));
    assert!(first.1 < 40_000, "{first:?}");
    let ev = rec.take_events();
    assert!(ev.iter().any(|e| matches!(e, Event::Resize { player: 3, width: 320, height: 240 })), "{ev:?}");
    // One second of video only is buffered: playing would stall at 1 s.
    e.command(Command::Play { player: 3 });
    e.clock(3, 0, 600_000, true);
    assert!(rec.sinks.lock().unwrap().iter().any(|(_, c)| *c == SinkCmd::Stall(true)), "{:?}", rec.sinks.lock().unwrap());
    e.command(Command::Append { sb: 1, data: fragment(1, 15360, &vs[30..]) });
    assert_eq!(rec.sinks.lock().unwrap().last(), Some(&(3, SinkCmd::Stall(false))));
    // Seeking to 1.5 s starts a new epoch from the keyframe before it; earlier pictures
    // aren't sent.
    e.command(Command::Seek { player: 3, time: 1.5 });
    rec.wait("frames after the seek", |r| r.frames.lock().unwrap().iter().any(|f| f.0 == 1));
    let ev = rec.take_events();
    assert!(ev.iter().any(|e| matches!(e, Event::Seeked { player: 3, .. })), "{ev:?}");
    rec.wait("decoding to the end", |r| r.frames.lock().unwrap().iter().filter(|f| f.0 == 1).count() >= 10);
    assert!(rec.frames.lock().unwrap().iter().filter(|f| f.0 == 1).all(|f| f.1 + 33_334 > 1_500_000));
    // End of stream: the clock reaching the end ends playback.
    e.command(Command::EndOfStream { ms: 2 });
    e.clock(3, 1, 1_990_000, true);
    let ev = rec.take_events();
    assert!(ev.iter().any(|e| matches!(e, Event::Ended { player: 3 })), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, Event::Time { time, .. } if (*time - 1.99).abs() < 1e-6)));
}
