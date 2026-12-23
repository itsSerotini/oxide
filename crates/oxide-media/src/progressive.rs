//! Progressive playback over byte-range fetches. WebM files are read in order (`stream.rs`).
//! For MP4: locates and parses `moov` (whether
//! at the start or end of the file), then feeds samples from `Movie.tables` into the
//! engine's track buffers on demand as playback advances or seeks.

use std::sync::Arc;

use crate::buffer::TrackBuffer;
use crate::engine::{AUDIO_BUDGET, InitInfo, MediaChunk, PState, Slot, VIDEO_BUDGET, secs};
use crate::mime::Caps;
use crate::mp4::{self, Micros, Sample, SampleRef, Track, TrackKind};
use crate::stream::Stream;

/// Initial range request size: holds `ftyp` + `moov` + initial `mdat` for typical faststart files.
pub(crate) const PROBE_SIZE: u64 = 256 << 10;
/// Range request size while streaming media samples.
pub(crate) const CHUNK_SIZE: u64 = 512 << 10;
/// Largest `moov` box accepted from an untrusted file.
const MAX_MOOV: u64 = 32 << 20;
/// Largest single byte-range request the engine asks the browser for.
const MAX_FETCH_CHUNK: u64 = 4 << 20;
/// How far ahead of playback position progressive fetching buffers samples.
pub(crate) const READAHEAD: Micros = 6_000_000;
/// Maximum top-level boxes scanned before giving up on finding `moov`.
const MAX_SCAN_HOPS: u32 = 32;
/// Recent fetched byte chunks kept in memory (covers interleaved and non-interleaved tracks).
const MAX_CACHE_CHUNKS: usize = 6;

struct InFlight {
    id: u32,
    start: u64,
}

struct ProgTrack {
    track: Track,
    samples: Vec<SampleRef>,
    next: usize,
}

enum Phase {
    Scanning {
        offset: u64,
        hops: u32,
    },
    ReadingMoov {
        moov_off: u64,
        moov_size: u64,
        buf: Vec<u8>,
    },
    Playing {
        tracks: Vec<ProgTrack>,
    },
    /// A WebM file.
    Stream(Box<Stream>),
    Failed,
}

/// Actions the engine should take after a progressive step.
#[derive(Default)]
pub(crate) struct Step {
    pub meta: Option<InitInfo>,
    pub fetch: Option<(u32, u64, u64)>,
    pub unsupported: Option<String>,
    pub error: Option<String>,
    pub notify: bool,
    /// The file's length turned out to be this (seconds), at its end.
    pub duration: Option<f64>,
}

pub(crate) struct Progressive {
    pub url: String,
    file_len: Option<u64>,
    next_fetch_id: u32,
    in_flight: Option<InFlight>,
    cache: Vec<(u64, Vec<u8>)>,
    phase: Phase,
}

impl Progressive {
    pub fn new(url: String) -> Self {
        Progressive {
            url,
            file_len: None,
            next_fetch_id: 0,
            in_flight: None,
            cache: Vec::new(),
            phase: Phase::Scanning { offset: 0, hops: 0 },
        }
    }

    /// Starts loading by requesting the initial probe range `[0, PROBE_SIZE)`.
    pub fn start(&mut self) -> (u32, u64, u64) {
        self.request(0, PROBE_SIZE)
    }

    fn request(&mut self, start: u64, end: u64) -> (u32, u64, u64) {
        let mut end = end.min(start.saturating_add(MAX_FETCH_CHUNK));
        if let Some(len) = self.file_len
            && len > start
        {
            end = end.min(len);
        }
        let end = end.max(start.saturating_add(1));
        self.next_fetch_id = self.next_fetch_id.wrapping_add(1).max(1);
        let id = self.next_fetch_id;
        self.in_flight = Some(InFlight { id, start });
        (id, start, end)
    }

