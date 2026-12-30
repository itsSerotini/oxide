//! The snapshot `build.rs` made: V8 starts from it, with the web APIs already built.
//!
//! V8's isolates share their read-only heap, so a process uses the snapshot for all of them
//! or for none. Without it (another V8, other flags) pages run the scripts themselves:
//! slower, and the same otherwise.

use std::borrow::Cow;
use std::ffi::c_void;
use std::sync::LazyLock;

use v8::{ExternalReference, MapFnTo};

use super::start::{Callbacks, Kind};
use super::{all_collection, native, realms};
use crate::{natives, worker};

#[repr(C, align(16))]
struct Aligned<T: ?Sized>(T);
static BLOB: &Aligned<[u8]> = &Aligned(*include_bytes!(concat!(env!("OUT_DIR"), "/snapshot.bin")));

struct Known {
    callbacks: Callbacks,
    /// What the snapshot's functions point at, by place. Empty: there is no snapshot to use.
    references: Vec<ExternalReference>,
}

// SAFETY: addresses of functions, which every thread may have.
unsafe impl Send for Known {}
// SAFETY: as above.
unsafe impl Sync for Known {}

static KNOWN: LazyLock<Known> = LazyLock::new(|| {
    let callbacks = Callbacks { native: native.map_fn_to(), all_collection: all_collection.map_fn_to(), frames: realms::frame_natives() };
    // (Flags may change what the snapshot has compiled.)
    let usable = std::env::var_os("OXIDE_V8_FLAGS").is_none() && fits(&BLOB.0) && [Kind::Page, Kind::Worker].into_iter().all(complete);
    if !usable {
        return Known { callbacks, references: Vec::new() };
    }
    // The same order as in `build.rs`.
    let mut references = vec![ExternalReference { function: callbacks.native }, ExternalReference { function: callbacks.all_collection }];
    references.extend(callbacks.frames.iter().map(|f| ExternalReference { function: f.1 }));
    for kind in [Kind::Page, Kind::Worker] {
        references.extend(natives_of(kind).into_iter().map(|(_, _, pointer)| ExternalReference { pointer }));
    }
    references.push(ExternalReference { pointer: std::ptr::null_mut() });
    Known { callbacks, references }
});

/// Whether `blob` is a snapshot of this V8.
fn fits(blob: &'static [u8]) -> bool {
    blob.len() > 4096 && v8::StartupData::from(blob).is_valid()
}

/// Whether the list the snapshot was made with is that of the natives there are.
fn complete(kind: Kind) -> bool {
    kind.natives().eq(natives_of(kind).into_iter().map(|(name, len, _)| (name, len)))
}

/// The natives of a page or a worker, as [`super::start::register`] takes them.
pub fn natives_of(kind: Kind) -> Vec<(&'static str, i32, *mut c_void)> {
    let table = match kind {
        Kind::Page => natives::natives(),
        Kind::Worker => worker::natives(),
    };
    table.into_iter().map(|(name, f, len)| (name, len as i32, f as *mut c_void)).collect()
}

/// The snapshot. (Empty: none could be made.)
pub fn blob() -> &'static [u8] {
    &BLOB.0
}

pub fn callbacks() -> &'static Callbacks {
    &KNOWN.callbacks
}

pub fn usable() -> bool {
    !KNOWN.references.is_empty()
}

/// An isolate made with the answer starts from the snapshot, if there is one.
pub fn start_from(params: v8::CreateParams) -> v8::CreateParams {
    if !usable() {
        return params;
    }
    params.snapshot_blob(BLOB.0.into()).external_references(Cow::Borrowed(&KNOWN.references))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_knows_every_native() {
        for kind in [Kind::Page, Kind::Worker] {
            let list: String = natives_of(kind).iter().map(|(name, len, _)| format!("{name} {len}\n")).collect();
            assert!(complete(kind), "natives.txt should have, for a {kind:?}:\n{list}");
        }
        assert!(usable(), "the snapshot is used");
    }

    #[test]
    fn a_snapshot_of_something_else_is_not_used() {
        super::super::platform::init();
        assert!(fits(&BLOB.0));
        assert!(!fits(&[]));
        assert!(!fits(&[0; 8192]));
        // One of another V8 has another version in it.
        let mut other = BLOB.0.to_vec();
        let version = v8::V8::get_version().as_bytes();
        let at = other.windows(version.len()).position(|w| w == version).expect("it says its version");
        other[at] = b'9';
        assert!(!fits(other.leak()));
    }

    /// The other way to start, which needs a process of its own: see [`super`].
    #[test]
    fn pages_start_without_the_snapshot_too() {
        if std::env::var_os("OXIDE_V8_FLAGS").is_none() {
            let me = std::env::current_exe().expect("this program");
            let name = concat!(module_path!(), "::pages_start_without_the_snapshot_too");
            let name = name.split_once("::").expect("the crate comes first").1;
            let out = std::process::Command::new(me).args([name, "--exact"]).env("OXIDE_V8_FLAGS", "--no-flush-bytecode").output();
            let out = out.expect("it runs");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
            return;
        }
        assert!(!usable());
        let doc = oxide_html::parse("<iframe></iframe><p>one");
        let url = url::Url::parse("https://a.example/").expect("an address");
        let mut rt = crate::Runtime::new(doc, url, (800.0, 600.0));
        let text =
            "document.querySelector('p').textContent + frames.length + typeof frames[0].document.createElement + performance.timeOrigin";
        let got = rt.eval(text).expect("it runs");
        assert!(got.starts_with("one1function1"), "{got}");
    }
}
