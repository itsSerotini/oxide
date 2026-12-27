//! Oxide's setup program. With a package behind it, it installs or updates Oxide; without,
//! as it lies in Oxide's folder, it removes it.
//!
//! ```text
//! OxideSetup.exe [--quiet] [--root <dir>]             installs, or updates
//! OxideSetup.exe --update --wait <pid> [--package <handle>] [--root <dir>]
//!                                                     updates, for the browser, which has
//!                                                     checked the file that is open there
//! setup.exe --remove [--quiet [--delete-profile]] [--root <dir>]
//! ```
//!
//! It ends with 0 if all went well, 1 if not, 2 if Oxide is open, 3 if the user said no.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    std::process::exit(setup::run());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Oxide's setup program is for Windows.");
}

#[cfg(windows)]
mod setup {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use anyhow::{Context, Result, bail};
    use oxide_setup::install::{self, InUse, Place, dialog};
    use oxide_setup::package::Package;
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
    use windows::Win32::UI::WindowsAndMessaging::{
        MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_RETRYCANCEL, MB_YESNO,
    };

    #[derive(Default)]
    struct Options {
        remove: bool,
        update: bool,
        quiet: bool,
        delete_profile: bool,
        wait: Option<u32>,
        package: Option<usize>,
        root: Option<PathBuf>,
    }

    /// The user doesn't want to.
    #[derive(Debug)]
    struct Cancelled;

