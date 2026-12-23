//! Decoders. On Windows they are Media Foundation transforms (the OS's own codecs; HANDOFF
//! §6f says why); elsewhere there are none yet, and capability probes say so.
//!
//! A decoder lives on one thread (Media Foundation objects aren't shared here): create it
//! on the thread that uses it.

use crate::mime::{Caps, CodecKind, Container};
use crate::mp4::{CodecConfig, Micros, Sample, Track};

/// A decoded picture: NV12 (a `width × height` luma plane, then interleaved half-resolution
/// chroma), `width` and `height` even.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VideoFrame {
    pub pts: Micros,
    pub duration: Micros,
    pub width: u32,
    pub height: u32,
    #[serde(with = "crate::bytes")]
    pub nv12: Vec<u8>,
}

/// Decoded audio: interleaved f32 samples.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioChunk {
    pub pts: Micros,
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What this machine decodes and this build demuxes.
pub fn probe() -> Caps {
    let mut caps = Caps { codecs: Vec::new(), containers: vec![Container::Mp4, Container::WebM] };
    #[cfg(windows)]
    {
        caps.codecs = mf::available();
    }
    // Only codecs the demuxers and decoder glue below handle.
    caps.codecs.retain(|c| !matches!(c, CodecKind::Hevc | CodecKind::Mp3 | CodecKind::Flac));
    caps
}

/// An `OpusHead` (RFC 7845), as WebM has it; MP4's `dOps` says the same with its numbers the
/// other way round and without the name.
#[cfg_attr(not(windows), allow(dead_code))]
fn opus_head(config: &[u8]) -> Option<Vec<u8>> {
    if config.starts_with(b"OpusHead") {
        return (config.len() >= 19).then(|| config.to_vec());
    }
    let [version, channels, skip0, skip1, r0, r1, r2, r3, gain0, gain1, ref mapping @ ..] = *config else { return None };
    if version != 0 || mapping.is_empty() {
        return None;
    }
    let mut out = b"OpusHead\x01".to_vec();
    out.extend([channels, skip1, skip0, r3, r2, r1, r0, gain1, gain0]);
    out.extend_from_slice(mapping);
    Some(out)
}

/// `VORBISFORMAT2` and the three header packets, from Matroska's laced ones.
#[cfg_attr(not(windows), allow(dead_code))]
fn vorbis_format(private: &[u8], rate: u32, channels: u16) -> Option<Vec<u8>> {
    let (&count, mut rest) = private.split_first()?;
    if count != 2 {
        return None;
    }
    let mut sizes = [0usize; 3];
    for size in &mut sizes[..2] {
        loop {
            let (&b, r) = rest.split_first()?;
            rest = r;
            *size += b as usize;
            if b < 255 {
                break;
            }
        }
    }
    sizes[2] = rest.len().checked_sub(sizes[0].checked_add(sizes[1])?)?;
    if sizes.contains(&0) || rest.len() > 1 << 20 {
        return None;
    }
    let mut out = Vec::with_capacity(24 + rest.len());
    for n in [channels as u32, rate, 0].into_iter().chain(sizes.map(|s| s as u32)) {
        out.extend(n.to_le_bytes());
    }
    out.extend_from_slice(rest);
    Some(out)
}

#[cfg(all(test, windows))]
pub(crate) use mf::tests as mf_tests;
#[cfg(windows)]
pub use mf::{AudioDecoder, VideoDecoder};

#[cfg(not(windows))]
pub struct VideoDecoder;
#[cfg(not(windows))]
pub struct AudioDecoder;

#[cfg(not(windows))]
impl VideoDecoder {
    pub fn new(_: &CodecConfig, _: &Track) -> Result<Self, DecodeError> {
        Err(DecodeError("no video decoders on this platform".into()))
    }
    pub fn push(&mut self, _: &Sample) -> Result<Vec<VideoFrame>, DecodeError> {
        Ok(Vec::new())
    }
    pub fn drain(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
        Ok(Vec::new())
    }
    pub fn flush(&mut self) {}
}