    fn cache_put(&mut self, offset: u64, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        if self.cache.len() >= MAX_CACHE_CHUNKS {
            self.cache.remove(0);
        }
        self.cache.push((offset, data));
    }

    /// Handles an arriving byte-range response from the browser.
    pub fn on_data(&mut self, id: u32, result: Result<MediaChunk, String>, caps: &Caps, st: &mut PState) -> Step {
        let Some(flight) = self.in_flight.take() else {
            return Step::default();
        };
        if flight.id != id {
            // Stale answer from before a seek; keep waiting for the active request.
            self.in_flight = Some(flight);
            return Step::default();
        }
        let chunk = match result {
            Ok(c) => c,
            Err(e) => {
                let before_meta = match &self.phase {
                    Phase::Scanning { .. } | Phase::ReadingMoov { .. } => true,
                    Phase::Stream(s) => !s.has_tracks(),
                    _ => false,
                };
                self.phase = Phase::Failed;
                return if before_meta {
                    Step { unsupported: Some(e), ..Step::default() }
                } else {
                    Step { error: Some(e), ..Step::default() }
                };
            }
        };
        if let Some(total) = chunk.total {
            self.file_len = Some(total);
        }
        match &mut self.phase {
            Phase::Scanning { offset, hops } => {
                let offset = *offset;
                let hops = *hops;
                let chunk_end = chunk.offset.saturating_add(chunk.data.len() as u64);
                if chunk.data.is_empty() || chunk.offset > offset || chunk_end <= offset {
                    self.phase = Phase::Failed;
                    return Step { unsupported: Some("missing MP4 metadata".into()), ..Step::default() };
                }
                let view_start = (offset - chunk.offset) as usize;
                let view = &chunk.data[view_start..];
                if offset == 0 && crate::webm::looks_like_webm(view) {
                    let mut stream = Box::new(Stream::new());
                    let step = stream.on_data(&chunk, self.file_len, caps, st);
                    self.phase = Phase::Stream(stream);
                    return self.stream_step(step);
                }
                if offset == 0 && !looks_like_mp4(view) {
                    self.phase = Phase::Failed;
                    return Step { unsupported: Some("unsupported media format".into()), ..Step::default() };
                }
                let rem_len = self.file_len.and_then(|l| l.checked_sub(offset));
                let top = match mp4::scan_top_level(view, rem_len) {
                    Ok(t) => t,
                    Err(e) => {
                        self.phase = Phase::Failed;
                        return Step { unsupported: Some(e.to_string()), ..Step::default() };
                    }
                };
                if let Some((rel_off, moov_size)) = top.moov {
                    let moov_off = offset.saturating_add(rel_off);
                    if !(8..=MAX_MOOV).contains(&moov_size) {
                        self.phase = Phase::Failed;
                        return Step { unsupported: Some("invalid moov box size".into()), ..Step::default() };
                    }
                    let rel_u = rel_off as usize;
                    let avail = view.len().saturating_sub(rel_u).min(moov_size as usize);
                    let moov_part = view[rel_u..rel_u + avail].to_vec();
                    // Keep the chunk so any `mdat` bytes already fetched with it aren't refetched.
                    self.cache_put(chunk.offset, chunk.data);
                    if avail as u64 == moov_size {
                        return self.finish_moov(&moov_part, caps, st);
                    }
                    self.phase = Phase::ReadingMoov { moov_off, moov_size, buf: moov_part };
                    let next_start = moov_off.saturating_add(avail as u64);
                    let next_end = moov_off.saturating_add(moov_size);
                    let fetch = self.request(next_start, next_end);
                    return Step { fetch: Some(fetch), ..Step::default() };
                }
                // Keep the initial prefix (which typically holds the start of `mdat` when
                // `moov` sits at the end of the file).
                if offset == 0 {
                    self.cache_put(chunk.offset, chunk.data);
                }
                let next_off = offset.saturating_add(top.next);
                if top.next == 0 || hops + 1 >= MAX_SCAN_HOPS || self.file_len.is_some_and(|l| next_off >= l) {
                    self.phase = Phase::Failed;
                    return Step { unsupported: Some("no moov box in MP4".into()), ..Step::default() };
                }
                self.phase = Phase::Scanning { offset: next_off, hops: hops + 1 };
                let fetch = self.request(next_off, next_off.saturating_add(PROBE_SIZE));
                Step { fetch: Some(fetch), ..Step::default() }
            }
            Phase::ReadingMoov { moov_off, moov_size, buf } => {
                let moov_off = *moov_off;
                let moov_size = *moov_size;
                let need = moov_off.saturating_add(buf.len() as u64);
                let chunk_end = chunk.offset.saturating_add(chunk.data.len() as u64);
                if chunk.data.is_empty() || chunk.offset > need || chunk_end <= need {
                    self.phase = Phase::Failed;
                    return Step { unsupported: Some("truncated moov box".into()), ..Step::default() };
                }
                let rel = (need - chunk.offset) as usize;
                let take = (chunk.data.len() - rel).min(moov_size as usize - buf.len());
                buf.extend_from_slice(&chunk.data[rel..rel + take]);
                if buf.len() as u64 == moov_size {
                    let full = std::mem::take(buf);
                    return self.finish_moov(&full, caps, st);
                }
                let next_start = moov_off.saturating_add(buf.len() as u64);
                let next_end = moov_off.saturating_add(moov_size);
                let fetch = self.request(next_start, next_end);
                Step { fetch: Some(fetch), ..Step::default() }
            }
            Phase::Playing { .. } => {
                self.cache_put(chunk.offset, chunk.data);
                self.pump(st, Some(flight.start))
            }
            Phase::Stream(stream) => {
                let step = stream.on_data(&chunk, self.file_len, caps, st);
                self.stream_step(step)
            }
            Phase::Failed => Step::default(),
        }
    }

