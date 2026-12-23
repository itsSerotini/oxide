//! Playing a WebM file over byte-range fetches. The file is read in order, as far ahead of
//! the position as needed; a seek goes on at the cluster the file's index names, or at the
//! last one seen before that time.

use crate::buffer::TrackBuffer;
use crate::engine::{AUDIO_BUDGET, InitInfo, MediaChunk, PState, Slot, VIDEO_BUDGET, secs};
use crate::mime::Caps;
use crate::mp4::{Micros, Movie, Parsed, Sample, Track, TrackKind};
use crate::progressive::{CHUNK_SIZE, PROBE_SIZE, READAHEAD, Step};
use crate::webm::Parser;

/// How much further to read when a track has nothing at the position.
const PATIENCE: Micros = 30_000_000;
/// The most that is read of a file before its tracks are found, and of its index.
const MAX_HEAD: u64 = 64 << 20;
/// Clusters to go back when one doesn't start with a keyframe.
const MAX_BACK: u8 = 8;

pub(crate) struct Stream {
    parser: Parser,
    /// The tracks that are played, once known.
    tracks: Vec<(u32, TrackKind)>,
    /// The time read so far without a gap: where it began, and the latest frame's.
    run: Option<(Micros, Micros)>,
    /// The end of the file was reached in this run.
    ended: bool,
    /// Reading the file's index, to go to this time after it.
    index_for: Option<Micros>,
    /// A seek whose first keyframe hasn't come yet: the time, where it reads from, tries left.
    seek: Option<(Micros, u64, u8)>,
    /// The bytes read for the index.
    read: u64,
    knows_duration: bool,
}

impl Stream {
    pub fn new() -> Self {
        Stream {
            parser: Parser::new(),
            tracks: Vec::new(),
            run: None,
            ended: false,
            index_for: None,
            seek: None,
            read: 0,
            knows_duration: false,
        }
    }

    pub fn on_data(&mut self, chunk: &MediaChunk, len: Option<u64>, caps: &Caps, st: &mut PState) -> Step {
        let want = self.parser.wants();
        let end = chunk.offset.saturating_add(chunk.data.len() as u64);
        if chunk.data.is_empty() || chunk.offset > want || end <= want {
            // Nothing there: the end, unless the server knows of more.
            if len.is_some_and(|l| want < l) {
                return self.fail("truncated WebM file");
            }
            return self.at_end(len, st);
        }
        let data = &chunk.data[(want - chunk.offset) as usize..];
        self.read = self.read.saturating_add(data.len() as u64);
        let parsed = self.parser.push(data);
        if let Some(t) = self.index_for {
            // Whatever came of it, the index isn't asked for again.
            if self.parser.at_index() && parsed.is_ok() && self.read < MAX_HEAD {
                return self.pump(len, false, st);
            }
            if self.parser.index_at().is_some() {
                self.parser.drop_index();
            }
            self.index_for = None;
            self.go_to(t, st);
            return self.pump(len, false, st);
        }
        let parsed = match parsed {
            Ok(p) => p,
            Err(e) => {
                // An index that names a wrong place: without it, seeking is only slower.
                if let Some((t, ..)) = self.seek
                    && self.parser.drop_index()
                {
                    self.go_to(t, st);
                    return self.pump(len, false, st);
                }
                return self.fail(e.0);
            }
        };
        let mut step = Step::default();
        for p in parsed {
            match p {
                Parsed::Init(movie) if self.tracks.is_empty() => {
                    let Some(info) = self.choose(&movie, caps, st) else {
                        return self.fail("no playable track in WebM");
                    };
                    step.meta = Some(info);
                    if st.position > 0 {
                        // Asked for before anything was known.
                        let (more, _) = self.on_seek(st.position, len, false, st);
                        return Step { meta: step.meta, notify: true, ..more };
                    }
                }
                // Another file behind the first isn't played.
                Parsed::Init(_) => {}
                Parsed::Samples(s) => {
                    if self.feed(s, st) {
                        // Too late a start for the seek: from an earlier cluster.
                        return self.pump(len, false, st);
                    }
                }
            }
        }
        if self.tracks.is_empty() && self.read > MAX_HEAD {
            return self.fail("no tracks in WebM");
        }
        let more = self.pump(len, false, st);
        Step { meta: step.meta, notify: true, ..more }
    }

    /// Whether it is known what the file holds.
    pub fn has_tracks(&self) -> bool {
        !self.tracks.is_empty()
    }

    fn fail(&self, why: &str) -> Step {
        if self.tracks.is_empty() {
            Step { unsupported: Some(why.into()), ..Step::default() }
        } else {
            Step { error: Some(why.into()), ..Step::default() }
        }
    }

