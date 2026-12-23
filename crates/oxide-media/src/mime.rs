//! MIME types with codec parameters (`video/mp4; codecs="avc1.4d401e"`), and the answer to
//! `canPlayType` / `MediaSource.isTypeSupported` for what this build can demux and the
//! machine can decode.

/// A codec Oxide can recognise in a `codecs` parameter or a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecKind {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    Aac,
    Mp3,
    Opus,
    Vorbis,
    Flac,
}

impl CodecKind {
    pub fn is_video(self) -> bool {
        matches!(self, CodecKind::H264 | CodecKind::Hevc | CodecKind::Vp8 | CodecKind::Vp9 | CodecKind::Av1)
    }
}

/// Containers the demuxers handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    WebM,
    Mp3,
}

/// What the machine can decode, probed once per process (see `decode::probe`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caps {
    pub codecs: Vec<CodecKind>,
    /// Containers this build can demux.
    pub containers: Vec<Container>,
}

impl Caps {
    pub fn can_decode(&self, c: CodecKind) -> bool {
        self.codecs.contains(&c)
    }

    pub fn can_demux(&self, c: Container) -> bool {
        self.containers.contains(&c)
    }
}

/// `canPlayType`'s three answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    No,
    Maybe,
    Probably,
}

impl Support {
    pub fn as_str(self) -> &'static str {
        match self {
            Support::No => "",
            Support::Maybe => "maybe",
            Support::Probably => "probably",
        }
    }
}

/// A parsed MIME type: lowercased essence plus parameters (names lowercased, values as given).
#[derive(Debug, Clone, PartialEq)]
pub struct ContentType {
    pub essence: String,
    pub params: Vec<(String, String)>,
}

impl ContentType {
    pub fn parse(s: &str) -> Option<ContentType> {
        let mut parts = split_params(s).into_iter();
        let essence = parts.next()?.trim().to_ascii_lowercase();
        let (ty, sub) = essence.split_once('/')?;
        if ty.is_empty() || sub.is_empty() || !essence.chars().all(|c| c.is_ascii_alphanumeric() || "/-+.".contains(c)) {
            return None;
        }
        let mut params = Vec::new();
        for p in parts {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            let (k, v) = p.split_once('=')?;
            let v = v.trim();
            let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v);
            params.push((k.trim().to_ascii_lowercase(), v.to_string()));
        }
        Some(ContentType { essence, params })
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// The `codecs` parameter's entries, trimmed (empty when absent).
    pub fn codecs(&self) -> Vec<&str> {
        self.param("codecs").map(|c| c.split(',').map(str::trim).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
    }

    pub fn container(&self) -> Option<Container> {
        match self.essence.as_str() {
            "video/mp4" | "audio/mp4" | "audio/x-m4a" | "audio/aac" | "video/quicktime" => Some(Container::Mp4),
            "video/webm" | "audio/webm" => Some(Container::WebM),
            "audio/mpeg" | "audio/mp3" => Some(Container::Mp3),
            _ => None,
        }
    }
}

/// Splits on `;` outside double quotes.
fn split_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// The codec a `codecs` entry names, if it's well formed (RFC 6381 and the codec specs'
/// own string formats).
pub fn codec_of(entry: &str) -> Option<CodecKind> {
    let lower = entry.to_ascii_lowercase();
    let (fourcc, rest) = match lower.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (lower.as_str(), None),
    };
    let hex = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_hexdigit());
    match fourcc {
        // avc1.PPCCLL: profile, constraint flags, level in hex.
        "avc1" | "avc3" => match rest {
            None => Some(CodecKind::H264),
            Some(r) if hex(r, 6) => Some(CodecKind::H264),
            _ => None,
        },
        "hev1" | "hvc1" => Some(CodecKind::Hevc),
        // mp4a.40.N (MPEG-4 audio object type N), mp4a.67/66/68 (MPEG-2 AAC), mp4a.69/6B (MP3).
        "mp4a" => {
            let r = rest?;
            let mut it = r.split('.');
            let oti = it.next()?;
            match oti {
                "40" => match it.next() {
                    // AAC-LC, HE-AAC, HE-AACv2 (and plain "mp4a.40").
                    None | Some("2" | "02" | "5" | "05" | "29") => Some(CodecKind::Aac),
                    Some("34") => Some(CodecKind::Mp3),
                    _ => None,
                },
                "66" | "67" | "68" => Some(CodecKind::Aac),
                "69" | "6b" => Some(CodecKind::Mp3),
                _ => None,
            }
        }
        "vp8" => Some(CodecKind::Vp8),
        "vp9" => Some(CodecKind::Vp9),
        // vp09.PP.LL.DD[...]: profile 0–3, a level, bit depth 8/10/12.
        "vp09" => {
            let f: Vec<&str> = rest?.split('.').collect();
            let num = |s: &str| s.len() == 2 && s.chars().all(|c| c.is_ascii_digit());
            if f.len() < 3 || !f.iter().all(|s| num(s)) {
                return None;
            }
            let profile: u8 = f[0].parse().ok()?;
            let depth: u8 = f[2].parse().ok()?;
            (profile <= 3 && matches!(depth, 8 | 10 | 12)).then_some(CodecKind::Vp9)
        }
        // av01.P.LLT.DD[...]
        "av01" => {
            let f: Vec<&str> = rest?.split('.').collect();
            if f.len() < 3 || f[0].len() != 1 || f[1].len() != 3 {
                return None;
            }
            let profile: u8 = f[0].parse().ok()?;
            let tier = f[1].as_bytes()[2];
            let depth: u8 = f[2].parse().ok()?;
            (profile <= 2 && (tier == b'm' || tier == b'h') && matches!(depth, 8 | 10 | 12)).then_some(CodecKind::Av1)
        }
        "opus" => rest.is_none().then_some(CodecKind::Opus),
        "vorbis" => rest.is_none().then_some(CodecKind::Vorbis),
        "flac" | "fLaC" => Some(CodecKind::Flac),
        "mp3" => Some(CodecKind::Mp3),
        _ => None,
    }
}

