//! Putting Oxide in its folder, telling Windows of it, and undoing both.
//!
//! - All new files are written and checked before an old one is touched. If anything fails
//!   while they change places, the old ones are put back.
//! - Removing takes away what installing put there, by name, and nothing else. The user's
//!   profile stays unless they say otherwise.

use std::fs;
use std::io::{ErrorKind, Read, Seek};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, Interface, PCWSTR};

use crate::package::Package;
use crate::release::Version;
use crate::{BROWSER, SETUP, UPDATES, is_update};

/// All that is ever installed. A file a later version drops must stay in this list.
const FILES: [&str; 5] = [BROWSER, SETUP, "LICENSE.txt", "V8.txt", "THIRD-PARTY.txt"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Oxide is running, so its files can't be changed.
#[derive(Debug)]
pub struct InUse;

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Oxide is open")
    }
}

impl std::error::Error for InUse {}

/// Where everything goes.
#[derive(Debug, Clone)]
pub struct Place {
    /// Oxide's folder.
    pub dir: PathBuf,
    /// The Start menu's folder of programs.
    menu: PathBuf,
    /// The name of its entry in Windows' list of apps.
    entry: String,
    /// The browser's profile (`oxide_core::profile::Profile::default_dir`).
    pub profile: PathBuf,
    /// The folder it all is in, when it is tried out.
    root: Option<PathBuf>,
}

fn folder(id: &GUID) -> Result<PathBuf> {
    // SAFETY: the string is Windows' until it is freed, once, after it was copied.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        Ok(PathBuf::from(s?))
    }
}

impl Place {
    /// For the user who runs this.
    pub fn usual() -> Result<Self> {
        let local = folder(&FOLDERID_LocalAppData)?;
        Ok(Self {
            dir: local.join("Programs").join("Oxide"),
            menu: folder(&FOLDERID_Programs)?,
            entry: "Oxide".into(),
            profile: local.join("Oxide").join("Profile"),
            root: None,
        })
    }

    /// All in one folder, and under another name in the list of apps: to try it out beside
    /// an Oxide that is installed.
    pub fn within(root: &Path) -> Result<Self> {
        // By its parts, or a `\` at its end would hide the quote after it.
        let root: PathBuf = std::path::absolute(root)?.components().collect();
        ensure!(root.parent().is_some(), "--root needs a folder, not a drive");
        Ok(Self {
            dir: root.join("Oxide"),
            menu: root.join("Menu"),
            entry: "Oxide (trial)".into(),
            profile: root.join("Profile"),
            root: Some(root),
        })
    }

