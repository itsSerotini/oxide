//! A new version is on trial until it has shown that it works here. What is known of that
//! is in Oxide's folder:
//!
//! - `trial.txt`: which version, which one it follows, how often it was started, whether it
//!   showed a window, whether it is being taken back, and the profiles it has opened.
//! - `refused.txt`: a version that failed. It isn't taken again by itself.
//! - `running.lock`: every window's process holds it, shared; who changes Oxide's files
//!   holds it alone.
//!
//! Whoever writes `trial.txt` holds `trial.lock`, and puts a new file in its place in one step.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::release::Version;

const HEAD: &str = "oxide-trial 1";
pub const TRIAL: &str = "trial.txt";
pub const REFUSED: &str = "refused.txt";
pub const RUNNING: &str = "running.lock";
const LOCK: &str = "trial.lock";
/// Every file here, for who removes them.
pub(crate) const ALL: [&str; 6] = [TRIAL, "trial.new", REFUSED, "refused.new", RUNNING, LOCK];
/// So many starts that came to nothing are enough.
pub const MOST_STARTS: u32 = 3;
const MAX: u64 = 64 << 10;
const MAX_PROFILES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trial {
    pub from: Version,
    pub to: Version,
    /// It is being taken back: that has to be finished before anything else.
    pub back: bool,
    pub starts: u32,
    /// It has shown a window.
    pub shown: bool,
    pub profiles: Vec<PathBuf>,
}

fn read_text(p: &Path) -> Option<String> {
    let mut s = String::new();
    File::open(p).ok()?.take(MAX).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Puts a file there in one step.
fn write_text(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let part = dir.join(name).with_extension("new");
    let mut f = File::create(&part)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(part, dir.join(name))
}

impl Trial {
    pub fn new(from: Version, to: Version) -> Self {
        Self { from, to, back: false, starts: 0, shown: false, profiles: Vec::new() }
    }

    fn parse(s: &str) -> Option<Self> {
        let mut lines = s.lines();
        if lines.next() != Some(HEAD) {
            return None;
        }
        let mut field = |name: &str| lines.next()?.strip_prefix(name)?.strip_prefix(' ');
        let (from, to) = (field("from")?.parse().ok()?, field("to")?.parse().ok()?);
        let (back, starts, shown) = (field("back")? == "1", field("starts")?.parse().ok()?, field("shown")? == "1");
        // (Whole paths only: a folder that depends on where one is isn't what was meant.)
        let profiles = lines.filter_map(|l| l.strip_prefix("profile ").map(PathBuf::from)).filter(|p| p.is_absolute());
        Some(Self { from, to, back, starts, shown, profiles: profiles.take(MAX_PROFILES).collect() })
    }

    fn text(&self) -> String {
        let mut s = format!(
            "{HEAD}\nfrom {}\nto {}\nback {}\nstarts {}\nshown {}\n",
            self.from,
            self.to,
            u8::from(self.back),
            self.starts,
            u8::from(self.shown)
        );
        for p in self.profiles.iter().filter_map(|p| p.to_str()) {
            s += &format!("profile {p}\n");
        }
        s
    }

    /// The trial in Oxide's folder, if there is one.
    pub fn read(dir: &Path) -> Option<Self> {
        Self::parse(&read_text(&dir.join(TRIAL))?)
    }

    pub fn write(&self, dir: &Path) -> Result<()> {
        write_text(dir, TRIAL, &self.text()).context("what is known of the new version can't be written")
    }

    /// Changes what is known, whoever else does so just now. `None`: there is no trial.
    pub fn change(dir: &Path, f: impl FnOnce(&mut Self)) -> Result<Option<Self>> {
        let lock = open_lock(dir, LOCK)?;
        lock.lock()?;
        let Some(mut t) = Self::read(dir) else { return Ok(None) };
        let before = t.clone();
        f(&mut t);
        if t != before {
            t.write(dir)?;
        }
        Ok(Some(t))
    }

    pub fn end(dir: &Path) -> std::io::Result<()> {
        crate::gone(fs::remove_file(dir.join(TRIAL)))
    }

    /// Another profile the new version opens.
    pub fn add_profile(&mut self, p: &Path) {
        if p.is_absolute() && p.to_str().is_some_and(|s| !s.contains(['\n', '\r'])) && !self.profiles.iter().any(|q| q == p) {
            self.profiles.push(p.to_path_buf());
        }
    }
}

/// The version that didn't work here.
pub fn refused(dir: &Path) -> Option<Version> {
    read_text(&dir.join(REFUSED))?.trim().parse().ok()
}

pub fn refuse(dir: &Path, v: Version) -> std::io::Result<()> {
    write_text(dir, REFUSED, &format!("{v}\n"))
}

pub fn forgive(dir: &Path) -> std::io::Result<()> {
    crate::gone(fs::remove_file(dir.join(REFUSED)))
}

fn open_lock(dir: &Path, name: &str) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name))
}