    impl std::fmt::Display for Cancelled {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("cancelled")
        }
    }

    impl std::error::Error for Cancelled {}

    /// It went wrong, and the user knows.
    #[derive(Debug)]
    struct Told(i32);

    impl std::fmt::Display for Told {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("it was said before")
        }
    }

    impl std::error::Error for Told {}

    pub fn run() -> i32 {
        // Libraries only from Windows' own folder, whatever lies beside this program.
        // SAFETY: a plain call.
        let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let mut quiet = false;
        let result = options().and_then(|o| {
            quiet = o.quiet;
            act(&o)
        });
        match result {
            Ok(()) => 0,
            Err(e) if e.is::<Cancelled>() => 3,
            Err(e) => {
                if let Some(Told(code)) = e.downcast_ref() {
                    return *code;
                }
                if !quiet {
                    dialog(&format!("That didn't work: {e:#}."), MB_ICONERROR);
                }
                if e.is::<InUse>() { 2 } else { 1 }
            }
        }
    }

    fn options() -> Result<Options> {
        let mut o = Options::default();
        let mut args = std::env::args_os().skip(1);
        while let Some(a) = args.next() {
            match a.to_str() {
                Some("--remove") => o.remove = true,
                Some("--update") => o.update = true,
                Some("--quiet") => o.quiet = true,
                Some("--delete-profile") => o.delete_profile = true,
                Some("--wait") => o.wait = Some(args.next().and_then(|v| v.to_str()?.parse().ok()).context("--wait needs a number")?),
                Some("--package") => {
                    o.package = Some(args.next().and_then(|v| v.to_str()?.parse().ok()).context("--package needs a handle")?);
                }
                Some("--root") => o.root = Some(args.next().context("--root needs a folder")?.into()),
                _ => bail!("{} means nothing here", a.display()),
            }
        }
        Ok(o)
    }

    /// What to install: the file the browser has checked and held open since, so that nobody
    /// could put another one in its place. Without a browser, it is this program's own.
    fn package(o: &Options, me: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        let Some(h) = o.package else { return std::fs::File::open(me) };
        // SAFETY: the handle was made for this process, and nothing else here uses it. If it is
        // none, reading fails.
        let f = unsafe { std::fs::File::from_raw_handle(h as _) };
        // The browser that is started afterwards doesn't get it.
        // SAFETY: a plain call.
        unsafe { SetHandleInformation(HANDLE(f.as_raw_handle()), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }?;
        Ok(f)
    }

    fn act(o: &Options) -> Result<()> {
        let place = match &o.root {
            Some(r) => Place::within(r)?,
            None => Place::usual()?,
        };
        if let Some(pid) = o.wait {
            install::wait_for(pid, Duration::from_secs(60));
        }
        let _alone = install::alone(&place)?;
        let me = std::env::current_exe()?;
        let file = package(o, &me);
        // The one in Oxide's folder has nothing to install. Any other without a package was
        // damaged on its way, and must not take Oxide away for that.
        let installed =
            std::fs::canonicalize(&place.dir).ok().zip(std::fs::canonicalize(&me).ok()).is_some_and(|(d, m)| m.parent() == Some(&d));
        if o.remove || (installed && !o.quiet && !o.update) {
            return remove(o, &place);
        }
        let done = file
            .map_err(Into::into)
            .and_then(|f| Package::open(std::io::BufReader::new(f)))
            .and_then(|p| p.context("this setup program is damaged; download it again"))
            .and_then(|p| add(o, &place, p));
        if !o.update {
            return done;
        }
        // The user was in the middle of something: they get their browser back, whichever.
        match done {
            // If they didn't close its other windows, it is still open.
            Err(e) if o.quiet || e.is::<Cancelled>() => Err(e),
            Ok(()) if o.quiet => Ok(()),
            Ok(()) => open_browser(&place),
            Err(e) => {
                dialog(&format!("Oxide couldn't be updated: {e:#}.\n\nThe version you have still works."), MB_ICONWARNING);
                let _ = open_browser(&place);
                Err(Told(if e.is::<InUse>() { 2 } else { 1 }).into())
            }
        }
    }

    /// Does `f`; while Oxide is open, asks the user to close it.
    fn closed<T>(quiet: bool, mut f: impl FnMut() -> Result<T>) -> Result<T> {
        loop {
            match f() {
                Err(e) if e.is::<InUse>() && !quiet => {
                    if !dialog("Oxide is open. Close all its windows, then choose Retry.", MB_RETRYCANCEL | MB_ICONWARNING) {
                        return Err(Cancelled.into());
                    }
                }
                r => return r,
            }
        }
    }

    fn open_browser(place: &Place) -> Result<()> {
        let mut c = Command::new(place.browser());
        if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| Path::new(h).is_dir()) {
            c.current_dir(home);
        }
        c.spawn().context("Oxide can't be started")?;
        Ok(())
    }

    fn add<F: std::io::Read + std::io::Seek>(o: &Options, place: &Place, mut p: Package<F>) -> Result<()> {
        let had = place.installed();
        if let Some(had) = had.filter(|h| *h > p.version) {
            // An older version may not understand what a newer one saved.
            bail!("Oxide {had} is installed, which is newer than {}", p.version);
        }
        if !o.quiet && !o.update {
            let what = match had {
                Some(h) if h == p.version => format!("Oxide {h} is installed. Install it again?"),
                Some(h) => format!("Update Oxide from {h} to {}?", p.version),
                None => format!("Install Oxide {}?\n\nIt is installed for you only, in\n{}", p.version, place.dir.display()),
            };
            if !dialog(&what, MB_YESNO | MB_ICONQUESTION) {
                return Err(Cancelled.into());
            }
        }
        closed(o.quiet, || install::install(place, &mut p))?;
        let done = format!(
            "Oxide {} is installed. Open it now?\n\nTo open the links of other programs in it, choose it in Oxide's settings.",
            p.version
        );
        if !o.quiet && !o.update && dialog(&done, MB_YESNO | MB_ICONINFORMATION) {
            open_browser(place)?;
        }
        Ok(())
    }

    fn remove(o: &Options, place: &Place) -> Result<()> {
        if !place.dir.join(oxide_setup::SETUP).exists() {
            bail!("Oxide isn't installed for you");
        }
        if !o.quiet && !dialog("Remove Oxide from this computer?", MB_YESNO | MB_ICONQUESTION) {
            return Err(Cancelled.into());
        }
        let ask = "Delete your Oxide profile too?\n\nIt has your passwords, bookmarks, history, open tabs, cookies and saved settings. This can't be undone: export your passwords first if you need them.\n\nFiles you downloaded stay either way.";
        let profile =
            if o.quiet { o.delete_profile } else { place.profile.exists() && dialog(ask, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) };
        let mut clean = closed(o.quiet, || install::remove(place))?;
        if profile {
            clean &= install::remove_profile(place)?;
        }
        if !o.quiet {
            let more = if clean { "" } else { "\n\nIts folders have other files in them, which were left there." };
            dialog(&format!("Oxide was removed.{more}"), MB_ICONINFORMATION);
        }
        install::vanish(place)
    }
}
