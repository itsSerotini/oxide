//! Files made here, piece by piece; no media files are checked in.

use super::*;

pub(crate) fn el(id: u32, content: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
    v.extend((content.len() as u64 | 1 << 56).to_be_bytes());
    v.extend_from_slice(content);
    v
}

fn num(id: u32, n: u64) -> Vec<u8> {
    el(id, &n.to_be_bytes())
}

/// An element whose size isn't known.
fn open(id: u32, content: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
    v.push(0xff);
    v.extend_from_slice(content);
    v
}

/// (number, codec, private data)
pub(crate) type Codec<'a> = (u64, &'a [u8], &'a [u8]);

pub(crate) fn tracks(video: Option<Codec>, audio: Option<Codec>, size: (u32, u32)) -> Vec<u8> {
    let mut v = Vec::new();
    if let Some((n, codec, private)) = video {
        let dims = [num(id::PIXEL_WIDTH, size.0 as u64), num(id::PIXEL_HEIGHT, size.1 as u64)].concat();
        let t = [num(id::TRACK_NUMBER, n), num(id::TRACK_TYPE, 1), el(id::CODEC_ID, codec), el(id::VIDEO, &dims)].concat();
        v.extend(el(id::TRACK_ENTRY, &[t, el(id::CODEC_PRIVATE, private)].concat()));
    }
    if let Some((n, codec, private)) = audio {
        let a = [el(id::SAMPLING_FREQUENCY, &48_000f64.to_be_bytes()), num(id::CHANNELS, 2)].concat();
        let t = [num(id::TRACK_NUMBER, n), num(id::TRACK_TYPE, 2), el(id::CODEC_ID, codec), el(id::AUDIO, &a)].concat();
        v.extend(el(id::TRACK_ENTRY, &[t, el(id::CODEC_PRIVATE, private)].concat()));
    }
    el(id::TRACKS, &v)
}

pub(crate) fn info(ms: Option<f64>) -> Vec<u8> {
    let d = ms.map(|d| el(id::DURATION, &d.to_be_bytes())).unwrap_or_default();
    el(id::INFO, &[num(id::TIMESTAMP_SCALE, 1_000_000), d].concat())
}

pub(crate) fn ebml() -> Vec<u8> {
    el(id::EBML, &el(id::DOC_TYPE, b"webm"))
}

pub(crate) fn simple(track: u8, rel: i16, key: bool, data: &[u8]) -> Vec<u8> {
    let r = rel.to_be_bytes();
    el(id::SIMPLE_BLOCK, &[&[0x80 | track, r[0], r[1], if key { 0x80 } else { 0 }], data].concat())
}

pub(crate) fn cluster(ms: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    el(id::CLUSTER, &[num(id::TIMESTAMP, ms), blocks.concat()].concat())
}

