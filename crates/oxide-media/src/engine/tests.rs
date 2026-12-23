use super::*;
use crate::mime::{CodecKind, Container};
use crate::mp4::tests::{ASC, AVCC, fragment, init_segment, init_segment_with, media_segment, progressive_mp4};
use std::time::Instant;

type FetchReq = (PlayerId, u32, String, u64, u64);

#[derive(Default)]
struct Rec {
    events: Mutex<Vec<Event>>,
    sinks: Mutex<Vec<(PlayerId, SinkCmd)>>,
    frames: Mutex<Vec<(u32, Micros, u32, u32)>>,
    audio: Mutex<Vec<(u32, Micros, usize)>>,
    fetches: Mutex<Vec<FetchReq>>,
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
    fn fetch(&self, player: PlayerId, id: u32, url: String, start: u64, end: u64) {
        self.fetches.lock().unwrap().push((player, id, url, start, end));
    }
}

impl Rec {
    fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn take_fetches(&self) -> Vec<FetchReq> {
        std::mem::take(&mut *self.fetches.lock().unwrap())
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

/// Serves all pending range requests against `file`, capping each reply at `cap` bytes to
/// exercise multi-chunk scanning and progressive streaming.
fn serve_fetches(e: &mut Engine, rec: &Rec, file: &[u8], cap: usize) -> usize {
    let mut served = 0;
    loop {
        let reqs = rec.take_fetches();
        if reqs.is_empty() {
            return served;
        }
        for (player, id, _, start, end) in reqs {
            served += 1;
            let total = file.len() as u64;
            let data = if start >= total {
                Vec::new()
            } else {
                let s = start as usize;
                let e_idx = (end as usize).min(file.len()).min(s.saturating_add(cap));
                file[s..e_idx].to_vec()
            };
            e.media_data(player, id, Ok(MediaChunk { offset: start, total: Some(total), data }));
        }
    }
}

#[test]
fn progressive_mp4_scans_moov_at_start_and_end_and_rejects_bad_data() {
    let vs: Vec<Sample> = (0..30)
        .map(|i| Sample {
            track: 1,
            dts: i * 33_333,
            pts: i * 33_333,
            duration: 33_333,
            key: i % 15 == 0,
            data: Arc::from(vec![(i % 251) as u8; 120]),
            config: 0,
        })
        .collect();
    let aus: Vec<Sample> = (0..44)
        .map(|i| Sample {
            track: 2,
            dts: i * 23_220,
            pts: i * 23_220,
            duration: 23_220,
            key: true,
            data: Arc::from(vec![(i % 199) as u8; 40]),
            config: 0,
        })
        .collect();
    for moov_at_end in [false, true] {
        let file = progressive_mp4(Some((AVCC, &vs)), Some((ASC, &aus)), moov_at_end);
        let rec = Arc::new(Rec::default());
        let mut e = Engine::new(caps(), rec.clone());
        // Keep the decode thread from touching fake sample bytes by using a fresh engine?
        // Actually the decode thread starts paused, and decodes preroll; fake H.264 bytes
        // may be rejected by MF, so test audio-less / check LoadedMeta + State before decode
        // or check on a short range cap. Better: feed metadata and check LoadedMeta + State
        // right away (on the engine thread, synchronously during serve_fetches!).
        e.command(Command::AttachUrl { player: 7, node: 4, url: "https://example.com/v.mp4".into() });
        let n = serve_fetches(&mut e, &rec, &file, 256);
        assert!(n >= 2, "expected multiple range fetches for moov_at_end={moov_at_end}, got {n}");
        let ev = rec.take_events();
        let meta = ev.iter().find_map(|e| match e {
            Event::LoadedMeta { player: 7, info } => Some(info),
            _ => None,
        });
        let info = meta.unwrap_or_else(|| panic!("no LoadedMeta (moov_at_end={moov_at_end}): {ev:?}"));
        assert_eq!((info.width, info.height, info.has_video, info.has_audio), (320, 240, true, true));
        assert!((info.duration - 1.0).abs() < 0.05, "duration {:?}", info.duration);
        assert!(
            ev.iter().any(|e| matches!(e, Event::State { player: 7, ready: 4, buffered } if !buffered.is_empty())),
            "ready state (moov_at_end={moov_at_end}): {ev:?}"
        );
        e.command(Command::Detach { player: 7 });
    }
    // Non-MP4 bytes fail cleanly with Unsupported.
    let rec = Arc::new(Rec::default());
    let mut e = Engine::new(caps(), rec.clone());
    e.command(Command::AttachUrl { player: 8, node: 4, url: "https://example.com/not-mp4".into() });
    serve_fetches(&mut e, &rec, b"<html><body>404</body></html>", 4096);
    let ev = rec.take_events();
    assert!(ev.iter().any(|e| matches!(e, Event::Unsupported { player: 8, .. })), "{ev:?}");
}

#[cfg(windows)]
#[test]
fn plays_progressive_mp4_with_real_h264_and_aac() {
    use crate::decode::mf_tests::{encode_aac, encode_h264};
    let (Some((avcc, vs)), Some((asc, aus))) = (encode_h264(60), encode_aac(2.0)) else {
        eprintln!("no Media Foundation encoders: skipped");
        return;
    };
    for (idx, moov_at_end) in [false, true].into_iter().enumerate() {
        let player = 10 + idx as PlayerId;
        let file = progressive_mp4(Some((&avcc, &vs)), Some((&asc, &aus)), moov_at_end);
        let rec = Arc::new(Rec::default());
        let mut e = Engine::new(caps(), rec.clone());
        e.command(Command::AttachUrl { player, node: 9, url: "https://example.com/clip.mp4".into() });
        // Serve in 16 KiB slices so both moov-at-end and mdat require several range fetches.
        let fetches = serve_fetches(&mut e, &rec, &file, 16 << 10);
        assert!(fetches >= 2, "expected multiple range requests (moov_at_end={moov_at_end}): {fetches}");
        rec.wait("progressive preroll", |r| r.frames.lock().unwrap().len() >= 25 && !r.audio.lock().unwrap().is_empty());
        let ev = rec.take_events();
        assert!(
            ev.iter().any(|e| matches!(e, Event::LoadedMeta { player: p, info } if *p == player && info.width == 320 && info.height == 240 && info.duration > 1.8)),
            "moov_at_end={moov_at_end}: {ev:?}"
        );
        assert!(ev.iter().any(|e| matches!(e, Event::State { player: p, ready: 4, .. } if *p == player)), "{ev:?}");
        assert!(ev.iter().any(|e| matches!(e, Event::Resize { player: p, width: 320, height: 240 } if *p == player)), "{ev:?}");
        // Seek to 1.5 s and decode epoch 1 to the end.
        e.command(Command::Play { player });
        e.command(Command::Seek { player, time: 1.5 });
        serve_fetches(&mut e, &rec, &file, 16 << 10);
        rec.wait("progressive seek", |r| r.frames.lock().unwrap().iter().filter(|f| f.0 == 1).count() >= 10);
        let ev = rec.take_events();
        assert!(ev.iter().any(|e| matches!(e, Event::Seeked { player: p, .. } if *p == player)), "{ev:?}");
        assert!(rec.frames.lock().unwrap().iter().filter(|f| f.0 == 1).all(|f| f.1 + 33_334 > 1_500_000));
        // Reach the end of the file.
        e.clock(player, 1, 1_990_000, true);
        let ev = rec.take_events();
        assert!(ev.iter().any(|e| matches!(e, Event::Ended { player: p } if *p == player)), "{ev:?}");
        e.command(Command::Detach { player });
    }
}

#[cfg(windows)]
mod webm {
    use super::*;
    use crate::decode::mf_tests::{encode_vp9, opus_silence};
    use crate::webm::tests::{cluster, ebml, el, info, simple, tracks, with_index};

    fn caps() -> Caps {
        Caps { codecs: vec![CodecKind::Vp9, CodecKind::Opus], containers: vec![Container::WebM] }
    }

    /// Its time in milliseconds, and itself.
    type Cluster = (u64, Vec<u8>);

    /// Four seconds of pictures and sound: a cluster for each keyframe.
    fn clip() -> Option<(Vec<u8>, Vec<Cluster>)> {
        let video = encode_vp9(120)?;
        let (head, sound) = opus_silence(200);
        let mut keys: Vec<i64> = video.iter().filter(|s| s.key).map(|s| s.pts).collect();
        if keys.len() < 2 {
            eprintln!("the encoder made one keyframe only");
        }
        keys.push(i64::MAX);
        let clusters = keys.windows(2).map(|k| {
            let mut all: Vec<&Sample> = video.iter().chain(&sound).filter(|s| (k[0]..k[1]).contains(&s.pts)).collect();
            all.sort_by_key(|s| s.pts);
            let ms = k[0] / 1000;
            let blocks: Vec<Vec<u8>> = all.iter().map(|s| simple(s.track as u8, (s.pts / 1000 - ms) as i16, s.key, &s.data)).collect();
            (ms as u64, cluster(ms as u64, &blocks))
        });
        Some((tracks(Some((1, b"V_VP9", b"")), Some((2, b"A_OPUS", &head)), (320, 240)), clusters.collect()))
    }

    #[test]
    fn plays_and_seeks_in_a_file() {
        let Some((tracks, clusters)) = clip() else {
            eprintln!("no VP9 encoder: skipped");
            return;
        };
        // With an index, with ones that point into something or behind the end, without
        // one and with no duration.
        let plain = [ebml(), el(0x1853_8067, &[info(None), tracks.clone(), clusters.iter().flat_map(|c| c.1.clone()).collect()].concat())];
        let files = [0, 3, 1 << 40].map(|off| with_index(tracks.clone(), Some(4000.0), &clusters, off)).into_iter().chain([plain.concat()]);
        for (i, file) in files.enumerate() {
            let file = &file;
            let rec = Arc::new(Rec::default());
            let mut e = Engine::new(caps(), rec.clone());
            e.command(Command::AttachUrl { player: 1, node: 9, url: "https://a.test/clip".into() });
            assert!(serve_fetches(&mut e, &rec, file, 4 << 10) > 3);
            rec.wait("preroll", |r| r.frames.lock().unwrap().len() >= 25 && r.audio.lock().unwrap().len() > 10);
            let ev = rec.take_events();
            let meta = ev.iter().find_map(|e| if let Event::LoadedMeta { info, .. } = e { Some(info.clone()) } else { None }).unwrap();
            assert_eq!((meta.width, meta.height, meta.has_video, meta.has_audio), (320, 240, true, true));
            if i == 3 {
                assert!(meta.duration.is_infinite());
                assert!(ev.iter().any(|e| matches!(e, Event::Duration { duration, .. } if (3.9..4.1).contains(duration))), "{ev:?}");
            } else {
                assert_eq!(meta.duration, 4.0);
            }
            assert!(ev.iter().any(|e| matches!(e, Event::State { ready: 4, .. })), "{ev:?}");
            e.command(Command::Play { player: 1 });
            for (epoch, to) in [(1, 3.5), (2, 0.5)] {
                e.command(Command::Seek { player: 1, time: to });
                serve_fetches(&mut e, &rec, file, 4 << 10);
                rec.wait("the seek", |r| r.frames.lock().unwrap().iter().filter(|f| f.0 == epoch).count() >= 10);
                let at = (to * 1e6) as i64;
                assert!(rec.frames.lock().unwrap().iter().filter(|f| f.0 == epoch).all(|f| f.1 + 40_000 > at));
            }
            e.command(Command::Seek { player: 1, time: 3.5 });
            serve_fetches(&mut e, &rec, file, 4 << 10);
            e.clock(1, 3, 3_990_000, true);
            assert!(rec.take_events().iter().any(|e| matches!(e, Event::Ended { .. })), "file {i}");
        }
    }

    #[test]
    fn a_seek_before_the_file_is_known_and_one_past_what_was_read() {
        let Some((tracks, clusters)) = clip() else { return };
        // Far apart: the second half isn't read ahead of time.
        let later: Vec<(u64, Vec<u8>)> = (0..12u64)
            .map(|i| {
                let blocks: Vec<Vec<u8>> = (0..100i16).map(|n| simple(2, n * 20, true, &[0xf8, 0xff, 0xfe])).collect();
                (i * 2000, cluster(i * 2000, &blocks))
            })
            .collect();
        assert!(!clusters.is_empty() && !tracks.is_empty());
        let sound = crate::webm::tests::tracks(None, Some((2, b"A_OPUS", &opus_silence(0).0)), (0, 0));
        for index in [true, false] {
            let file = if index {
                with_index(sound.clone(), Some(24_000.0), &later, 0)
            } else {
                [ebml(), el(0x1853_8067, &[info(Some(24_000.0)), sound.clone(), later.iter().flat_map(|c| c.1.clone()).collect()].concat())]
                    .concat()
            };
            let rec = Arc::new(Rec::default());
            let mut e = Engine::new(caps(), rec.clone());
            e.command(Command::AttachUrl { player: 1, node: 9, url: "https://a.test/clip".into() });
            e.command(Command::Seek { player: 1, time: 15.0 });
            let mut read = 0;
            for _ in 0..200 {
                for (p, id, _, start, end) in rec.take_fetches() {
                    let end = (end as usize).min(file.len()).min(start as usize + 1000);
                    let data = file[start as usize..end].to_vec();
                    read += data.len();
                    e.media_data(p, id, Ok(MediaChunk { offset: start, total: Some(file.len() as u64), data }));
                }
            }
            rec.wait("sound", |r| !r.audio.lock().unwrap().is_empty());
            let first = rec.audio.lock().unwrap()[0];
            assert!((14_900_000..15_100_000).contains(&first.1), "{first:?}");
            assert!(rec.take_events().iter().any(|e| matches!(e, Event::Seeked { .. })));
            if index {
                assert!(read < file.len(), "the index saves reading: {read} of {}", file.len());
            }
        }
    }

    #[test]
    fn plays_an_appended_stream_to_its_end() {
        let Some((tracks, clusters)) = clip() else { return };
        let rec = Arc::new(Rec::default());
        let mut e = Engine::new(caps(), rec.clone());
        e.command(Command::AttachSource { player: 1, node: 9, ms: 1 });
        e.command(Command::AddSourceBuffer { ms: 1, sb: 1, mime: r#"video/webm; codecs="vp9,opus""#.into() });
        // The segment's size isn't known, as in a live stream.
        let init = [ebml(), vec![0x18, 0x53, 0x80, 0x67, 0xff], info(None), tracks].concat();
        e.command(Command::Append { sb: 1, data: init });
        let ev = rec.take_events();
        assert!(matches!(appended(&ev)[0], Event::Appended { init: Some(i), .. } if i.duration.is_nan() && i.has_audio), "{ev:?}");
        for (_, c) in &clusters {
            let half = c.len() / 2;
            e.command(Command::Append { sb: 1, data: c[..half].to_vec() });
            e.command(Command::Append { sb: 1, data: c[half..].to_vec() });
        }
        let ev = rec.take_events();
        assert!(appended(&ev).iter().all(|e| matches!(e, Event::Appended { error: None, .. })), "{ev:?}");
        e.command(Command::EndOfStream { ms: 1 });
        rec.wait("preroll", |r| r.frames.lock().unwrap().len() >= 25 && r.audio.lock().unwrap().len() > 10);
        e.command(Command::Play { player: 1 });
        e.clock(1, 0, 3_990_000, true);
        assert!(rec.take_events().iter().any(|e| matches!(e, Event::Ended { .. })));
        // Tracks that change within one append: each frame goes with its own. The frame a
        // `changeType` or an abort finds waiting isn't lost.
        e.command(Command::AttachSource { player: 2, node: 9, ms: 2 });
        e.command(Command::AddSourceBuffer { ms: 2, sb: 3, mime: r#"video/webm; codecs="vp9""#.into() });
        let video = |private: &[u8]| {
            let head = [ebml(), vec![0x18, 0x53, 0x80, 0x67, 0xff], info(None)].concat();
            [head, crate::webm::tests::tracks(Some((1, b"V_VP9", private)), None, (2, 2))].concat()
        };
        let one = |ms: u64| cluster(ms, &[simple(1, 0, true, b"x"), simple(1, 40, false, b"y")]);
        e.command(Command::Append { sb: 3, data: [video(b"1"), one(0), video(b"2"), one(80), video(b"3"), one(160)].concat() });
        let shared = e.players[&2].shared.clone();
        let configs: Vec<_> = shared.lock().slots[0].configs.iter().map(|t| t.codec.clone().unwrap().config).collect();
        assert_eq!(configs, [b"1", b"2", b"3"]);
        let unsized_cluster = [&[0x1f, 0x43, 0xb6, 0x75, 0xff, 0xe7, 0x81, 240][..], &simple(1, 0, true, b"z")].concat();
        e.command(Command::Append { sb: 3, data: unsized_cluster });
        e.command(Command::ChangeType { sb: 3, mime: r#"video/webm; codecs="vp9""#.into() });
        let end = shared.lock().slots[0].buf.buffered().last().unwrap().1;
        assert_eq!(end, 280_000);
        rec.take_events();
        // What isn't WebM ends in an append error.
        e.command(Command::AddSourceBuffer { ms: 1, sb: 2, mime: r#"audio/webm; codecs="opus""#.into() });
        e.command(Command::Append { sb: 2, data: init_segment() });
        assert!(matches!(appended(&rec.take_events())[0], Event::Appended { sb: 2, error: Some(_), .. }));
    }
}
