//! Round trips through the OS's own encoders: synthetic pictures and a tone are encoded
//! with Media Foundation's H.264 and AAC encoders, then decoded by our decoders. No media
//! files are checked in.

use super::*;
use crate::mp4::{Sample, Track, TrackKind};
use std::sync::Arc;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};

const W: u32 = 320;
const H: u32 = 240;

fn picture(i: u32) -> Vec<u8> {
    // A luma gradient with a bright bar moving right; neutral chroma.
    let mut v = vec![0u8; (W * H * 3 / 2) as usize];
    for y in 0..H {
        for x in 0..W {
            let bar = (x / 16) == (i % (W / 16));
            v[(y * W + x) as usize] = if bar { 235 } else { (16 + x * 200 / W) as u8 };
        }
    }
    for b in &mut v[(W * H) as usize..] {
        *b = 128;
    }
    v
}

/// Splits an Annex B stream into NAL units.
fn nals(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut start = None;
    while i + 3 <= b.len() {
        let sc3 = b[i] == 0 && b[i + 1] == 0 && b[i + 2] == 1;
        if sc3 {
            if let Some(s) = start {
                let mut e = i;
                while e > s && b[e - 1] == 0 {
                    e -= 1;
                }
                out.push(&b[s..e]);
            }
            i += 3;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        out.push(&b[s..]);
    }
    out
}

pub(crate) fn encode_h264(frames: u32) -> Option<(Vec<u8>, Vec<Sample>)> {
    init_thread().ok()?;
    // SAFETY: COM creation and attribute calls on objects we own.
    unsafe {
        let t: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER).ok()?;
        let out = media_type(MFMediaType_Video, MFVideoFormat_H264).ok()?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 2_000_000).ok()?;
        out.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1).ok()?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64).ok()?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, 77).ok()?; // Main
        t.SetOutputType(0, &out, 0).ok()?;
        let inp = media_type(MFMediaType_Video, MFVideoFormat_NV12).ok()?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1).ok()?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64).ok()?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
        t.SetInputType(0, &inp, 0).ok()?;
        let mut m = Mft::start(t).ok()?;
        let mut coded: Vec<(Vec<u8>, i64, bool)> = Vec::new();
        let take = |m: &mut Mft, coded: &mut Vec<(Vec<u8>, i64, bool)>| loop {
            match m.output().ok()? {
                Out::Sample(s) => {
                    let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                    coded.push((bytes_of(&s).ok()?, s.GetSampleTime().unwrap_or(0) / 10, key));
                }
                Out::NeedInput => return Some(()),
                Out::Changed => {
                    m.stream_info().ok()?;
                }
            }
        };
        for i in 0..frames {
            let s = sample_from(&picture(i), i as i64 * 33_333, 33_333, false).ok()?;
            while !m.input(&s).ok()? {
                take(&mut m, &mut coded)?;
            }
            take(&mut m, &mut coded)?;
        }
        m.drain_message();
        take(&mut m, &mut coded)?;
        // Annex B → avcC + length-prefixed samples.
        let (mut sps, mut pps) = (None, None);
        let mut samples = Vec::new();
        for (dts, (bytes, pts, key)) in coded.into_iter().enumerate() {
            let mut data = Vec::new();
            for n in nals(&bytes) {
                match n.first().map(|b| b & 0x1f) {
                    Some(7) => sps = Some(n.to_vec()),
                    Some(8) => pps = Some(n.to_vec()),
                    Some(9) | None => {}
                    _ => {
                        data.extend((n.len() as u32).to_be_bytes());
                        data.extend_from_slice(n);
                    }
                }
            }
            samples.push(Sample { track: 1, dts: dts as i64 * 33_333, pts, duration: 33_333, key, data: Arc::from(data), config: 0 });
        }
        let (sps, pps) = (sps?, pps?);
        let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
        avcc.extend((sps.len() as u16).to_be_bytes());
        avcc.extend(&sps);
        avcc.push(1);
        avcc.extend((pps.len() as u16).to_be_bytes());
        avcc.extend(&pps);
        Some((avcc, samples))
    }
}