    /// Of the Oxide in this folder.
    pub fn of(dir: &Path) -> Result<Self> {
        let usual = Self::usual()?;
        // One folder has many names: short ones, other cases, links.
        let real = |p: &Path| fs::canonicalize(p).ok();
        if real(&usual.dir).is_some_and(|u| Some(u) == real(dir)) {
            return Ok(usual);
        }
        let trial = Self::within(dir.parent().context("Oxide is in no folder")?)?;
        ensure!(real(&trial.dir) == real(dir), "Oxide was moved from where it was installed");
        Ok(trial)
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn browser(&self) -> PathBuf {
        self.dir.join(BROWSER)
    }

    fn shortcut(&self) -> PathBuf {
        self.menu.join(format!("{}.lnk", self.entry))
    }

    fn key(&self) -> HSTRING {
        HSTRING::from(format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}", self.entry))
    }

    /// The key that what Windows should know of the browser goes in, when it is tried out:
    /// then Windows shouldn't.
    fn trial_key(&self) -> Option<String> {
        self.root.as_ref().map(|_| format!(r"Software\{}", self.entry))
    }

    /// The version that is installed.
    pub fn installed(&self) -> Option<Version> {
        if !self.browser().exists() {
            return None;
        }
        let mut buf = [0u16; 64];
        let mut len = size_of_val(&buf) as u32;
        // SAFETY: `buf` has the size it is given.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &self.key(),
                windows::core::w!("DisplayVersion"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        (r == ERROR_SUCCESS).then_some(())?;
        String::from_utf16_lossy(&buf).trim_end_matches('\0').parse().ok()
    }
}

/// Fails with [`InUse`] if the browser of this folder is running. Windows lets nobody
/// write to a program that is.
fn free(place: &Place) -> Result<()> {
    let mut tries = 0;
    loop {
        match fs::OpenOptions::new().write(true).share_mode(0).open(place.browser()) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            // ERROR_SHARING_VIOLATION. A virus scanner may have it for a moment, too.
            Err(e) if e.raw_os_error() == Some(32) => {
                tries += 1;
                if tries == 10 {
                    return Err(InUse.into());
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => return Err(e).with_context(|| format!("{} can't be changed", place.browser().display())),
        }
    }
}

fn gone(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Whether `name` is something this program puts in Oxide's folder.
fn is_ours(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    let name = name.strip_suffix(".new").or_else(|| name.strip_suffix(".old")).unwrap_or(name);
    name == UPDATES || FILES.contains(&name)
}

/// Installs what `package` carries, over an older version if there is one, or over what
/// is left of an attempt that was cut short.
pub fn install<F: Read + Seek>(place: &Place, package: &mut Package<F>) -> Result<()> {
    for f in &package.files {
        ensure!(FILES.contains(&f.name.as_str()), "the package has a file of another program ({})", f.name);
    }
    for need in [BROWSER, SETUP] {
        ensure!(package.files.iter().any(|f| f.name == need), "the package has no {need}");
    }
    // Then nothing of the user's is there, nor a version that works or can be mended.
    let new = fs::read_dir(&place.dir).map_or(true, |mut d| d.next().is_none());
    if !place.dir.join(SETUP).exists() && fs::read_dir(&place.dir).is_ok_and(|mut d| d.any(|f| f.is_ok_and(|f| !is_ours(&f.file_name())))) {
        bail!("{} has other files in it", place.dir.display());
    }
    free(place)?;
    fs::create_dir_all(&place.dir).with_context(|| format!("{} can't be created", place.dir.display()))?;
    let paths: Vec<PathBuf> = package.files.iter().map(|f| place.dir.join(&f.name)).collect();
    let clean = |ending: &str| paths.iter().for_each(|p| drop(fs::remove_file(with(p, ending))));
    let mut put = || {
        write(package, &paths).context("Oxide's files can't be written")?;
        // It may have been started since.
        free(place)?;
        swap(&paths)?;
        register(place, package).inspect_err(|_| swap_back(&paths))
    };
    let result = put();
    clean(".new");
    // After a failure there is one only if it couldn't be put back.
    if result.is_ok() {
        clean(".old");
    }
    if result.is_err() && new {
        let _ = remove_files(place);
        let _ = fs::remove_file(place.dir.join(SETUP));
        remove_empty(&place.dir);
        let _ = unregister(place);
    }
    result
}

fn with(p: &Path, ending: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(ending);
    s.into()
}

/// Writes all new files, checked, beside the old ones.
fn write<F: Read + Seek>(package: &mut Package<F>, paths: &[PathBuf]) -> Result<()> {
    let names: Vec<String> = package.files.iter().map(|f| f.name.clone()).collect();
    for (name, p) in names.iter().zip(paths) {
        let mut f = fs::File::create(with(p, ".new"))?;
        package.unpack(name, &mut f)?;
        f.sync_all()?;
    }
    Ok(())
}

/// Puts each `x.new` in the place of `x`, all or none. What was there stays as `x.old`.
///
/// There is an `x` at any moment: the old file gets a second name, and the new one takes
/// its place in one step. That step fails for a program that is running.
fn swap(paths: &[PathBuf]) -> Result<()> {
    for p in paths {
        gone(fs::remove_file(with(p, ".old"))).with_context(|| format!("{} can't be replaced", p.display()))?;
    }
    for (i, p) in paths.iter().enumerate() {
        let old = with(p, ".old");
        let one = || -> std::io::Result<()> {
            if p.exists() && fs::hard_link(p, &old).is_err() {
                fs::copy(p, &old)?;
            }
            fs::rename(with(p, ".new"), p)
        };
        if let Err(e) = one() {
            // Another name for what is still there.
            let _ = fs::remove_file(&old);
            swap_back(&paths[..i]);
            return Err(e).with_context(|| format!("{} can't be replaced", p.display()));
        }
    }
    Ok(())
}

/// Undoes [`swap`].
fn swap_back(paths: &[PathBuf]) {
    for p in paths {
        let old = with(p, ".old");
        // A virus scanner may look at the new one just now.
        for _ in 0..20 {
            if !old.exists() || fs::rename(&old, p).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The Start menu, and Windows' list of apps.
fn register<F>(place: &Place, package: &Package<F>) -> Result<()> {
    shortcut(place).context("the Start menu entry can't be created")?;
    let setup = place.dir.join(SETUP);
    let root = place.root.as_ref().map(|r| format!(" --root \"{}\"", r.display())).unwrap_or_default();
    let remove = format!("\"{}\" --remove{root}", setup.display());
    let size: u64 = package.files.iter().map(|f| f.size).sum();
    let texts = [
        ("DisplayName", place.entry.clone()),
        ("DisplayVersion", package.version.to_string()),
        ("Publisher", "Oxide".into()),
        ("DisplayIcon", place.browser().display().to_string()),
        ("InstallLocation", place.dir.display().to_string()),
        ("QuietUninstallString", format!("{remove} --quiet")),
        ("UninstallString", remove),
    ];
    let numbers = [("EstimatedSize", (size / 1024) as u32), ("NoModify", 1), ("NoRepair", 1)];
    let mut key = HKEY::default();
    // SAFETY: the key is open until it is closed below, and each value has the length it says.
    unsafe {
        RegCreateKeyExW(HKEY_CURRENT_USER, &place.key(), None, None, REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, None, &mut key, None)
            .ok()?;
        let mut result = Ok(());
        for (name, text) in texts {
            let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            result = result.and(RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(&bytes)).ok());
        }
        for (name, n) in numbers {
            result = result.and(RegSetValueExW(key, &HSTRING::from(name), None, REG_DWORD, Some(&n.to_le_bytes())).ok());
        }
        let _ = RegCloseKey(key);
        result.context("Windows' list of apps can't be changed")?;
    }
    // Oxide works without that, too.
    let _ = register_browser(place);
    Ok(())
}

/// Puts Oxide on the list of browsers the user can choose from ([`crate::browser`]).
pub fn register_browser(place: &Place) -> Result<()> {
    crate::browser::register(&place.browser(), place.trial_key().as_deref())
}

fn shortcut(place: &Place) -> Result<()> {
    fs::create_dir_all(&place.menu)?;
    // SAFETY: plain COM calls on objects that live as long as they are used.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(place.browser().as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(place.dir.as_os_str()))?;
        link.SetDescription(&HSTRING::from("Browse the web"))?;
        link.SetShowCmd(SW_SHOWNORMAL)?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(place.shortcut().as_os_str()), true)?;
    }
    Ok(())
}

fn unregister(place: &Place) -> Result<()> {
    gone(fs::remove_file(place.shortcut())).context("the Start menu entry can't be removed")?;
    // SAFETY: a plain call.
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &place.key()) };
    ensure!(r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND, "the entry in Windows' list of apps can't be removed");
    crate::browser::unregister(place.trial_key().as_deref())
}

/// Whether a folder is really there, and not a link to another one: what that has in it
/// isn't Oxide's.
fn own_folder(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Removes a folder that is empty. For a link to one, only the link goes; for one to a folder
/// that still has something in it, nothing does (Windows would take the link away).
fn remove_empty(dir: &Path) {
    if fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none()) {
        let _ = fs::remove_dir(dir);
    }
}

/// The plain files in a folder of Oxide's own.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    if !own_folder(dir) {
        return Vec::new();
    }
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    files.filter(|f| f.file_type().is_ok_and(|t| t.is_file())).map(|f| f.path()).collect()
}