/// Codecs a container may carry.
fn fits(container: Container, c: CodecKind) -> bool {
    use CodecKind::*;
    match container {
        Container::Mp4 => matches!(c, H264 | Hevc | Vp9 | Av1 | Aac | Mp3 | Opus | Flac),
        Container::WebM => matches!(c, Vp8 | Vp9 | Av1 | Opus | Vorbis),
        Container::Mp3 => c == Mp3,
    }
}

/// `HTMLMediaElement.canPlayType(type)`.
pub fn can_play_type(ty: &str, caps: &Caps) -> Support {
    let Some(ct) = ContentType::parse(ty) else { return Support::No };
    answer(&ct, caps, false)
}

/// `MediaSource.isTypeSupported(type)`: MSE needs the codecs named. Like desktop Chrome, the
/// extra parameters players add (`width`, `framerate`, `eotf`, …) are ignored: YouTube
/// probes them with impossible values to learn whether they are checked, and its desktop
/// player is tuned for Chrome's answers.
pub fn is_type_supported(ty: &str, caps: &Caps) -> bool {
    let Some(ct) = ContentType::parse(ty) else { return false };
    // Byte-stream formats MSE supports: ISO BMFF and WebM (not plain MP3 files).
    if !matches!(ct.container(), Some(Container::Mp4 | Container::WebM)) {
        return false;
    }
    answer(&ct, caps, true) == Support::Probably
}

/// Pictures are taken with 8 bits and 4:2:0 colour: other profiles aren't played.
fn eight_bit(entry: &str) -> bool {
    let f: Vec<&str> = entry.split('.').collect();
    match f[0].to_ascii_lowercase().as_str() {
        "vp09" => f.get(1) == Some(&"00") && f.get(3) == Some(&"08"),
        "av01" => f.get(1) == Some(&"0") && f.get(3) == Some(&"08"),
        _ => true,
    }
}