    /// Picks a video and an audio track that can be played.
    fn choose(&mut self, movie: &Movie, caps: &Caps, st: &mut PState) -> Option<InitInfo> {
        let mut chosen: Vec<&Track> = Vec::new();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            chosen.extend(movie.tracks.iter().find(|t| t.kind == kind && t.codec.as_ref().is_some_and(|c| caps.can_decode(c.kind))));
        }
        if chosen.is_empty() {
            return None;
        }
        st.waiting_init.clear();
        st.slots.clear();
        for t in &chosen {
            self.tracks.push((t.id, t.kind));
            st.slots.push(Slot {
                sb: 0,
                kind: t.kind,
                configs: vec![std::sync::Arc::new((*t).clone())],
                buf: TrackBuffer::new(t.kind == TrackKind::Video),
            });
        }
        self.knows_duration = movie.duration.is_some();
        let v = chosen.iter().find(|t| t.kind == TrackKind::Video);
        Some(InitInfo {
            duration: movie.duration.map_or(f64::INFINITY, secs),
            width: v.map_or(0, |t| t.width),
            height: v.map_or(0, |t| t.height),
            has_video: v.is_some(),
            has_audio: chosen.iter().any(|t| t.kind == TrackKind::Audio),
        })
    }

    /// Hands frames to the track buffers. True: reading has to go on elsewhere.
    fn feed(&mut self, samples: Vec<Sample>, st: &mut PState) -> bool {
        let mut by_track: Vec<Vec<Sample>> = vec![Vec::new(); self.tracks.len()];
        for mut s in samples {
            let Some(i) = self.tracks.iter().position(|t| t.0 == s.track) else { continue };
            s.config = 1;
            by_track[i].push(s);
        }
        if let Some((t, from, tries)) = self.seek {
            let video = self.tracks.iter().position(|t| t.1 == TrackKind::Video);
            let first = by_track[video.unwrap_or(0)].iter().find(|s| s.key);
            if let Some(first) = first {
                self.seek = None;
                if first.pts > t
                    && tries > 0
                    && let Some(before) = self.parser.place_before(from)
                {
                    self.read_from(before, t, tries - 1, st);
                    return true;
                }
            }
        }
        for s in by_track.iter().flatten() {
            let r = self.run.get_or_insert((s.pts, s.pts));
            *r = (r.0.min(s.pts), r.1.max(s.pts));
        }
        for ((_, kind), batch) in self.tracks.iter().zip(by_track) {
            let Some(slot) = st.slots.iter_mut().find(|s| s.kind == *kind).filter(|_| !batch.is_empty()) else { continue };
            slot.buf.append(batch, 0, (Micros::MIN, Micros::MAX));
            let budget = if *kind == TrackKind::Video { VIDEO_BUDGET } else { AUDIO_BUDGET };
            slot.buf.evict_before(st.position - 5_000_000, budget);
        }
        false
    }

    fn at_end(&mut self, len: Option<u64>, st: &mut PState) -> Step {
        if self.tracks.is_empty() {
            return self.fail("no tracks in WebM");
        }
        if let Some(t) = self.index_for.take() {
            self.parser.drop_index();
            self.go_to(t, st);
            return self.pump(len, false, st);
        }
        let last = self.parser.finish();
        if self.feed(last, st) {
            return self.pump(len, false, st);
        }
        if let Some((t, ..)) = self.seek.take()
            && self.run.is_none()
            && self.parser.drop_index()
        {
            // The index named a place behind the end.
            self.go_to(t, st);
            return self.pump(len, false, st);
        }
        self.ended = true;
        st.eos = true;
        let end = st.slots.iter().filter_map(|s| s.buf.buffered().last().map(|r| r.1)).max();
        let duration = end.filter(|_| !std::mem::replace(&mut self.knows_duration, true)).map(secs);
        Step { notify: true, duration, ..Step::default() }
    }

    /// What to read next, if it is time to.
    pub fn pump(&mut self, len: Option<u64>, in_flight: bool, st: &mut PState) -> Step {
        if in_flight || self.ended {
            return Step::default();
        }
        let start = self.parser.wants();
        if len.is_some_and(|l| start >= l) {
            return self.at_end(len, st);
        }
        if let Some((_, front)) = self.run
            && self.index_for.is_none()
        {
            let target = st.position.saturating_add(READAHEAD);
            let there = st.slots.iter().all(|s| s.buf.buffered_end_from(st.position).is_some());
            if front > target && self.seek.is_none() && (there || front > target.saturating_add(PATIENCE)) {
                return Step::default();
            }
        }
        let size = if self.tracks.is_empty() { PROBE_SIZE } else { CHUNK_SIZE };
        Step { fetch: Some((0, start, start.saturating_add(size))), ..Step::default() }
    }

    /// The step after a seek, and whether what is being fetched is of no use any more.
    pub fn on_seek(&mut self, t: Micros, len: Option<u64>, in_flight: bool, st: &mut PState) -> (Step, bool) {
        if self.tracks.is_empty() {
            return (Step::default(), false);
        }
        let read = self.run.is_some_and(|(from, front)| from <= t && t <= front);
        if read && self.index_for.is_none() && st.slots.iter().all(|s| s.buf.buffered_end_from(t).is_some()) {
            // It is there, and reading goes on where it was.
            st.eos = self.ended;
            self.seek = None;
            return (self.pump(len, in_flight, st), false);
        }
        self.run = None;
        self.ended = false;
        st.eos = false;
        if let Some(at) = self.parser.index_at() {
            self.index_for = Some(t);
            self.read = 0;
            self.parser.continue_at(at);
        } else {
            self.go_to(t, st);
        }
        (self.pump(len, false, st), true)
    }

    fn go_to(&mut self, t: Micros, st: &mut PState) {
        match self.parser.place_of(t) {
            Some(at) => self.read_from(at, t, MAX_BACK, st),
            None => self.parser.start_over(),
        }
    }

    fn read_from(&mut self, at: u64, t: Micros, tries: u8, st: &mut PState) {
        self.parser.continue_at(at);
        self.seek = Some((t, at, tries));
        self.run = None;
        self.ended = false;
        for s in &mut st.slots {
            s.buf.require_key();
        }
    }
}