fn name_of(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

/// Every file of Oxide's but the setup program, which may be the one that runs. If Oxide's
/// folder is a link, the user moved it elsewhere: it is Oxide's there as well.
fn remove_files(place: &Place) -> Result<()> {
    // The browser first: if it was started just now, nothing else is gone.
    for name in FILES {
        let p = place.dir.join(name);
        for ending in ["", ".new", ".old"] {
            let p = with(&p, ending);
            if p.file_name() == Some(SETUP.as_ref()) {
                continue;
            }
            gone(fs::remove_file(&p)).with_context(|| format!("{} can't be removed", p.display()))?;
        }
    }
    let updates = place.dir.join(UPDATES);
    for f in files_in(&updates).iter().filter(|f| is_update(name_of(f))) {
        gone(fs::remove_file(f))?;
    }
    if own_folder(&updates) {
        remove_empty(&updates);
    }
    Ok(())
}

/// Removes Oxide, all but the setup program if it is running: see [`vanish`]. True if
/// nothing else is left in its folder.
pub fn remove(place: &Place) -> Result<bool> {
    free(place)?;
    remove_files(place)?;
    unregister(place)?;
    let setup = place.dir.join(SETUP);
    let _ = fs::remove_file(&setup);
    remove_empty(&place.dir);
    Ok(fs::read_dir(&place.dir).map_or(true, |mut d| d.all(|f| f.is_ok_and(|f| f.path() == setup))))
}

/// Has the setup program, which can't remove itself while it runs, removed a moment after
/// it ends. The last thing it does.
pub fn vanish(place: &Place) -> Result<()> {
    let setup = place.dir.join(SETUP);
    if !setup.exists() {
        return Ok(());
    }
    // It can be moved, though, so that its folder can go now.
    let away = std::env::temp_dir().join(format!("oxide-removed-{}.exe", std::process::id()));
    let moved = fs::rename(&setup, &away).is_ok();
    if moved {
        remove_empty(&place.dir);
    }
    // `rmdir` takes a link away whatever it leads to.
    let dir = if own_folder(&place.dir) { place.dir.as_path() } else { Path::new("") };
    let system = PathBuf::from(std::env::var_os("SystemRoot").context("no SystemRoot")?).join("System32");
    // The paths go in the environment, and are put in (`!`) after `cmd` has read the line:
    // nothing in them means anything to it.
    let script = r#"/d /v:on /c (for /l %i in (1,1,60) do @if exist "!OXIDE_GONE!" (del /f /q "!OXIDE_GONE!" & if exist "!OXIDE_GONE!" "!OXIDE_PING!" -n 2 127.0.0.1)) & rmdir "!OXIDE_DIR!""#;
    Command::new(system.join("cmd.exe"))
        .raw_arg(script)
        .env("OXIDE_GONE", if moved { &away } else { &setup })
        .env("OXIDE_DIR", dir)
        .env("OXIDE_PING", system.join("ping.exe"))
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("the setup program can't be removed")?;
    Ok(())
}

/// One setup program at a time changes a place. The file goes when the program ends.
pub fn alone(place: &Place) -> Result<fs::File> {
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let lock = std::env::temp_dir().join(if place.root.is_some() { "oxide-setup-trial.lock" } else { "oxide-setup.lock" });
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(false).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    o.open(lock).context("Oxide's setup program is already running")
}

/// What the browser keeps in its profile.
const DATABASES: [&str; 3] = ["browser.db", "Local Storage.db", "cookies.db"];

/// The lists of its ad blocker, and what they are written as.
const LISTS: [&str; 2] = ["easylist.", "easyprivacy."];

/// Deletes the user's profile: history, bookmarks, cookies and all. True if nothing is
/// left; files that aren't Oxide's stay.
///
/// A profile that is a link was moved elsewhere by the user, and it is that one Oxide wrote
/// in: Oxide's files there go too, and the folder they were in stays. Links inside a profile
/// aren't Oxide's doing, and are left alone.
pub fn remove_profile(place: &Place) -> Result<bool> {
    let p = &place.profile;
    let del = |f: &Path| gone(fs::remove_file(f)).with_context(|| format!("{} can't be deleted", f.display()));
    let (cache, filters) = (p.join("Cache"), p.join("Filters"));
    for db in DATABASES {
        for ending in ["-wal", "-shm", "-journal", ""] {
            del(&with(&p.join(db), ending))?;
            if own_folder(&cache) {
                del(&with(&cache.join("http.db"), ending))?;
            }
        }
    }
    for f in files_in(&filters) {
        if LISTS.iter().any(|l| name_of(&f).starts_with(l)) && (name_of(&f).ends_with(".txt") || name_of(&f).ends_with(".new")) {
            del(&f)?;
        }
    }
    // The locks by which windows know of each other.
    let windows = p.join("Windows");
    for f in files_in(&windows) {
        if name_of(&f).strip_suffix(".lock").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            del(&f)?;
        }
    }
    // The databases of sites.
    let sites = p.join("Site Data");
    for f in files_in(&sites) {
        let name = name_of(&f);
        let kept = name.split_once('.').is_some_and(|(n, ending)| {
            let ours = ["db", "db-wal", "db-shm", "db-journal", "lock", "gate"].contains(&ending);
            ours && (n == "index" || (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        });
        if kept {
            del(&f)?;
        }
    }
    del(&p.join("open.lock"))?;
    for dir in [&filters, &cache, &windows, &sites] {
        if own_folder(dir) {
            remove_empty(dir);
        }
    }
    remove_empty(p);
    if place.root.is_none()
        && let Some(up) = p.parent()
    {
        remove_empty(up);
    }
    Ok(!p.exists())
}

/// Waits until a process has ended, for a while.
pub fn wait_for(pid: u32, most: Duration) {
    // SAFETY: the handle is ours until it is closed.
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, most.as_millis() as u32);
            let _ = CloseHandle(h);
        }
    }
}