#[cfg(not(windows))]
impl AudioDecoder {
    pub fn new(_: &CodecConfig, _: &Track) -> Result<Self, DecodeError> {
        Err(DecodeError("no audio decoders on this platform".into()))
    }
    pub fn push(&mut self, _: &Sample) -> Result<Vec<AudioChunk>, DecodeError> {
        Ok(Vec::new())
    }
    pub fn drain(&mut self) -> Result<Vec<AudioChunk>, DecodeError> {
        Ok(Vec::new())
    }
    pub fn flush(&mut self) {}
}

#[cfg(windows)]
mod mf {
    use super::*;
    use crate::mp4::{avcc_parameter_sets, to_annex_b};
    use std::sync::OnceLock;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    use windows::Win32::System::WinRT::IActivationFactory;
    use windows::core::{GUID, HRESULT, HSTRING, Interface, PWSTR, s};

    fn err(what: &str, e: windows::core::Error) -> DecodeError {
        DecodeError(format!("{what}: {e}"))
    }

    /// COM and Media Foundation for this thread (idempotent per thread; MF is ref-counted).
    fn init_thread() -> Result<(), DecodeError> {
        thread_local! { static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
        if DONE.with(|d| d.get()) {
            return Ok(());
        }
        // SAFETY: plain initialisation calls; an "already initialised in another mode"
        // result from COM is fine for our use (we only create in-process objects).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| err("MFStartup", e))?;
        }
        DONE.with(|d| d.set(true));
        Ok(())
    }

    fn subtype(c: CodecKind) -> Option<(GUID, GUID, GUID)> {
        use CodecKind::*;
        let v = (MFT_CATEGORY_VIDEO_DECODER, MFMediaType_Video);
        let a = (MFT_CATEGORY_AUDIO_DECODER, MFMediaType_Audio);
        let ((cat, major), sub) = match c {
            H264 => (v, MFVideoFormat_H264),
            Hevc => (v, MFVideoFormat_HEVC),
            Vp8 => (v, MFVideoFormat_VP80),
            Vp9 => (v, MFVideoFormat_VP90),
            Av1 => (v, MFVideoFormat_AV1),
            Aac => (a, MFAudioFormat_AAC),
            Mp3 => (a, MFAudioFormat_MP3),
            Opus => (a, MFAudioFormat_Opus),
            Flac => (a, MFAudioFormat_FLAC),
            Vorbis => (a, MFAudioFormat_Vorbis),
        };
        Some((cat, major, sub))
    }