fn track(kind: TrackKind, codec: CodecConfig) -> Track {
    Track {
        id: 1,
        kind,
        codec: Some(codec),
        timescale: 90_000,
        duration: None,
        width: W,
        height: H,
        channels: 2,
        sample_rate: 44_100,
        defaults: Default::default(),
    }
}

#[test]
fn probe_finds_h264_and_aac() {
    let caps = crate::decode::probe();
    assert!(caps.can_decode(CodecKind::H264) && caps.can_decode(CodecKind::Aac), "{caps:?}");
}

#[test]
fn decodes_h264_from_the_os_encoder() {
    let Some((avcc, samples)) = encode_h264(30) else {
        eprintln!("no H.264 encoder on this machine: skipped");
        return;
    };
    assert!(samples[0].key);
    let cfg = CodecConfig { kind: CodecKind::H264, config: avcc };
    let mut d = VideoDecoder::new(&cfg, &track(TrackKind::Video, cfg.clone())).unwrap();
    let mut frames = Vec::new();
    for s in &samples {
        frames.extend(d.push(s).unwrap());
    }
    frames.extend(d.drain().unwrap());
    assert_eq!(frames.len(), 30);
    let f = &frames[5];
    assert_eq!((f.width, f.height), (W, H));
    assert_eq!(f.nv12.len(), (W * H * 3 / 2) as usize);
    // Presentation order, and the picture survived: the bar is bright, the left edge dark.
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
    let y = |x: u32, row: u32| f.nv12[(row * W + x) as usize] as i32;
    let bar_x = (5 % (W / 16)) * 16 + 8;
    assert!(y(bar_x, 100) > 200, "bar luma {}", y(bar_x, 100));
    assert!(y(2, 100) < 50, "edge luma {}", y(2, 100));
    // A flush (seek) followed by the stream from the keyframe decodes again.
    d.flush();
    let mut again = Vec::new();
    for s in &samples {
        again.extend(d.push(s).unwrap());
    }
    again.extend(d.drain().unwrap());
    assert_eq!(again.len(), 30);
}

pub(crate) fn encode_aac(seconds: f32) -> Option<(Vec<u8>, Vec<Sample>)> {
    init_thread().ok()?;
    let rate = 44_100u32;
    let out_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
    let t = enum_mft(MFT_CATEGORY_AUDIO_ENCODER, None, Some(out_info)).ok()??;
    // SAFETY: attribute calls on objects we own.
    unsafe {
        let out = media_type(MFMediaType_Audio, MFAudioFormat_AAC).ok()?;
        out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).ok()?;
        out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ok()?;
        out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok()?;
        out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000).ok()?;
        t.SetOutputType(0, &out, 0).ok()?;
        let inp = media_type(MFMediaType_Audio, MFAudioFormat_PCM).ok()?;
        inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).ok()?;
        inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ok()?;
        inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok()?;
        inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).ok()?;
        inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * 4).ok()?;
        t.SetInputType(0, &inp, 0).ok()?;
        // The AudioSpecificConfig is the output type's user data after HEAACWAVEINFO's 12 bytes.
        let cur = t.GetOutputCurrentType(0).ok()?;
        let mut ud = [0u8; 64];
        let mut len = 0u32;
        cur.GetBlob(&MF_MT_USER_DATA, &mut ud, Some(&mut len)).ok()?;
        let asc = ud[12..len as usize].to_vec();
        let mut m = Mft::start(t).ok()?;
        let total = (rate as f32 * seconds) as usize;
        let mut pcm = Vec::with_capacity(total * 4);
        for i in 0..total {
            let v = ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 12_000.0) as i16;
            pcm.extend(v.to_le_bytes());
            pcm.extend(v.to_le_bytes());
        }
        let mut frames = Vec::new();
        let take = |m: &mut Mft, frames: &mut Vec<Vec<u8>>| loop {
            match m.output().ok()? {
                Out::Sample(s) => frames.push(bytes_of(&s).ok()?),
                Out::NeedInput => return Some(()),
                Out::Changed => {
                    m.stream_info().ok()?;
                }
            }
        };
        for (i, chunk) in pcm.chunks(4096 * 4).enumerate() {
            let s = sample_from(chunk, i as i64 * 4096 * 1_000_000 / rate as i64, 0, true).ok()?;
            while !m.input(&s).ok()? {
                take(&mut m, &mut frames)?;
            }
            take(&mut m, &mut frames)?;
        }
        m.drain_message();
        take(&mut m, &mut frames)?;
        let samples = frames
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let t = i as i64 * 1024 * 1_000_000 / rate as i64;
                Sample { track: 2, dts: t, pts: t, duration: 23_219, key: true, data: Arc::from(f), config: 0 }
            })
            .collect();
        Some((asc, samples))
    }
}

