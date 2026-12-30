//! Putting Oxide in its folder, telling Windows of it, and undoing both.
//!
//! - All new files are written and checked beside the old ones, in `Next\`, before an old one
//!   is touched. The browser changes places last, in one step. If anything fails, the old
//!   ones are put back.
//! - What was checked is what is used: a file is held open from its check until it has its
//!   place, and nobody else can write or move it meanwhile.
//! - The version before stays until the new one has proved itself ([`crate::trial`]).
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
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, Interface};

use crate::package::Package;
use crate::release::{Installed, Version};
use crate::trial::{self, Trial};
use crate::{BROWSER, CHOICES, FILES, GETTING, NEXT, PREVIOUS, SETUP, UPDATES, gone, is_update, own_folder, remove_empty, stage};

/// Where the power may fail: tests let it.
#[cfg(not(test))]
fn cut() {}
#[cfg(test)]
use tests::cut;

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

const APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

/// What the user can choose as they install Oxide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    /// An entry in the Start menu.
    pub menu: bool,
    /// A shortcut on the desktop.
    pub desktop: bool,
    /// How new versions come: a value of the setting `updates.how`. `None`: the user said
    /// nothing, and a profile that is there from before keeps its own.
    pub updates: Option<String>,
}

impl Default for Choices {
    fn default() -> Self {
        Self { menu: true, desktop: false, updates: None }
    }
}

/// Where everything goes.
#[derive(Debug, Clone)]
pub struct Place {
    /// Oxide's folder.
    pub dir: PathBuf,
    /// The Start menu's folder of programs.
    menu: PathBuf,
    desktop: PathBuf,
    /// Its name in the menu and in Windows' list of apps.
    entry: String,
    /// The key of that list's entry.
    apps: String,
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
    /// For the user who runs this: where Oxide is, or where it goes if they say nothing else.
    pub fn usual() -> Result<Self> {
        let local = folder(&FOLDERID_LocalAppData)?;
        let mut place = Self {
            dir: local.join("Programs").join("Oxide"),
            menu: folder(&FOLDERID_Programs)?,
            desktop: folder(&FOLDERID_Desktop)?,
            entry: "Oxide".into(),
            apps: format!(r"{APPS}\Oxide"),
            profile: local.join("Oxide").join("Profile"),
            root: None,
        };
        // They may have chosen another folder.
        if let Some(dir) = place.value("InstallLocation").map(PathBuf::from)
            && dir.is_absolute()
            && dir.join(SETUP).exists()
        {
            place.dir = dir;
        }
        Ok(place)
    }

