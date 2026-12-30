//! Installing, updating and removing Oxide on Windows, for one user and without an
//! administrator.
//!
//! - [`package`]: what a setup program carries: Oxide's files, behind its own code.
//! - [`release`]: the signed notes that say which package is the newest one.
//! - [`delta`]: what is different between two versions, to download only that.
//! - [`stage`]: the next version, made ready beside the one in use.
//! - [`trial`]: a new version has to prove itself, or the one before comes back.
//! - [`install`]: putting the files in place, and taking them away again.
//! - [`start`]: what a window's process does about all this as it starts and ends.
//! - [`browser`]: being one of the browsers the user can choose for links.
//! - [`window`]: the setup program's window.
//!
//! How it fits together: `HANDOFF.md`, "Phase 27".

use std::path::Path;

#[cfg(windows)]
pub mod browser;
pub mod delta;
#[cfg(windows)]
pub mod install;
pub mod metered;
pub mod package;
pub mod release;
pub mod stage;
pub mod start;
pub mod trial;
#[cfg(windows)]
pub mod window;

pub const BROWSER: &str = "oxide.exe";
/// The setup program itself, without a package: it stays, to remove Oxide.
pub const SETUP: &str = "setup.exe";
/// All that is ever installed. A file a later version drops must stay in this list. The
/// browser comes last: with it, a version is there.
pub const FILES: [&str; 5] = [SETUP, "LICENSE.txt", "V8.txt", "THIRD-PARTY.txt", BROWSER];
/// Where the browser puts what it downloads of a new version, in Oxide's folder.
pub const UPDATES: &str = "Updates";
/// The files of the next version.
pub const NEXT: &str = "Next";
/// The browser of the version before, while the new one is on trial.
pub const PREVIOUS: &str = "Previous";
/// The signed note about the version in [`NEXT`], and its name where it is published.
pub const NOTE: &str = "OxideRelease.txt";
/// What was chosen while installing, for the browser's first start.
pub const CHOICES: &str = "choices.txt";

/// The lock of the window that downloads a new version, in [`UPDATES`].
pub const GETTING: &str = "getting.lock";

/// Whether `name` is of something the browser got to become another version.
pub fn is_update(name: &str) -> bool {
    name.starts_with("oxide-") && (name.ends_with(".exe") || name.ends_with(".part") || name.ends_with(".patch"))
}

fn gone(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Whether a folder is really there, and not a link to another one: what that has in it
/// isn't Oxide's.
fn own_folder(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Removes a folder that is empty. For a link to one, only the link goes; for one to a folder
/// that still has something in it, nothing does (Windows would take the link away).
fn remove_empty(dir: &Path) {
    if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none()) {
        let _ = std::fs::remove_dir(dir);
    }
}
