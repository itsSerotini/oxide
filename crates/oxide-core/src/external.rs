//! Addresses that another program opens (`mailto:`, `tel:`, …). Such a program is only started
//! after the user says so, every time; the address is given to Windows as one, never put into
//! a command line.

use url::Url;

/// The longest address given to another program.
const MAX: usize = 2048;

/// What no program is ever started for, whatever is registered: what Oxide opens or fetches
/// itself, and schemes that have been used to attack Windows.
const NEVER: [&str; 29] = [
    "http",
    "https",
    "ws",
    "wss",
    "ftp",
    "file",
    "javascript",
    "vbscript",
    "data",
    "blob",
    "about",
    "view-source",
    "oxide",
    "res",
    "shell",
    "hcp",
    "mk",
    "its",
    "jar",
    "ldap",
    "afp",
    "nntp",
    "disk",
    "disks",
    "search",
    "search-ms",
    "vnd.ms.radio",
    "iehistory",
    "ierss",
];
/// And every scheme that begins with one of these.
const NEVER_BEGINS: [&str; 4] = ["ms-", "microsoft", "windows", "ie."];

/// `url` as it is given to another program, if it may be.
pub fn external(url: &str) -> Option<String> {
    if url.len() > MAX || url.chars().any(char::is_control) {
        return None;
    }
    let u = Url::parse(url).ok()?;
    let scheme = u.scheme();
    // (A scheme of one letter is a drive.)
    if scheme.len() < 2 || NEVER.contains(&scheme) || NEVER_BEGINS.iter().any(|b| scheme.starts_with(b)) {
        return None;
    }
    let mut out = String::with_capacity(u.as_str().len());
    for c in u.as_str().chars() {
        match c {
            ' ' | '"' | '<' | '>' | '\\' | '`' => out.push_str(&format!("%{:02X}", c as u8)),
            c => out.push(c),
        }
    }
    (out.len() <= MAX).then_some(out)
}

/// The address another program opens, if that is what was typed. Much of what is typed looks
/// like it has a scheme (`localhost:3000`, `define: word`): only `mailto:`, `tel:`, and one
/// with `://` that a program is registered for, count.
pub fn typed(input: &str) -> Option<String> {
    let url = external(input.trim())?;
    let (scheme, rest) = url.split_once(':')?;
    (matches!(scheme, "mailto" | "tel") || rest.starts_with("//") && program(scheme).is_some()).then_some(url)
}

/// The name of the program that opens addresses of `scheme`, if one does.
#[cfg(windows)]
pub fn program(scheme: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
    let scheme: Vec<u16> = scheme.encode_utf16().chain([0]).collect();
    let mut name = [0u16; 260];
    let mut len = name.len() as u32;
    // SAFETY: a string that ends in 0, and a buffer of `len` characters.
    let result = unsafe {
        AssocQueryStringW(ASSOCF_IS_PROTOCOL, ASSOCSTR_FRIENDLYAPPNAME, scheme.as_ptr(), std::ptr::null(), name.as_mut_ptr(), &mut len)
    };
    let name = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
    (result >= 0 && !name.is_empty()).then_some(name)
}

#[cfg(not(windows))]
pub fn program(_scheme: &str) -> Option<String> {
    None
}

/// Has Windows open `url` (one that [`external`] gave). A captured window (tests) starts
/// nothing: the address is written beside its picture.
pub fn open(url: &str) {
    if let Some(picture) = std::env::var_os("OXIDE_CAPTURE") {
        let mut file = std::path::PathBuf::from(picture);
        file.set_extension("opened");
        if let Err(e) = std::fs::write(&file, url) {
            tracing::warn!("the address for another program wasn't written: {e}");
        }
        return;
    }
    start(url);
}

#[cfg(windows)]
fn start(url: &str) {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    // On a thread of its own: it may show questions and wait for them.
    let _ = std::thread::Builder::new().name("oxide-open-link".into()).spawn(move || {
        let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
        // SAFETY: strings that end in 0; COM is left as it was entered.
        unsafe {
            let com = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
            let r = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), url.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
            if r as usize <= 32 {
                tracing::warn!(code = r as usize, "a link couldn't be opened");
            }
            if com {
                CoUninitialize();
            }
        }
    });
}

#[cfg(not(windows))]
fn start(_url: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_another_program_may_open() {
        assert_eq!(external("mailto:a@b.com").as_deref(), Some("mailto:a@b.com"));
        assert_eq!(external("MAILTO:a@b.com?subject=a b\"<>`").as_deref(), Some("mailto:a@b.com?subject=a%20b%22%3C%3E%60"));
        assert_eq!(external("tel:+55-11-5555").as_deref(), Some("tel:+55-11-5555"));
        for never in NEVER {
            assert_eq!(external(&format!("{never}:x")), None, "{never}");
        }
        for url in ["ms-settings:x", "MS-MSDT:x", "microsoft-edge:x", "windowsdefender:x", "ie.http:x", "c:\\a.exe", "/a", "a b", ""] {
            assert_eq!(external(url), None, "{url}");
        }
        assert_eq!(external(&format!("mailto:{}", "a".repeat(MAX))), None);
        assert_eq!(external("mailto:a\n@b.com"), None);
    }

    #[test]
    fn what_is_typed_is_seldom_for_another_program() {
        assert_eq!(typed(" mailto:a@b.com ").as_deref(), Some("mailto:a@b.com"));
        assert_eq!(typed("tel:123").as_deref(), Some("tel:123"));
        for no in ["localhost:3000", "example.com:8080/x", "define: word", "https://a.com", "nobody-opens-this://x", "rust"] {
            assert_eq!(typed(no), None, "{no}");
        }
    }
}
