//! What a downloaded file is called. A server or a page proposes the name, and may mean
//! harm with it: it must stay in the downloads folder, be a name Windows takes for a plain
//! file's, and show what kind of file it is.

use url::Url;

/// Longest name kept, in UTF-16 units: with a folder before it, it stays below the 260 that
/// many programs can handle.
const MAX_NAME: usize = 150;
/// Longest ending that counts as a file type.
const MAX_EXT: usize = 16;

/// The name in a `Content-Disposition` header (RFC 6266), and whether it asks to save.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Disposition {
    pub attachment: bool,
    pub name: Option<String>,
}

pub fn disposition(header: &[u8]) -> Disposition {
    // Servers send UTF-8 where only ASCII is allowed, or Latin-1.
    let text = match std::str::from_utf8(header) {
        Ok(s) => s.to_string(),
        Err(_) => header.iter().map(|&b| b as char).collect(),
    };
    let mut parts = split(&text).into_iter();
    let kind = parts.next().unwrap_or_default();
    // Any kind but `inline` is to be saved (RFC 6266 §4.2). `filename=x` alone is no kind.
    let kind = kind.trim();
    let attachment = !kind.is_empty() && !kind.eq_ignore_ascii_case("inline") && !kind.contains('=');
    let (mut plain, mut extended) = (None, None);
    for p in std::iter::once(kind.to_string()).filter(|k| k.contains('=')).chain(parts) {
        let Some((k, v)) = p.split_once('=') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "filename" if plain.is_none() => {
                let quoted = v.strip_prefix('"').map(|v| v.strip_suffix('"').unwrap_or(v));
                plain = Some(quoted.map_or_else(|| v.to_string(), unescape));
            }
            "filename*" if extended.is_none() => extended = extended_value(v),
            _ => {}
        }
    }
    // A plain name that is percent-encoded all the same, as some servers send it.
    let plain = plain.map(|n: String| percent_encoding::percent_decode_str(&n).decode_utf8().map_or(n.clone(), |d| d.into_owned()));
    Disposition { attachment, name: extended.or(plain).filter(|n| !n.trim().is_empty()) }
}

/// Splits at semicolons outside quotes.
fn split(s: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in s.chars() {
        match c {
            ';' if !quoted => {
                out.push(String::new());
                continue;
            }
            '"' if !escaped => quoted = !quoted,
            _ => {}
        }
        escaped = quoted && c == '\\' && !escaped;
        out.last_mut().expect("never empty").push(c);
    }
    out
}

/// Undoes `\"` and `\\`. Other backslashes stay: they are of a path, which is cut off later.
fn unescape(s: &str) -> String {
    s.replace("\\\"", "\"").replace("\\\\", "\\")
}

/// `UTF-8''na%C3%AFve.txt` (RFC 8187).
fn extended_value(v: &str) -> Option<String> {
    let v = v.trim_matches('"');
    let (charset, rest) = v.split_once('\'')?;
    let (_, value) = rest.split_once('\'')?;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(value).collect();
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else {
        charset.eq_ignore_ascii_case("iso-8859-1").then(|| bytes.iter().map(|&b| b as char).collect())
    }
}

/// The name an address gives a file.
pub fn from_url(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let last = url.path_segments()?.next_back().filter(|s| !s.is_empty())?;
    Some(percent_encoding::percent_decode_str(last).decode_utf8_lossy().into_owned())
}

/// Characters that hide or reorder others, so that `exe.pdf` could be shown for `fdp.exe`.
fn deceptive(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180e}'
        | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// Names that Windows takes for devices, whatever follows the first dot.
fn is_device(stem: &str) -> bool {
    let s = stem.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let numbered = |p: &str| {
        s.strip_prefix(p).is_some_and(|r| matches!(r, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    };
    matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") || numbered("COM") || numbered("LPT")
}

/// The file type a name ends in, in lower case.
pub fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_lowercase())
}

/// A name that is safe to give a file: `proposed` without what could make it another file
/// than it looks like. `mime` gives it a type if it has none.
pub fn safe(proposed: &str, mime: &str) -> String {
    // Of a path, only the last part.
    let last = proposed.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("");
    let mut name = String::with_capacity(last.len());
    for c in last.chars().filter(|&c| !deceptive(c)) {
        // Rows of spaces push the end of a name out of sight.
        if c.is_whitespace() || c.is_control() {
            if !name.is_empty() && !name.ends_with(' ') {
                name.push(' ');
            }
        } else if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            name.push('_');
        } else {
            name.push(c);
        }
    }
    // Windows drops dots and spaces at the end by itself, which would change the type; at
    // the start they hide a file elsewhere.
    let mut name = tame(&name, mime);
    // Cutting a name can bring to its end what was harmless in its middle.
    loop {
        let short = shorten(&name, MAX_NAME);
        name = tame(&short, mime);
        if name == short {
            return name;
        }
    }
}

