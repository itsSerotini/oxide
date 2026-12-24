//! Telling Windows that Oxide is a browser, so that the user can make it the one that opens
//! the links of other programs.
//!
//! - **Only the user chooses.** This is an entry in the list they choose from. What they
//!   chose (`UserChoice`, and the hash that seals it) is never written, and never taken from
//!   another browser.
//! - **All for this user** (`HKEY_CURRENT_USER`), under names of Oxide's own but for one value
//!   in the list of programs.
//! - **A link can't be more than a link.** It comes after `--open-link`, in quotes; Oxide
//!   takes one address of the web after that, and nothing else.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegSetKeyValueW};
use windows::Win32::UI::Shell::{
    ASSOCF_NONE, ASSOCSTR_PROGID, AssocQueryStringW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PWSTR, w};

/// Oxide's name in the list of programs.
const NAME: &str = "Oxide";
/// What opens an address, by Windows' name for it.
const KIND: &str = "OxideURL";
const CLIENT: &str = r"Software\Clients\StartMenuInternet\Oxide";
const CLASS: &str = r"Software\Classes\OxideURL";
const PROGRAMS: &str = r"Software\RegisteredApplications";
const SCHEMES: [&str; 2] = ["http", "https"];

/// What the user has chosen for links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chosen {
    Oxide,
    Other,
}

/// Key, name (empty: the key's own value) and text of everything that is written.
fn entries(exe: &Path) -> Result<Vec<(String, &'static str, String)>> {
    let exe = exe.to_str().context("Oxide's folder has a name that can't be written down")?;
    // Windows would put something else in its place.
    ensure!(!exe.contains(['%', '"']), "Oxide's folder has a % in its name");
    let (icon, open) = (format!("{exe},0"), format!("\"{exe}\""));
    let sub = |key: &str, more: &str| format!(r"{key}\{more}");
    let mut all = vec![
        (CLIENT.into(), "", NAME.into()),
        (sub(CLIENT, "DefaultIcon"), "", icon.clone()),
        (sub(CLIENT, r"shell\open\command"), "", open.clone()),
        (sub(CLIENT, "Capabilities"), "ApplicationName", NAME.into()),
        (sub(CLIENT, "Capabilities"), "ApplicationDescription", "Browse the web".into()),
        (sub(CLIENT, "Capabilities"), "ApplicationIcon", icon.clone()),
        (sub(CLIENT, r"Capabilities\StartMenu"), "StartMenuInternet", NAME.into()),
        (CLASS.into(), "", "Oxide address".into()),
        (CLASS.into(), "URL Protocol", String::new()),
        (sub(CLASS, "DefaultIcon"), "", icon),
        (sub(CLASS, r"shell\open\command"), "", format!("{open} --open-link \"%1\"")),
    ];
    all.extend(SCHEMES.map(|s| (sub(CLIENT, r"Capabilities\URLAssociations"), s, KIND.into())));
    // Last: from here on Windows looks at the rest.
    all.push((PROGRAMS.into(), NAME, sub(CLIENT, "Capabilities")));
    Ok(all)
}

/// Adds Oxide to the programs that can open links. `under`: a key that all of it goes in
/// instead, where Windows doesn't look, to try it out.
pub(crate) fn register(exe: &Path, under: Option<&str>) -> Result<()> {
    for (key, name, text) in entries(exe)? {
        let bytes: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // SAFETY: the text is as long as it says, and ends with a zero.
        let r = unsafe {
            let len = size_of_val(&bytes[..]) as u32;
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(place(under, &key)),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(bytes.as_ptr().cast()),
                len,
            )
        };
        r.ok().with_context(|| format!("{key} can't be written"))?;
    }
    tell(under);
    Ok(())
}

/// Takes away what [`register`] wrote, and nothing else.
pub(crate) fn unregister(under: Option<&str>) -> Result<()> {
    let gone = |r: WIN32_ERROR| if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].contains(&r) { Ok(()) } else { r.ok() };
    // SAFETY: plain calls.
    let results = unsafe {
        let list = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(place(under, PROGRAMS)), &HSTRING::from(NAME));
        // With a key of its own, that goes as well.
        let trees = [Some(CLIENT), Some(CLASS), under.map(|_| "")].into_iter().flatten();
        let trees = trees.map(|k| RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(place(under, k).trim_end_matches('\\'))));
        std::iter::once(list).chain(trees).collect::<Vec<_>>()
    };
    tell(under);
    results.into_iter().try_for_each(gone).context("Oxide can't be taken from the list of browsers")
}

fn place(under: Option<&str>, key: &str) -> String {
    under.map_or_else(|| key.into(), |u| format!(r"{u}\{key}"))
}