const VP9: Codec = (1, b"V_VP9", b"");
const OPUS: Codec = (2, b"A_OPUS", b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0");

fn header_bytes() -> Vec<u8> {
    [ebml(), open(id::SEGMENT, &[]), info(Some(4000.0)), tracks(Some(VP9), Some(OPUS), (640, 360))].concat()
}

/// 25 pictures and 50 packets of sound a second; `keys`: a keyframe starts this cluster.
fn second(at: u64, key: bool) -> Vec<u8> {
    let mut blocks = Vec::new();
    for i in 0..50i16 {
        // An Opus packet of 20 ms (configuration 31, one frame).
        blocks.push(simple(2, i * 20, true, &[31 << 3, i as u8]));
        if i % 2 == 0 {
            blocks.push(simple(1, i * 20, key && i == 0, &[at as u8, i as u8, 7]));
        }
    }
    cluster(at * 1000, &blocks)
}

fn samples(p: Vec<Parsed>) -> Vec<Sample> {
    p.into_iter().filter_map(|p| if let Parsed::Samples(s) = p { Some(s) } else { None }).flatten().collect()
}

#[test]
fn reads_tracks_and_clusters_split_anywhere() {
    let file = [header_bytes(), second(0, true), second(1, true), el(id::TAGS, &[0xec, 0x80])].concat();
    let mut p = Parser::new();
    let mut all = p.push(&file).unwrap();
    let Parsed::Init(movie) = all.remove(0) else { panic!("{all:?}") };
    assert_eq!(movie.duration, Some(4_000_000));
    let (v, a) = (&movie.tracks[0], &movie.tracks[1]);
    assert_eq!((v.kind, v.codec.as_ref().unwrap().kind, v.width, v.height), (TrackKind::Video, CodecKind::Vp9, 640, 360));
    assert_eq!((a.kind, a.codec.as_ref().unwrap().kind, a.sample_rate, a.channels), (TrackKind::Audio, CodecKind::Opus, 48_000, 2));
    let all = samples(all);
    assert_eq!(all.len(), 150);
    let video: Vec<&Sample> = all.iter().filter(|s| s.track == 1).collect();
    assert_eq!((video[0].pts, video[0].duration, video[0].key, video[1].key), (0, 40_000, true, false));
    // The last of a cluster lasts as long as the others did.
    assert_eq!((video[24].pts, video[24].duration), (960_000, 40_000));
    assert_eq!((video[25].pts, video[25].key), (1_000_000, true));
    assert!(all.iter().filter(|s| s.track == 2).all(|s| s.duration == 20_000 && s.key));
    assert_eq!(p.pending(), 0);
    for step in [1, 2, 3, 7, 64, 1000] {
        let mut p = Parser::new();
        let parsed: Vec<Parsed> = file.chunks(step).flat_map(|c| p.push(c).unwrap()).collect();
        assert!(matches!(parsed[0], Parsed::Init(_)));
        assert_eq!(samples(parsed), all, "in pieces of {step}");
    }
}

#[test]
fn the_tracks_come_out_before_any_cluster() {
    // As MSE has them: an initialisation segment alone, `Info` on either side.
    for (a, b) in [(info(None), tracks(Some(VP9), None, (2, 2))), (tracks(Some(VP9), None, (2, 2)), info(None))] {
        let mut p = Parser::new();
        let parsed = p.push(&[ebml(), open(id::SEGMENT, &[]), a, b].concat()).unwrap();
        assert!(matches!(&parsed[..], [Parsed::Init(m)] if m.duration.is_none()), "{parsed:?}");
    }
}

#[test]
fn clusters_of_unknown_size_end_at_the_next() {
    let c = |ms: u64, b: &[Vec<u8>]| open(id::CLUSTER, &[num(id::TIMESTAMP, ms), b.concat()].concat());
    let mut p = Parser::new();
    let file = [
        header_bytes(),
        c(0, &[simple(1, 0, true, b"a"), simple(1, 40, false, b"b")]),
        c(100, &[simple(1, 0, true, b"c"), el(0xec, &[0; 9])]),
        header_bytes(),
        c(0, &[simple(1, 5, true, b"d")]),
        // So can an index, and what is in it.
        open(id::CUES, &open(id::CUE_POINT, &num(id::CUE_TIME, 9))),
    ]
    .concat();
    let parsed = p.push(&file).unwrap();
    assert_eq!(parsed.iter().filter(|p| matches!(p, Parsed::Init(_))).count(), 2);
    let s = samples(parsed);
    assert_eq!(s[..3].iter().map(|s| (s.pts, s.duration)).collect::<Vec<_>>(), [(0, 40_000), (40_000, 40_000), (100_000, 40_000)]);
    assert!(p.finish().is_empty());
    assert_eq!((s[3].pts, &s[3].data[..]), (5_000, &b"d"[..]));
}

#[test]
fn frames_come_out_before_the_tracks_of_the_next_segment() {
    let mut p = Parser::new();
    let open_cluster = open(id::CLUSTER, &[num(id::TIMESTAMP, 0), simple(1, 0, true, b"a")].concat());
    let parsed = p.push(&[header_bytes(), open_cluster, header_bytes(), second(0, true)].concat()).unwrap();
    assert!(
        matches!(&parsed[..], [Parsed::Init(_), Parsed::Samples(a), Parsed::Init(_), Parsed::Samples(_)] if a.len() == 1),
        "{parsed:?}"
    );
    // Half a header, then an abort: its tracks are forgotten.
    let mut p = Parser::new();
    p.push(&[ebml(), open(id::SEGMENT, &[]), tracks(Some(VP9), None, (2, 2))].concat()).unwrap();
    p.reset();
    assert!(p.push(&second(0, true)).is_err());
}

#[test]
fn an_abort_goes_on_with_a_cluster() {
    let mut p = Parser::new();
    p.push(&header_bytes()).unwrap();
    let whole = second(3, true);
    p.push(&whole[..whole.len() / 2]).unwrap();
    p.reset();
    let s = samples(p.push(&whole).unwrap());
    assert_eq!((s.len(), s[0].pts), (75, 3_000_000));
}

#[test]
fn laced_blocks_and_block_groups() {
    let mut p = Parser::new();
    p.push(&header_bytes()).unwrap();
    let block = |flags: u8, data: &[u8]| el(id::SIMPLE_BLOCK, &[&[0x82, 0, 0, flags], data].concat());
    let pkt = |n: u8, len: usize| {
        let mut v = vec![n; len];
        v[0] = 31 << 3;
        v
    };
    let (a, b, c) = (pkt(1, 300), pkt(2, 5), pkt(3, 40));
    let frames = [&a[..], &b, &c].concat();
    // 300 is 255 + 45. EBML: 300 in two bytes, then 5 - 300 in two.
    let diff = ((5i64 - 300 + 8191) as u16 | 0x4000).to_be_bytes();
    let first = (300u16 | 0x4000).to_be_bytes();
    let xiph = [&[2u8, 255, 45, 5][..], &frames].concat();
    let ebml = [&[2u8][..], &first, &diff, &frames].concat();
    for (flags, data) in [(2, xiph), (6, ebml)] {
        let s = samples(p.push(&cluster(0, &[block(flags, &data)])).unwrap());
        assert_eq!(s.iter().map(|s| (s.pts, s.data.len())).collect::<Vec<_>>(), [(0, 300), (20_000, 5), (40_000, 40)]);
        p.reset();
    }
    let fixed = [&[1u8][..], &pkt(1, 8), &pkt(2, 8)].concat();
    let s = samples(p.push(&cluster(0, &[block(4, &fixed)])).unwrap());
    assert_eq!(s.len(), 2);
    // A group says how long its picture lasts, and what it refers to.
    let group = |more: Vec<u8>| el(id::BLOCK_GROUP, &[el(id::BLOCK, &[0x81, 0, 9, 0, 5]), num(id::BLOCK_DURATION, 70), more].concat());
    let s = samples(p.push(&cluster(0, &[group(vec![]), group(num(id::REFERENCE_BLOCK, 1))])).unwrap());
    assert_eq!((s[0].pts, s[0].duration, s[0].key, s[1].key), (9_000, 70_000, true, false));
    for (flags, data) in [(2, &[9u8, 255][..]), (6, &[3, 0x81]), (4, &[1, 1, 2, 3]), (2, &[1, 200, 1]), (6, &[2, 0x85, 0x80, 0])] {
        let mut p = Parser::new();
        p.push(&header_bytes()).unwrap();
        assert!(p.push(&cluster(0, &[block(flags, data)])).is_err(), "{flags} {data:?}");
    }
}

#[test]
fn hostile_sizes_are_refused_and_nothing_large_is_kept() {
    let refused = |b: Vec<u8>| assert!(Parser::new().push(&b).is_err());
    refused(b"<!doctype html>".to_vec());
    refused(el(id::EBML, &el(id::DOC_TYPE, b"other")));
    // A track list of a terabyte, and one without a size.
    let huge = |id: u32| [&id.to_be_bytes()[..], &(1u64 << 40 | 1 << 56).to_be_bytes()].concat();
    refused([ebml(), open(id::SEGMENT, &huge(id::TRACKS))].concat());
    refused([ebml(), open(id::SEGMENT, &open(id::TRACKS, &[]))].concat());
    // A child larger than its parent; a block larger than its cluster; media without tracks.
    refused([ebml(), open(id::SEGMENT, &el(id::TRACKS, &[0xae, 0x90, 1]))].concat());
    refused([header_bytes(), el(id::CLUSTER, &[0xa3, 0x88, 0x81, 0, 0])].concat());
    refused([ebml(), open(id::SEGMENT, &second(0, true))].concat());
    refused([ebml(), open(id::SEGMENT, &tracks(Some(VP9), Some((1, b"A_OPUS", b"")), (2, 2)))].concat());
    // An attachment of a terabyte is left out, not kept: the reader is told where to go on.
    let mut p = Parser::new();
    p.push(&[header_bytes(), huge(id::ATTACHMENTS), vec![0; 5000]].concat()).unwrap();
    assert_eq!(p.pending(), 0);
    assert_eq!(p.wants(), header_bytes().len() as u64 + 12 + (1 << 40));
}

#[test]
fn survives_garbage() {
    let cues =
        el(id::CUES, &el(id::CUE_POINT, &[num(id::CUE_TIME, 9), el(id::CUE_TRACK_POSITIONS, &num(id::CUE_CLUSTER_POSITION, 5))].concat()));
    let good = [header_bytes(), cues, second(0, true), second(1, false)].concat();
    let mut x = 12345u32;
    let mut next = || {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        x >> 8
    };
    for round in 0..6000 {
        let mut b = good.clone();
        // The first rounds aim at the headers, where most of the numbers are.
        let within = if round % 2 == 0 { 700 } else { b.len() };
        for _ in 0..1 + round % 5 {
            let at = next() as usize % within;
            b[at] = next() as u8;
        }
        let mut p = Parser::new();
        let step = 1 + next() as usize % 3000;
        for c in b.chunks(step) {
            if p.push(c).is_err() {
                break;
            }
            assert!(p.pending() <= b.len());
        }
        p.wants();
        p.place_of(next() as i64);
        p.finish();
    }
}

/// A file with its index at the end and what points there at the start; the places in it
/// are `off` too far.
pub(crate) fn with_index(tracks: Vec<u8>, duration: Option<f64>, clusters: &[(u64, Vec<u8>)], off: u64) -> Vec<u8> {
    let seek = |at: u64| el(id::SEEK_HEAD, &el(id::SEEK, &[el(id::SEEK_ID, &id::CUES.to_be_bytes()), num(id::SEEK_POSITION, at)].concat()));
    let mut body = [seek(0), info(duration), tracks].concat();
    let mut cues = Vec::new();
    for (ms, c) in clusters {
        let at = body.len() as u64 + off;
        cues.extend(el(id::CUE_POINT, &[num(id::CUE_TIME, *ms), el(id::CUE_TRACK_POSITIONS, &num(id::CUE_CLUSTER_POSITION, at))].concat()));
        body.extend_from_slice(c);
    }
    let at = seek(body.len() as u64);
    body[..at.len()].copy_from_slice(&at);
    body.extend(el(id::CUES, &cues));
    [ebml(), el(id::SEGMENT, &body)].concat()
}

#[test]
fn the_index_tells_where_to_go() {
    let file =
        with_index(tracks(Some(VP9), None, (2, 2)), None, &[(0, second(0, true)), (1000, second(1, true)), (2000, second(2, true))], 0);
    let mut p = Parser::new();
    p.push(&file[..600]).unwrap();
    let at = p.index_at().unwrap();
    p.continue_at(at);
    p.push(&file[at as usize..]).unwrap();
    assert!(p.index_at().is_none());
    let place = p.place_of(1_500_000).unwrap();
    p.continue_at(place);
    let s = samples(p.push(&file[place as usize..]).unwrap());
    assert_eq!((s[0].pts, s[0].key), (1_000_000, true));
    assert_eq!(p.place_before(place), p.place_of(0));
}