    /// Makes requests of what the reader of a WebM file wants.
    fn stream_step(&mut self, mut step: Step) -> Step {
        if step.error.is_some() || step.unsupported.is_some() {
            self.phase = Phase::Failed;
        }
        step.fetch = step.fetch.map(|(_, start, end)| self.request(start, end));
        step
    }

    fn finish_moov(&mut self, moov_box: &[u8], caps: &Caps, st: &mut PState) -> Step {
        let movie = match mp4::box_payload(moov_box).and_then(mp4::parse_moov) {
            Ok(m) => m,
            Err(e) => {
                self.phase = Phase::Failed;
                return Step { unsupported: Some(e.to_string()), ..Step::default() };
            }
        };
        let mut chosen: Vec<ProgTrack> = Vec::new();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            for t in movie.tracks.iter().filter(|t| t.kind == kind) {
                if !t.codec.as_ref().is_some_and(|c| caps.can_decode(c.kind)) {
                    continue;
                }
                if let Some((_, table)) = movie.tables.iter().find(|(id, tbl)| *id == t.id && !tbl.is_empty()) {
                    chosen.push(ProgTrack { track: t.clone(), samples: table.clone(), next: 0 });
                    break;
                }
            }
        }
        if chosen.is_empty() {
            self.phase = Phase::Failed;
            return Step { unsupported: Some("no playable track in MP4".into()), ..Step::default() };
        }
        let max_end = chosen.iter().filter_map(|pt| pt.samples.last().map(|s| s.pts + s.duration)).max();
        let v = chosen.iter().find(|pt| pt.track.kind == TrackKind::Video);
        let info = InitInfo {
            duration: movie
                .duration
                .or_else(|| chosen.iter().filter_map(|pt| pt.track.duration).max())
                .or(max_end)
                .map(secs)
                .unwrap_or(f64::NAN),
            width: v.map(|pt| pt.track.width).unwrap_or(0),
            height: v.map(|pt| pt.track.height).unwrap_or(0),
            has_video: v.is_some(),
            has_audio: chosen.iter().any(|pt| pt.track.kind == TrackKind::Audio),
        };
        st.waiting_init.clear();
        st.slots.clear();
        for pt in &mut chosen {
            if st.position > 0 {
                pt.next = seek_sample_index(&pt.samples, st.position, pt.track.kind == TrackKind::Video);
            }
            st.slots.push(Slot {
                sb: 0,
                kind: pt.track.kind,
                configs: vec![Arc::new(pt.track.clone())],
                buf: TrackBuffer::new(pt.track.kind == TrackKind::Video),
            });
        }
        self.phase = Phase::Playing { tracks: chosen };
        let mut step = self.pump(st, None);
        step.meta = Some(info);
        step.notify = true;
        step
    }

    /// Updates sample cursors after a seek to `t` and starts fetching if needed.
    pub fn on_seek(&mut self, t: Micros, st: &mut PState) -> Step {
        if let Phase::Stream(stream) = &mut self.phase {
            let (step, moved) = stream.on_seek(t, self.file_len, self.in_flight.is_some(), st);
            if moved {
                self.in_flight = None;
            }
            return self.stream_step(step);
        }
        let Phase::Playing { tracks } = &mut self.phase else {
            return Step::default();
        };
        let mut moved = false;
        for pt in tracks.iter_mut() {
            let Some(slot) = st.slots.iter_mut().find(|s| s.kind == pt.track.kind) else {
                continue;
            };
            let video = pt.track.kind == TrackKind::Video;
            match slot.buf.buffered_end_from(t) {
                None => {
                    pt.next = seek_sample_index(&pt.samples, t, video);
                    slot.buf.require_key();
                    st.eos = false;
                    moved = true;
                }
                Some(end) => {
                    // Already buffered at `t`: make sure `next` will continue from `end`
                    // if a previous seek had moved it elsewhere.
                    let out_of_place = pt.samples.get(pt.next).is_some_and(|s| s.pts < t || s.pts > end + 200_000)
                        || (pt.next >= pt.samples.len() && !st.eos);
                    if out_of_place {
                        pt.next = resume_sample_index(&pt.samples, end, video);
                        if pt.next < pt.samples.len() {
                            st.eos = false;
                        }
                        moved = true;
                    }
                }
            }
        }
        if moved {
            self.in_flight = None;
        }
        self.pump(st, None)
    }

    /// Feeds already-cached samples into `st.slots` up to `position + READAHEAD`, sets
    /// `st.eos` at the end, and requests the next byte range if needed.
    pub fn pump(&mut self, st: &mut PState, just_fetched: Option<u64>) -> Step {
        if let Phase::Stream(stream) = &mut self.phase {
            let step = stream.pump(self.file_len, self.in_flight.is_some(), st);
            return self.stream_step(step);
        }
        let pos = st.position;
        let target = pos.saturating_add(READAHEAD);
        let mut fed = false;
        let mut want: Option<(Micros, u64, u32)> = None;
        let all_done = {
            let Phase::Playing { tracks } = &mut self.phase else {
                return Step::default();
            };
            // First pass: extract every sample we already have in our byte cache.
            for pt in tracks.iter_mut() {
                let Some(slot) = st.slots.iter_mut().find(|s| s.kind == pt.track.kind) else {
                    continue;
                };
                let mut batch = Vec::new();
                while pt.next < pt.samples.len() {
                    let sr = pt.samples[pt.next];
                    let have_pos = slot.buf.buffered_end_from(pos).is_some() || !batch.is_empty();
                    if sr.dts > target && have_pos {
                        break;
                    }
                    let data: Arc<[u8]> = if sr.size == 0 {
                        Arc::from([])
                    } else if let Some(slice) = cache_get(&self.cache, sr.offset, sr.size) {
                        Arc::from(slice)
                    } else {
                        break;
                    };
                    batch.push(Sample {
                        track: pt.track.id,
                        dts: sr.dts,
                        pts: sr.pts,
                        duration: sr.duration,
                        key: sr.key,
                        data,
                        config: 1,
                    });
                    pt.next += 1;
                }
                if !batch.is_empty() {
                    slot.buf.append(batch, 0, (Micros::MIN, Micros::MAX));
                    let budget = if slot.kind == TrackKind::Video { VIDEO_BUDGET } else { AUDIO_BUDGET };
                    slot.buf.evict_before(pos - 5_000_000, budget);
                    fed = true;
                }
            }
            let done = tracks.iter().all(|pt| pt.next >= pt.samples.len());
            if !done && self.in_flight.is_none() {
                // Pick the track needing data with the earliest decode time so A/V stay aligned.
                for pt in tracks.iter() {
                    let Some(&sr) = pt.samples.get(pt.next) else {
                        continue;
                    };
                    let slot_has_pos =
                        st.slots.iter().find(|s| s.kind == pt.track.kind).is_some_and(|s| s.buf.buffered_end_from(pos).is_some());
                    if sr.dts > target && slot_has_pos {
                        continue;
                    }
                    if want.is_none_or(|(best_dts, _, _)| sr.dts < best_dts) {
                        want = Some((sr.dts, sr.offset, sr.size));
                    }
                }
            }
            done
        };
        if all_done {
            if !st.eos {
                st.eos = true;
                fed = true;
            }
            return Step { notify: fed, ..Step::default() };
        }
        let Some((_, off, size)) = want else {
            return Step { notify: fed, ..Step::default() };
        };
        if size as u64 > MAX_FETCH_CHUNK {
            self.phase = Phase::Failed;
            return Step { error: Some("MP4 sample exceeds maximum fetch size".into()), notify: fed, ..Step::default() };
        }
        if just_fetched == Some(off) {
            self.phase = Phase::Failed;
            return Step { error: Some("truncated MP4 media data".into()), notify: fed, ..Step::default() };
        }
        let end = off.saturating_add(size as u64).max(off.saturating_add(CHUNK_SIZE));
        let fetch = self.request(off, end);
        Step { fetch: Some(fetch), notify: fed, ..Step::default() }
    }
}

