//! WebM (Matroska) demuxing: one incremental parser, fed by MSE appends or by a file's
//! bytes in order. Every read is bounds-checked, and nothing is kept that isn't needed: the
//! input is untrusted.
//!
//! A file is a tree of elements (id, size, content). `Segment` and `Cluster` are entered,
//! since they can be endless; what matters of the others is taken whole, within limits; the
//! rest is skipped without being kept.

use std::sync::Arc;

use crate::mime::CodecKind;
use crate::mp4::{CodecConfig, Error, Micros, Movie, Parsed, Sample, Track, TrackKind};

type Result<T> = std::result::Result<T, Error>;

mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const DOC_TYPE: u32 = 0x4282;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const SEEK: u32 = 0x4DBB;
    pub const SEEK_ID: u32 = 0x53AB;
    pub const SEEK_POSITION: u32 = 0x53AC;
    pub const INFO: u32 = 0x1549_A966;
    pub const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const DEFAULT_DURATION: u32 = 0x23_E383;
    pub const CONTENT_ENCODINGS: u32 = 0x6D80;
    pub const VIDEO: u32 = 0xE0;
    pub const PIXEL_WIDTH: u32 = 0xB0;
    pub const PIXEL_HEIGHT: u32 = 0xBA;
    pub const CROP_BOTTOM: u32 = 0x54AA;
    pub const CROP_TOP: u32 = 0x54BB;
    pub const CROP_LEFT: u32 = 0x54CC;
    pub const CROP_RIGHT: u32 = 0x54DD;
    pub const AUDIO: u32 = 0xE1;
    pub const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub const CHANNELS: u32 = 0x9F;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const BLOCK_DURATION: u32 = 0x9B;
    pub const REFERENCE_BLOCK: u32 = 0xFB;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const CUE_POINT: u32 = 0xBB;
    pub const CUE_TIME: u32 = 0xB3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
    pub const TAGS: u32 = 0x1254_C367;
    pub const CHAPTERS: u32 = 0x1043_A770;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
}

/// The largest header, track list or index taken whole.
const MAX_META: u64 = 8 << 20;
/// The largest block (one coded picture, or a few of sound).
const MAX_BLOCK: u64 = 32 << 20;
/// Tracks, and index entries, that are looked at.
const MAX_TRACKS: usize = 64;
const MAX_CUES: usize = 200_000;
/// How long a frame is taken to last when nothing says so.
const VIDEO_FRAME: Micros = 42_000;
const AUDIO_FRAME: Micros = 20_000;

/// Whether an element can only be a child of the segment, or start another file: it ends a
/// cluster of unknown size.
fn ends_cluster(id: u32) -> bool {
    use id::*;
    matches!(id, EBML | SEGMENT | SEEK_HEAD | INFO | TRACKS | CLUSTER | CUES | TAGS | CHAPTERS | ATTACHMENTS)
}

/// An element's id and size (`None`: unknown), and the bytes they took. `Ok(None)`: more
/// bytes are needed.
fn header(b: &[u8]) -> Result<Option<(u32, Option<u64>, usize)>> {
    let Some(&first) = b.first() else { return Ok(None) };
    let id_len = first.leading_zeros() as usize + 1;
    if id_len > 4 {
        return Err(Error("bad WebM element"));
    }
    if b.len() <= id_len {
        return Ok(None);
    }
    let id = b[..id_len].iter().fold(0u32, |v, &x| v << 8 | x as u32);
    let Some((size, n)) = vint(&b[id_len..])? else { return Ok(None) };
    Ok(Some((id, size, id_len + n)))
}

/// A variable-length number (`None` inside: all ones, "unknown") and its length.
#[allow(clippy::type_complexity)]
fn vint(b: &[u8]) -> Result<Option<(Option<u64>, usize)>> {
    let Some(&first) = b.first() else { return Ok(None) };
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(Error("bad WebM number"));
    }
    if b.len() < len {
        return Ok(None);
    }
    let mask = (1u64 << (7 * len)) - 1;
    let v = b[..len].iter().fold(0u64, |v, &x| v << 8 | x as u64) & mask;
    Ok(Some(((v != mask).then_some(v), len)))
}

/// The children of an element that is there whole. A child that doesn't fit is an error.
struct Children<'a>(&'a [u8]);