/// `name` without an end, or a whole, that means something to Windows.
fn tame(name: &str, mime: &str) -> String {
    let mut name = name.trim_matches(['.', ' ']).to_string();
    if name.is_empty() {
        name = "download".into();
    }
    match extension(&name) {
        // Explorer reads these as it shows a folder, and can be made to ask a server for
        // their icons, or to show another type than they are.
        Some(e)
            if matches!(
                e.as_str(),
                "lnk" | "url" | "scf" | "local" | "library-ms" | "search-ms" | "searchconnector-ms" | "desklink" | "mapimail" | "website"
            ) || e.starts_with('{') =>
        {
            name.push_str(".download");
        }
        Some(_) => {}
        None => {
            if let Some(e) = extension_for(mime) {
                name.push('.');
                name.push_str(e);
            }
        }
    }
    if is_device(&name) || name.eq_ignore_ascii_case("desktop.ini") || name.eq_ignore_ascii_case("autorun.inf") {
        name.insert(0, '_');
    }
    name
}

/// Cuts a name's middle part so that it has at most `max` UTF-16 units and keeps its type.
fn shorten(name: &str, max: usize) -> String {
    let len = |s: &str| s.encode_utf16().count();
    if len(name) <= max {
        return name.to_string();
    }
    let ext = match name.rsplit_once('.') {
        Some((_, e)) if len(e) <= MAX_EXT => format!(".{e}"),
        // Its real end stays in sight all the same.
        _ => String::new(),
    };
    let stem = &name[..name.len() - ext.len()];
    let room = max - len(&ext);
    let mut used = 0;
    let cut: String = stem
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= room
        })
        .collect();
    format!("{}{ext}", cut.trim_end_matches(['.', ' ']))
}

/// The name to try when there are `n - 1` files of that name: `a (2).txt`.
pub fn numbered(name: &str, n: u32) -> String {
    // `.tar.gz` and the like stay together.
    let at = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    let at = name[..at].rfind('.').filter(|&i| i > 0 && name[i..at].eq_ignore_ascii_case(".tar")).unwrap_or(at);
    format!("{} ({n}){}", &name[..at], &name[at..])
}

/// The usual ending for a type.
fn extension_for(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match m.as_str() {
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "application/epub+zip" => "epub",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/x-tar" => "tar",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/x-msdownload" | "application/vnd.microsoft.portable-executable" => "exe",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/css" => "css",
        "text/csv" => "csv",
        "text/calendar" => "ics",
        "text/javascript" | "application/javascript" => "js",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        _ => return None,
    })
}

