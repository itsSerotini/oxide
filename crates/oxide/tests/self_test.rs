//! What the setup program asks a new version before a user sees it (`--self-test`).

use std::process::{Command, Stdio};

/// A version that fails it is taken back. So it mustn't fail because the computer is busy:
/// here many of them keep each other waiting.
#[test]
fn a_busy_computer_fails_no_version() {
    let start = |_| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_oxide"));
        c.arg("--self-test").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    };
    let all: Vec<_> = (0..16).map(start).collect();
    for child in all {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