    /// The same in the folder that the user chose: in one of its own there, if it has other
    /// things in it.
    pub fn in_folder(&self, chosen: &str) -> Result<Self> {
        let chosen = chosen.trim();
        ensure!(Path::new(chosen).is_absolute() && !chosen.starts_with(['\\', '/']), "Give the whole path of a folder on this computer");
        // (Windows couldn't start it from there for a link.)
        ensure!(!chosen.contains(['%', '"', '\n', '\r']), "Oxide can't be in a folder with a % in its name");
        // (With `..` worked out, and no `\` at the end.)
        let dir: PathBuf = std::path::absolute(chosen)?.components().collect();
        let empty = |d: &Path| fs::read_dir(d).map_or(true, |mut d| d.next().is_none());
        let own = is_oxide(&dir) || (empty(&dir) && dir.parent().is_some());
        Ok(Self { dir: if own { dir } else { dir.join("Oxide") }, ..self.clone() })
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
            desktop: root.join("Desktop"),
            entry: "Oxide (trial)".into(),
            apps: format!(r"{APPS}\Oxide (trial)"),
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

    fn shortcuts(&self) -> [PathBuf; 2] {
        [&self.menu, &self.desktop].map(|d| d.join(format!("{}.lnk", self.entry)))
    }

    fn key(&self) -> HSTRING {
        HSTRING::from(self.apps.as_str())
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
        self.value("DisplayVersion")?.parse().ok()
    }

    /// A text of its entry in the list of apps.
    fn value(&self, name: &str) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut len = size_of_val(&buf) as u32;
        // SAFETY: `buf` has the size it is given.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &self.key(),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string())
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

/// Nothing of Oxide runs in its folder, nor starts, for as long as what this returns is held.
fn closed(place: &Place, most: Duration) -> Result<fs::File> {
    let lock = trial::alone(&place.dir, most).with_context(|| format!("{} can't be changed", place.dir.display()))?.ok_or(InUse)?;
    // (Versions before 0.3.0 don't know the lock.)
    free(place)?;
    Ok(lock)
}

/// Whether `name` is something this program puts in Oxide's folder.
fn is_ours(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    let bare = name.strip_suffix(".new").or_else(|| name.strip_suffix(".old")).unwrap_or(name);
    [UPDATES, NEXT, PREVIOUS, CHOICES].contains(&name) || trial::ALL.contains(&name) || FILES.contains(&bare)
}

/// Whether a folder has Oxide in it, or what is left of it and nothing else.
fn is_oxide(dir: &Path) -> bool {
    let left = || fs::read_dir(dir).map_or(true, |mut d| d.all(|f| f.is_ok_and(|f| is_ours(&f.file_name()))));
    (dir.join(SETUP).exists() && dir.join(BROWSER).exists()) || left()
}

/// A file that was checked, and that nobody else can write, move or delete for as long as
/// this is there. What is done with it is done with this very file, whatever has its name.
struct Checked {
    name: String,
    file: fs::File,
}

impl Checked {
    fn open(p: &Path, want: &Installed) -> Result<Self> {
        const GENERIC_READ: u32 = 0x8000_0000;
        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_READ: u32 = 1;
        let mut o = fs::OpenOptions::new();
        o.access_mode(GENERIC_READ | DELETE).share_mode(FILE_SHARE_READ);
        let mut tries = 0;
        let mut file = loop {
            match o.open(p) {
                // The browser that has just ended, or a virus scanner.
                Err(e) if e.raw_os_error() == Some(32) && tries < 40 => tries += 1,
                r => break r.with_context(|| format!("{} can't be read", p.display()))?,
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        ensure!(file.metadata()?.is_file(), "{} is no file", p.display());
        ensure!(stage::hash_file(&mut file)? == (want.size, want.sha256), "{} isn't what Oxide's makers signed", want.name);
        Ok(Self { name: want.name.clone(), file })
    }

    /// Gives it another name, in one step, in the place of whatever has that.
    fn become_file(&self, to: &Path) -> std::io::Result<()> {
        let mut tries = 0;
        loop {
            match self.rename(to) {
                // A setup program that is about to end, or a virus scanner.
                Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && tries < 30 => tries += 1,
                r => return r,
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn rename(&self, to: &Path) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        let name: Vec<u16> = to.as_os_str().encode_wide().collect();
        let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let size = at + (name.len() + 1) * 2;
        // (u64s, for the alignment.)
        let mut buf = vec![0u64; size.div_ceil(8).max(size_of::<FILE_RENAME_INFO>().div_ceil(8))];
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: `buf` has room for the structure with the whole name and a zero behind it.
        unsafe {
            (*info).Anonymous.ReplaceIfExists = true;
            (*info).FileNameLength = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(name.as_ptr(), info.cast::<u8>().add(at).cast::<u16>(), name.len());
            let h = HANDLE(self.file.as_raw_handle());
            SetFileInformationByHandle(h, FileRenameInfo, info.cast(), size as u32).map_err(|_| std::io::Error::last_os_error())
        }
    }
}

/// Holds a file that is about to be started, if it is the one of the note: nobody can put
/// another in its place meanwhile.
pub(crate) fn hold_checked(p: &Path, want: &Installed) -> Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    // FILE_SHARE_READ: it can be started, but not written, moved or deleted.
    o.read(true).share_mode(1);
    let mut f = o.open(p).with_context(|| format!("{} can't be read", p.display()))?;
    ensure!(stage::hash_file(&mut f)? == (want.size, want.sha256), "{} isn't what Oxide's makers signed", want.name);
    Ok(f)
}

/// Gives a file a second name, or makes a copy where that can't be.
fn keep(from: &Path, to: &Path) -> std::io::Result<()> {
    gone(fs::remove_file(to))?;
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to)?;
        fs::OpenOptions::new().write(true).open(to)?.sync_all()?;
    }
    Ok(())
}

/// What of the version in use is kept, to go back to it: all but the setup program. A newer
/// one does for an older Oxide, and it is the one that goes back.
fn kept() -> impl Iterator<Item = &'static str> {
    FILES.into_iter().filter(|f| *f != SETUP)
}

fn previous(place: &Place) -> PathBuf {
    place.dir.join(PREVIOUS)
}

fn clear_previous(place: &Place) -> std::io::Result<()> {
    let dir = previous(place);
    if own_folder(&dir) {
        FILES.iter().try_for_each(|f| gone(fs::remove_file(dir.join(f))))?;
        remove_empty(&dir);
    }
    Ok(())
}

/// Puts the files of `Previous\` back in place, the browser last. Those that are back
/// already are no longer there.
fn put_back(place: &Place) -> Result<()> {
    for name in kept() {
        let old = previous(place).join(name);
        let mut tries = 0;
        while let Err(e) = gone(fs::rename(&old, place.dir.join(name))) {
            tries += 1;
            // The licences aren't worth staying with a version that doesn't work.
            if name != BROWSER && tries > 3 {
                break;
            }
            if tries == 50 {
                return Err(e).with_context(|| format!("{name} can't be put back"));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        cut();
    }
    Ok(())
}

/// Makes the version in `Next\` the one that is installed. Every file is checked, and held
/// from then on; the old browser stays in `Previous\`. May be done again after it was cut
/// short: files that have moved are checked where they are.
fn change_over(place: &Place, version: Version, files: &[Installed]) -> Result<()> {
    let next = stage::next(&place.dir);
    let mut ready = Vec::new();
    // In their order here: the browser last.
    for name in FILES {
        let Some(f) = files.iter().find(|f| f.name == name) else { continue };
        let there = next.join(name);
        if there.exists() {
            ready.push(Checked::open(&there, f)?);
        } else {
            Checked::open(&place.dir.join(name), f).with_context(|| format!("{name} is missing"))?;
        }
    }
    let had = place.installed();
    let trial = Trial::read(&place.dir);
    let begun = trial.as_ref().is_some_and(|t| t.to == version);
    let new = !place.browser().exists();
    // (It may have moved before all was cut short.)
    let moves = ready.iter().any(|f| f.name == BROWSER);
    if !new && !begun && moves {
        // One that hasn't proved itself isn't gone back to: the one before it is.
        let from = trial.as_ref().map(|t| t.from).filter(|_| previous(place).join(BROWSER).exists());
        if from.is_none() {
            clear_previous(place)?;
            let dir = previous(place);
            ensure!(!dir.exists() || own_folder(&dir), "{} isn't a folder of Oxide's", dir.display());
            fs::create_dir_all(&dir)?;
            for name in kept().filter(|n| place.dir.join(n).exists()) {
                keep(&place.dir.join(name), &dir.join(name)).context("the version in use can't be kept")?;
            }
        }
        // Written before the first file moves.
        if let Some(from) = from.or(had).filter(|f| *f != version) {
            let mut t = Trial::new(from, version);
            t.profiles = trial.map(|t| t.profiles).unwrap_or_default();
            t.write(&place.dir)?;
            cut();
        }
    }
    let put = || -> Result<()> {
        for f in &ready {
            f.become_file(&place.dir.join(&f.name)).with_context(|| format!("{} can't be put in place", f.name))?;
            cut();
        }
        register(place, version, files.iter().map(|f| f.size).sum())
    };
    if let Err(e) = put() {
        drop(ready);
        // As it was. (If this is cut short, or fails too, the next start goes on with it.)
        if let Some(t) = Trial::read(&place.dir) {
            finish_back(place)?;
            if t.to == version {
                let _ = trial::forgive(&place.dir);
            }
        } else if !new {
            put_back(place)?;
            clear_previous(place)?;
        }
        return Err(e);
    }
    drop(ready);
    cut();
    stage::clear(&place.dir)?;
    cut();
    if Trial::read(&place.dir).is_none() {
        // The same version again: nothing to go back to.
        clear_previous(place)?;
    }
    // Of installers before 0.3.0, and of what the browser downloaded.
    for p in FILES.iter().flat_map(|f| [".new", ".old"].map(|e| place.dir.join(format!("{f}{e}")))) {
        let _ = fs::remove_file(p);
    }
    // The new version is in place, whatever stays there: browsers before 0.3.0 start this
    // very program from that folder, and it can't be deleted while it runs. The new browser
    // does it when it next looks for versions.
    let _ = clear_updates(place);
    Ok(())
}

/// Installs what `package` carries, over an older version if there is one, or over what
/// is left of an attempt that was cut short. `step`: hears of how much is done, 0 to 1.
pub fn install<F: Read + Seek>(place: &Place, package: &mut Package<F>, step: &dyn Fn(f32)) -> Result<()> {
    for f in &package.files {
        ensure!(FILES.contains(&f.name.as_str()), "the package has a file of another program ({})", f.name);
    }
    for need in [BROWSER, SETUP] {
        ensure!(package.files.iter().any(|f| f.name == need), "the package has no {need}");
    }
    // Then nothing of the user's is there, nor a version that works or can be mended.
    let new = fs::read_dir(&place.dir).map_or(true, |mut d| d.next().is_none());
    if !is_oxide(&place.dir) {
        bail!("{} has other files in it", place.dir.display());
    }
    fs::create_dir_all(&place.dir).with_context(|| format!("{} can't be created", place.dir.display()))?;
    let mut put = || -> Result<()> {
        let _closed = closed(place, Duration::from_secs(2))?;
        if Trial::read(&place.dir).is_some_and(|t| t.back) {
            finish_back(place)?;
        }
        stage::clear(&place.dir)?;
        let next = stage::next(&place.dir);
        fs::create_dir_all(&next)?;
        ensure!(own_folder(&next), "{} isn't a folder of Oxide's", next.display());
        let files: Vec<Installed> =
            package.files.iter().map(|f| Installed { name: f.name.clone(), size: f.size, sha256: f.sha256 }).collect();
        let (all, mut done) = (files.iter().map(|f| f.size).sum::<u64>().max(1), 0);
        for f in &files {
            let mut out = Steps { to: fs::File::create(next.join(&f.name))?, done, all, step };
            package.unpack(&f.name, &mut out).context("Oxide's files can't be written")?;
            out.to.sync_all()?;
            done += f.size;
        }
        change_over(place, package.version, &files)?;
        let _ = trial::forgive(&place.dir);
        Ok(())
    };
    let result = put();
    if result.is_err() {
        let _ = stage::clear(&place.dir);
        if new {
            let _ = remove_files(place);
            let _ = fs::remove_file(place.dir.join(SETUP));
            remove_empty(&place.dir);
            let _ = unregister(place);
        }
    }
    result
}

/// Tells how much has been written.
struct Steps<'a> {
    to: fs::File,
    done: u64,
    all: u64,
    step: &'a dyn Fn(f32),
}

impl std::io::Write for Steps<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.to.write(b)?;
        self.done += n as u64;
        (self.step)(self.done as f32 / self.all as f32);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// Makes the version that the browser made ready the one in use. `keys`: whose notes count.
/// Waits up to `most` for Oxide to be closed.
pub fn switch(place: &Place, keys: &[Vec<u8>], most: Duration) -> Result<Version> {
    // (Another setup program has done it, and Oxide may run by now: no need to wait for its end.)
    ensure!(stage::next(&place.dir).join(crate::NOTE).exists(), "no new version is ready");
    let _closed = closed(place, most)?;
    if Trial::read(&place.dir).is_some_and(|t| t.back) {
        finish_back(place)?;
        bail!("the version before had to be put back first");
    }
    let done = (|| {
        let (edition, _) = stage::ready(&place.dir, keys).context("no new version is ready")?;
        let had = place.installed().context("Oxide isn't installed")?;
        ensure!(edition.version > had, "Oxide {} isn't newer than {had}", edition.version);
        // (Cut short after the browser had moved, it is on trial already, but not registered.)
        let unproved = Trial::read(&place.dir).is_some_and(|t| t.to != edition.version);
        ensure!(!unproved, "the version in use hasn't proved itself yet");
        change_over(place, edition.version, &edition.files)?;
        Ok(edition.version)
    })();
    // One that can't be used isn't tried at every start.
    done.inspect_err(|_| drop(stage::clear(&place.dir)))
}

/// Whether the browser that is installed runs at all here.
pub fn self_test(place: &Place) -> Result<()> {
    let mut c = Command::new(place.browser());
    c.arg("--self-test").creation_flags(CREATE_NO_WINDOW).current_dir(std::env::temp_dir());
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = c.spawn().context("Oxide can't be started")?;
    // (A virus scanner may look at the whole new program first.)
    for _ in 0..1200 {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Oxide ended with {status}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("Oxide didn't answer")
}

/// Brings back the version before the one that is on trial, and the profiles as it knew
/// them. Returns both versions: the one that is back, and the one that is gone.
pub fn go_back(place: &Place, most: Duration) -> Result<(Version, Version)> {
    Trial::read(&place.dir).context("no version is on trial")?;
    let _closed = closed(place, most)?;
    let t = Trial::read(&place.dir).context("no version is on trial")?;
    if !t.back {
        ensure!(previous(place).join(BROWSER).exists(), "the version before is gone");
        // From here on it is finished, whatever happens.
        Trial { back: true, ..t }.write(&place.dir)?;
        cut();
    }
    finish_back(place)
}

/// What [`go_back`] began. Every step may have been done before.
fn finish_back(place: &Place) -> Result<(Version, Version)> {
    let t = Trial::read(&place.dir).context("no version is on trial")?;
    // The profiles first: the old browser must not meet one that it can't read.
    for p in &t.profiles {
        restore_profile(p)?;
        cut();
    }
    put_back(place)?;
    cut();
    trial::refuse(&place.dir, t.to)?;
    cut();
    let size = FILES.iter().filter_map(|f| Some(fs::metadata(place.dir.join(f)).ok()?.len())).sum();
    // (The list of apps isn't worth stopping for.)
    let _ = register(place, t.from, size);
    let _ = stage::clear(&place.dir);
    clear_previous(place)?;
    cut();
    Trial::end(&place.dir)?;
    cut();
    Ok((t.from, t.to))
}

/// Ends the trial: the new version works. What was kept to go back goes.
pub fn prove(dir: &Path) -> Result<()> {
    let Some(t) = Trial::read(dir) else { return Ok(()) };
    ensure!(!t.back, "it is being taken back");
    // First: from here on nobody goes back to what is about to go.
    Trial::end(dir)?;
    cut();
    trial::forgive(dir)?;
    t.profiles.iter().for_each(|p| forget_kept(p));
    let old = dir.join(PREVIOUS);
    if own_folder(&old) {
        FILES.iter().for_each(|f| drop(fs::remove_file(old.join(f))));
        remove_empty(&old);
    }
    Ok(())
}

/// The ending of a database's copy from before a new version changed its form
/// (`oxide_net::schema`). An empty one: the database can go.
const BEFORE: &str = ".before";

/// The copies in a profile. (The profile's folder may be a link; its folders aren't followed.)
fn kept_databases(profile: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(profile)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.file_type().is_ok_and(|t| t.is_file()))
        .map(|f| f.path())
        .collect();
    all.extend(["Site Data", "Cache"].iter().flat_map(|d| files_in(&profile.join(d))));
    let is = |n: &str| n.contains(&format!(".db{BEFORE}")) && (n.ends_with(BEFORE) || n.ends_with(".part"));
    all.retain(|f| is(name_of(f)));
    all
}

/// Forgets the copies in a profile that a new version opens for the first time: they are of an
/// earlier trial, and must not come back with this one.
pub(crate) fn forget_kept(profile: &Path) {
    kept_databases(profile).iter().for_each(|f| drop(fs::remove_file(f)));
}

fn restore_profile(profile: &Path) -> Result<()> {
    for copy in kept_databases(profile) {
        let Some(name) = name_of(&copy).strip_suffix(BEFORE) else {
            // It wasn't finished, so nothing was changed after it.
            gone(fs::remove_file(&copy))?;
            continue;
        };
        let db = copy.with_file_name(name);
        let sure = |r: std::io::Result<()>| r.with_context(|| format!("{} can't be put back", db.display()));
        // What was written to the new one goes first; then it is the old one in one step.
        for ending in ["-wal", "-shm", "-journal"] {
            sure(gone(fs::remove_file(with(&db, ending))))?;
            cut();
        }
        if fs::metadata(&copy)?.len() == 0 {
            sure(gone(fs::remove_file(&db)))?;
            sure(fs::remove_file(&copy))?;
        } else {
            sure(fs::rename(&copy, &db))?;
        }
    }
    Ok(())
}

fn with(p: &Path, ending: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(ending);
    s.into()
}

/// Takes away what the browser downloaded.
fn clear_updates(place: &Place) -> Result<()> {
    let updates = place.dir.join(UPDATES);
    let mut done = Ok(());
    for f in files_in(&updates).iter().filter(|f| is_update(name_of(f)) || name_of(f) == GETTING) {
        // (All that can go does.)
        done = done.and(gone(fs::remove_file(f)));
    }
    if own_folder(&updates) {
        remove_empty(&updates);
    }
    Ok(done?)
}

/// Windows' list of apps, and of browsers.
fn register(place: &Place, version: Version, size: u64) -> Result<()> {
    let setup = place.dir.join(SETUP);
    let root = place.root.as_ref().map(|r| format!(" --root \"{}\"", r.display())).unwrap_or_default();
    let remove = format!("\"{}\" --remove{root}", setup.display());
    let texts = [
        ("DisplayName", place.entry.clone()),
        ("DisplayVersion", version.to_string()),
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

/// Does what the user chose, once Oxide is installed.
pub fn choose(place: &Place, choices: &Choices) -> Result<()> {
    for (wanted, link) in [choices.menu, choices.desktop].into_iter().zip(place.shortcuts()) {
        if wanted {
            shortcut(place, &link).with_context(|| format!("the shortcut {} can't be created", link.display()))?;
        } else {
            gone(fs::remove_file(&link))?;
        }
    }
    // The browser's settings are in its profile, which only it writes to.
    if let Some(how) = &choices.updates {
        fs::write(place.dir.join(CHOICES), format!("updates {how}\n"))?;
    }
    Ok(())
}

/// The shortcuts there are: in the Start menu, and on the desktop.
pub fn has_shortcuts(place: &Place) -> [bool; 2] {
    place.shortcuts().map(|l| l.exists())
}

fn shortcut(place: &Place, at: &Path) -> Result<()> {
    fs::create_dir_all(at.parent().context("no folder")?)?;
    // SAFETY: plain COM calls on objects that live as long as they are used.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(place.browser().as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(place.dir.as_os_str()))?;
        link.SetDescription(&HSTRING::from("Browse the web"))?;
        link.SetShowCmd(SW_SHOWNORMAL)?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at.as_os_str()), true)?;
    }
    Ok(())
}

fn unregister(place: &Place) -> Result<()> {
    for link in place.shortcuts() {
        gone(fs::remove_file(&link)).context("Oxide's shortcut can't be removed")?;
    }
    // SAFETY: a plain call.
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &place.key()) };
    ensure!(r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND, "the entry in Windows' list of apps can't be removed");
    crate::browser::unregister(place.trial_key().as_deref())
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
    for name in FILES.into_iter().rev() {
        let p = place.dir.join(name);
        for ending in ["", ".new", ".old"] {
            let p = with(&p, ending);
            if p.file_name() == Some(SETUP.as_ref()) {
                continue;
            }
            gone(fs::remove_file(&p)).with_context(|| format!("{} can't be removed", p.display()))?;
        }
    }
    clear_updates(place)?;
    stage::clear(&place.dir)?;
    clear_previous(place)?;
    for name in trial::ALL.into_iter().chain([CHOICES]) {
        gone(fs::remove_file(place.dir.join(name)))?;
    }
    Ok(())
}

