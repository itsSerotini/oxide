//! Oxide's passwords. Only the browser's process uses this; pages and their processes never
//! hear of what is in here.
//!
//! - [`store`]: Oxide's own, locked, in a file of its own.
//! - [`source`]: the one way to it and to other managers ([`keepassxc`]).
//! - [`keeper`]: the thread all of it is on.
//! - [`csv`]: what other browsers and managers export, and what Oxide does.
//! - [`sync`]: what is ready for an Oxide Account. There is none yet.

pub mod account;
pub mod csv;
pub mod keepassxc;
pub mod keeper;
pub mod lock;
pub mod make;
pub mod origin;
pub mod secret;
pub mod source;
pub mod store;
pub mod sync;
pub mod verify;

pub use origin::Origin;
pub use secret::Secret;
