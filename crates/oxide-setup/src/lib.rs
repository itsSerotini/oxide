//! Installing, updating and removing Oxide on Windows, for one user and without an
//! administrator.
//!
//! - [`package`]: what a setup program carries: Oxide's files, behind its own code.
//! - [`release`]: the signed note that says which package is the newest one.
//! - [`install`]: putting the files in place, and taking them away again.
//! - [`browser`]: being one of the browsers the user can choose for links.

#[cfg(windows)]
pub mod browser;
#[cfg(windows)]
pub mod install;
pub mod package;
pub mod release;

pub const BROWSER: &str = "oxide.exe";
/// The setup program itself, without a package: it stays, to remove Oxide.
pub const SETUP: &str = "setup.exe";
/// Where the browser puts the package of a new version, in Oxide's folder.
pub const UPDATES: &str = "Updates";

/// Whether `name` is of a package the browser got.
pub fn is_update(name: &str) -> bool {
    name.starts_with("oxide-") && (name.ends_with(".exe") || name.ends_with(".part"))
}