impl<'a> Iterator for Children<'a> {
    type Item = Result<(u32, &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let whole = std::mem::take(&mut self.0);
        let (id, size, n) = match header(whole) {
            Ok(Some(h)) => h,
            Ok(None) => return Some(Err(Error("truncated WebM element"))),
            Err(e) => return Some(Err(e)),
        };
        let rest = &whole[n..];
        let Some(size) = size.and_then(|s| usize::try_from(s).ok()).filter(|&s| s <= rest.len()) else {
            return Some(Err(Error("a WebM element is larger than its parent")));
        };
        self.0 = &rest[size..];
        Some(Ok((id, &rest[..size])))
    }
}

/// An unsigned integer of up to 8 bytes.
fn uint(b: &[u8]) -> Result<u64> {
    if b.len() > 8 {
        return Err(Error("bad WebM integer"));
    }
    Ok(b.iter().fold(0, |v, &x| v << 8 | x as u64))
}

fn float(b: &[u8]) -> Result<f64> {
    match b.len() {
        0 => Ok(0.0),
        4 => Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64),
        8 => Ok(f64::from_bits(uint(b)?)),
        _ => Err(Error("bad WebM number")),
    }
}

fn nanos(ns: u64) -> Micros {
    (ns / 1000).min(i64::MAX as u64) as Micros
}

/// What the parser remembers of a track.
#[derive(Debug, Clone)]
struct State {
    number: u64,
    kind: TrackKind,
    codec: CodecKind,
    default_duration: Option<Micros>,
    /// The frame whose end isn't known yet: the next one tells.
    held: Option<Sample>,
    last_dts: Option<Micros>,
    /// How long the last frame lasted, for the one at the end.
    typical: Option<Micros>,
}

enum Level {
    /// Before the segment.
    Top,
    Segment,
    /// In a cluster, with what is left of it (`None`: unknown).
    Cluster(Option<u64>),
}