fn tell(under: Option<&str>) {
    if under.is_none() {
        // SAFETY: a plain call.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
}

/// Which browser links open in now. Only looks.
pub fn chosen() -> Chosen {
    let is_ours = |scheme: &str| {
        let mut buf = [0u16; 128];
        let mut len = buf.len() as u32;
        let scheme = HSTRING::from(scheme);
        // SAFETY: `buf` is as long as it says.
        let r = unsafe { AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_PROGID, &scheme, None, Some(PWSTR(buf.as_mut_ptr())), &mut len) };
        r.is_ok() && String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]).trim_end_matches('\0') == KIND
    };
    if SCHEMES.into_iter().all(is_ours) { Chosen::Oxide } else { Chosen::Other }
}

/// Opens the page of Windows' settings where the user chooses.
pub fn open_choice() -> Result<()> {
    // SAFETY: a plain call.
    let r = unsafe { ShellExecuteW(None, w!("open"), w!("ms-settings:defaultapps?registeredAppUser=Oxide"), None, None, SW_SHOWNORMAL) };
    ensure!(r.0 as usize > 32, "Windows' settings can't be opened");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};

    /// A key of this test, where Windows doesn't look. It goes, however the test ends.
    struct Trial(String);

    impl Trial {
        fn get(&self, key: &str, name: &str) -> Option<String> {
            let mut buf = [0u16; 512];
            let mut len = size_of_val(&buf) as u32;
            // SAFETY: `buf` has the size it is given.
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(place(Some(&self.0), key)),
                    &HSTRING::from(name),
                    RRF_RT_REG_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut len),
                )
            };
            r.is_ok().then(|| String::from_utf16_lossy(&buf).trim_end_matches('\0').into())
        }

        fn is_there(&self) -> bool {
            use windows::Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegOpenKeyExW};
            let mut key = HKEY::default();
            // SAFETY: what is opened is closed.
            unsafe {
                let r = RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(self.0.as_str()), None, KEY_READ, &mut key);
                r.is_ok() && RegCloseKey(key).is_ok()
            }
        }
    }

    impl Drop for Trial {
        fn drop(&mut self) {
            // SAFETY: a plain call.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.0.as_str())) };
        }
    }

    #[test]
    fn what_is_written_goes_again() {
        let t = Trial(format!(r"Software\Oxide test {}", std::process::id()));
        let exe = Path::new(r"C:\Users\Zoë Q\AppData\Local\Programs\Oxide\oxide.exe");
        // Twice, as an update does.
        for _ in 0..2 {
            register(exe, Some(&t.0)).unwrap();
        }
        let capabilities = t.get(PROGRAMS, NAME).unwrap();
        for s in SCHEMES {
            assert_eq!(t.get(&format!(r"{capabilities}\URLAssociations"), s).as_deref(), Some(KIND));
        }
        assert_eq!(t.get(CLASS, "URL Protocol").as_deref(), Some(""));
        assert_eq!(
            t.get(&format!(r"{CLASS}\shell\open\command"), "").as_deref(),
            Some(r#""C:\Users\Zoë Q\AppData\Local\Programs\Oxide\oxide.exe" --open-link "%1""#)
        );
        // Another program's entry in the list stays when Oxide's goes.
        // SAFETY: the text is as long as it says.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(place(Some(&t.0), PROGRAMS)),
                w!("Another"),
                REG_SZ.0,
                Some(w!("x").0.cast()),
                4,
            )
            .ok()
            .unwrap();
            RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(place(Some(&t.0), PROGRAMS)), &HSTRING::from(NAME)).ok().unwrap();
        }
        assert_eq!(t.get(PROGRAMS, "Another").as_deref(), Some("x"));
        unregister(Some(&t.0)).unwrap();
        assert!(!t.is_there());
        unregister(Some(&t.0)).unwrap();
    }

    /// Everything is under a name of Oxide's own, or is one value with its name; none of it is
    /// the user's choice.
    #[test]
    fn nothing_of_others_is_written() {
        for (key, name, _) in entries(Path::new(r"C:\x\oxide.exe")).unwrap() {
            let own = [CLIENT, CLASS].iter().any(|k| key == *k || key.starts_with(&format!(r"{k}\")));
            assert!(own || (key == PROGRAMS && name == NAME), "{key} {name}");
            assert!(!key.to_lowercase().contains("userchoice"));
        }
    }

    #[test]
    fn a_folder_windows_would_misread_is_refused() {
        assert!(entries(Path::new(r"C:\100%1\oxide.exe")).is_err());
        assert!(entries(Path::new(r"C:\100\oxide.exe")).is_ok());
    }
}
