//! ISO base media file format (MP4) demuxing: initialisation segments (`moov`), media
//! segments (`moof` + `mdat`, fed incrementally as MSE appends them) and progressive files
//! (sample tables). Every read is bounds-checked: the input is untrusted.

use std::sync::Arc;

use crate::mime::CodecKind;

/// Microseconds: every timestamp in this crate.
pub type Micros = i64;

pub fn to_micros(t: i64, timescale: u32) -> Micros {
    if timescale == 0 {
        return 0;
    }
    (t as i128 * 1_000_000 / timescale as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
}

/// A track's codec and its configuration record, as the decoder needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct CodecConfig {
    pub kind: CodecKind,
    /// `avcC` / `hvcC` / `vpcC` / `av1C` / `dOps` contents, or the AAC AudioSpecificConfig.
    pub config: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub id: u32,
    pub kind: TrackKind,
    /// `None`: a codec Oxide doesn't know (or an encrypted entry).
    pub codec: Option<CodecConfig>,
    pub timescale: u32,
    pub duration: Option<Micros>,
    pub width: u32,
    pub height: u32,
    pub channels: u16,
    pub sample_rate: u32,
    /// `trex` defaults for fragments.
    pub(crate) defaults: Defaults,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

/// What an initialisation segment (or a progressive file's `moov`) declares.
#[derive(Debug, Clone, PartialEq)]
pub struct Movie {
    pub tracks: Vec<Track>,
    /// `mvhd`/`mehd` duration, if known.
    pub duration: Option<Micros>,
    /// Progressive files: every track's samples with their file offsets.
    pub tables: Vec<(u32, Vec<SampleRef>)>,
}

/// One coded frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub track: u32,
    pub dts: Micros,
    pub pts: Micros,
    pub duration: Micros,
    pub key: bool,
    pub data: Arc<[u8]>,
    /// Which codec configuration (init segment) of its track the sample belongs to; set by
    /// whoever buffers it (0 from the parser).
    pub config: u32,
}

/// A progressive file's sample: where its bytes are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleRef {
    pub offset: u64,
    pub size: u32,
    pub dts: Micros,
    pub pts: Micros,
    pub duration: Micros,
    pub key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// A bounds-checked big-endian reader.
#[derive(Clone, Copy)]
struct R<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> R<'a> {
    fn new(b: &'a [u8]) -> Self {
        R { b, p: 0 }
    }
    fn left(&self) -> usize {
        self.b.len() - self.p
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.left() {
            return Err(Error("truncated box"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes(s.try_into().unwrap_or([0; 8])))
    }
    fn rest(&mut self) -> &'a [u8] {
        let s = &self.b[self.p..];
        self.p = self.b.len();
        s
    }
}

/// A box header found at the start of `b`: (type, header length, total length). `None`
/// when `b` doesn't hold the whole header yet. A size of 0 ("to the end") is only accepted
/// when `to_end` is true.
fn header(b: &[u8], to_end: bool) -> Result<Option<([u8; 4], usize, u64)>> {
    if b.len() < 8 {
        return Ok(None);
    }
    let size = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
    let ty = [b[4], b[5], b[6], b[7]];
    let (hlen, total) = match size {
        1 => {
            if b.len() < 16 {
                return Ok(None);
            }
            (16, u64::from_be_bytes(b[8..16].try_into().unwrap_or([0; 8])))
        }
        0 if to_end => (8, b.len() as u64),
        0 => return Err(Error("box extends to end of stream")),
        s => (8, s),
    };
    if total < hlen as u64 {
        return Err(Error("box smaller than its header"));
    }
    Ok(Some((ty, hlen, total)))
}

/// Iterates the child boxes of a container payload.
fn children(b: &[u8]) -> impl Iterator<Item = Result<([u8; 4], &[u8])>> {
    let mut p = 0usize;
    let mut failed = false;
    std::iter::from_fn(move || {
        if failed || p >= b.len() {
            return None;
        }
        match header(&b[p..], true) {
            Ok(Some((ty, hlen, total))) if (total as usize) <= b.len() - p => {
                let payload = &b[p + hlen..p + total as usize];
                p += total as usize;
                Some(Ok((ty, payload)))
            }
            Ok(_) => {
                failed = true;
                Some(Err(Error("truncated child box")))
            }
            Err(e) => {
                failed = true;
                Some(Err(e))
            }
        }
    })
}

fn child<'a>(b: &'a [u8], name: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    for c in children(b) {
        let (ty, payload) = c?;
        if &ty == name {
            return Ok(Some(payload));
        }
    }
    Ok(None)
}

/// A full box's version and flags.
fn full(r: &mut R) -> Result<(u8, u32)> {
    let v = r.u32()?;
    Ok(((v >> 24) as u8, v & 0x00ff_ffff))
}