pub struct Parser {
    buf: Vec<u8>,
    /// Where `buf` starts in the file.
    at: u64,
    /// Bytes still to be thrown away.
    skip: u64,
    level: Level,
    /// Where the segment's content starts: positions in the index count from there.
    segment_at: u64,
    /// Nanoseconds for a tick.
    scale: u64,
    /// `Info` was read.
    informed: bool,
    duration: Option<Micros>,
    tracks: Vec<Track>,
    states: Vec<State>,
    /// The tracks were read, but not handed out yet.
    fresh: bool,
    cluster_time: u64,
    /// Where the clusters seen so far are, by time.
    clusters: Vec<(Micros, u64)>,
    cluster_at: u64,
    cues: Vec<(Micros, u64)>,
    cues_at: Option<u64>,
    /// The index was no good: it isn't looked at again.
    no_index: bool,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Parser {
            buf: Vec::new(),
            at: 0,
            skip: 0,
            level: Level::Top,
            segment_at: 0,
            scale: 1_000_000,
            informed: false,
            duration: None,
            tracks: Vec::new(),
            states: Vec::new(),
            fresh: false,
            cluster_time: 0,
            clusters: Vec::new(),
            cluster_at: 0,
            cues: Vec::new(),
            cues_at: None,
            no_index: false,
        }
    }

    /// Forgets a started element, as `SourceBuffer.abort()` asks: next comes a cluster, or
    /// another initialisation segment.
    pub fn reset(&mut self) {
        if std::mem::take(&mut self.fresh) {
            // The initialisation segment wasn't complete.
            self.tracks.clear();
            self.states.clear();
        }
        self.clusters.clear();
        self.continue_at(0);
    }

    /// Goes on at another place of the file, where a cluster or another child of the
    /// segment starts.
    pub fn continue_at(&mut self, offset: u64) {
        self.buf.clear();
        self.skip = 0;
        self.at = offset;
        if !self.states.is_empty() {
            self.level = Level::Segment;
        } else {
            self.level = Level::Top;
        }
        for s in &mut self.states {
            s.held = None;
            s.last_dts = None;
        }
    }

    /// The offset in the file of the byte to push next. What needn't be read is left out.
    pub fn wants(&mut self) -> u64 {
        if self.skip > 0 {
            self.at = self.at.saturating_add(std::mem::take(&mut self.skip));
        }
        self.at.saturating_add(self.buf.len() as u64)
    }

    /// The bytes kept of an element that isn't complete.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Where the index is, if the file says so and it wasn't read yet.
    pub fn index_at(&self) -> Option<u64> {
        self.cues_at.filter(|_| self.cues.is_empty())
    }

    /// Whether what is read is still the index, after going to where it should be.
    pub fn at_index(&self) -> bool {
        self.index_at().is_some_and(|i| self.at <= i)
    }

    /// The file's index turned out to be wrong, or can't be had. False: there was none.
    pub fn drop_index(&mut self) -> bool {
        self.no_index = true;
        self.cues_at = None;
        !std::mem::take(&mut self.cues).is_empty()
    }

    /// Goes back to the start of the segment.
    pub fn start_over(&mut self) {
        self.continue_at(self.segment_at);
    }

    /// Where to read from to play at `t`: the last known cluster that starts at or before it.
    pub fn place_of(&self, t: Micros) -> Option<u64> {
        let best = |list: &[(Micros, u64)]| {
            let i = list.partition_point(|&(at, _)| at <= t);
            list.get(i.saturating_sub(1)).copied()
        };
        match (best(&self.cues), best(&self.clusters)) {
            (Some(a), Some(b)) if a.0 <= t && (a.0 >= b.0 || b.0 > t) => Some(a.1),
            (Some(a), None) => Some(a.1),
            (_, Some(b)) => Some(b.1),
            (None, None) => None,
        }
    }

    /// Takes the next bytes. An error ends the stream.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Parsed>> {
        let mut bytes = bytes;
        if self.skip > 0 {
            let n = self.skip.min(bytes.len() as u64);
            self.skip -= n;
            self.at = self.at.saturating_add(n);
            bytes = &bytes[n as usize..];
        }
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut samples = Vec::new();
        // Elements are taken from `p` on; the buffer is cut once, at the end.
        let buf = std::mem::take(&mut self.buf);
        let mut p = 0usize;
        let start = self.at;
        let r = loop {
            self.at = start.saturating_add(p as u64);
            match self.element(&buf[p..], &mut out, &mut samples) {
                Ok(0) => break Ok(()),
                Ok(n) if n > buf.len() - p => {
                    self.skip = (n - (buf.len() - p)) as u64;
                    p = buf.len();
                    self.at = start.saturating_add(p as u64);
                    break Ok(());
                }
                Ok(n) => p += n,
                Err(e) => break Err(e),
            }
        };
        r?;
        self.buf = buf;
        self.buf.drain(..p);
        self.at = start.saturating_add(p as u64);
        if !samples.is_empty() {
            out.push(Parsed::Samples(samples));
        }
        Ok(out)
    }

    /// The frames held back, once nothing follows them.
    pub fn finish(&mut self) -> Vec<Sample> {
        let mut out = Vec::new();
        self.release(&mut out);
        out
    }

    fn release(&mut self, samples: &mut Vec<Sample>) {
        for s in &mut self.states {
            if let Some(mut f) = s.held.take() {
                let usual = if s.kind == TrackKind::Video { VIDEO_FRAME } else { AUDIO_FRAME };
                f.duration = s.default_duration.or(s.typical).unwrap_or(usual);
                samples.push(f);
            }
        }
    }

    /// Takes one element from the start of `b`; how many bytes it uses, which can be more
    /// than there are when they needn't be read. 0: more bytes are needed.
    fn element(&mut self, b: &[u8], out: &mut Vec<Parsed>, samples: &mut Vec<Sample>) -> Result<usize> {
        if let Level::Cluster(Some(0)) = self.level {
            self.level = Level::Segment;
            self.release(samples);
        }
        let Some((id, size, head)) = header(b)? else { return Ok(0) };
        let body = &b[head..];
        // An element taken whole, or nothing if it isn't there yet.
        let whole = |max: u64| -> Result<Option<&[u8]>> {
            match size {
                Some(s) if s <= max => Ok(body.get(..s as usize)),
                _ => Err(Error("a WebM element is too large")),
            }
        };
        let past = |size: Option<u64>| -> Result<usize> {
            let s = size.ok_or(Error("a WebM element has no size"))?;
            usize::try_from(s).ok().and_then(|s| s.checked_add(head)).ok_or(Error("a WebM element is too large"))
        };
        if let Level::Cluster(left) = self.level {
            if left.is_none() && ends_cluster(id) {
                self.level = Level::Segment;
                self.release(samples);
            } else {
                let used = match id {
                    id::TIMESTAMP | id::SIMPLE_BLOCK | id::BLOCK_GROUP => {
                        if left.is_some_and(|l| size.is_none_or(|s| s.saturating_add(head as u64) > l)) {
                            return Err(Error("a WebM element is larger than its parent"));
                        }
                        let Some(content) = whole(if id == id::TIMESTAMP { 8 } else { MAX_BLOCK })? else { return Ok(0) };
                        match id {
                            id::TIMESTAMP => {
                                self.cluster_time = uint(content)?;
                                self.know_cluster(self.ticks(self.cluster_time, 0), self.cluster_at);
                            }
                            id::SIMPLE_BLOCK => self.block(content, None, None, samples)?,
                            _ => self.block_group(content, samples)?,
                        }
                        head + content.len()
                    }
                    _ => past(size)?,
                };
                if let Some(l) = left {
                    let l = l.checked_sub(used as u64).ok_or(Error("a WebM element is larger than its parent"))?;
                    self.level = Level::Cluster(Some(l));
                }
                return Ok(used);
            }
        }
        match (id, &self.level) {
            // Another file can follow the one before (MSE's initialisation segments).
            (id::EBML, _) => {
                let Some(content) = whole(MAX_META)? else { return Ok(0) };
                for c in Children(content) {
                    let (id, v) = c?;
                    if id == id::DOC_TYPE && !matches!(v.trim_ascii_end(), b"webm" | b"matroska" | b"webm\0" | b"matroska\0") {
                        return Err(Error("not a WebM file"));
                    }
                }
                self.level = Level::Top;
                Ok(head + content.len())
            }
            (id::SEGMENT, Level::Top) => {
                self.level = Level::Segment;
                self.segment_at = self.at.saturating_add(head as u64);
                self.tracks.clear();
                self.states.clear();
                self.clusters.clear();
                self.cues.clear();
                self.cues_at = None;
                self.no_index = false;
                self.duration = None;
                self.informed = false;
                self.scale = 1_000_000;
                self.fresh = false;
                Ok(head)
            }
            (_, Level::Top) => {
                if self.at == 0 {
                    return Err(Error("not a WebM file"));
                }
                past(size)
            }
            (id::INFO, _) => {
                let Some(content) = whole(MAX_META)? else { return Ok(0) };
                self.info(content)?;
                Ok(head + content.len())
            }
            (id::TRACKS, _) => {
                let Some(content) = whole(MAX_META)? else { return Ok(0) };
                self.track_list(content)?;
                Ok(head + content.len())
            }
            (id::SEEK_HEAD, _) => {
                let Some(content) = whole(MAX_META)? else { return Ok(0) };
                self.seek_head(content)?;
                Ok(head + content.len())
            }
            (id::CUES, _) if !self.no_index && size.is_some_and(|s| s <= MAX_META) => {
                let Some(content) = whole(MAX_META)? else { return Ok(0) };
                // A broken index only makes seeking slower.
                if self.index(content).is_err() {
                    self.drop_index();
                }
                self.cues_at = None;
                Ok(head + content.len())
            }
            (id::CLUSTER, _) => {
                if self.states.is_empty() && self.tracks.is_empty() {
                    return Err(Error("WebM media before its tracks"));
                }
                self.hand_out_tracks(out, samples);
                self.level = Level::Cluster(size);
                self.cluster_at = self.at;
                self.cluster_time = 0;
                Ok(head)
            }
            // An index made while streaming can be without a size: its parts pass by, one by one.
            _ if size.is_none() => Ok(head),
            _ => past(size),
        }
        .inspect(|_| {
            // The tracks and what `Info` says of them can come in either order, but MSE
            // wants to know of them before the first cluster.
            if self.informed {
                self.hand_out_tracks(out, samples);
            }
        })
    }

    /// Reports the tracks once, after the frames of the ones before them.
    fn hand_out_tracks(&mut self, out: &mut Vec<Parsed>, samples: &mut Vec<Sample>) {
        if std::mem::take(&mut self.fresh) {
            if !samples.is_empty() {
                out.push(Parsed::Samples(std::mem::take(samples)));
            }
            out.push(Parsed::Init(Movie { tracks: self.tracks.clone(), duration: self.duration, tables: Vec::new() }));
        }
    }

    /// Remembers a cluster, if it is in order: else it would be of no use to look up.
    fn know_cluster(&mut self, time: Micros, at: u64) {
        let i = self.clusters.partition_point(|c| c.0 < time);
        let fits = self.clusters.get(i).is_none_or(|c| c.0 > time && c.1 > at) && (i == 0 || self.clusters[i - 1].1 < at);
        // Those that come in between move all after them, which a file could have done forever.
        let most = if i == self.clusters.len() { MAX_CUES } else { MAX_CUES / 10 };
        if fits && self.clusters.len() < most {
            self.clusters.insert(i, (time, at));
        }
    }

    /// The last known place before `offset`, to look for a keyframe there.
    pub fn place_before(&self, offset: u64) -> Option<u64> {
        self.cues.iter().chain(&self.clusters).map(|c| c.1).filter(|&at| at < offset).max()
    }

    /// `at` ticks and `rel` more, in microseconds.
    fn ticks(&self, at: u64, rel: i16) -> Micros {
        let ns = (at as i128 + rel as i128) * self.scale as i128;
        (ns / 1000).clamp(i64::MIN as i128 / 4, i64::MAX as i128 / 4) as Micros
    }

    fn info(&mut self, b: &[u8]) -> Result<()> {
        let mut duration = None;
        for c in Children(b) {
            match c? {
                (id::TIMESTAMP_SCALE, v) => self.scale = uint(v)?.clamp(1, 10_000_000_000),
                (id::DURATION, v) => duration = Some(float(v)?),
                _ => {}
            }
        }
        self.informed = true;
        self.duration = duration.filter(|d| d.is_finite() && *d > 0.0).map(|d| (d * self.scale as f64 / 1000.0).min(9e15) as Micros);
        Ok(())
    }

    fn track_list(&mut self, b: &[u8]) -> Result<()> {
        self.tracks.clear();
        self.states.clear();
        for c in Children(b) {
            let (id, v) = c?;
            if id == id::TRACK_ENTRY && self.tracks.len() < MAX_TRACKS {
                self.track(v)?;
            }
        }
        if self.tracks.is_empty() {
            return Err(Error("no tracks in WebM"));
        }
        self.fresh = true;
        Ok(())
    }

    fn track(&mut self, b: &[u8]) -> Result<()> {
        let (mut number, mut kind, mut codec, mut private, mut encoded) = (0, 0, &b""[..], &b""[..], false);
        let (mut size, mut crop, mut rate, mut channels, mut default) = ((0u32, 0u32), [0u32; 4], 8000.0, 1u64, None);
        let small = |v: &[u8]| uint(v).map(|n| n.min(1 << 16) as u32);
        for c in Children(b) {
            let (id, v) = c?;
            match id {
                id::TRACK_NUMBER => number = uint(v)?,
                id::TRACK_TYPE => kind = uint(v)?,
                id::CODEC_ID => codec = v,
                id::CODEC_PRIVATE => private = v,
                id::DEFAULT_DURATION => default = Some(nanos(uint(v)?)).filter(|&d| d > 0 && d < 60_000_000),
                id::CONTENT_ENCODINGS => encoded = true,
                id::VIDEO => {
                    for c in Children(v) {
                        let (id, v) = c?;
                        match id {
                            id::PIXEL_WIDTH => size.0 = small(v)?,
                            id::PIXEL_HEIGHT => size.1 = small(v)?,
                            id::CROP_LEFT => crop[0] = small(v)?,
                            id::CROP_RIGHT => crop[1] = small(v)?,
                            id::CROP_TOP => crop[2] = small(v)?,
                            id::CROP_BOTTOM => crop[3] = small(v)?,
                            _ => {}
                        }
                    }
                }
                id::AUDIO => {
                    for c in Children(v) {
                        let (id, v) = c?;
                        match id {
                            id::SAMPLING_FREQUENCY => rate = float(v)?,
                            id::CHANNELS => channels = uint(v)?,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        let kind = match kind {
            1 => TrackKind::Video,
            2 => TrackKind::Audio,
            // Subtitles and the like.
            _ => return Ok(()),
        };
        // Its blocks name it with 1 to 8 bytes; `Track::id` has room for any sensible one.
        let Some(id) = u32::try_from(number).ok().filter(|&n| n > 0) else { return Err(Error("bad WebM track number")) };
        if self.tracks.iter().any(|t| t.id == id) {
            return Err(Error("two WebM tracks have one number"));
        }
        let codec = match codec.strip_suffix(b"\0").unwrap_or(codec) {
            b"V_VP8" => Some(CodecKind::Vp8),
            b"V_VP9" => Some(CodecKind::Vp9),
            b"V_AV1" => Some(CodecKind::Av1),
            b"A_OPUS" => Some(CodecKind::Opus),
            b"A_VORBIS" => Some(CodecKind::Vorbis),
            _ => None,
        }
        // Encrypted or compressed frames can't be decoded as they are.
        .filter(|c| !encoded && c.is_video() == (kind == TrackKind::Video));
        let visible = (size.0.saturating_sub(crop[0] + crop[1]), size.1.saturating_sub(crop[2] + crop[3]));
        self.tracks.push(Track {
            id,
            kind,
            codec: codec.map(|kind| CodecConfig { kind, config: private.to_vec() }),
            timescale: 1_000_000,
            duration: None,
            width: visible.0,
            height: visible.1,
            channels: channels.clamp(1, 255) as u16,
            sample_rate: if rate.is_finite() { rate.clamp(0.0, 768_000.0) as u32 } else { 0 },
            defaults: Default::default(),
        });
        if let Some(codec) = codec {
            self.states.push(State { number, kind, codec, default_duration: default, held: None, last_dts: None, typical: None });
        }
        Ok(())
    }

    fn seek_head(&mut self, b: &[u8]) -> Result<()> {
        for c in Children(b) {
            let (id, v) = c?;
            if id != id::SEEK {
                continue;
            }
            let (mut what, mut at) = (0, None);
            for c in Children(v) {
                match c? {
                    (id::SEEK_ID, v) => what = uint(v)?,
                    (id::SEEK_POSITION, v) => at = Some(uint(v)?),
                    _ => {}
                }
            }
            if what == id::CUES as u64 && !self.no_index {
                self.cues_at = at.and_then(|a| a.checked_add(self.segment_at));
            }
        }
        Ok(())
    }

    fn index(&mut self, b: &[u8]) -> Result<()> {
        let mut cues = Vec::new();
        for c in Children(b) {
            let (id, v) = c?;
            if id != id::CUE_POINT || cues.len() >= MAX_CUES {
                continue;
            }
            let (mut time, mut at) = (0, None);
            for c in Children(v) {
                match c? {
                    (id::CUE_TIME, v) => time = uint(v)?,
                    (id::CUE_TRACK_POSITIONS, v) => {
                        for c in Children(v) {
                            if let (id::CUE_CLUSTER_POSITION, v) = c? {
                                let p = uint(v)?.checked_add(self.segment_at).ok_or(Error("bad WebM index"))?;
                                // Of several tracks, the one that comes first in the file.
                                at = Some(at.map_or(p, |a: u64| a.min(p)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(at) = at {
                cues.push((self.ticks(time, 0), at));
            }
        }
        cues.sort_unstable();
        self.cues = cues;
        Ok(())
    }

    fn block_group(&mut self, b: &[u8], samples: &mut Vec<Sample>) -> Result<()> {
        let (mut block, mut duration, mut key) = (None, None, true);
        for c in Children(b) {
            match c? {
                (id::BLOCK, v) => block = Some(v),
                (id::BLOCK_DURATION, v) => duration = Some(uint(v)?),
                (id::REFERENCE_BLOCK, _) => key = false,
                _ => {}
            }
        }
        match block {
            Some(b) => {
                let duration = duration.map(|d| self.ticks(d, 0)).filter(|&d| d > 0);
                self.block(b, Some(key), duration, samples)
            }
            None => Ok(()),
        }
    }

    /// A block: its track, time and flags, then one frame or several ("lacing").
    fn block(&mut self, b: &[u8], key: Option<bool>, duration: Option<Micros>, samples: &mut Vec<Sample>) -> Result<()> {
        let short = Error("truncated WebM block");
        let Some((Some(number), n)) = vint(b)? else { return Err(short) };
        let [t0, t1, flags, ref data @ ..] = b[n..] else { return Err(short) };
        let pts = self.ticks(self.cluster_time, i16::from_be_bytes([t0, t1]));
        let Some(s) = self.states.iter_mut().find(|s| s.number == number) else { return Ok(()) };
        let frames = laces(data, flags >> 1 & 3)?;
        let count = frames.len() as i64;
        let key = s.kind == TrackKind::Audio || key.unwrap_or(flags & 0x80 != 0);
        // The frame before lasts until this one, if it didn't say.
        if let Some(mut f) = s.held.take() {
            let d = pts - f.pts;
            f.duration = if d > 0 && d < 10_000_000 { d } else { s.default_duration.or(s.typical).unwrap_or(0) };
            if d > 0 && f.duration == d {
                s.typical = Some(d);
            }
            samples.push(f);
        }
        let mut at = pts;
        for (i, f) in frames.iter().enumerate() {
            let own = match s.codec {
                CodecKind::Opus => opus_duration(f),
                _ => None,
            };
            let lasts = own.or(duration.map(|d| d / count)).or(s.default_duration);
            // Frames that share a millisecond still have an order.
            let dts = match s.last_dts {
                Some(last) if at <= last && last - at < 10_000 => last + 1,
                _ => at,
            };
            s.last_dts = Some(dts);
            let sample = Sample { track: number as u32, dts, pts: at, duration: lasts.unwrap_or(0), key, data: Arc::from(*f), config: 0 };
            // Sound says how long it lasts; a picture is shown until the next one.
            if lasts.is_some() && (s.kind == TrackKind::Audio || duration.is_some()) || i + 1 < frames.len() {
                at += lasts.unwrap_or(s.typical.unwrap_or(AUDIO_FRAME));
                samples.push(sample);
            } else {
                s.held = Some(sample);
            }
        }
        Ok(())
    }
}

/// Splits a block's content into its frames.
fn laces(b: &[u8], lacing: u8) -> Result<Vec<&[u8]>> {
    let bad = Error("bad WebM lacing");
    if lacing == 0 {
        return Ok(vec![b]);
    }
    let (&n, mut b) = b.split_first().ok_or(bad.clone())?;
    let n = n as usize + 1;
    let mut sizes = Vec::with_capacity(n);
    match lacing {
        // Xiph: each size is a row of 255s and a last byte.
        1 => {
            for _ in 1..n {
                let mut size = 0usize;
                loop {
                    let (&x, rest) = b.split_first().ok_or(bad.clone())?;
                    b = rest;
                    size += x as usize;
                    if x < 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        // EBML: the first size, then how much each differs from the one before.
        3 => {
            let mut size = 0i64;
            for i in 1..n {
                let Some((Some(v), len)) = vint(b)? else { return Err(bad) };
                b = &b[len..];
                size = if i == 1 { v as i64 } else { size + v as i64 - ((1i64 << (7 * len - 1)) - 1) };
                if !(0..=MAX_BLOCK as i64).contains(&size) {
                    return Err(bad);
                }
                sizes.push(size as usize);
            }
        }
        // All of one size.
        _ => {
            if !b.len().is_multiple_of(n) {
                return Err(bad);
            }
            sizes = vec![b.len() / n; n - 1];
        }
    }
    let mut out = Vec::with_capacity(n);
    for size in sizes {
        if size > b.len() {
            return Err(bad);
        }
        let (f, rest) = b.split_at(size);
        out.push(f);
        b = rest;
    }
    out.push(b);
    Ok(out)
}

/// How long an Opus packet lasts, which its first bytes tell (RFC 6716 §3.1).
fn opus_duration(b: &[u8]) -> Option<Micros> {
    let toc = *b.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [10_000, 20_000, 40_000, 60_000][config as usize % 4],
        12..=15 => [10_000, 20_000][config as usize % 2],
        _ => [2_500, 5_000, 10_000, 20_000][config as usize % 4],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*b.get(1)? & 0x3f) as Micros,
    };
    Some(frame * count).filter(|&d| d > 0 && d <= 120_000)
}

/// Whether a file starts like WebM.
pub fn looks_like_webm(b: &[u8]) -> bool {
    b.starts_with(&id::EBML.to_be_bytes())
}

#[cfg(test)]
pub(crate) mod tests;