#[test]
fn decodes_aac_from_the_os_encoder() {
    let Some((asc, samples)) = encode_aac(1.0) else {
        eprintln!("no AAC encoder on this machine: skipped");
        return;
    };
    assert_eq!(crate::mp4::aac_rate_channels(&asc), Some((44_100, 2)));
    let cfg = CodecConfig { kind: CodecKind::Aac, config: asc };
    let mut d = AudioDecoder::new(&cfg, &track(TrackKind::Audio, cfg.clone())).unwrap();
    let mut chunks = Vec::new();
    for s in &samples {
        chunks.extend(d.push(s).unwrap());
    }
    chunks.extend(d.drain().unwrap());
    let total: usize = chunks.iter().map(|c| c.samples.len()).sum();
    assert_eq!((chunks[0].rate, chunks[0].channels), (44_100, 2));
    // About one second of stereo (the encoder pads the ends).
    assert!((80_000..100_000).contains(&total), "{total} samples");
    let rms = (chunks.iter().flat_map(|c| c.samples.iter()).map(|s| s * s).sum::<f32>() / total as f32).sqrt();
    assert!(rms > 0.15 && rms < 0.4, "rms {rms}");
    assert!(chunks.windows(2).all(|w| w[0].pts < w[1].pts));
}

/// Two seconds and a half or so of VP9 from the Store package's encoder.
pub(crate) fn encode_vp9(count: u32) -> Option<Vec<Sample>> {
    init_thread().ok()?;
    let to = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_VP90 };
    let t = enum_mft(MFT_CATEGORY_VIDEO_ENCODER, None, Some(to)).ok()??;
    // SAFETY: attribute calls on objects we own.
    unsafe {
        let out = media_type(MFMediaType_Video, MFVideoFormat_VP90).ok()?;
        out.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64).ok()?;
        out.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1).ok()?;
        out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).ok()?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 800_000).ok()?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
        t.SetOutputType(0, &out, 0).ok()?;
        let inp = media_type(MFMediaType_Video, MFVideoFormat_NV12).ok()?;
        inp.SetUINT64(&MF_MT_FRAME_SIZE, ((W as u64) << 32) | H as u64).ok()?;
        inp.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1).ok()?;
        inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).ok()?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ok()?;
        t.SetInputType(0, &inp, 0).ok()?;
    }
    let mut m = Mft::start(t).ok()?;
    let mut out = Vec::new();
    let take = |m: &mut Mft, out: &mut Vec<Vec<u8>>| loop {
        match m.output().ok()? {
            Out::Sample(s) => out.push(bytes_of(&s).ok()?),
            Out::NeedInput => return Some(()),
            Out::Changed => m.stream_info().ok()?,
        }
    };
    for i in 0..count {
        let s = sample_from(&picture(i), i as i64 * 33_333, 33_333, false).ok()?;
        while !m.input(&s).ok()? {
            take(&mut m, &mut out)?;
        }
        take(&mut m, &mut out)?;
    }
    m.drain_message();
    take(&mut m, &mut out)?;
    Some(
        out.into_iter()
            .enumerate()
            .map(|(i, f)| {
                // `frame_type` of the uncompressed header (profile 0, a frame that is there).
                let key = f[0] >> 6 == 2 && f[0] & 0b1100 == 0;
                let t = i as i64 * 33_333;
                Sample { track: 1, dts: t, pts: t, duration: 33_333, key, data: Arc::from(f), config: 0 }
            })
            .collect(),
    )
}

