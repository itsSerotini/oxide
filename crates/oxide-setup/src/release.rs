//! The note a new version is announced with. It names one package by its hash, and is
//! signed with Ed25519; the browser has the public key in it. So whoever serves the note
//! or the package can't make a browser run anything else.
//!
//! ```text
//! oxide-release 1
//! version 0.2.0
//! size 31457280
//! sha256 …
//! url https://…
//! signature …
//! ```

use anyhow::{Context, Result, bail, ensure};
use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};

const HEAD: &str = "oxide-release 1";
/// The most a note may be, and a package.
pub const MAX_NOTE: usize = 4096;
pub const MAX_PACKAGE: u64 = 512 << 20;

/// `1.2.3`, which is all Oxide has: no suffixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl std::str::FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parts: Vec<u32> = s
            .split('.')
            .map(|p| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None })
            .collect::<Option<_>>()
            .context("not a version")?;
        let [a, b, c] = parts[..] else { bail!("not a version") };
        Ok(Self(a, b, c))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The version this program was built as.
pub fn this_version() -> Version {
    env!("CARGO_PKG_VERSION").parse().expect("the workspace's version is three numbers")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
    pub url: String,
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok().filter(|_| s.as_bytes()[i] != b'+')).collect()
}

impl Release {
    /// What is signed.
    pub fn text(&self) -> String {
        format!("{HEAD}\nversion {}\nsize {}\nsha256 {}\nurl {}\n", self.version, self.size, hex(&self.sha256), self.url)
    }

    /// Reads a note that `key` signed. Nothing in it is looked at before its signature is.
    pub fn read(note: &[u8], key: &[u8]) -> Result<Self> {
        ensure!(note.len() <= MAX_NOTE, "the note is too long");
        let note = std::str::from_utf8(note).context("the note isn't text")?;
        let (text, signature) = note.rsplit_once("signature ").context("the note isn't signed")?;
        let signature = unhex(signature).context("the note isn't signed")?;
        UnparsedPublicKey::new(&ED25519, key)
            .verify(text.as_bytes(), &signature)
            .ok()
            .context("the note isn't signed by Oxide's makers")?;
        let mut lines = text.lines();
        ensure!(lines.next() == Some(HEAD), "the note is of another kind");
        let mut field = |name: &str| -> Result<&str> {
            let l = lines.next().and_then(|l| l.strip_prefix(name)?.strip_prefix(' '));
            l.with_context(|| format!("the note has no {name}"))
        };
        let version = field("version")?.parse()?;
        let size = field("size")?.parse()?;
        let sha256 = unhex(field("sha256")?).and_then(|h| h.try_into().ok()).context("the note's hash is damaged")?;
        let url = field("url")?.to_string();
        ensure!(size <= MAX_PACKAGE, "the package is too large");
        Ok(Self { version, size, sha256, url })
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    fn key() -> Ed25519KeyPair {
        Ed25519KeyPair::generate().unwrap()
    }

    #[test]
    fn only_signed_notes_are_read() {
        let (ours, other) = (key(), key());
        let r = Release { version: Version(0, 2, 0), size: 10, sha256: [7; 32], url: "https://a.example/x.exe".into() };
        let sign = |k: &Ed25519KeyPair, t: &str| format!("{t}signature {}\n", hex(k.sign(t.as_bytes()).as_ref()));
        let note = sign(&ours, &r.text());
        let public = ours.public_key().as_ref();
        assert_eq!(Release::read(note.as_bytes(), public).unwrap(), r);
        let bad = [
            sign(&other, &r.text()),
            r.text(),
            note.replace("0.2.0", "0.3.0"),
            note.replace("a.example", "b.example"),
            format!("{note}signature 00"),
            String::new(),
            sign(&ours, "oxide-release 2\nversion 0.2.0\n"),
            sign(&ours, &r.text().replace("size 10", "size 99999999999")),
            sign(&ours, &r.text().replace("0.2.0", "0.2")),
        ];
        for b in bad {
            assert!(Release::read(b.as_bytes(), public).is_err(), "{b}");
        }
        assert!(Release::read(note.as_bytes(), &[]).is_err());
    }

    #[test]
    fn versions_are_numbers() {
        let v = |s: &str| s.parse::<Version>();
        assert!(v("0.10.0").unwrap() > v("0.9.9").unwrap());
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.3-a", "+1.2.3", "1..3", "99999999999.0.0"] {
            assert!(v(bad).is_err(), "{bad}");
        }
        assert_eq!((unhex("+1"), unhex("0g"), unhex("abc")), (None, None, None));
    }
}