fn cache_get(cache: &[(u64, Vec<u8>)], offset: u64, size: u32) -> Option<&[u8]> {
    let end = offset.checked_add(size as u64)?;
    for (c_off, c_data) in cache.iter().rev() {
        let c_end = c_off.saturating_add(c_data.len() as u64);
        if *c_off <= offset && end <= c_end {
            let s = (offset - *c_off) as usize;
            return Some(&c_data[s..s + size as usize]);
        }
    }
    None
}

/// Checks whether the first 8 bytes look like a top-level ISO BMFF box.
fn looks_like_mp4(b: &[u8]) -> bool {
    if b.len() < 8 {
        return false;
    }
    matches!(&b[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pdin" | b"styp" | b"pnot" | b"uuid")
}

/// Starting sample index to decode from for presentation time `t`.
fn seek_sample_index(samples: &[SampleRef], t: Micros, key_only: bool) -> usize {
    let mut best = None;
    let mut first_key = None;
    for (i, s) in samples.iter().enumerate() {
        if !key_only || s.key {
            first_key.get_or_insert(i);
            if s.pts <= t {
                best = Some(i);
            }
        }
    }
    best.or(first_key).unwrap_or(0)
}

/// First sample index at or after buffered `end` (backing up to a keyframe for video if
/// needed so the next append starts cleanly).
fn resume_sample_index(samples: &[SampleRef], end: Micros, key_only: bool) -> usize {
    let Some(i) = samples.iter().position(|s| s.pts >= end) else {
        return samples.len();
    };
    if !key_only || samples[i].key {
        return i;
    }
    samples[..=i].iter().rposition(|s| s.key).unwrap_or(i)
}