/// Removes Oxide, all but the setup program if it is running: see [`vanish`]. True if
/// nothing else is left in its folder.
pub fn remove(place: &Place) -> Result<bool> {
    // (The lock's own file goes with the others.)
    drop(closed(place, Duration::from_secs(2))?);
    // Copies of the profile hold what the user may have deleted since.
    if let Some(t) = Trial::read(&place.dir) {
        if t.back {
            finish_back(place)?;
        } else {
            prove(&place.dir)?;
        }
    }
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

/// One setup program at a time changes a place. The file goes when the program ends. Waits up
/// to `most` for another one: windows that close or open together each start theirs.
pub fn alone(place: &Place, most: Duration) -> Result<fs::File> {
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let lock = std::env::temp_dir().join(if place.root.is_some() { "oxide-setup-trial.lock" } else { "oxide-setup.lock" });
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(false).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    let until = std::time::Instant::now() + most;
    loop {
        match o.open(&lock) {
            // (5: the other one ends just now, and its file goes.)
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r.context("Oxide's setup program is already running"),
        }
    }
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
    for f in kept_databases(p) {
        del(&f)?;
    }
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

/// How a process has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Not,
    Well,
    Badly,
}

/// A process that is looked after.
pub struct Watched(HANDLE);

impl Watched {
    pub fn open(pid: u32) -> Option<Self> {
        // SAFETY: the handle is closed once, below.
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid) }.ok().map(Self)
    }

    /// Waits for its end for so long.
    pub fn wait(&self, most: Duration) -> Ended {
        let mut code = 1;
        // SAFETY: the handle is open.
        unsafe {
            if WaitForSingleObject(self.0, most.as_millis() as u32) != WAIT_OBJECT_0 {
                return Ended::Not;
            }
            let _ = GetExitCodeProcess(self.0, &mut code);
        }
        if code == 0 { Ended::Well } else { Ended::Badly }
    }

    pub fn end(&self) {
        // SAFETY: as above.
        unsafe {
            let _ = TerminateProcess(self.0, 1);
            WaitForSingleObject(self.0, 5000);
        }
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        // SAFETY: as above.
        let _ = unsafe { CloseHandle(self.0) };
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::Edition;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxide-setup-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    thread_local! {
        /// After so many steps the power fails.
        static LEFT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn cut() {
        LEFT.set(match LEFT.get() {
            Some(0) => std::panic::resume_unwind(Box::new("cut")),
            n => n.map(|n| n - 1),
        });
    }

    /// Does something until the power fails. Whether it got to its end.
    fn until(step: u32, f: impl FnOnce()) -> bool {
        LEFT.set(Some(step));
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok();
        LEFT.set(None);
        done
    }

    /// A place with names of its own in the registry.
    fn place(name: &str) -> (Place, Sweep) {
        let d = dir(name);
        let entry = format!("Oxide test {}-{name}", std::process::id());
        let sweep = Sweep(d.clone(), entry.clone());
        (Place { apps: format!(r"Software\{entry} apps"), entry, ..Place::within(&d).unwrap() }, sweep)
    }

    /// Nothing of a test stays, however it ends.
    struct Sweep(PathBuf, String);

    impl Drop for Sweep {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
            for k in [format!(r"Software\{} apps", self.1), format!(r"Software\{}", self.1)] {
                // SAFETY: a plain call.
                let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(k)) };
            }
        }
    }

    struct Maker(aws_lc_rs::signature::Ed25519KeyPair);

    impl Maker {
        fn new() -> Self {
            Self(aws_lc_rs::signature::Ed25519KeyPair::generate().unwrap())
        }

        fn keys(&self) -> Vec<Vec<u8>> {
            use aws_lc_rs::signature::KeyPair;
            vec![self.0.public_key().as_ref().to_vec()]
        }

        fn note(&self, version: Version, files: &[(&str, Vec<u8>)]) -> (Edition, Vec<u8>) {
            let sha = |b: &[u8]| aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b).as_ref().try_into().unwrap();
            let files = files.iter().map(|(n, b)| Installed { name: n.to_string(), size: b.len() as u64, sha256: sha(b) }).collect();
            let package = crate::release::Piece { size: 1, sha256: [0; 32], url: "x".into() };
            let e = Edition { version, channel: Default::default(), package, files, patches: vec![] };
            let t = e.text();
            let signature = crate::release::hex(self.0.sign(t.as_bytes()).as_ref());
            (e, format!("{t}signature {signature}\n").into_bytes())
        }
    }

    fn files_of(v: Version) -> Vec<(&'static str, Vec<u8>)> {
        FILES.iter().map(|f| (*f, format!("{f} of {v}").into_bytes())).collect()
    }

    fn package_of(v: Version, files: &[(&str, Vec<u8>)]) -> std::io::Cursor<Vec<u8>> {
        // The least that is a program.
        let mut p = vec![0u8; 144];
        p[..2].copy_from_slice(b"MZ");
        p[60] = 64;
        p[64..72].copy_from_slice(b"PE\0\0\x64\x86\x01\0");
        (p[88 + 16], p[88 + 20]) = (16, 128);
        let mut out = Vec::new();
        crate::package::write(&p, v, files, &mut out).unwrap();
        std::io::Cursor::new(out)
    }

    const ONE: Version = Version(1, 0, 0);
    const TWO: Version = Version(1, 1, 0);

    fn put_in(place: &Place, v: Version) {
        let mut p = Package::open(package_of(v, &files_of(v))).unwrap().unwrap();
        install(place, &mut p, &|_| {}).unwrap();
    }

    fn make_ready(place: &Place, by: &Maker, v: Version) {
        let (e, note) = by.note(v, &files_of(v));
        stage::from_package(&place.dir, &note, &e, package_of(v, &files_of(v))).unwrap();
    }

    fn is_whole(place: &Place, v: Version) {
        for (name, bytes) in files_of(v) {
            // The setup program may be the newer one.
            let there = fs::read(place.dir.join(name)).unwrap();
            assert!(there == bytes || (name == SETUP && v == ONE), "{name} isn't of {v}");
        }
        assert_eq!(place.installed(), Some(v));
    }

    /// What the new version does with a profile: a copy first, then the new form.
    fn open_profile(place: &Place, v: Version) {
        let db = place.profile.join("browser.db");
        fs::create_dir_all(place.profile.join("Cache")).unwrap();
        Trial::change(&place.dir, |t| t.add_profile(&place.profile)).unwrap();
        if v == TWO && fs::read(&db).unwrap() == b"form 1" {
            let copy = with(&db, BEFORE);
            fs::write(&copy, "form 1").unwrap();
            fs::write(place.profile.join("Cache").join("http.db.before"), "").unwrap();
            fs::write(place.profile.join("Cache").join("http.db"), "form 2").unwrap();
            fs::write(with(&db, "-wal"), "form 2").unwrap();
        }
        fs::write(&db, if v == ONE { "form 1" } else { "form 2" }).unwrap();
    }

    fn profile_is(place: &Place, v: Version) {
        let old = v == ONE;
        assert_eq!(fs::read(place.profile.join("browser.db")).unwrap(), if old { b"form 1" } else { b"form 2" });
        if old {
            assert!(!place.profile.join("browser.db-wal").exists() && !place.profile.join("Cache").join("http.db").exists());
        }
        assert!(kept_databases(&place.profile).is_empty());
    }

    /// What starting Oxide does, for as long as there is something to do first.
    fn start(place: &Place, by: &Maker) -> Version {
        for _ in 0..4 {
            let me = [ONE, TWO].into_iter().find(|v| fs::read(place.browser()).unwrap() == files_of(*v)[4].1).unwrap();
            match crate::start::first(&place.dir, me, true, false) {
                crate::start::First::Open { .. } => return me,
                crate::start::First::Tidy => prove(&place.dir).unwrap(),
                crate::start::First::GoBack => drop(go_back(place, Duration::ZERO).unwrap()),
                crate::start::First::Switch => drop(switch(place, &by.keys(), Duration::ZERO)),
            }
        }
        panic!("it never opens");
    }

    #[test]
    fn a_version_comes_stays_and_goes() {
        let (place, _sweep) = place("round");
        let by = Maker::new();
        put_in(&place, ONE);
        is_whole(&place, ONE);
        assert_eq!(Trial::read(&place.dir), None, "the first one has nothing to prove");
        open_profile(&place, ONE);
        make_ready(&place, &by, TWO);
        is_whole(&place, ONE);

        // While a window is open, nothing changes.
        let window = trial::running(&place.dir, Duration::ZERO).unwrap();
        assert!(switch(&place, &by.keys(), Duration::ZERO).unwrap_err().is::<InUse>());
        is_whole(&place, ONE);
        assert!(stage::ready(&place.dir, &by.keys()).is_some(), "and it can be done later");
        drop(window);

        assert_eq!(switch(&place, &by.keys(), Duration::ZERO).unwrap(), TWO);
        is_whole(&place, TWO);
        assert!(Trial::read(&place.dir).is_some_and(|t| (t.from, t.to) == (ONE, TWO)));
        open_profile(&place, TWO);
        assert_eq!(go_back(&place, Duration::ZERO).unwrap(), (ONE, TWO));
        is_whole(&place, ONE);
        profile_is(&place, ONE);
        assert_eq!(trial::refused(&place.dir), Some(TWO));
        assert!(!previous(&place).exists() && !stage::next(&place.dir).exists());

        make_ready(&place, &by, TWO);
        switch(&place, &by.keys(), Duration::ZERO).unwrap();
        open_profile(&place, TWO);
        prove(&place.dir).unwrap();
        is_whole(&place, TWO);
        profile_is(&place, TWO);
        assert!(!previous(&place).exists() && trial::refused(&place.dir).is_none());
        assert!(go_back(&place, Duration::ZERO).is_err(), "there is nothing to go back to");
        is_whole(&place, TWO);

        // Mended: the same version again.
        fs::write(place.dir.join("V8.txt"), "damaged").unwrap();
        put_in(&place, TWO);
        is_whole(&place, TWO);
        assert_eq!(Trial::read(&place.dir), None);

        assert!(remove(&place).unwrap());
        assert!(!place.dir.exists() && place.installed().is_none());
        assert!(place.profile.exists());
    }

    /// The power fails after each step in turn, and Oxide is started again.
    #[test]
    fn a_power_cut_leaves_a_version_that_works() {
        let by = Maker::new();
        for back in [false, true] {
            let mut cuts = 0;
            for step in 0.. {
                let (place, _sweep) = place(&format!("cut-{back}-{step}"));
                put_in(&place, ONE);
                open_profile(&place, ONE);
                make_ready(&place, &by, TWO);
                let done = if back {
                    switch(&place, &by.keys(), Duration::ZERO).unwrap();
                    open_profile(&place, TWO);
                    until(step, || _ = go_back(&place, Duration::ZERO).unwrap())
                } else {
                    until(step, || _ = switch(&place, &by.keys(), Duration::ZERO).unwrap())
                };
                cuts += u32::from(!done);
                let v = start(&place, &by);
                if back {
                    assert_eq!(v, ONE, "cut after {step}");
                    is_whole(&place, ONE);
                    profile_is(&place, ONE);
                    assert!(trial::refused(&place.dir) == Some(TWO) && !previous(&place).exists());
                } else {
                    // It is the new one, whole. It can prove itself, or go back.
                    assert_eq!(v, TWO, "cut after {step}");
                    open_profile(&place, TWO);
                    if step % 2 == 0 {
                        until(step / 2, || prove(&place.dir).unwrap());
                        assert_eq!(start(&place, &by), TWO);
                        is_whole(&place, TWO);
                    } else {
                        go_back(&place, Duration::ZERO).unwrap();
                        is_whole(&place, ONE);
                        profile_is(&place, ONE);
                    }
                }
                if done {
                    break;
                }
            }
            assert!(cuts > 6, "{cuts}");
        }
    }

    /// The same as the setup program is run by the user.
    #[test]
    fn a_cut_installation_can_be_done_again() {
        for had in [None, Some(ONE)] {
            for step in 0.. {
                let (place, _sweep) = place(&format!("again-{}-{step}", had.is_some()));
                if let Some(v) = had {
                    put_in(&place, v);
                }
                let mut p = Package::open(package_of(TWO, &files_of(TWO))).unwrap().unwrap();
                let done = until(step, || install(&place, &mut p, &|_| {}).unwrap());
                put_in(&place, TWO);
                is_whole(&place, TWO);
                assert_eq!(Trial::read(&place.dir).is_some(), had.is_some());
                if had.is_some() {
                    go_back(&place, Duration::ZERO).unwrap();
                    is_whole(&place, ONE);
                }
                if done {
                    break;
                }
            }
        }
    }

    #[test]
    fn only_what_was_signed_is_put_in_place() {
        let (place, _sweep) = place("signed");
        let (by, other) = (Maker::new(), Maker::new());
        put_in(&place, ONE);
        let refused = |why: &str| {
            let e = switch(&place, &by.keys(), Duration::ZERO).unwrap_err();
            assert!(format!("{e:#}").contains(why), "{e:#}");
            is_whole(&place, ONE);
            assert!(!stage::next(&place.dir).exists(), "it isn't tried again");
            assert_eq!(Trial::read(&place.dir), None);
        };
        // Signed by someone else.
        make_ready(&place, &other, TWO);
        refused("no new version");
        // An older one, and the same.
        make_ready(&place, &by, Version(0, 9, 9));
        refused("isn't newer");
        make_ready(&place, &by, ONE);
        refused("isn't newer");
        // Each file changed, cut short or gone after it was made ready.
        for name in FILES {
            let f = stage::next(&place.dir).join(name);
            make_ready(&place, &by, TWO);
            fs::write(&f, format!("{name} of 1.1.1")).unwrap();
            refused("makers signed");
            make_ready(&place, &by, TWO);
            fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(3).unwrap();
            refused("makers signed");
            make_ready(&place, &by, TWO);
            fs::remove_file(&f).unwrap();
            refused("missing");
        }
        // A folder in the place of a file.
        make_ready(&place, &by, TWO);
        let f = stage::next(&place.dir).join(BROWSER);
        fs::remove_file(&f).unwrap();
        fs::create_dir(&f).unwrap();
        assert!(switch(&place, &by.keys(), Duration::ZERO).is_err());
        is_whole(&place, ONE);
    }

    #[test]
    fn a_checked_file_cannot_be_swapped() {
        let d = dir("swap");
        let (p, to) = (d.join("a"), d.join("b"));
        fs::write(&p, "good").unwrap();
        fs::write(&to, "old").unwrap();
        let sha256 = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b"good").as_ref().try_into().unwrap();
        let want = Installed { name: "a".into(), size: 4, sha256 };
        let evil = d.join("evil");
        fs::write(&evil, "evil").unwrap();
        let tried = || {
            assert!(fs::write(&p, "evil").is_err() && fs::remove_file(&p).is_err());
            assert!(fs::rename(&evil, &p).is_err() && fs::rename(&p, d.join("away")).is_err());
        };
        let held = hold_checked(&p, &want).unwrap();
        tried();
        drop(held);
        let c = Checked::open(&p, &want).unwrap();
        tried();
        c.become_file(&to).unwrap();
        assert!(fs::write(&to, "evil").is_err());
        drop(c);
        assert_eq!((fs::read(&to).unwrap(), p.exists()), (b"good".to_vec(), false));
        assert!(Checked::open(&evil, &want).is_err() && hold_checked(&evil, &want).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    /// `Next` and `Previous` as links to folders of the user's: nothing there is touched.
    #[test]
    fn links_in_oxides_folder_are_not_followed() {
        let (place, sweep) = place("linked");
        let by = Maker::new();
        put_in(&place, ONE);
        let mine = sweep.0.join("mine");
        fs::create_dir_all(&mine).unwrap();
        fs::write(mine.join(BROWSER), "mine").unwrap();
        let link = |name: &str| {
            let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(place.dir.join(name)).arg(&mine).output().unwrap();
            assert!(made.status.success());
        };
        link(NEXT);
        let (e, note) = by.note(TWO, &files_of(TWO));
        assert!(stage::from_package(&place.dir, &note, &e, package_of(TWO, &files_of(TWO))).is_err());
        fs::remove_dir(place.dir.join(NEXT)).unwrap();
        link(PREVIOUS);
        make_ready(&place, &by, TWO);
        assert!(switch(&place, &by.keys(), Duration::ZERO).is_err());
        is_whole(&place, ONE);
        assert_eq!(fs::read(mine.join(BROWSER)).unwrap(), b"mine");
        assert_eq!(fs::read_dir(&mine).unwrap().count(), 1);
        fs::remove_dir(place.dir.join(PREVIOUS)).unwrap();
    }

    #[test]
    fn choices_are_kept_for_the_first_start() {
        let (place, _sweep) = place("choices");
        put_in(&place, ONE);
        choose(&place, &Choices { menu: true, desktop: true, updates: None }).unwrap();
        assert!(!place.dir.join(CHOICES).exists(), "nothing was said");
        choose(&place, &Choices { menu: true, desktop: true, updates: Some("ask".into()) }).unwrap();
        assert_eq!(has_shortcuts(&place), [true, true]);
        assert_eq!(fs::read_to_string(place.dir.join(CHOICES)).unwrap(), "updates ask\n");
        choose(&place, &Choices { desktop: false, ..Choices::default() }).unwrap();
        assert_eq!(has_shortcuts(&place), [true, false]);
        assert!(remove(&place).unwrap());
        assert_eq!(has_shortcuts(&place), [false, false]);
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
        assert!(install(&place, &mut p, &|_| {}).unwrap_err().to_string().contains("other files"));
        assert_eq!(fs::read_dir(&place.dir).unwrap().count(), 1);
        fs::remove_dir_all(d).unwrap();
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