/// Parses a `moov` box's payload.
pub fn parse_moov(moov: &[u8]) -> Result<Movie> {
    let mut movie_timescale = 1000;
    let mut duration = None;
    let mut tracks = Vec::new();
    let mut tables = Vec::new();
    let mut trex = Vec::new();
    for c in children(moov) {
        let (ty, payload) = c?;
        match &ty {
            b"mvhd" => {
                let mut r = R::new(payload);
                let (v, _) = full(&mut r)?;
                let d = if v == 1 {
                    r.skip(16)?;
                    movie_timescale = r.u32()?;
                    r.u64()?
                } else {
                    r.skip(8)?;
                    movie_timescale = r.u32()?;
                    r.u32()? as u64
                };
                // All ones: unknown.
                if d != 0 && d != u32::MAX as u64 && d != u64::MAX {
                    duration = Some(to_micros(d.min(i64::MAX as u64) as i64, movie_timescale));
                }
            }
            b"trak" => {
                if let Some((t, table)) = parse_trak(payload)? {
                    if let Some(table) = table {
                        tables.push((t.id, table));
                    }
                    tracks.push(t);
                }
            }
            b"mvex" => {
                for c in children(payload) {
                    let (ty, p) = c?;
                    let mut r = R::new(p);
                    match &ty {
                        b"trex" => {
                            full(&mut r)?;
                            let id = r.u32()?;
                            r.u32()?; // sample description index
                            trex.push((id, Defaults { duration: r.u32()?, size: r.u32()?, flags: r.u32()? }));
                        }
                        b"mehd" => {
                            let (v, _) = full(&mut r)?;
                            let d = if v == 1 { r.u64()? } else { r.u32()? as u64 };
                            if d > 0 {
                                duration = Some(to_micros(d.min(i64::MAX as u64) as i64, movie_timescale));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    for t in &mut tracks {
        if let Some((_, d)) = trex.iter().find(|(id, _)| *id == t.id) {
            t.defaults = *d;
        }
    }
    Ok(Movie { tracks, duration, tables })
}

type TrakResult = Option<(Track, Option<Vec<SampleRef>>)>;

fn parse_trak(trak: &[u8]) -> Result<TrakResult> {
    let mut id = 0;
    let (mut width, mut height) = (0, 0);
    let mut mdia = None;
    for c in children(trak) {
        let (ty, p) = c?;
        match &ty {
            b"tkhd" => {
                let mut r = R::new(p);
                let (v, _) = full(&mut r)?;
                r.skip(if v == 1 { 16 } else { 8 })?;
                id = r.u32()?;
                r.skip(4)?;
                r.skip(if v == 1 { 8 } else { 4 })?;
                r.skip(8 + 2 + 2 + 2 + 2 + 36)?;
                width = r.u32()? >> 16;
                height = r.u32()? >> 16;
            }
            b"mdia" => mdia = Some(p),
            _ => {}
        }
    }
    let Some(mdia) = mdia else { return Ok(None) };
    let mut timescale = 0;
    let mut duration = None;
    let mut kind = None;
    let mut stbl = None;
    for c in children(mdia) {
        let (ty, p) = c?;
        match &ty {
            b"mdhd" => {
                let mut r = R::new(p);
                let (v, _) = full(&mut r)?;
                let d = if v == 1 {
                    r.skip(16)?;
                    timescale = r.u32()?;
                    r.u64()?
                } else {
                    r.skip(8)?;
                    timescale = r.u32()?;
                    r.u32()? as u64
                };
                if d != 0 && d != u32::MAX as u64 && d != u64::MAX {
                    duration = Some(to_micros(d.min(i64::MAX as u64) as i64, timescale));
                }
            }
            b"hdlr" => {
                let mut r = R::new(p);
                full(&mut r)?;
                r.skip(4)?;
                kind = match r.take(4)? {
                    b"vide" => Some(TrackKind::Video),
                    b"soun" => Some(TrackKind::Audio),
                    _ => None,
                };
            }
            b"minf" => stbl = child(p, b"stbl")?,
            _ => {}
        }
    }
    let (Some(kind), Some(stbl)) = (kind, stbl) else { return Ok(None) };
    if timescale == 0 {
        return Err(Error("track timescale is 0"));
    }
    let mut track =
        Track { id, kind, codec: None, timescale, duration, width, height, channels: 0, sample_rate: 0, defaults: Defaults::default() };
    if let Some(stsd) = child(stbl, b"stsd")? {
        parse_stsd(stsd, &mut track)?;
    }
    let table = sample_table(stbl, timescale)?;
    Ok(Some((track, table)))
}

fn parse_stsd(stsd: &[u8], t: &mut Track) -> Result<()> {
    let mut r = R::new(stsd);
    full(&mut r)?;
    let count = r.u32()?;
    if count == 0 {
        return Ok(());
    }
    // The first entry describes the track (several entries are rare in practice).
    let Some(c) = children(r.rest()).next() else { return Ok(()) };
    let (ty, entry) = c?;
    let mut r = R::new(entry);
    r.skip(8)?; // reserved + data reference index
    match t.kind {
        TrackKind::Video => {
            r.skip(16)?;
            let w = r.u16()? as u32;
            let h = r.u16()? as u32;
            if w > 0 && h > 0 {
                (t.width, t.height) = (w, h);
            }
            r.skip(50)?;
            let boxes = r.rest();
            let cfg = |name: &[u8; 4], kind| -> Result<Option<CodecConfig>> {
                Ok(child(boxes, name)?.map(|c| CodecConfig { kind, config: c.to_vec() }))
            };
            t.codec = match &ty {
                b"avc1" | b"avc3" => cfg(b"avcC", CodecKind::H264)?,
                b"hvc1" | b"hev1" => cfg(b"hvcC", CodecKind::Hevc)?,
                b"vp09" => cfg(b"vpcC", CodecKind::Vp9)?,
                b"av01" => cfg(b"av1C", CodecKind::Av1)?,
                // `encv` (encrypted) and anything else: not playable.
                _ => None,
            };
        }
        TrackKind::Audio => {
            let version = r.u16()?;
            r.skip(6)?;
            t.channels = r.u16()?;
            r.skip(6)?;
            t.sample_rate = r.u32()? >> 16;
            match version {
                1 => r.skip(16)?,
                2 => r.skip(36)?,
                _ => {}
            }
            let boxes = r.rest();
            t.codec = match &ty {
                b"mp4a" => match child(boxes, b"esds")? {
                    Some(esds) => parse_esds(esds)?,
                    None => None,
                },
                b"Opus" => child(boxes, b"dOps")?.map(|c| CodecConfig { kind: CodecKind::Opus, config: c.to_vec() }),
                b"fLaC" => child(boxes, b"dfLa")?.map(|c| CodecConfig { kind: CodecKind::Flac, config: c.to_vec() }),
                b".mp3" => Some(CodecConfig { kind: CodecKind::Mp3, config: Vec::new() }),
                _ => None,
            };
            if let Some(CodecConfig { kind: CodecKind::Aac, config }) = &t.codec
                && let Some((rate, ch)) = aac_rate_channels(config)
            {
                // The AudioSpecificConfig is authoritative (the sample entry often says 2ch/44.1k).
                t.sample_rate = rate;
                if ch > 0 {
                    t.channels = ch;
                }
            }
        }
    }
    Ok(())
}

/// An MPEG-4 descriptor's tag and payload.
fn descriptor<'a>(r: &mut R<'a>) -> Result<(u8, &'a [u8])> {
    let tag = r.u8()?;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = r.u8()?;
        len = (len << 7) | (b & 0x7f) as usize;
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok((tag, r.take(len)?))
}

fn parse_esds(esds: &[u8]) -> Result<Option<CodecConfig>> {
    let mut r = R::new(esds);
    full(&mut r)?;
    let (tag, es) = descriptor(&mut r)?;
    if tag != 3 {
        return Ok(None);
    }
    let mut r = R::new(es);
    r.u16()?; // ES id
    let flags = r.u8()?;
    if flags & 0x80 != 0 {
        r.u16()?;
    }
    if flags & 0x40 != 0 {
        let n = r.u8()? as usize;
        r.skip(n)?;
    }
    if flags & 0x20 != 0 {
        r.u16()?;
    }
    while r.left() > 0 {
        let (tag, d) = descriptor(&mut r)?;
        if tag != 4 {
            continue;
        }
        let mut dr = R::new(d);
        let oti = dr.u8()?;
        dr.skip(12)?;
        let kind = match oti {
            0x40 | 0x66 | 0x67 | 0x68 => CodecKind::Aac,
            0x69 | 0x6b => return Ok(Some(CodecConfig { kind: CodecKind::Mp3, config: Vec::new() })),
            _ => return Ok(None),
        };
        while dr.left() > 0 {
            let (tag, dsi) = descriptor(&mut dr)?;
            if tag == 5 {
                return Ok(Some(CodecConfig { kind, config: dsi.to_vec() }));
            }
        }
        return Ok(None);
    }
    Ok(None)
}

/// The sample rate and channel count an AAC AudioSpecificConfig declares.
pub fn aac_rate_channels(asc: &[u8]) -> Option<(u32, u16)> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    if asc.len() < 2 {
        return None;
    }
    let bits = u32::from_be_bytes([asc[0], asc[1], *asc.get(2).unwrap_or(&0), *asc.get(3).unwrap_or(&0)]);
    let mut pos = 5; // object type (5 bits)
    if bits >> 27 == 31 {
        pos += 6;
    }
    let idx = (bits >> (32 - pos - 4)) & 0xf;
    pos += 4;
    let rate = if idx == 15 {
        if asc.len() < 5 {
            return None;
        }
        // 24-bit explicit rate.
        let mut v = 0u64;
        for &b in &asc[..5.min(asc.len())] {
            v = (v << 8) | b as u64;
        }
        let shift = 40 - pos - 24;
        pos += 24;
        ((v >> shift) & 0xff_ffff) as u32
    } else {
        *RATES.get(idx as usize)?
    };
    let ch = if pos + 4 <= 32 { (bits >> (32 - pos - 4)) & 0xf } else { 0 };
    let ch = match ch {
        7 => 8,
        c => c as u16,
    };
    Some((rate, ch))
}

/// A progressive file's sample table (`None` when the track has no samples there, as in
/// fragmented files).
fn sample_table(stbl: &[u8], timescale: u32) -> Result<Option<Vec<SampleRef>>> {
    let mut sizes: Vec<u32> = Vec::new();
    let mut deltas: Vec<(u32, u32)> = Vec::new();
    let mut ctts: Vec<(u32, i32)> = Vec::new();
    let mut stsc: Vec<(u32, u32)> = Vec::new();
    let mut chunks: Vec<u64> = Vec::new();
    let mut sync: Option<Vec<u32>> = None;
    // Untrusted counts: never allocate more entries than the box can hold.
    let cap = |n: u32, each: usize, r: &R| (n as usize).min(r.left() / each.max(1));
    for c in children(stbl) {
        let (ty, p) = c?;
        let mut r = R::new(p);
        match &ty {
            b"stsz" => {
                full(&mut r)?;
                let fixed = r.u32()?;
                let n = r.u32()?;
                if fixed != 0 {
                    // A fixed size: no table follows. Bound the count by something sane.
                    if n > 50_000_000 {
                        return Err(Error("too many samples"));
                    }
                    sizes = vec![fixed; n as usize];
                } else {
                    sizes.reserve(cap(n, 4, &r));
                    for _ in 0..n {
                        sizes.push(r.u32()?);
                    }
                }
            }
            b"stts" => {
                full(&mut r)?;
                let n = r.u32()?;
                deltas.reserve(cap(n, 8, &r));
                for _ in 0..n {
                    deltas.push((r.u32()?, r.u32()?));
                }
            }
            b"ctts" => {
                let (v, _) = full(&mut r)?;
                let n = r.u32()?;
                ctts.reserve(cap(n, 8, &r));
                for _ in 0..n {
                    let count = r.u32()?;
                    let off = r.u32()?;
                    ctts.push((count, if v == 1 { off as i32 } else { off.min(i32::MAX as u32) as i32 }));
                }
            }
            b"stsc" => {
                full(&mut r)?;
                let n = r.u32()?;
                stsc.reserve(cap(n, 12, &r));
                for _ in 0..n {
                    let first = r.u32()?;
                    let per = r.u32()?;
                    r.u32()?;
                    stsc.push((first, per));
                }
            }
            b"stco" => {
                full(&mut r)?;
                let n = r.u32()?;
                chunks.reserve(cap(n, 4, &r));
                for _ in 0..n {
                    chunks.push(r.u32()? as u64);
                }
            }
            b"co64" => {
                full(&mut r)?;
                let n = r.u32()?;
                chunks.reserve(cap(n, 8, &r));
                for _ in 0..n {
                    chunks.push(r.u64()?);
                }
            }
            b"stss" => {
                full(&mut r)?;
                let n = r.u32()?;
                let mut v = Vec::with_capacity(cap(n, 4, &r));
                for _ in 0..n {
                    v.push(r.u32()?);
                }
                sync = Some(v);
            }
            _ => {}
        }
    }
    if sizes.is_empty() || chunks.is_empty() || stsc.is_empty() {
        return Ok(None);
    }
    // Offsets: walk chunks, each holding `per` samples from the stsc run it falls in.
    let mut offsets = Vec::with_capacity(sizes.len());
    let mut sample = 0usize;
    for (ci, &chunk_off) in chunks.iter().enumerate() {
        let chunk_no = ci as u32 + 1;
        let per = stsc.iter().take_while(|(first, _)| *first <= chunk_no).last().map(|(_, p)| *p).unwrap_or(0);
        let mut off = chunk_off;
        for _ in 0..per {
            if sample >= sizes.len() {
                break;
            }
            offsets.push(off);
            off = off.saturating_add(sizes[sample] as u64);
            sample += 1;
        }
    }
    let n = offsets.len();
    let mut out = Vec::with_capacity(n);
    let mut dts: i64 = 0;
    let mut stts = deltas.iter().flat_map(|&(count, d)| std::iter::repeat_n(d, count as usize));
    let mut ct = ctts.iter().flat_map(|&(count, o)| std::iter::repeat_n(o, count as usize));
    let mut sync_iter = sync.as_ref().map(|s| s.iter().copied().peekable());
    for i in 0..n {
        let d = stts.next().unwrap_or(0) as i64;
        let off = ct.next().unwrap_or(0) as i64;
        let key = match &mut sync_iter {
            None => true,
            Some(it) => {
                while it.peek().is_some_and(|&s| (s as usize) < i + 1) {
                    it.next();
                }
                it.peek() == Some(&(i as u32 + 1))
            }
        };
        out.push(SampleRef {
            offset: offsets[i],
            size: sizes[i],
            dts: to_micros(dts, timescale),
            pts: to_micros(dts + off, timescale),
            duration: to_micros(d, timescale),
            key,
        });
        dts += d;
    }
    Ok(Some(out))
}

/// What a [`SegmentParser`] found in appended bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Init(Movie),
    Samples(Vec<Sample>),
}

/// Incremental parser for MSE's ISO BMFF byte stream: boxes may be split across appends.
#[derive(Default)]
pub struct SegmentParser {
    buf: Vec<u8>,
    movie: Option<Movie>,
    /// A `moof` waiting for its `mdat`.
    moof: Option<Vec<u8>>,
}

/// Top-level boxes larger than this are refused (an `mdat` of a sane segment is far smaller).
const MAX_BOX: u64 = 256 << 20;

impl SegmentParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn movie(&self) -> Option<&Movie> {
        self.movie.as_ref()
    }

    /// Bytes held back waiting for the rest of a box.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Drops buffered partial data (`SourceBuffer.abort()`), keeping the init segment.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.moof = None;
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Parsed>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut p = 0usize;
        while let Some((ty, hlen, total)) = header(&self.buf[p..], false)? {
            if total > MAX_BOX {
                return Err(Error("box too large"));
            }
            let total = total as usize;
            if self.buf.len() - p < total {
                break;
            }
            let payload = &self.buf[p + hlen..p + total];
            match &ty {
                b"moov" => {
                    let movie = parse_moov(payload)?;
                    out.push(Parsed::Init(movie.clone()));
                    self.movie = Some(movie);
                }
                b"moof" => self.moof = Some(self.buf[p..p + total].to_vec()),
                b"mdat" => {
                    if let (Some(moof), Some(movie)) = (self.moof.take(), &self.movie) {
                        let samples = parse_fragment(&moof, &self.buf[p..p + total], movie)?;
                        out.push(Parsed::Samples(samples));
                    }
                }
                // ftyp, styp, sidx, emsg, prft, free, skip…: nothing to play.
                _ => {}
            }
            p += total;
        }
        self.buf.drain(..p);
        Ok(out)
    }
}

/// The samples a `moof` (whole box, header included) describes in the `mdat` that follows
/// it (whole box). Data offsets are relative to the `moof`'s first byte.
pub fn parse_fragment(moof: &[u8], mdat: &[u8], movie: &Movie) -> Result<Vec<Sample>> {
    let Some((_, hlen, _)) = header(moof, false)? else { return Err(Error("truncated moof")) };
    let moof_len = moof.len() as u64;
    let mut out = Vec::new();
    for c in children(&moof[hlen..]) {
        let (ty, traf) = c?;
        if &ty != b"traf" {
            continue;
        }
        let mut track = None;
        let mut base_dts: i64 = 0;
        let mut d = Defaults::default();
        let mut base: Option<u64> = None;
        for c in children(traf) {
            let (ty, p) = c?;
            let mut r = R::new(p);
            match &ty {
                b"tfhd" => {
                    let (_, flags) = full(&mut r)?;
                    let id = r.u32()?;
                    let t = movie.tracks.iter().find(|t| t.id == id);
                    track = t;
                    d = t.map(|t| t.defaults).unwrap_or_default();
                    if flags & 0x01 != 0 {
                        base = Some(r.u64()?);
                    }
                    if flags & 0x02 != 0 {
                        r.u32()?;
                    }
                    if flags & 0x08 != 0 {
                        d.duration = r.u32()?;
                    }
                    if flags & 0x10 != 0 {
                        d.size = r.u32()?;
                    }
                    if flags & 0x20 != 0 {
                        d.flags = r.u32()?;
                    }
                }
                b"tfdt" => {
                    let (v, _) = full(&mut r)?;
                    base_dts = if v == 1 { r.u64()?.min(i64::MAX as u64) as i64 } else { r.u32()? as i64 };
                }
                b"trun" => {
                    let Some(t) = track else { continue };
                    let (v, flags) = full(&mut r)?;
                    let count = r.u32()?;
                    let data_offset = if flags & 0x01 != 0 { r.u32()? as i32 as i64 } else { 0 };
                    let first_flags = if flags & 0x04 != 0 { Some(r.u32()?) } else { None };
                    // Offsets are from the moof start (default-base-is-moof, which MSE requires
                    // in practice); an explicit base data offset is from the stream start and
                    // can't be resolved here, so it's treated the same way.
                    let _ = base;
                    let mut pos = data_offset;
                    for i in 0..count {
                        let dur = if flags & 0x100 != 0 { r.u32()? } else { d.duration };
                        let size = if flags & 0x200 != 0 { r.u32()? } else { d.size };
                        let sflags = if flags & 0x400 != 0 {
                            r.u32()?
                        } else if i == 0 {
                            first_flags.unwrap_or(d.flags)
                        } else {
                            d.flags
                        };
                        let cto = if flags & 0x800 != 0 {
                            let raw = r.u32()?;
                            if v == 0 { raw.min(i32::MAX as u32) as i64 } else { raw as i32 as i64 }
                        } else {
                            0
                        };
                        let start = pos - moof_len as i64;
                        let end = start + size as i64;
                        if start < 8 || end > mdat.len() as i64 {
                            return Err(Error("sample outside its mdat"));
                        }
                        let key = match t.kind {
                            TrackKind::Audio => true,
                            TrackKind::Video => (sflags >> 16) & 1 == 0,
                        };
                        out.push(Sample {
                            track: t.id,
                            dts: to_micros(base_dts, t.timescale),
                            pts: to_micros(base_dts + cto, t.timescale),
                            duration: to_micros(dur as i64, t.timescale),
                            key,
                            data: Arc::from(&mdat[start as usize..end as usize]),
                            config: 0,
                        });
                        base_dts += dur as i64;
                        pos += size as i64;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// The top-level boxes of a progressive file prefix: where `moov` is and where `mdat`
/// starts, as far as `b` shows. Returns `(moov range, file offset of the first box not
/// fully in b)`.
pub fn scan_top_level(b: &[u8], file_len: Option<u64>) -> Result<TopLevel> {
    let mut p = 0u64;
    let mut moov = None;
    let mut mdat = None;
    loop {
        if p >= b.len() as u64 {
            break;
        }
        let rest = &b[p as usize..];
        let Some((ty, _, total)) = header(rest, false).or_else(|e| match file_len {
            // A size-0 last box (mdat to the end of the file).
            Some(len) if rest.len() >= 8 && rest[0..4] == [0, 0, 0, 0] && len >= p + 8 => {
                Ok(Some(([rest[4], rest[5], rest[6], rest[7]], 8, len - p)))
            }
            _ => Err(e),
        })?
        else {
            break;
        };
        match &ty {
            b"moov" => moov = Some((p, total)),
            b"mdat" => mdat = Some((p, total)),
            _ => {}
        }
        p = p.saturating_add(total);
    }
    Ok(TopLevel { moov, mdat, next: p })
}

/// What [`scan_top_level`] found: `(offset, size)` pairs, and the offset of the first box
/// beyond the bytes seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopLevel {
    pub moov: Option<(u64, u64)>,
    pub mdat: Option<(u64, u64)>,
    pub next: u64,
}

/// Returns the payload of a single complete top-level box (stripping its 8- or 16-byte header).
pub fn box_payload(b: &[u8]) -> Result<&[u8]> {
    let Some((_, hlen, total)) = header(b, false)? else {
        return Err(Error("truncated box"));
    };
    if (b.len() as u64) < total {
        return Err(Error("truncated box"));
    }
    Ok(&b[hlen..total as usize])
}

/// H.264: the SPS and PPS NAL units of an `avcC` record, and its NAL length size.
pub fn avcc_parameter_sets(avcc: &[u8]) -> Option<(Vec<Vec<u8>>, usize)> {
    let mut r = R::new(avcc);
    r.u8().ok()?; // version
    r.skip(3).ok()?; // profile, compatibility, level
    let len_size = (r.u8().ok()? & 3) as usize + 1;
    let mut sets = Vec::new();
    let nsps = r.u8().ok()? & 0x1f;
    for _ in 0..nsps {
        let n = r.u16().ok()? as usize;
        sets.push(r.take(n).ok()?.to_vec());
    }
    let npps = r.u8().ok()?;
    for _ in 0..npps {
        let n = r.u16().ok()? as usize;
        sets.push(r.take(n).ok()?.to_vec());
    }
    Some((sets, len_size))
}

/// Rewrites length-prefixed NAL units (MP4) as an Annex B byte stream (start codes),
/// optionally with parameter sets first.
pub fn to_annex_b(sample: &[u8], len_size: usize, params: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(sample.len() + 64);
    for p in params {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(p);
    }
    let mut r = R::new(sample);
    while r.left() > 0 {
        let mut n = 0usize;
        for _ in 0..len_size {
            n = (n << 8) | r.u8().ok()? as usize;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(r.take(n).ok()?);
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a box.
    pub fn bx(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(payload);
        v
    }

    fn fullbox(ty: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut p = (((version as u32) << 24) | flags).to_be_bytes().to_vec();
        p.extend_from_slice(payload);
        bx(ty, &p)
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn be32(v: u32) -> Vec<u8> {
        v.to_be_bytes().to_vec()
    }

    pub const AVCC: &[u8] = &[1, 0x4d, 0x40, 0x1e, 0xff, 0xe1, 0, 4, 0x67, 0x4d, 0x40, 0x1e, 1, 0, 2, 0x68, 0xee];
    /// AAC-LC, 44.1 kHz, stereo.
    pub const ASC: &[u8] = &[0x12, 0x10];

    fn trak(id: u32, video: bool, timescale: u32, cfg: &[u8]) -> Vec<u8> {
        let mut tkhd = vec![0u8; 8];
        tkhd.extend(be32(id));
        tkhd.extend([0u8; 4 + 4 + 8 + 8 + 36]);
        tkhd.extend(be32(if video { 640 << 16 } else { 0 }));
        tkhd.extend(be32(if video { 360 << 16 } else { 0 }));
        let mut mdhd = vec![0u8; 8];
        mdhd.extend(be32(timescale));
        mdhd.extend(be32(0));
        mdhd.extend([0u8; 4]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(if video { b"vide" } else { b"soun" });
        hdlr.extend([0u8; 13]);
        let entry = if video {
            let mut e = vec![0u8; 6];
            e.extend([0, 1]);
            e.extend([0u8; 16]);
            e.extend([2, 0x80, 1, 0x68]); // 640×360
            e.extend([0u8; 50]);
            e.extend(bx(b"avcC", cfg));
            bx(b"avc1", &e)
        } else {
            let mut e = vec![0u8; 6];
            e.extend([0, 1]);
            e.extend([0u8; 8]);
            e.extend([0, 2, 0, 16, 0, 0, 0, 0]);
            e.extend(be32(44100 << 16));
            // esds: ES_Descriptor(3) { id, flags, DecoderConfig(4) { oti 0x40, …, DSI(5) } }
            let mut dcd = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            dcd.extend([5, cfg.len() as u8]);
            dcd.extend_from_slice(cfg);
            let mut es = vec![0, 1, 0];
            es.extend([4, dcd.len() as u8]);
            es.extend(dcd);
            let mut d = vec![3, es.len() as u8];
            d.extend(es);
            e.extend(fullbox(b"esds", 0, 0, &d));
            bx(b"mp4a", &e)
        };
        let stsd = fullbox(b"stsd", 0, 0, &cat(&[be32(1), entry]));
        let stbl = bx(b"stbl", &stsd);
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &cat(&[fullbox(b"mdhd", 0, 0, &mdhd), fullbox(b"hdlr", 0, 0, &hdlr), minf]));
        bx(b"trak", &cat(&[fullbox(b"tkhd", 0, 3, &tkhd), mdia]))
    }

    fn prog_trak(id: u32, video: bool, timescale: u32, cfg: &[u8], samples: &[Sample], chunk_offset: u32) -> Vec<u8> {
        let ts = |us: i64| (us as i128 * timescale as i128 / 1_000_000) as i64;
        let dur_ts: u32 = samples.iter().map(|s| ts(s.duration).max(1) as u32).sum();
        let mut tkhd = vec![0u8; 8];
        tkhd.extend(be32(id));
        tkhd.extend([0u8; 4]);
        tkhd.extend(be32(dur_ts));
        tkhd.extend([0u8; 8 + 8 + 36]);
        tkhd.extend(be32(if video { 320 << 16 } else { 0 }));
        tkhd.extend(be32(if video { 240 << 16 } else { 0 }));
        let mut mdhd = vec![0u8; 8];
        mdhd.extend(be32(timescale));
        mdhd.extend(be32(dur_ts));
        mdhd.extend([0u8; 4]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(if video { b"vide" } else { b"soun" });
        hdlr.extend([0u8; 13]);
        let entry = if video {
            let mut e = vec![0u8; 6];
            e.extend([0, 1]);
            e.extend([0u8; 16]);
            e.extend([1, 0x40, 0, 0xf0]); // 320×240
            e.extend([0u8; 50]);
            e.extend(bx(b"avcC", cfg));
            bx(b"avc1", &e)
        } else {
            let mut e = vec![0u8; 6];
            e.extend([0, 1]);
            e.extend([0u8; 8]);
            e.extend([0, 2, 0, 16, 0, 0, 0, 0]);
            e.extend(be32(44100 << 16));
            let mut dcd = vec![0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            dcd.extend([5, cfg.len() as u8]);
            dcd.extend_from_slice(cfg);
            let mut es = vec![0, 1, 0];
            es.extend([4, dcd.len() as u8]);
            es.extend(dcd);
            let mut d = vec![3, es.len() as u8];
            d.extend(es);
            e.extend(fullbox(b"esds", 0, 0, &d));
            bx(b"mp4a", &e)
        };
        let stsd = fullbox(b"stsd", 0, 0, &cat(&[be32(1), entry]));
        let mut stts_p = be32(samples.len() as u32);
        let mut ctts_p = be32(samples.len() as u32);
        let mut stsz_p = cat(&[be32(0), be32(samples.len() as u32)]);
        let mut syncs = Vec::new();
        for (i, s) in samples.iter().enumerate() {
            stts_p.extend(be32(1));
            stts_p.extend(be32(ts(s.duration).max(1) as u32));
            ctts_p.extend(be32(1));
            ctts_p.extend(be32((ts(s.pts) - ts(s.dts)) as i32 as u32));
            stsz_p.extend(be32(s.data.len() as u32));
            if s.key {
                syncs.push(i as u32 + 1);
            }
        }
        let stts = fullbox(b"stts", 0, 0, &stts_p);
        let ctts = fullbox(b"ctts", 1, 0, &ctts_p);
        let stsz = fullbox(b"stsz", 0, 0, &stsz_p);
        let stsc = fullbox(b"stsc", 0, 0, &cat(&[be32(1), be32(1), be32(samples.len() as u32), be32(1)]));
        let stco = fullbox(b"stco", 0, 0, &cat(&[be32(1), be32(chunk_offset)]));
        let mut stbl_parts = vec![stsd, stts, ctts, stsz, stsc, stco];
        if video {
            let mut stss_p = be32(syncs.len() as u32);
            for k in syncs {
                stss_p.extend(be32(k));
            }
            stbl_parts.push(fullbox(b"stss", 0, 0, &stss_p));
        }
        let stbl = bx(b"stbl", &cat(&stbl_parts));
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &cat(&[fullbox(b"mdhd", 0, 0, &mdhd), fullbox(b"hdlr", 0, 0, &hdlr), minf]));
        bx(b"trak", &cat(&[fullbox(b"tkhd", 0, 3, &tkhd), mdia]))
    }

    /// Builds a progressive MP4 (no fragments, full sample tables) from real or synthetic
    /// video and/or audio samples, with `moov` either before `mdat` (faststart) or after it.
    pub fn progressive_mp4(video: Option<(&[u8], &[Sample])>, audio: Option<(&[u8], &[Sample])>, moov_at_end: bool) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        let mut mdat_payload = Vec::new();
        let v_rel = 0u32;
        if let Some((_, vs)) = video {
            for s in vs {
                mdat_payload.extend_from_slice(&s.data);
            }
        }
        let a_rel = mdat_payload.len() as u32;
        if let Some((_, aus)) = audio {
            for s in aus {
                mdat_payload.extend_from_slice(&s.data);
            }
        }
        let mdat = bx(b"mdat", &mdat_payload);
        let max_us = video
            .into_iter()
            .flat_map(|(_, s)| s.iter())
            .chain(audio.into_iter().flat_map(|(_, s)| s.iter()))
            .map(|s| s.pts + s.duration)
            .max()
            .unwrap_or(0);
        let build_moov = |mdat_data_off: u32| {
            let mut mvhd = vec![0u8; 8];
            mvhd.extend(be32(1000));
            mvhd.extend(be32((max_us / 1000).max(0) as u32));
            mvhd.extend([0u8; 80]);
            let mut parts = vec![fullbox(b"mvhd", 0, 0, &mvhd)];
            if let Some((avcc, vs)) = video {
                parts.push(prog_trak(1, true, 15360, avcc, vs, mdat_data_off + v_rel));
            }
            if let Some((asc, aus)) = audio {
                parts.push(prog_trak(2, false, 44100, asc, aus, mdat_data_off + a_rel));
            }
            bx(b"moov", &cat(&parts))
        };
        if moov_at_end {
            let moov = build_moov(ftyp.len() as u32 + 8);
            cat(&[ftyp, mdat, moov])
        } else {
            let probe_len = build_moov(0).len() as u32;
            let moov = build_moov(ftyp.len() as u32 + probe_len + 8);
            assert_eq!(moov.len() as u32, probe_len);
            cat(&[ftyp, moov, mdat])
        }
    }

    pub fn init_segment() -> Vec<u8> {
        init_segment_with(AVCC, ASC)
    }

    /// An init segment for a 640×360 H.264 track 1 (timescale 15360) and an AAC track 2 (44.1 kHz).
    pub fn init_segment_with(avcc: &[u8], asc: &[u8]) -> Vec<u8> {
        let mut mvhd = vec![0u8; 8];
        mvhd.extend(be32(1000));
        mvhd.extend(be32(0));
        mvhd.extend([0u8; 80]);
        let trex = |id: u32, dur: u32| fullbox(b"trex", 0, 0, &cat(&[be32(id), be32(1), be32(dur), be32(0), be32(0x0001_0000)]));
        let mvex = bx(b"mvex", &cat(&[trex(1, 512), trex(2, 1024)]));
        let moov = bx(b"moov", &cat(&[fullbox(b"mvhd", 0, 0, &mvhd), trak(1, true, 15360, avcc), trak(2, false, 44100, asc), mvex]));
        cat(&[bx(b"ftyp", b"iso5\0\0\0\x01iso5"), moov])
    }

    /// A media segment for track `id` holding `samples` (times in microseconds, converted
    /// to `timescale`), with sizes, durations, flags and composition offsets per sample.
    pub fn fragment(id: u32, timescale: u32, samples: &[Sample]) -> Vec<u8> {
        let ts = |us: i64| (us as i128 * timescale as i128 / 1_000_000) as i64;
        let base = ts(samples[0].dts) as u64;
        let tfhd = fullbox(b"tfhd", 0, 0x02_0000, &be32(id));
        let tfdt = fullbox(b"tfdt", 1, 0, &base.to_be_bytes());
        let mut entries = Vec::new();
        let mut data = Vec::new();
        for s in samples {
            entries.extend(be32(ts(s.duration) as u32));
            entries.extend(be32(s.data.len() as u32));
            entries.extend(be32(if s.key { 0x0200_0000 } else { 0x0001_0000 }));
            entries.extend(be32((ts(s.pts) - ts(s.dts)) as i32 as u32));
            data.extend_from_slice(&s.data);
        }
        let trun_len = 8 + 4 + 4 + 4 + entries.len();
        let traf_len = 8 + tfhd.len() + tfdt.len() + trun_len;
        let moof_len = 8 + 16 + traf_len;
        let data_offset = moof_len as u32 + 8;
        let trun =
            fullbox(b"trun", 1, 0x01 | 0x100 | 0x200 | 0x400 | 0x800, &cat(&[be32(samples.len() as u32), be32(data_offset), entries]));
        let traf = bx(b"traf", &cat(&[tfhd, tfdt, trun]));
        let moof = bx(b"moof", &cat(&[fullbox(b"mfhd", 0, 0, &be32(1)), traf]));
        cat(&[moof, bx(b"mdat", &data)])
    }

    /// A media segment for track `id` with `n` samples of `size` bytes starting at `dts`.
    pub fn media_segment(id: u32, dts: u64, n: u32, size: u32, first_key: bool) -> Vec<u8> {
        let tfhd = fullbox(b"tfhd", 0, 0x02_0000, &be32(id));
        let tfdt = fullbox(b"tfdt", 1, 0, &dts.to_be_bytes());
        let mut entries = Vec::new();
        for i in 0..n {
            entries.extend(be32(size));
            let non_sync = !(i == 0 && first_key);
            entries.extend(be32(if non_sync { 0x0001_0000 } else { 0x0200_0000 }));
        }
        // trun: data offset + sizes + flags.
        let trun_len = 8 + 4 + 4 + 4 + entries.len();
        let traf_len = 8 + tfhd.len() + tfdt.len() + trun_len;
        let moof_len = 8 + 16 + traf_len;
        let data_offset = moof_len as u32 + 8;
        let trun = fullbox(b"trun", 0, 0x01 | 0x200 | 0x400, &cat(&[be32(n), be32(data_offset), entries]));
        let traf = bx(b"traf", &cat(&[tfhd, tfdt, trun]));
        let moof = bx(b"moof", &cat(&[fullbox(b"mfhd", 0, 0, &be32(1)), traf]));
        assert_eq!(moof.len(), moof_len);
        let data: Vec<u8> = (0..n * size).map(|i| (i % 251) as u8).collect();
        cat(&[bx(b"styp", b"msdh\0\0\0\0msdh"), moof, bx(b"mdat", &data)])
    }

    #[test]
    fn parses_an_init_segment() {
        let mut p = SegmentParser::new();
        let out = p.push(&init_segment()).unwrap();
        let Parsed::Init(m) = &out[0] else { panic!("{out:?}") };
        assert_eq!(m.tracks.len(), 2);
        let v = &m.tracks[0];
        assert_eq!((v.kind, v.width, v.height, v.timescale), (TrackKind::Video, 640, 360, 15360));
        assert_eq!(v.codec.as_ref().unwrap().kind, CodecKind::H264);
        assert_eq!(v.codec.as_ref().unwrap().config, AVCC);
        let a = &m.tracks[1];
        assert_eq!((a.kind, a.channels, a.sample_rate), (TrackKind::Audio, 2, 44100));
        assert_eq!(a.codec.as_ref().unwrap(), &CodecConfig { kind: CodecKind::Aac, config: ASC.to_vec() });
        assert_eq!(v.defaults.duration, 512);
    }

    #[test]
    fn parses_media_segments_split_anywhere() {
        let init = init_segment();
        let seg = media_segment(1, 15360, 30, 100, true);
        let whole: Vec<u8> = [init.clone(), seg.clone()].concat();
        for split in [1, 7, 8, 9, init.len() - 1, init.len(), init.len() + 3, init.len() + 40, whole.len() - 1] {
            let mut p = SegmentParser::new();
            let mut got = p.push(&whole[..split]).unwrap();
            got.extend(p.push(&whole[split..]).unwrap());
            assert_eq!(got.len(), 2, "split at {split}");
            let Parsed::Samples(s) = &got[1] else { panic!() };
            assert_eq!(s.len(), 30);
            assert_eq!(s[0].dts, 1_000_000);
            assert_eq!(s[1].dts, 1_000_000 + 33_333);
            assert!(s[0].key && !s[1].key);
            assert_eq!(s[0].data.len(), 100);
            assert_eq!(s[1].data[0], 100);
            assert_eq!(p.pending(), 0);
        }
    }

    #[test]
    fn rejects_samples_outside_mdat_and_survives_garbage() {
        let mut p = SegmentParser::new();
        p.push(&init_segment()).unwrap();
        let mut seg = media_segment(2, 0, 4, 50, true);
        let n = seg.len();
        seg.truncate(n - 20);
        // Patch the mdat size to the shorter length.
        let mdat_at = n - (4 * 50 + 8);
        let len = (seg.len() - mdat_at) as u32;
        seg[mdat_at..mdat_at + 4].copy_from_slice(&len.to_be_bytes());
        assert!(p.push(&seg).is_err());
        // Random bytes never panic.
        let mut x: u32 = 1;
        for _ in 0..2000 {
            let mut q = SegmentParser::new();
            let mut buf = init_segment();
            buf.extend(media_segment(1, 0, 3, 10, true));
            for _ in 0..4 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let i = (x as usize >> 8) % buf.len();
                buf[i] = (x >> 3) as u8;
            }
            let _ = q.push(&buf);
        }
    }

    #[test]
    fn annex_b_conversion() {
        let (sets, n) = avcc_parameter_sets(AVCC).unwrap();
        assert_eq!(n, 4);
        assert_eq!(sets, vec![vec![0x67, 0x4d, 0x40, 0x1e], vec![0x68, 0xee]]);
        let s = to_annex_b(&[0, 0, 0, 2, 0x65, 0x88], 4, &sets).unwrap();
        assert_eq!(s, vec![0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x1e, 0, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x65, 0x88]);
        assert!(to_annex_b(&[0, 0, 0, 9, 1], 4, &[]).is_none());
    }

    #[test]
    fn aac_config() {
        assert_eq!(aac_rate_channels(&[0x12, 0x10]), Some((44100, 2)));
        assert_eq!(aac_rate_channels(&[0x11, 0x90]), Some((48000, 2)));
        assert_eq!(aac_rate_channels(&[0x13, 0x08]), Some((24000, 1)));
    }

    #[test]
    fn progressive_sample_tables() {
        // Three video samples in two chunks: sizes 10, 20, 30; chunk offsets 100 and 500.
        let stsz = fullbox(b"stsz", 0, 0, &cat(&[be32(0), be32(3), be32(10), be32(20), be32(30)]));
        let stts = fullbox(b"stts", 0, 0, &cat(&[be32(1), be32(3), be32(512)]));
        let stsc = fullbox(b"stsc", 0, 0, &cat(&[be32(2), be32(1), be32(2), be32(1), be32(2), be32(1), be32(1)]));
        let stco = fullbox(b"stco", 0, 0, &cat(&[be32(2), be32(100), be32(500)]));
        let stss = fullbox(b"stss", 0, 0, &cat(&[be32(1), be32(1)]));
        let ctts = fullbox(b"ctts", 0, 0, &cat(&[be32(1), be32(3), be32(512)]));
        let stbl = cat(&[stsz, stts, stsc, stco, stss, ctts]);
        let t = sample_table(&stbl, 15360).unwrap().unwrap();
        assert_eq!(t.iter().map(|s| s.offset).collect::<Vec<_>>(), vec![100, 110, 500]);
        assert_eq!(t.iter().map(|s| s.key).collect::<Vec<_>>(), vec![true, false, false]);
        assert_eq!(t[1].dts, 33_333);
        assert_eq!(t[1].pts, 66_666);
    }
}