/// Whether opening a file of this name can run what is in it: programs, scripts,
/// installers, shortcuts, and containers that Windows opens like a folder but whose
/// content loses the mark of the web. Unknown types aren't programs: Windows asks what to
/// open them with.
pub fn is_program(name: &str) -> bool {
    let Some(e) = extension(name) else { return false };
    matches!(
        e.trim_end_matches([' ', '.']),
        "ade"
            | "adp"
            | "ahk"
            | "app"
            | "appcontent-ms"
            | "appinstaller"
            | "application"
            | "appref-ms"
            | "appx"
            | "appxbundle"
            | "appxmanifest"
            | "asp"
            | "aspx"
            | "bas"
            | "bat"
            | "bgi"
            | "cab"
            | "cer"
            | "chm"
            | "cmd"
            | "cnt"
            | "com"
            | "cpl"
            | "crt"
            | "crx"
            | "csh"
            | "der"
            | "desktop"
            | "diagcab"
            | "dll"
            | "docm"
            | "dotm"
            | "drv"
            | "exe"
            | "fon"
            | "fxp"
            | "gadget"
            | "grp"
            | "hlp"
            | "hpj"
            | "hta"
            | "htt"
            | "img"
            | "inf"
            | "ins"
            | "inx"
            | "iso"
            | "isp"
            | "isu"
            | "jar"
            | "jnlp"
            | "job"
            | "js"
            | "jse"
            | "ksh"
            | "library-ms"
            | "lnk"
            | "local"
            | "mad"
            | "maf"
            | "mag"
            | "mam"
            | "manifest"
            | "maq"
            | "mar"
            | "mas"
            | "mat"
            | "mau"
            | "mav"
            | "maw"
            | "mcf"
            | "mda"
            | "mdb"
            | "mde"
            | "mdt"
            | "mdw"
            | "mdz"
            | "msc"
            | "msh"
            | "msh1"
            | "msh1xml"
            | "msh2"
            | "msh2xml"
            | "mshxml"
            | "msi"
            | "msix"
            | "msixbundle"
            | "msp"
            | "mst"
            | "msu"
            | "ocx"
            | "ops"
            | "osd"
            | "paf"
            | "partial"
            | "pcd"
            | "pif"
            | "pl"
            | "plg"
            | "potm"
            | "ppa"
            | "ppam"
            | "ppkg"
            | "ppsm"
            | "pptm"
            | "prf"
            | "prg"
            | "printerexport"
            | "ps1"
            | "ps1xml"
            | "ps2"
            | "ps2xml"
            | "psc1"
            | "psc2"
            | "psd1"
            | "psdm1"
            | "psm1"
            | "pst"
            | "py"
            | "pyc"
            | "pyo"
            | "pyw"
            | "pyz"
            | "pyzw"
            | "rb"
            | "rdp"
            | "reg"
            | "rgs"
            | "scf"
            | "scr"
            | "sct"
            | "search-ms"
            | "searchconnector-ms"
            | "settingcontent-ms"
            | "sh"
            | "shb"
            | "shs"
            | "sldm"
            | "slk"
            | "sys"
            | "theme"
            | "themepack"
            | "udl"
            | "url"
            | "vb"
            | "vbe"
            | "vbp"
            | "vbs"
            | "vbscript"
            | "vhd"
            | "vhdx"
            | "vsmacros"
            | "vsto"
            | "vsw"
            | "vxd"
            | "webpnp"
            | "website"
            | "wll"
            | "ws"
            | "wsb"
            | "wsc"
            | "wsf"
            | "wsh"
            | "xbap"
            | "xla"
            | "xlam"
            | "xll"
            | "xlm"
            | "xlsm"
            | "xltm"
            | "xnk"
            | "xrm-ms"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is cut off a long name must not uncover another type.
    #[test]
    fn cutting_uncovers_nothing() {
        let tail = "b".repeat(17);
        for (stem, end) in
            [("a".repeat(146), ".lnk"), ("a".repeat(146), ".url"), ("a".repeat(111), ".{ED7BA470-8E54-465E-825C-99712043E01C}")]
        {
            for cut in 0..60 {
                let name = safe(&format!("{}{end}.{tail}", &stem[cut..]), "");
                let e = extension(&name).unwrap_or_default();
                assert!(!matches!(e.as_str(), "lnk" | "url") && !e.starts_with('{'), "{name}");
                assert!(name.encode_utf16().count() <= MAX_NAME);
            }
        }
        for special in ["desktop.ini", "autorun.inf", "con"] {
            for dots in 120..150 {
                let name = safe(&format!("{special}{}{tail}", ".".repeat(dots)), "").to_lowercase();
                assert!(name != special && !is_device(&name), "{name}");
            }
        }
    }

    #[test]
    fn headers_name_files() {
        let d = |h: &str| disposition(h.as_bytes());
        let is = |attachment, name: &str| Disposition { attachment, name: (!name.is_empty()).then(|| name.to_string()) };
        assert_eq!(d("attachment"), is(true, ""));
        assert_eq!(d("inline"), is(false, ""));
        assert_eq!(d(""), is(false, ""));
        assert_eq!(d("ATTACHMENT; FileName=\"a b.txt\""), is(true, "a b.txt"));
        assert_eq!(d("attachment; filename=plain.txt; size=3"), is(true, "plain.txt"));
        assert_eq!(d(r#"attachment; filename="a;\"b\".txt""#), is(true, "a;\"b\".txt"));
        assert_eq!(d("attachment; filename=\"x.txt\"; filename*=UTF-8''na%C3%AFve%20.pdf"), is(true, "naïve .pdf"));
        assert_eq!(d("attachment; filename*=UTF-8''%ff.pdf; filename=ok.pdf"), is(true, "ok.pdf"), "bad UTF-8 doesn't count");
        assert_eq!(d("attachment; filename=na%20me.pdf"), is(true, "na me.pdf"));
        assert_eq!(d("filename=x.pdf"), is(false, "x.pdf"));
        assert_eq!(d("foo; filename=x.pdf"), is(true, "x.pdf"));
        assert_eq!(d("attachment; filename=\"unclosed"), is(true, "unclosed"));
        assert_eq!(disposition(b"attachment; filename=\"caf\xe9.txt\""), is(true, "café.txt"));
        for junk in ["; ; ;", "=;=", "attachment; filename", "attachment; filename*=x", "\"", "\\", "attachment; filename=\"\\"] {
            d(junk);
        }
    }

    #[test]
    fn hostile_names_become_plain_ones() {
        for (from, to) in [
            ("report.pdf", "report.pdf"),
            ("../../../Windows/System32/evil.dll", "evil.dll"),
            ("..\\..\\Startup\\run.bat", "run.bat"),
            ("C:\\Users\\x\\a.txt", "a.txt"),
            ("C:a.txt", "C_a.txt"),
            ("a.txt:Zone.Identifier", "a.txt_Zone.Identifier"),
            ("a.txt::$DATA", "a.txt__$DATA"),
            ("..", "download"),
            ("", "download"),
            ("...", "download"),
            ("/", "download"),
            (".htaccess", "htaccess"),
            ("evil.exe. . .", "evil.exe"),
            ("evil.exe ", "evil.exe"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("Aux .tar.gz", "_Aux .tar.gz"),
            ("lpt1.pdf", "_lpt1.pdf"),
            ("COM¹.log", "_COM¹.log"),
            ("com10.log", "com10.log"),
            ("console.log", "console.log"),
            ("invoice.pdf                                          .exe", "invoice.pdf .exe"),
            ("inv\u{202e}fdp.exe", "invfdp.exe"),
            ("a\u{200b}.exe\u{200b}", "a.exe"),
            ("a\r\nb\0.txt", "a b .txt"),
            ("link.lnk", "link.lnk.download"),
            ("Desktop.INI", "_Desktop.INI"),
            ("x.{ED7BA470-8E54-465E-825C-99712043E01C}", "x.{ED7BA470-8E54-465E-825C-99712043E01C}.download"),
            ("what?<>|*.txt", "what_____.txt"),
        ] {
            assert_eq!(safe(from, ""), to, "{from:?}");
        }
        assert_eq!(safe("file", "application/pdf; x=y"), "file.pdf");
        assert_eq!(safe("", "image/png"), "download.png");
        assert_eq!(safe("a.bin", "image/png"), "a.bin");
    }

    #[test]
    fn long_names_keep_their_type() {
        for unit in ["a", "é", "😀"] {
            let n = safe(&format!("{}.exe", unit.repeat(500)), "");
            assert!(n.encode_utf16().count() <= MAX_NAME && n.ends_with(".exe") && is_program(&n), "{n}");
        }
        let n = safe(&"x.".repeat(400), "");
        assert!(n.len() <= MAX_NAME && !n.ends_with('.'), "{n}");
        assert!(safe(&format!("{}.{}", "a".repeat(10), "b".repeat(400)), "").len() <= MAX_NAME);
        // Whatever comes in, what goes out is safe already.
        let mut seed = 7u32;
        for _ in 0..3000 {
            let s: String = (0..seed % 40)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    ['a', '.', ' ', '/', '\\', ':', '\u{202e}', 'N', 'U', 'L', '\0', 'é', '{', 'l', 'n', 'k'][(seed >> 16) as usize % 16]
                })
                .collect();
            seed = seed.wrapping_add(1);
            let n = safe(&s, "");
            assert!(
                !n.is_empty() && !n.contains(['/', '\\', ':', '\0', '\u{202e}']) && !n.ends_with(['.', ' ']) && !n.starts_with('.'),
                "{s:?}: {n:?}"
            );
            assert!(!is_device(&n), "{s:?}: {n:?}");
            assert_eq!(safe(&n, "").trim_end_matches(".download"), n.trim_end_matches(".download"));
        }
    }

    #[test]
    fn numbers_go_before_the_type() {
        assert_eq!(numbered("a.txt", 2), "a (2).txt");
        assert_eq!(numbered("a.tar.gz", 1), "a (1).tar.gz");
        assert_eq!(numbered("Makefile", 3), "Makefile (3)");
    }

    #[test]
    fn programs_are_known() {
        for n in ["a.exe", "A.EXE", "a.pdf.scr", "x.msi", "x.ps1", "x.iso", "x.docm", "x.jar"] {
            assert!(is_program(n), "{n}");
        }
        for n in ["a.pdf", "exe", "a.txt", "a.zip", "a.docx", "a.mp4"] {
            assert!(!is_program(n), "{n}");
        }
    }
}