fn answer(ct: &ContentType, caps: &Caps, mse: bool) -> Support {
    let Some(container) = ct.container() else { return Support::No };
    if !caps.can_demux(container) {
        return Support::No;
    }
    let codecs = ct.codecs();
    if codecs.is_empty() {
        // "video/mp4" alone: depends on what's inside.
        let any = caps.codecs.iter().any(|&c| fits(container, c));
        return if mse || !any { Support::No } else { Support::Maybe };
    }
    let audio_only = ct.essence.starts_with("audio/");
    for entry in codecs {
        let Some(c) = codec_of(entry) else { return Support::No };
        if !fits(container, c) || !caps.can_decode(c) || (audio_only && c.is_video()) || !eight_bit(entry) {
            return Support::No;
        }
    }
    Support::Probably
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> Caps {
        Caps { codecs: vec![CodecKind::H264, CodecKind::Aac, CodecKind::Mp3], containers: vec![Container::Mp4, Container::Mp3] }
    }

    #[test]
    fn parses_types_with_quoted_codecs() {
        let ct = ContentType::parse(r#"Video/MP4; codecs="avc1.4d401e, mp4a.40.2"; width=640"#).unwrap();
        assert_eq!(ct.essence, "video/mp4");
        assert_eq!(ct.codecs(), vec!["avc1.4d401e", "mp4a.40.2"]);
        assert_eq!(ct.param("width"), Some("640"));
        assert!(ContentType::parse("nonsense").is_none());
        assert!(ContentType::parse("video/mp4; codecs").is_none());
    }

    #[test]
    fn recognises_codec_strings() {
        assert_eq!(codec_of("avc1.4D400C"), Some(CodecKind::H264));
        assert_eq!(codec_of("avc1.42001E"), Some(CodecKind::H264));
        assert_eq!(codec_of("avc1.zz"), None);
        assert_eq!(codec_of("mp4a.40.2"), Some(CodecKind::Aac));
        assert_eq!(codec_of("mp4a.40.99"), None);
        assert_eq!(codec_of("vp09.02.51.10.01.09.16.09.00"), Some(CodecKind::Vp9));
        assert_eq!(codec_of("vp09.09.51.10"), None);
        assert_eq!(codec_of("av01.0.05M.08"), Some(CodecKind::Av1));
        assert_eq!(codec_of("av01.0.00M.08.0.110.05.01.06.0"), Some(CodecKind::Av1));
        assert_eq!(codec_of("opus"), Some(CodecKind::Opus));
    }

    #[test]
    fn can_play_type_answers_for_caps() {
        let c = caps();
        assert_eq!(can_play_type(r#"video/mp4; codecs="avc1.42E01E, mp4a.40.2""#, &c), Support::Probably);
        assert_eq!(can_play_type("video/mp4", &c), Support::Maybe);
        assert_eq!(can_play_type("audio/mpeg", &c), Support::Maybe);
        assert_eq!(can_play_type(r#"video/webm; codecs="vp9""#, &c), Support::No);
        assert_eq!(can_play_type(r#"audio/mp4; codecs="avc1.42E01E""#, &c), Support::No);
        assert_eq!(can_play_type("application/x-mpegurl", &c), Support::No);
        assert_eq!(can_play_type(r#"video/mp4; codecs="vp09.00.10.08""#, &c), Support::No);
    }

    #[test]
    fn webm_is_answered_by_what_decodes() {
        let c = Caps { codecs: vec![CodecKind::Vp9, CodecKind::Opus], containers: vec![Container::Mp4, Container::WebM] };
        assert_eq!(can_play_type("video/webm", &c), Support::Maybe);
        for ty in [r#"video/webm; codecs="vp9, opus""#, r#"audio/webm; codecs="opus""#, r#"video/mp4; codecs="vp09.00.51.08""#] {
            assert!(is_type_supported(ty, &c), "{ty}");
        }
        // No decoder here; pictures of 10 bits; the wrong container.
        for ty in [r#"video/webm; codecs="vp8""#, r#"video/webm; codecs="vp09.02.51.10""#, r#"video/webm; codecs="avc1.4d401e""#] {
            assert!(!is_type_supported(ty, &c), "{ty}");
        }
    }

    #[test]
    fn is_type_supported_checks_youtube_probes() {
        let c = caps();
        let yes = |t: &str| assert!(is_type_supported(t, &c), "{t}");
        let no = |t: &str| assert!(!is_type_supported(t, &c), "{t}");
        yes(r#"video/mp4; codecs="avc1.4d401e"; width=640"#);
        // Ignored like in Chrome, impossible values included.
        yes(r#"video/mp4; codecs="avc1.4d401e"; width=99999"#);
        yes(r#"video/mp4; codecs="avc1.4d401e"; eotf=catavision"#);
        yes(r#"audio/mp4; codecs="mp4a.40.2"; channels=2"#);
        no(r#"video/webm; codecs="vp9"; width=640"#);
        no(r#"video/mp4; codecs="av01.0.05M.08""#);
        no("video/mp4");
        no(r#"audio/webm; codecs="opus""#);
        no("audio/mpeg");
    }
}
