//! What the process of a window does about new versions, as it starts and as it ends.
//!
//! - A version that is ready is put in place while nothing of Oxide runs: as the last window
//!   closes, or at the next start, before there is a window. `Next\setup.exe` does it.
//! - A version on trial is watched ([`crate::trial`]).
//!
//! In an Oxide that isn't installed all of this does nothing. In one that is, it costs a
//! start two looks at files that aren't there, and a lock.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::SETUP;
use crate::release::Version;

/// After it was started so, it is a window's process for as long as this is.
struct Running {
    dir: PathBuf,
    /// Held as long as it runs.
    lock: std::sync::Mutex<Option<File>>,
    trial: std::sync::atomic::AtomicBool,
    /// It is the first window, not one that another opened.
    first: bool,
    /// It opens again once it has ended.
    again: std::sync::atomic::AtomicBool,
    /// The version that was taken back just now.
    back: Option<Version>,
}

/// What comes of a start.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Go,
    /// The setup program goes on, and opens Oxide with the same arguments when it is done.
    Leave,
}

static RUNNING: std::sync::OnceLock<Running> = std::sync::OnceLock::new();

/// The setup program tells the Oxide it opens that it has done, or tried, all there is.
pub const DONE: &str = "OXIDE_SETUP_DONE";

/// The folder this Oxide is installed in, if it is.
pub fn installed_in() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    dir.join(SETUP).exists().then_some(dir)
}

/// Whether this is a new version that hasn't proved itself yet.
pub fn on_trial() -> bool {
    RUNNING.get().is_some_and(|r| r.trial.load(std::sync::atomic::Ordering::SeqCst))
}

/// Whether this is the window that says what concerns all of them.
pub fn is_first() -> bool {
    RUNNING.get().is_some_and(|r| r.first)
}