    /// A synchronous software decoder transform for `c`.
    fn find(c: CodecKind) -> Result<Option<IMFTransform>, DecodeError> {
        let Some((cat, major, sub)) = subtype(c) else { return Ok(None) };
        if let Some(t) = enum_mft(cat, Some(MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: sub }), None)? {
            return Ok(Some(t));
        }
        Ok(from_store(c))
    }

    /// A decoder that comes with Windows as a Microsoft Store package. `MFTEnumEx` doesn't
    /// list those in the renderer's sandbox, but Windows lets every AppContainer read and
    /// run their files, so the transform is made from its library, as Windows would do it.
    /// Only packages of Microsoft's own publisher id, which are where only Windows writes.
    fn from_store(c: CodecKind) -> Option<IMFTransform> {
        let (family, library, class) = match c {
            CodecKind::Vp8 | CodecKind::Vp9 => {
                ("Microsoft.VP9VideoExtensions_8wekyb3d8bbwe", "msvp9dec_store.dll", "WebmMfVp8DecLib.MSMfVp9Dec")
            }
            CodecKind::Av1 => ("Microsoft.AV1VideoExtension_8wekyb3d8bbwe", "av1decodermft_store.dll", "AV1DecMft"),
            CodecKind::Vorbis => ("Microsoft.WebMediaExtensions_8wekyb3d8bbwe", "FFmpegDecoder.dll", "FFmpegDecoder.FFmpegDecoderMFT"),
            _ => return None,
        };
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
        init_thread().ok()?;
        let path = std::path::Path::new(&package_folder(family)?).join(arch).join(library);
        type Factory = unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut std::ffi::c_void) -> HRESULT;
        // SAFETY: the library stays loaded, so the function and what it makes stay valid. The
        // entry point is WinRT's documented one: it takes a class name (an HSTRING, which is
        // one pointer and lives over the call) and gives a factory that we own.
        unsafe {
            let module = LoadLibraryExW(&HSTRING::from(path.as_path()), None, LOAD_WITH_ALTERED_SEARCH_PATH).ok()?;
            let entry = GetProcAddress(module, s!("DllGetActivationFactory"))?;
            let entry = std::mem::transmute::<unsafe extern "system" fn() -> isize, Factory>(entry);
            let class = HSTRING::from(class);
            let mut factory = std::ptr::null_mut();
            entry(std::mem::transmute_copy(&class), &mut factory).ok().ok()?;
            if factory.is_null() {
                return None;
            }
            IActivationFactory::from_raw(factory).ActivateInstance().ok()?.cast().ok()
        }
    }

    /// Where a package of this family is installed for the user.
    fn package_folder(family: &str) -> Option<std::ffi::OsString> {
        use std::os::windows::ffi::OsStringExt;
        let family = HSTRING::from(family);
        let (mut count, mut len) = (0, 0);
        // SAFETY: the first call asks for sizes; the second gets buffers of them, and its
        // names point into `text`, which outlives them.
        unsafe {
            let r = GetPackagesByPackageFamily(&family, &mut count, None, &mut len, None);
            if r != ERROR_INSUFFICIENT_BUFFER || count == 0 {
                return None;
            }
            let mut names = vec![PWSTR::null(); count as usize];
            let mut text = vec![0u16; len as usize];
            GetPackagesByPackageFamily(&family, &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(text.as_mut_ptr())))
                .ok()
                .ok()?;
            let name = names.first().filter(|n| !n.is_null())?;
            let mut size = 1024;
            let mut path = vec![0u16; size as usize];
            GetPackagePathByFullName(*name, &mut size, Some(PWSTR(path.as_mut_ptr()))).ok().ok()?;
            let end = path.iter().position(|&c| c == 0)?;
            Some(std::ffi::OsString::from_wide(&path[..end]))
        }
    }

    /// The first synchronous transform of `cat` taking `input` and producing `output`.
    fn enum_mft(
        cat: GUID,
        input: Option<MFT_REGISTER_TYPE_INFO>,
        output: Option<MFT_REGISTER_TYPE_INFO>,
    ) -> Result<Option<IMFTransform>, DecodeError> {
        init_thread()?;
        let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        // SAFETY: MFTEnumEx fills `acts` with `n` activation objects that we own and free.
        unsafe {
            MFTEnumEx(
                cat,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                input.as_ref().map(|i| i as *const _),
                output.as_ref().map(|o| o as *const _),
                &mut acts,
                &mut n,
            )
            .map_err(|e| err("MFTEnumEx", e))?;
            if acts.is_null() {
                return Ok(None);
            }
            let list = std::slice::from_raw_parts_mut(acts, n as usize);
            let mut found = None;
            for a in list.iter_mut() {
                if found.is_none()
                    && let Some(a) = a.as_ref()
                    && let Ok(t) = a.ActivateObject::<IMFTransform>()
                {
                    found = Some(t);
                }
                // Release each activation object before freeing the array.
                drop(a.take());
            }
            CoTaskMemFree(Some(acts as _));
            Ok(found)
        }
    }

    /// The codecs Media Foundation can decode here (probed once per process).
    pub fn available() -> Vec<CodecKind> {
        static CACHE: OnceLock<Vec<CodecKind>> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                use CodecKind::*;
                [H264, Vp8, Vp9, Av1, Aac, Opus, Vorbis].into_iter().filter(|&c| matches!(find(c), Ok(Some(_)))).collect()
            })
            .clone()
    }

    fn hns(us: Micros) -> i64 {
        us.saturating_mul(10)
    }

    fn sample_from(data: &[u8], pts: Micros, duration: Micros, key: bool) -> Result<IMFSample, DecodeError> {
        // SAFETY: the buffer is locked for exactly `data.len()` bytes, which it was created with.
        unsafe {
            let s = MFCreateSample().map_err(|e| err("MFCreateSample", e))?;
            let b = MFCreateMemoryBuffer(data.len().max(1) as u32).map_err(|e| err("MFCreateMemoryBuffer", e))?;
            let mut p = std::ptr::null_mut();
            b.Lock(&mut p, None, None).map_err(|e| err("Lock", e))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            b.Unlock().map_err(|e| err("Unlock", e))?;
            b.SetCurrentLength(data.len() as u32).map_err(|e| err("SetCurrentLength", e))?;
            s.AddBuffer(&b).map_err(|e| err("AddBuffer", e))?;
            s.SetSampleTime(hns(pts)).map_err(|e| err("SetSampleTime", e))?;
            s.SetSampleDuration(hns(duration)).map_err(|e| err("SetSampleDuration", e))?;
            if key {
                let _ = s.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            }
            Ok(s)
        }
    }

    /// The bytes of a sample's buffers.
    fn bytes_of(s: &IMFSample) -> Result<Vec<u8>, DecodeError> {
        // SAFETY: locked for its current length, copied, unlocked.
        unsafe {
            let b = s.ConvertToContiguousBuffer().map_err(|e| err("ConvertToContiguousBuffer", e))?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            b.Lock(&mut p, None, Some(&mut len)).map_err(|e| err("Lock", e))?;
            let v = std::slice::from_raw_parts(p, len as usize).to_vec();
            let _ = b.Unlock();
            Ok(v)
        }
    }

    /// One transform with its output loop; shared by both decoder kinds.
    struct Mft {
        t: IMFTransform,
        /// The transform allocates its own output samples.
        provides: bool,
        out_size: u32,
    }

    enum Out {
        Sample(IMFSample),
        NeedInput,
        Changed,
    }

    impl Mft {
        fn start(t: IMFTransform) -> Result<Mft, DecodeError> {
            let mut m = Mft { t, provides: false, out_size: 0 };
            m.stream_info()?;
            // SAFETY: plain messages on a configured transform.
            unsafe {
                let _ = m.t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = m.t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            }
            Ok(m)
        }

        fn stream_info(&mut self) -> Result<(), DecodeError> {
            // SAFETY: querying stream 0 of a transform with one output stream.
            let info = unsafe { self.t.GetOutputStreamInfo(0) }.map_err(|e| err("GetOutputStreamInfo", e))?;
            self.provides =
                info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            self.out_size = info.cbSize.max(1);
            Ok(())
        }

        fn input(&self, s: &IMFSample) -> Result<bool, DecodeError> {
            // SAFETY: stream 0, a valid sample.
            match unsafe { self.t.ProcessInput(0, s, 0) } {
                Ok(()) => Ok(true),
                // Output must be drained first.
                Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(false),
                Err(e) => Err(err("ProcessInput", e)),
            }
        }

        fn output(&mut self) -> Result<Out, DecodeError> {
            // SAFETY: one output buffer for stream 0; we own the sample we pass in, and the
            // ManuallyDrop fields are taken back out (or dropped) after the call.
            unsafe {
                let mine = if self.provides {
                    None
                } else {
                    let s = MFCreateSample().map_err(|e| err("MFCreateSample", e))?;
                    let b = MFCreateMemoryBuffer(self.out_size).map_err(|e| err("MFCreateMemoryBuffer", e))?;
                    s.AddBuffer(&b).map_err(|e| err("AddBuffer", e))?;
                    Some(s)
                };
                let mut buf = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(mine),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let r = self.t.ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut buf.pSample);
                drop(std::mem::ManuallyDrop::take(&mut buf.pEvents));
                match r {
                    Ok(()) => match sample {
                        Some(s) => Ok(Out::Sample(s)),
                        None => Ok(Out::NeedInput),
                    },
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Out::NeedInput),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Out::Changed),
                    Err(e) => Err(err("ProcessOutput", e)),
                }
            }
        }

        fn flush(&self) {
            // SAFETY: plain message.
            unsafe {
                let _ = self.t.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }

        fn drain_message(&self) {
            // SAFETY: plain message.
            unsafe {
                let _ = self.t.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            }
        }
    }

    fn media_type(major: GUID, sub: GUID) -> Result<IMFMediaType, DecodeError> {
        // SAFETY: a new attribute store.
        unsafe {
            let t = MFCreateMediaType().map_err(|e| err("MFCreateMediaType", e))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &major).map_err(|e| err("SetGUID", e))?;
            t.SetGUID(&MF_MT_SUBTYPE, &sub).map_err(|e| err("SetGUID", e))?;
            Ok(t)
        }
    }

    /// Picks the first available output type with `sub`.
    fn set_output(t: &IMFTransform, sub: GUID) -> Result<IMFMediaType, DecodeError> {
        for i in 0..64 {
            // SAFETY: enumerating output types of stream 0.
            let ty = match unsafe { t.GetOutputAvailableType(0, i) } {
                Ok(ty) => ty,
                Err(_) => break,
            };
            // SAFETY: reading an attribute of a media type.
            if unsafe { ty.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(sub) {
                // SAFETY: setting a type the transform offered.
                unsafe { t.SetOutputType(0, &ty, 0) }.map_err(|e| err("SetOutputType", e))?;
                return Ok(ty);
            }
        }
        Err(DecodeError("decoder offers no usable output format".into()))
    }

    pub struct VideoDecoder {
        mft: Mft,
        /// H.264: parameter sets to put before keyframes, and the NAL length size.
        params: Vec<Vec<u8>>,
        nal_len: usize,
        codec: CodecKind,
        /// Output geometry: allocated size, visible size and row pitch.
        alloc: (u32, u32),
        visible: (u32, u32),
        stride: u32,
    }

    impl VideoDecoder {
        pub fn new(cfg: &CodecConfig, track: &Track) -> Result<Self, DecodeError> {
            Self::with(find(cfg.kind)?.ok_or_else(|| DecodeError(format!("no {:?} decoder", cfg.kind)))?, cfg, track)
        }

        fn with(t: IMFTransform, cfg: &CodecConfig, track: &Track) -> Result<Self, DecodeError> {
            let (_, major, sub) = subtype(cfg.kind).ok_or_else(|| DecodeError("unsupported codec".into()))?;
            let (mut params, mut nal_len) = (Vec::new(), 4);
            if cfg.kind == CodecKind::H264 {
                (params, nal_len) = avcc_parameter_sets(&cfg.config).ok_or_else(|| DecodeError("bad avcC".into()))?;
            }
            let input = media_type(major, sub)?;
            // SAFETY: attribute writes on our own media type, then handing it to the transform.
            unsafe {
                // Output each picture as soon as it may be shown, instead of holding a full
                // reorder window back (the H.264 decoder keeps up to 16 frames otherwise).
                if let Ok(attrs) = t.GetAttributes() {
                    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                }
                if track.width > 0 && track.height > 0 {
                    let _ = input.SetUINT64(&MF_MT_FRAME_SIZE, ((track.width as u64) << 32) | track.height as u64);
                }
                let _ = input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                t.SetInputType(0, &input, 0).map_err(|e| err("SetInputType", e))?;
            }
            set_output(&t, MFVideoFormat_NV12)?;
            let mut d = VideoDecoder { mft: Mft::start(t)?, params, nal_len, codec: cfg.kind, alloc: (0, 0), visible: (0, 0), stride: 0 };
            d.read_geometry();
            Ok(d)
        }

        fn read_geometry(&mut self) {
            // SAFETY: reading attributes of the current output type.
            unsafe {
                let Ok(ty) = self.mft.t.GetOutputCurrentType(0) else { return };
                if let Ok(fs) = ty.GetUINT64(&MF_MT_FRAME_SIZE) {
                    self.alloc = ((fs >> 32) as u32, fs as u32);
                    self.visible = self.alloc;
                }
                let mut area = MFVideoArea::default();
                let mut size = 0u32;
                let buf = std::slice::from_raw_parts_mut(&mut area as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>());
                if ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, buf, Some(&mut size)).is_ok() && area.Area.cx > 0 && area.Area.cy > 0 {
                    self.visible = ((area.Area.cx as u32).min(self.alloc.0), (area.Area.cy as u32).min(self.alloc.1));
                }
                self.stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(0).unsigned_abs();
                if self.stride < self.alloc.0 {
                    self.stride = self.alloc.0;
                }
            }
        }

        pub fn push(&mut self, s: &Sample) -> Result<Vec<VideoFrame>, DecodeError> {
            let data = if self.codec == CodecKind::H264 {
                let params: &[Vec<u8>] = if s.key { &self.params } else { &[] };
                to_annex_b(&s.data, self.nal_len, params).ok_or_else(|| DecodeError("malformed H.264 sample".into()))?
            } else {
                s.data.to_vec()
            };
            let sample = sample_from(&data, s.pts, s.duration, s.key)?;
            let mut out = Vec::new();
            while !self.mft.input(&sample)? {
                self.collect(&mut out)?;
            }
            self.collect(&mut out)?;
            Ok(out)
        }

        pub fn drain(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
            self.mft.drain_message();
            let mut out = Vec::new();
            self.collect(&mut out)?;
            Ok(out)
        }

        pub fn flush(&mut self) {
            self.mft.flush();
        }

        fn collect(&mut self, out: &mut Vec<VideoFrame>) -> Result<(), DecodeError> {
            loop {
                match self.mft.output()? {
                    Out::NeedInput => return Ok(()),
                    Out::Changed => {
                        set_output(&self.mft.t, MFVideoFormat_NV12)?;
                        self.mft.stream_info()?;
                        self.read_geometry();
                    }
                    Out::Sample(s) => {
                        if let Some(f) = self.frame(&s)? {
                            out.push(f);
                        }
                    }
                }
            }
        }

        fn frame(&self, s: &IMFSample) -> Result<Option<VideoFrame>, DecodeError> {
            let (aw, ah) = self.alloc;
            let (vw, vh) = (self.visible.0 & !1, self.visible.1 & !1);
            if aw == 0 || ah == 0 || vw == 0 || vh == 0 {
                return Ok(None);
            }
            let raw = bytes_of(s)?;
            let pitch = self.stride as usize;
            // NV12 with the chroma plane after `ah` rows of luma (both at `pitch`).
            let need = pitch * ah as usize * 3 / 2;
            if raw.len() < need {
                return Err(DecodeError(format!("short NV12 frame: {} < {need}", raw.len())));
            }
            let (w, h) = (vw as usize, vh as usize);
            let mut nv12 = Vec::with_capacity(w * h * 3 / 2);
            for row in 0..h {
                nv12.extend_from_slice(&raw[row * pitch..row * pitch + w]);
            }
            let uv = pitch * ah as usize;
            for row in 0..h / 2 {
                nv12.extend_from_slice(&raw[uv + row * pitch..uv + row * pitch + w]);
            }
            // SAFETY: reading the sample's time attributes.
            let (pts, dur) = unsafe { (s.GetSampleTime().unwrap_or(0) / 10, s.GetSampleDuration().unwrap_or(0) / 10) };
            Ok(Some(VideoFrame { pts, duration: dur, width: vw, height: vh, nv12 }))
        }
    }

    pub struct AudioDecoder {
        mft: Mft,
        rate: u32,
        channels: u16,
        /// Where the next chunk starts when the decoder gives no timestamp.
        next_pts: Option<Micros>,
    }

    impl AudioDecoder {
        pub fn new(cfg: &CodecConfig, track: &Track) -> Result<Self, DecodeError> {
            let t = find(cfg.kind)?.ok_or_else(|| DecodeError(format!("no {:?} decoder", cfg.kind)))?;
            let (_, major, sub) = subtype(cfg.kind).ok_or_else(|| DecodeError("unsupported codec".into()))?;
            let input = media_type(major, sub)?;
            // Opus always decodes at 48 kHz, whatever was recorded.
            let rate = if cfg.kind == CodecKind::Opus { 48_000 } else { track.sample_rate.max(8000) };
            let channels = track.channels.clamp(1, 8);
            let user_data = match cfg.kind {
                // Raw AAC frames; the user data is HEAACWAVEINFO's tail (payload type 0,
                // profile 0xFE "unknown", then reserved fields) plus the AudioSpecificConfig.
                CodecKind::Aac => Some([&[0u8, 0, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0], &cfg.config[..]].concat()),
                CodecKind::Opus => Some(opus_head(&cfg.config).ok_or_else(|| DecodeError("bad Opus header".into()))?),
                CodecKind::Vorbis => {
                    Some(vorbis_format(&cfg.config, rate, channels).ok_or_else(|| DecodeError("bad Vorbis headers".into()))?)
                }
                _ => None,
            };
            // SAFETY: attribute writes on our own media type, then handing it to the transform.
            unsafe {
                let _ = input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate);
                let _ = input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32);
                if cfg.kind == CodecKind::Aac {
                    let _ = input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0);
                }
                if let Some(ud) = &user_data {
                    input.SetBlob(&MF_MT_USER_DATA, ud).map_err(|e| err("SetBlob", e))?;
                }
                t.SetInputType(0, &input, 0).map_err(|e| err("SetInputType", e))?;
            }
            set_output(&t, MFAudioFormat_Float)?;
            let mut d = AudioDecoder { mft: Mft::start(t)?, rate, channels, next_pts: None };
            d.read_format();
            Ok(d)
        }

        fn read_format(&mut self) {
            // SAFETY: reading attributes of the current output type.
            unsafe {
                if let Ok(ty) = self.mft.t.GetOutputCurrentType(0) {
                    if let Ok(r) = ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                        self.rate = r.max(1);
                    }
                    if let Ok(c) = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) {
                        self.channels = (c as u16).max(1);
                    }
                }
            }
        }

        pub fn push(&mut self, s: &Sample) -> Result<Vec<AudioChunk>, DecodeError> {
            if self.next_pts.is_none() {
                self.next_pts = Some(s.pts);
            }
            let sample = sample_from(&s.data, s.pts, s.duration, true)?;
            let mut out = Vec::new();
            while !self.mft.input(&sample)? {
                self.collect(&mut out)?;
            }
            self.collect(&mut out)?;
            Ok(out)
        }

        pub fn drain(&mut self) -> Result<Vec<AudioChunk>, DecodeError> {
            self.mft.drain_message();
            let mut out = Vec::new();
            self.collect(&mut out)?;
            Ok(out)
        }

        pub fn flush(&mut self) {
            self.mft.flush();
            self.next_pts = None;
        }

        fn collect(&mut self, out: &mut Vec<AudioChunk>) -> Result<(), DecodeError> {
            loop {
                match self.mft.output()? {
                    Out::NeedInput => return Ok(()),
                    Out::Changed => {
                        set_output(&self.mft.t, MFAudioFormat_Float)?;
                        self.mft.stream_info()?;
                        self.read_format();
                    }
                    Out::Sample(s) => {
                        let raw = bytes_of(&s)?;
                        let samples: Vec<f32> = raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                        if samples.is_empty() {
                            continue;
                        }
                        // SAFETY: reading the sample's time.
                        let pts = unsafe { s.GetSampleTime() }.ok().map(|t| t / 10).or(self.next_pts).unwrap_or(0);
                        let frames = samples.len() as i64 / self.channels as i64;
                        self.next_pts = Some(pts + frames * 1_000_000 / self.rate as i64);
                        out.push(AudioChunk { pts, rate: self.rate, channels: self.channels, samples });
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) mod tests;
}