fn waiting(most: Duration, mut lock: impl FnMut() -> Result<(), TryLockError>) -> bool {
    let until = Instant::now() + most;
    loop {
        match lock() {
            Ok(()) => return true,
            Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return false,
        }
    }
}

/// For a window's process: Oxide runs for as long as this is held. `None` if its files are
/// still being changed after `most`.
pub fn running(dir: &Path, most: Duration) -> Option<File> {
    let f = open_lock(dir, RUNNING).ok()?;
    waiting(most, || f.try_lock_shared()).then_some(f)
}

/// For who changes Oxide's files: nothing of Oxide runs, nor starts. `None` if it does.
pub fn alone(dir: &Path, most: Duration) -> std::io::Result<Option<File>> {
    let f = open_lock(dir, RUNNING)?;
    Ok(waiting(most, || f.try_lock()).then_some(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("oxide-trial-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn what_is_written_is_read() {
        let d = dir("text");
        assert_eq!(Trial::read(&d), None);
        assert_eq!(Trial::change(&d, |t| t.starts += 1).unwrap(), None, "and none comes of a change");
        let mut t = Trial::new(Version(0, 3, 0), Version(0, 3, 1));
        t.add_profile(&d.join("Zoë & co"));
        t.add_profile(&d.join("Zoë & co"));
        t.add_profile(Path::new("somewhere"));
        assert_eq!(t.profiles.len(), 1);
        t.write(&d).unwrap();
        assert_eq!(Trial::read(&d), Some(t));
        // Several at once: none is lost.
        std::thread::scope(|s| (0..8).for_each(|_| drop(s.spawn(|| Trial::change(&d, |t| t.starts += 1).unwrap()))));
        assert_eq!(Trial::read(&d).unwrap().starts, 8);
        for bad in ["", "oxide-trial 1\nfrom 1.2\n", "oxide-trial 2\n", "oxide-trial 1\nfrom 0.3.0\nto 0.3.1\nback 0\nstarts x\nshown 0\n"]
        {
            fs::write(d.join(TRIAL), bad).unwrap();
            assert_eq!(Trial::read(&d), None, "{bad:?}");
        }
        refuse(&d, Version(1, 2, 3)).unwrap();
        assert_eq!(refused(&d), Some(Version(1, 2, 3)));
        forgive(&d).unwrap();
        forgive(&d).unwrap();
        assert_eq!(refused(&d), None);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn files_change_only_while_nothing_runs() {
        let d = dir("locks");
        let short = Duration::from_millis(60);
        let (a, b) = (running(&d, short).unwrap(), running(&d, short).unwrap());
        assert!(alone(&d, short).unwrap().is_none());
        drop((a, b));
        let changing = alone(&d, short).unwrap().unwrap();
        assert!(running(&d, short).is_none() && alone(&d, short).unwrap().is_none());
        std::thread::scope(|s| {
            let waits = s.spawn(|| running(&d, Duration::from_secs(20)).is_some());
            std::thread::sleep(short);
            drop(changing);
            assert!(waits.join().unwrap(), "whoever starts meanwhile waits for it");
        });
        fs::remove_dir_all(d).unwrap();
    }
}