/// The user wants the next version now: Oxide opens again after [`end`].
pub fn open_again() {
    if let Some(r) = RUNNING.get() {
        r.again.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The version that didn't work here, if this one has just come back in its place.
pub fn taken_back() -> Option<Version> {
    RUNNING.get()?.back
}

/// How new versions come, as it was chosen while installing: once, for the first start.
pub fn chosen_updates() -> Option<String> {
    take_choice(&RUNNING.get()?.dir)
}

fn take_choice(dir: &Path) -> Option<String> {
    let file = dir.join(crate::CHOICES);
    let text = std::fs::read_to_string(&file).ok()?;
    // (Gone first: what can't be removed would count at every start.)
    std::fs::remove_file(&file).ok()?;
    text.lines().find_map(|l| l.strip_prefix("updates ")).map(str::to_string)
}

/// What is to be done before a window opens.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum First {
    /// Nothing. `trial`: it is watched, as a new version.
    Open { trial: bool },
    /// It is taken back, or that has to be finished.
    GoBack,
    /// The next version is put in place.
    Switch,
    /// What is known of a trial is about a version that isn't here.
    Tidy,
}

/// `begins`: the user started it, not another window.
pub(crate) fn first(dir: &Path, me: Version, begins: bool, done: bool) -> First {
    use crate::trial::{MOST_STARTS, Trial};
    match Trial::read(dir) {
        Some(t) if t.back && !done => First::GoBack,
        Some(t) if t.to == me && !t.back => match t.starts >= MOST_STARTS && begins && !done {
            true => First::GoBack,
            false => First::Open { trial: true },
        },
        _ if crate::stage::next(dir).join(crate::NOTE).exists() && begins && !done => First::Switch,
        Some(t) if !t.back => First::Tidy,
        _ => First::Open { trial: false },
    }
}

#[cfg(windows)]
mod system {
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::install::{Place, forget_kept, hold_checked, prove};
    use crate::release::{built_in_keys, this_version};
    use crate::stage;
    use crate::trial::{self, Trial};

    /// Runs the setup program that is right for `what`, which waits for this process to end.
    fn setup(dir: &Path, what: &str, then: Option<&[OsString]>) -> anyhow::Result<()> {
        let mut program = dir.join(SETUP);
        // The next version's own puts it in place, once it is known to be Oxide's. Nobody can
        // put another there until it runs.
        let mut held = None;
        if what == "--switch"
            && let Some((edition, _)) = stage::ready(dir, &built_in_keys())
        {
            let there = stage::next(dir).join(SETUP);
            if there.exists() {
                let want = edition.file(SETUP).expect("a note has one");
                held = Some(hold_checked(&there, want)?);
                program = there;
            }
        }
        let mut c = Command::new(program);
        c.arg(what).arg("--wait").arg(std::process::id().to_string());
        if let Some(root) = Place::of(dir)?.root() {
            c.arg("--root").arg(root);
        }
        if let Some(args) = then {
            c.arg("--then").args(args);
        }
        // Not Oxide's folder: it would be in use.
        c.current_dir(std::env::temp_dir()).spawn()?;
        drop(held);
        Ok(())
    }

    /// Before anything else a window's process does. `args`: what it was started with;
    /// `profile`: the one it will open.
    pub fn begin(args: &[OsString], begins: bool, profile: Option<&Path>) -> Start {
        let done = std::env::var_os(DONE).is_some();
        if done {
            // Those it starts begin anew.
            // SAFETY: the program has just started, and has no other thread.
            unsafe { std::env::remove_var(DONE) };
        }
        let Some(dir) = installed_in() else { return Start::Go };
        // While its files are being changed it waits: soon this program may be another one.
        let mut lock = trial::running(&dir, Duration::from_secs(60));
        let me = this_version();
        let what = first(&dir, me, begins, done);
        let mut trial = false;
        match what {
            First::GoBack | First::Switch => {
                drop(lock.take());
                // With other windows open, that has to wait. (Theirs is this very version.)
                if let Ok(Some(alone)) = trial::alone(&dir, Duration::ZERO) {
                    drop(alone);
                    let what = if what == First::Switch { "--switch" } else { "--back" };
                    match setup(&dir, what, Some(args)) {
                        Ok(()) => return Start::Leave,
                        Err(e) => {
                            say(&format!("the setup program can't be started: {e:#}"));
                            if what == "--switch" {
                                let _ = stage::clear(&dir);
                            }
                        }
                    }
                } else {
                    trial = Trial::read(&dir).is_some_and(|t| t.to == me && !t.back);
                }
                lock = trial::running(&dir, Duration::from_secs(60));
            }
            First::Tidy => drop(prove(&dir)),
            First::Open { trial: true } => {
                trial = true;
                let changed = Trial::change(&dir, |t| {
                    t.starts += u32::from(begins);
                    if let Some(p) = profile.filter(|p| !t.profiles.iter().any(|q| q == p)) {
                        // (Before it is noted, and before anything in it changes.)
                        forget_kept(p);
                        t.add_profile(p);
                    }
                });
                if let Err(e) = changed {
                    say(&format!("the new version's start can't be noted: {e:#}"));
                }
                if begins && let Err(e) = setup(&dir, "--watch", None) {
                    say(&format!("nobody watches the new version: {e:#}"));
                }
            }
            First::Open { trial: false } => {}
        }
        let back = trial::refused(&dir).filter(|v| done && !trial && *v != me);
        let running = Running {
            dir,
            lock: std::sync::Mutex::new(lock),
            trial: AtomicBool::new(trial),
            first: begins,
            again: AtomicBool::new(false),
            back,
        };
        let _ = RUNNING.set(running);
        Start::Go
    }

    /// (There is no log yet.)
    fn say(what: &str) {
        eprintln!("{what}");
    }

    /// A window is there.
    pub fn shown() {
        if let Some(r) = RUNNING.get().filter(|_| on_trial()) {
            let _ = Trial::change(&r.dir, |t| t.shown = true);
        }
    }

    /// The new version works: the one before isn't needed any more. Takes a moment.
    pub fn proved() {
        if let Some(r) = RUNNING.get()
            && r.trial.swap(false, Ordering::SeqCst)
            && let Err(e) = prove(&r.dir)
        {
            say(&format!("the end of the trial can't be noted: {e:#}"));
        }
    }

    /// As the process ends well, and all it had to save is saved.
    pub fn end() {
        let Some(r) = RUNNING.get() else { return };
        let again = r.again.load(Ordering::SeqCst);
        // (Whatever comes in between, the user gets their browser back.)
        let open = || {
            if again && let Ok(me) = std::env::current_exe() {
                let _ = Command::new(me).env(DONE, "1").spawn();
            }
        };
        if on_trial() {
            // It ended well, even if there was nothing to see: it was a link for another window.
            let _ = Trial::change(&r.dir, |t| t.starts = 0);
            return open();
        }
        if !stage::next(&r.dir).join(crate::NOTE).exists() {
            return open();
        }
        if let Ok(mut lock) = r.lock.lock() {
            lock.take();
        }
        let last = matches!(trial::alone(&r.dir, Duration::ZERO), Ok(Some(_)));
        if (last || again)
            && let Err(e) = setup(&r.dir, "--switch", again.then_some(&[]))
        {
            say(&format!("the setup program can't be started: {e:#}"));
            open();
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;

    pub fn begin(_: &[OsString], _: bool, _: Option<&Path>) -> Start {
        Start::Go
    }

    pub fn shown() {}
    pub fn proved() {}
    pub fn end() {}
}

pub use system::{begin, end, proved, shown};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trial::Trial;

    #[test]
    fn a_choice_counts_once() {
        let dir = std::env::temp_dir().join(format!("oxide-choice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(take_choice(&dir), None);
        std::fs::write(dir.join(crate::CHOICES), "updates ask\n").unwrap();
        assert_eq!((take_choice(&dir).as_deref(), take_choice(&dir)), (Some("ask"), None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_comes_before_a_window() {
        let dir = std::env::temp_dir().join(format!("oxide-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(crate::NEXT)).unwrap();
        let (old, new) = (Version(1, 0, 0), Version(1, 1, 0));
        let at = |me, begins, done| first(&dir, me, begins, done);
        assert_eq!(at(old, true, false), First::Open { trial: false });
        std::fs::write(dir.join(crate::NEXT).join(crate::NOTE), "x").unwrap();
        assert_eq!(at(old, true, false), First::Switch);
        assert_eq!(at(old, true, true), First::Open { trial: false }, "it was tried just now");
        assert_eq!(at(old, false, false), First::Open { trial: false }, "another window runs");
        std::fs::remove_file(dir.join(crate::NEXT).join(crate::NOTE)).unwrap();

        let mut t = Trial::new(old, new);
        t.write(&dir).unwrap();
        assert_eq!(at(new, true, false), First::Open { trial: true });
        assert_eq!(at(new, false, false), First::Open { trial: true }, "it keeps copies, too");
        assert_eq!(at(old, true, false), First::Tidy, "the change never came to be");
        t.starts = crate::trial::MOST_STARTS;
        t.write(&dir).unwrap();
        assert_eq!(at(new, true, false), First::GoBack);
        assert_eq!(at(new, false, false), First::Open { trial: true });
        assert_eq!(at(new, true, true), First::Open { trial: true }, "it couldn't be taken back");
        t.back = true;
        t.write(&dir).unwrap();
        for me in [old, new] {
            assert_eq!(at(me, true, false), First::GoBack, "what was begun is finished");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