/// Asks or tells the user something. True for yes.
pub fn dialog(text: &str, style: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IDOK, IDRETRY, IDYES, MB_SETFOREGROUND, MessageBoxW};
    let text: Vec<u16> = std::ffi::OsStr::new(text).encode_wide().chain([0]).collect();
    // SAFETY: the text ends with a zero.
    let r = unsafe { MessageBoxW(None::<HWND>, PCWSTR(text.as_ptr()), windows::core::w!("Oxide"), style | MB_SETFOREGROUND) };
    [IDOK, IDRETRY, IDYES].contains(&r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxide-setup-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn files_change_places_all_or_none() {
        let d = dir("swap");
        let p = [d.join("a"), d.join("b")];
        for f in &p {
            fs::write(f, "old").unwrap();
            fs::write(with(f, ".new"), "new").unwrap();
        }
        // The second can't be replaced: it is held open.
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&p[1]).unwrap();
        assert!(swap(&p).is_err());
        assert_eq!(p.each_ref().map(|f| fs::read_to_string(f).unwrap()), ["old", "old"]);
        drop(held);
        fs::write(with(&p[0], ".new"), "new").unwrap();
        swap(&p).unwrap();
        assert_eq!(p.each_ref().map(|f| fs::read_to_string(f).unwrap()), ["new", "new"]);
        swap_back(&p);
        assert_eq!(p.each_ref().map(|f| fs::read_to_string(f).unwrap()), ["old", "old"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_profile_goes_but_not_what_else_is_there() {
        let d = dir("profile");
        let place = Place::within(&d).unwrap();
        fs::create_dir_all(place.profile.join("Cache")).unwrap();
        fs::create_dir_all(place.profile.join("Filters")).unwrap();
        fs::create_dir_all(place.profile.join("Windows")).unwrap();
        fs::create_dir_all(place.profile.join("Site Data")).unwrap();
        for f in [
            r"Site Data\index.db",
            r"Site Data\index.db-wal",
            r"Site Data\7.db",
            r"Site Data\7.db-shm",
            r"Site Data\7.lock",
            r"Site Data\12.gate",
            "open.lock",
            r"Windows\1.lock",
            r"Windows\12.lock",
            "browser.db",
            "browser.db-wal",
            "cookies.db",
            "Local Storage.db",
            r"Cache\http.db",
            r"Filters\easylist.txt",
        ] {
            fs::write(place.profile.join(f), "x").unwrap();
        }
        fs::write(place.profile.join("mine.txt"), "x").unwrap();
        fs::write(place.profile.join("Filters").join("notes.txt"), "x").unwrap();
        assert!(!remove_profile(&place).unwrap());
        let left: Vec<_> = fs::read_dir(&place.profile).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["Filters", "mine.txt"]);
        fs::remove_file(place.profile.join("Filters").join("notes.txt")).unwrap();
        fs::remove_file(place.profile.join("mine.txt")).unwrap();
        assert!(remove_profile(&place).unwrap());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_folder_with_other_things_is_left_alone() {
        let d = dir("other");
        let place = Place::within(&d).unwrap();
        fs::create_dir_all(&place.dir).unwrap();
        fs::write(place.dir.join("thesis.doc"), "x").unwrap();
        let mut p = test_package();
        assert!(install(&place, &mut p).unwrap_err().to_string().contains("other files"));
        assert_eq!(fs::read_dir(&place.dir).unwrap().count(), 1);
        fs::remove_dir_all(d).unwrap();
    }

    /// A power cut can leave any of these.
    #[test]
    fn an_attempt_that_was_cut_short_is_no_obstacle() {
        for left in [&["oxide.exe.new"][..], &["oxide.exe", "setup.exe.new", "setup.exe.old"], &["oxide.exe.old"], &[]] {
            let d = dir("short");
            fs::create_dir_all(d.join(UPDATES)).unwrap();
            for f in left {
                fs::write(d.join(f), "part").unwrap();
            }
            assert!(fs::read_dir(&d).unwrap().all(|f| is_ours(&f.unwrap().file_name())));
            let paths = [d.join(BROWSER), d.join(SETUP)];
            write(&mut test_package(), &paths).unwrap();
            swap(&paths).unwrap();
            assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "browser");
            assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "setup");
            fs::remove_dir_all(d).unwrap();
        }
    }

    /// The user moved the profile, and left a link where it was.
    #[test]
    fn a_profile_that_was_moved_goes_too() {
        let d = dir("moved");
        let place = Place::within(&d).unwrap();
        let there = d.join("there");
        fs::create_dir_all(there.join("Filters")).unwrap();
        fs::write(there.join("Filters").join("easylist.txt"), "x").unwrap();
        fs::write(there.join("cookies.db"), "x").unwrap();
        fs::write(there.join("mine.txt"), "x").unwrap();
        let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&place.profile).arg(&there).output().unwrap();
        assert!(made.status.success());
        assert!(!remove_profile(&place).unwrap(), "something is left");
        let left = || fs::read_dir(&there).unwrap().map(|f| f.unwrap().file_name()).collect::<Vec<_>>();
        assert_eq!(left(), ["mine.txt"]);
        assert!(place.profile.exists(), "and can be found");
        fs::remove_file(there.join("mine.txt")).unwrap();
        assert!(remove_profile(&place).unwrap());
        assert!(!place.profile.exists() && there.exists() && left().is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    /// A link in the profile leads to files of the user's.
    #[test]
    fn links_are_not_followed() {
        let d = dir("links");
        let place = Place::within(&d).unwrap();
        let mine = d.join("mine");
        fs::create_dir_all(&mine).unwrap();
        fs::create_dir_all(&place.profile).unwrap();
        fs::write(mine.join("easylist.txt"), "x").unwrap();
        let link = place.profile.join("Filters");
        let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&mine).output().unwrap();
        assert!(made.status.success());
        assert!(!remove_profile(&place).unwrap());
        assert!(mine.join("easylist.txt").exists());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(d).unwrap();
    }

    /// This very test program, carrying two small files.
    fn test_package() -> Package<std::io::Cursor<Vec<u8>>> {
        let me = fs::read(std::env::current_exe().unwrap()).unwrap();
        let mut out = Vec::new();
        let files = [(BROWSER, b"browser".to_vec()), (SETUP, b"setup".to_vec())];
        crate::package::write(&me, Version(9, 0, 0), &files, &mut out).unwrap();
        Package::open(std::io::Cursor::new(out)).unwrap().unwrap()
    }
}
