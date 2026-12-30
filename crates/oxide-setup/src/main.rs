//! Oxide's setup program. With a package behind it, it installs or updates Oxide; without,
//! as it lies in Oxide's folder, it removes it, and changes versions for the browser.
//!
//! ```text
//! OxideSetup.exe [--quiet [--dir <folder>] [--no-menu] [--desktop] [--updates <how>]] [--root <dir>]
//!                                                     installs, or updates
//! OxideSetup.exe --update --wait <pid> [--package <handle>] [--root <dir>]
//!                                                     updates, for a browser before 0.3.0, which
//!                                                     has checked the file that is open there
//! setup.exe --remove [--quiet [--delete-profile]] [--root <dir>]
//! setup.exe --switch --wait <pid> [--root <dir>] [--then <argument>...]
//!                                                     puts the version in place that the browser
//!                                                     made ready, then opens Oxide
//! setup.exe --watch --wait <pid> [--root <dir>]       takes a new version back if it fails
//! setup.exe --back --wait <pid> [--root <dir>] [--then <argument>...]
//!                                                     takes it back now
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
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::{BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{Context, Result, bail, ensure};
    use oxide_setup::install::{self, Choices, Ended, InUse, Place};
    use oxide_setup::package::Package;
    use oxide_setup::release::{Version, built_in_keys};
    use oxide_setup::trial::Trial;
    use oxide_setup::window::flow::{Installing, Removing, is_way};
    use oxide_setup::{browser, start, window};
    use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};

    /// How long the other windows may take to close, when all do.
    const CLOSING: Duration = Duration::from_secs(20);
    /// How long another setup program may take, when nobody is there to try again.
    const ANOTHER: Duration = Duration::from_secs(60);
    /// How long a new version may take to show a window.
    const SHOWING: u32 = 90;

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum What {
        #[default]
        Install,
        Remove,
        Update,
        Switch,
        Watch,
        Back,
    }

    #[derive(Default)]
    struct Options {
        what: What,
        quiet: bool,
        delete_profile: bool,
        wait: Option<u32>,
        package: Option<usize>,
        root: Option<PathBuf>,
        dir: Option<String>,
        no_menu: bool,
        desktop: bool,
        updates: Option<String>,
        then: Option<Vec<OsString>>,
    }

    /// Nobody is there to read of it.
    impl Options {
        fn silent(&self) -> bool {
            self.quiet || matches!(self.what, What::Switch | What::Watch | What::Back)
        }
    }

    pub fn run() -> i32 {
        // Libraries only from Windows' own folder, whatever lies beside this program.
        // SAFETY: a plain call.
        let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let mut silent = false;
        let result = options().and_then(|o| {
            silent = o.silent();
            act(o)
        });
        result.unwrap_or_else(|e| {
            if silent {
                // For whoever started it from a script and keeps what it says.
                let _ = writeln!(std::io::stderr(), "{e:#}");
            } else {
                let _ = window::tell("That didn't work", &format!("{e:#}."));
            }
            if e.is::<InUse>() { 2 } else { 1 }
        })
    }

    fn options() -> Result<Options> {
        let mut o = Options::default();
        let mut args = std::env::args_os().skip(1);
        while let Some(a) = args.next() {
            let mut number =
                |what: &str| args.next().and_then(|v| v.to_str()?.parse().ok()).with_context(|| format!("{what} needs a number"));
            match a.to_str() {
                Some("--remove") => o.what = What::Remove,
                Some("--update") => o.what = What::Update,
                Some("--switch") => o.what = What::Switch,
                Some("--watch") => o.what = What::Watch,
                Some("--back") => o.what = What::Back,
                Some("--quiet") => o.quiet = true,
                Some("--delete-profile") => o.delete_profile = true,
                Some("--wait") => o.wait = Some(number("--wait")? as u32),
                Some("--package") => o.package = Some(number("--package")?),
                Some("--root") => o.root = Some(args.next().context("--root needs a folder")?.into()),
                Some("--dir") => o.dir = Some(args.next().and_then(|d| d.into_string().ok()).context("--dir needs a folder")?),
                Some("--no-menu") => o.no_menu = true,
                Some("--desktop") => o.desktop = true,
                Some("--updates") => {
                    let how = args.next().and_then(|d| d.into_string().ok()).filter(|h| is_way(h));
                    o.updates = Some(how.context("--updates needs one of auto, ask, tell and never")?);
                }
                // All that follows is for the browser.
                Some("--then") => {
                    o.then = Some(args.collect());
                    break;
                }
                _ => bail!("{} means nothing here", a.display()),
            }
        }
        Ok(o)
    }

    /// What to install: the file the browser has checked and held open since, so that nobody
    /// could put another one in its place. Without a browser, it is this program's own.
    fn package(o: &Options, me: &Path) -> std::io::Result<File> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        let Some(h) = o.package else { return File::open(me) };
        // SAFETY: the handle was made for this process, and nothing else here uses it. If it is
        // none, reading fails.
        let f = unsafe { File::from_raw_handle(h as _) };
        // The browser that is started afterwards doesn't get it.
        // SAFETY: a plain call.
        unsafe { SetHandleInformation(HANDLE(f.as_raw_handle()), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }?;
        Ok(f)
    }

    fn act(o: Options) -> Result<i32> {
        let mut place = match &o.root {
            Some(r) => Place::within(r)?,
            None => Place::usual()?,
        };
        if o.what == What::Watch {
            return watch(&place, o.wait.context("--watch needs --wait")?);
        }
        if let Some(pid) = o.wait {
            install::wait_for(pid, Duration::from_secs(60));
        }
        let _alone = install::alone(&place, if o.silent() { ANOTHER } else { Duration::ZERO })?;
        match o.what {
            What::Switch => return switch(&place, o.then),
            What::Back => return back(&place, o.then),
            _ => {}
        }
        let me = std::env::current_exe()?;
        let file = package(&o, &me);
        // The one in Oxide's folder has nothing to install. Any other without a package was
        // damaged on its way, and must not take Oxide away for that.
        let installed =
            std::fs::canonicalize(&place.dir).ok().zip(std::fs::canonicalize(&me).ok()).is_some_and(|(d, m)| m.parent() == Some(&d));
        if o.what == What::Remove || (installed && !o.quiet && o.what != What::Update) {
            return remove(&o, place);
        }
        let opened = file.map_err(Into::into).and_then(|f| Package::open(BufReader::new(f)));
        let package = opened.and_then(|p| p.context("this setup program is damaged; download it again"));
        if o.what == What::Update {
            let done = package.and_then(|p| {
                let had = newer(&place, p.version)?;
                add(&place, &Mutex::new(p), None, had, &|_| {})
            });
            return updated(&o, &place, done);
        }
        let p = package?;
        let (version, had) = (p.version, newer(&place, p.version)?);
        let mut choices = Choices::default();
        if had.is_some() {
            [choices.menu, choices.desktop] = install::has_shortcuts(&place);
        }
        if o.quiet {
            if let Some(d) = &o.dir {
                ensure!(had.is_none(), "Oxide is installed already, in {}", place.dir.display());
                place = place.in_folder(d)?;
            }
            choices.menu &= !o.no_menu;
            choices.desktop |= o.desktop;
            let said = o.no_menu || o.desktop || o.updates.is_some();
            choices.updates = o.updates;
            let p = Mutex::new(p);
            add(&place, &p, (had.is_none() || said).then_some(&choices), had, &|_| {})?;
            return Ok(0);
        }
        let p = Mutex::new(p);
        let install = Arc::new(move |place: &Place, c: Option<&Choices>, step: &dyn Fn(f32)| add(place, &p, c, had, step));
        let open = Box::new(|place: &Place, choose: bool| {
            let _ = open_browser(place, &[], false);
            if choose && place.root().is_none() {
                let _ = browser::open_choice();
            }
        });
        let result = Rc::default();
        window::run(Installing::new(place, version, had, choices, install, open, Rc::clone(&result)))?;
        Ok(result.get())
    }

    /// The version there is, if `new` may take its place.
    fn newer(place: &Place, new: Version) -> Result<Option<Version>> {
        let had = place.installed();
        if let Some(had) = had.filter(|h| *h > new) {
            // An older version may not understand what a newer one saved.
            bail!("Oxide {had} is installed, which is newer than {new}");
        }
        Ok(had)
    }

    /// Installs, and has the new browser say that it runs.
    fn add(
        place: &Place,
        p: &Mutex<Package<BufReader<File>>>,
        choices: Option<&Choices>,
        had: Option<Version>,
        step: &dyn Fn(f32),
    ) -> Result<()> {
        let mut p = p.lock().map_err(|_| anyhow::anyhow!("something in the setup program is broken"))?;
        install::install(place, &mut p, &|f| step(f * 0.9))?;
        if let Some(c) = choices {
            install::choose(place, c)?;
        }
        let runs = install::self_test(place);
        if let (Err(e), Some(had)) = (&runs, had)
            && Trial::read(&place.dir).is_some()
        {
            let why = format!("{e:#}");
            install::go_back(place, Duration::from_secs(5))?;
            bail!("Oxide {} doesn't run on this computer ({why}), so {had} was put back", p.version);
        }
        runs?;
        step(1.0);
        Ok(())
    }

    /// After an update for an older browser: the user was in the middle of something, and gets
    /// their browser back, whichever.
    fn updated(o: &Options, place: &Place, done: Result<()>) -> Result<i32> {
        match done {
            // If they didn't close its other windows, it is still open.
            Err(e) if o.quiet => Err(e),
            Ok(()) if o.quiet => Ok(0),
            Ok(()) => open_browser(place, &[], false).map(|()| 0),
            Err(e) => {
                window::tell("Oxide couldn't be updated", &format!("{e:#}. The version you have still works."))?;
                let _ = open_browser(place, &[], false);
                Ok(if e.is::<InUse>() { 2 } else { 1 })
            }
        }
    }

    /// `done`: the browser needn't do anything about versions this time.
    fn open_browser(place: &Place, args: &[OsString], done: bool) -> Result<()> {
        let mut c = Command::new(place.browser());
        c.args(args);
        if done {
            c.env(start::DONE, "1");
        }
        if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| Path::new(h).is_dir()) {
            c.current_dir(home);
        }
        c.spawn().context("Oxide can't be started")?;
        Ok(())
    }

    fn switch(place: &Place, then: Option<Vec<OsString>>) -> Result<i32> {
        let result = install::switch(place, &built_in_keys(), CLOSING).and_then(|_| {
            if install::self_test(place).is_err() {
                install::go_back(place, CLOSING)?;
                bail!("the new version doesn't run here");
            }
            Ok(())
        });
        // Whatever came of it, the user wanted to browse.
        if let Some(args) = then {
            open_browser(place, &args, result.is_err())?;
        }
        result.map(|()| 0)
    }

    fn back(place: &Place, then: Option<Vec<OsString>>) -> Result<i32> {
        let result = install::go_back(place, CLOSING);
        if let Ok((back, failed)) = &result {
            say_back(*back, *failed);
        }
        if let Some(args) = then {
            open_browser(place, &args, true)?;
        }
        result.map(|_| 0)
    }

    /// Browsers since 0.3.0 say it themselves, in their window.
    fn say_back(back: Version, failed: Version) {
        if back < Version(0, 3, 0) {
            std::thread::spawn(move || {
                let text = format!("So you have {back} again, with your tabs, passwords and settings as they were before.");
                window::tell(&format!("Oxide {failed} didn't start"), &text)
            });
            // (The browser is opened meanwhile.)
        }
    }

    /// Looks after the first start of a new version.
    fn watch(place: &Place, pid: u32) -> Result<i32> {
        let running = install::Watched::open(pid);
        let mut seconds = 0;
        let failed = loop {
            let Some(t) = Trial::read(&place.dir).filter(|t| !t.back) else { return Ok(0) };
            match running.as_ref().map_or(Ended::Badly, |r| r.wait(Duration::from_secs(1))) {
                // It has just begun, and this program has, too: it may have proved itself since.
                Ended::Badly => break Trial::read(&place.dir).is_some(),
                Ended::Well => return Ok(0),
                Ended::Not => {}
            }
            // (Counted, not read from a clock: the computer may sleep.)
            seconds += u32::from(!t.shown);
            if seconds >= SHOWING {
                running.as_ref().inspect(|r| r.end());
                break true;
            }
        };
        // As Windows shuts down it ends everyone.
        // SAFETY: a plain call.
        if !failed || unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0 {
            return Ok(0);
        }
        let _alone = install::alone(place, ANOTHER)?;
        back(place, Some(Vec::new()))
    }

    fn remove(o: &Options, place: Place) -> Result<i32> {
        ensure!(place.dir.join(oxide_setup::SETUP).exists(), "Oxide isn't installed for you");
        let to = place.clone();
        let remove = move |profile: bool| {
            // (Once more after the profile failed: Oxide itself is gone by then.)
            let mut clean = install::remove(&to)?;
            if profile {
                clean &= install::remove_profile(&to)?;
            }
            Ok(clean)
        };
        let result = Rc::default();
        if o.quiet {
            remove(o.delete_profile)?;
        } else {
            window::run(Removing::new(place.clone(), Arc::new(remove), Rc::clone(&result)))?;
        }
        if result.get() == 0 {
            install::vanish(&place)?;
        }
        Ok(result.get())
    }
}