/// Silence in Opus packets of 20 ms, and their `OpusHead`: Windows has no Opus encoder.
pub(crate) fn opus_silence(count: usize) -> (Vec<u8>, Vec<Sample>) {
    let head = b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0".to_vec();
    let packets = (0..count as i64).map(|i| {
        let (t, data) = (i * 20_000, Arc::from([0xf8, 0xff, 0xfe]));
        Sample { track: 2, dts: t, pts: t, duration: 20_000, key: true, data, config: 0 }
    });
    (head, packets.collect())
}

#[test]
fn decodes_vp9_from_the_os_encoder() {
    let Some(samples) = encode_vp9(30) else {
        eprintln!("no VP9 encoder on this machine: skipped");
        return;
    };
    let cfg = CodecConfig { kind: CodecKind::Vp9, config: Vec::new() };
    // As it is found outside the sandbox, and as inside.
    for t in [find(CodecKind::Vp9).unwrap().unwrap(), from_store(CodecKind::Vp9).unwrap()] {
        let mut d = VideoDecoder::with(t, &cfg, &track(TrackKind::Video, cfg.clone())).unwrap();
        for round in 0..2 {
            let mut frames = Vec::new();
            for s in &samples {
                frames.extend(d.push(s).unwrap());
            }
            frames.extend(d.drain().unwrap());
            assert_eq!(frames.len(), 30, "round {round}");
            let f = &frames[5];
            assert_eq!((f.width, f.height, f.nv12.len()), (W, H, (W * H * 3 / 2) as usize));
            let y = |x: u32| f.nv12[(100 * W + x) as usize];
            assert!(y(5 * 16 + 8) > 200 && y(2) < 50, "{} {}", y(88), y(2));
            d.flush();
        }
    }
}

#[test]
fn decodes_opus() {
    let (head, packets) = opus_silence(50);
    // WebM's header, and the same as MP4 writes it.
    let dops = [0u8, 2, 0, 0, 0, 0, 0xbb, 0x80, 0, 0, 0];
    assert_eq!(opus_head(&dops).unwrap(), head);
    assert!(opus_head(b"OpusHead\x01").is_none() && opus_head(&dops[..10]).is_none());
    let cfg = CodecConfig { kind: CodecKind::Opus, config: head };
    let mut d = AudioDecoder::new(&cfg, &track(TrackKind::Audio, cfg.clone())).unwrap();
    let mut chunks = Vec::new();
    for s in &packets {
        chunks.extend(d.push(s).unwrap());
    }
    chunks.extend(d.drain().unwrap());
    assert!(chunks.iter().all(|c| (c.rate, c.channels) == (48_000, 2)));
    let all: Vec<f32> = chunks.iter().flat_map(|c| c.samples.iter().copied()).collect();
    let seconds = all.len() as f32 / 2.0 / 48_000.0;
    assert!((0.95..1.05).contains(&seconds), "{seconds}");
    assert!(all.iter().all(|v| v.abs() < 0.001));
}

#[test]
fn vorbis_headers_are_unlaced_for_the_decoder() {
    let packed = [&[2u8, 3, 255, 1][..], b"abc", &[7; 256], b"setup"].concat();
    let ud = vorbis_format(&packed, 44_100, 2).unwrap();
    let words: Vec<u32> = ud[..24].chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    assert_eq!(words, [2, 44_100, 0, 3, 256, 5]);
    assert_eq!(&ud[24..27], b"abc");
    for bad in [&b""[..], &[1, 1, 1, 1], &[2, 255, 255], &[2, 9, 9, 1, 2, 3], &[2, 1, 1, 5, 5]] {
        assert!(vorbis_format(bad, 44_100, 2).is_none(), "{bad:?}");
    }
}

#[test]
fn store_decoders_are_made_without_being_listed() {
    // What the sandboxed renderer does; the same codecs must be there both ways.
    for c in [CodecKind::Vp8, CodecKind::Vp9, CodecKind::Av1, CodecKind::Vorbis] {
        assert_eq!(from_store(c).is_some(), find(c).unwrap().is_some(), "{c:?}");
    }
    assert!(package_folder("Oxide.NoSuchPackage_8wekyb3d8bbwe").is_none());
}
