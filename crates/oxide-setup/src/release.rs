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

/// The version this program was built as. (`OXIDE_TRY_VERSION` is for trying updates out: two
/// builds of the same code that take each other for another version.)
pub const VERSION: &str = match option_env!("OXIDE_TRY_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub fn this_version() -> Version {
    VERSION.parse().expect("the workspace's version is three numbers")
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
        let keys = [key.to_vec()];
        let text = signed(note, &keys)?;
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

/// The versions installed copies hear of: all, or also those that are tried out first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channel {
    #[default]
    Stable,
    Early,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Early => "early",
        }
    }
}

impl std::str::FromStr for Channel {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        [Self::Stable, Self::Early].into_iter().find(|c| c.name() == s).context("the note is for another channel")
    }
}

/// Something to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub size: u64,
    pub sha256: [u8; 32],
    pub url: String,
}

/// A file as it is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// What makes the new version of an earlier one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    /// Of that version, and the hash of its `oxide.exe`.
    pub from: Version,
    pub base: [u8; 32],
    pub piece: Piece,
}

/// The second kind of note, which Oxide 0.3.0 and later look for:
///
/// ```text
/// oxide-release 2
/// version 0.3.1
/// channel stable
/// package <size> <sha256> <url>
/// file oxide.exe <size> <sha256>
/// …
/// patch 0.3.0 <sha256 of its oxide.exe> <size> <sha256> <url>
/// …
/// signature …
/// ```
///
/// It names every file as it will be installed, so that they can be checked by it at any
/// time, however they came to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edition {
    pub version: Version,
    pub channel: Channel,
    pub package: Piece,
    pub files: Vec<Installed>,
    pub patches: Vec<Patch>,
}

const HEAD_2: &str = "oxide-release 2";
/// The most the second kind may be.
pub const MAX_EDITION: usize = 16 << 10;
const MAX_FILES: usize = 16;
const MAX_PATCHES: usize = 16;

fn number(s: &str) -> Result<u64> {
    ensure!(!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()), "a number is damaged");
    Ok(s.parse()?)
}

fn hash_of(s: &str) -> Result<[u8; 32]> {
    unhex(s).and_then(|h| h.try_into().ok()).context("a hash is damaged")
}

impl Piece {
    fn read(parts: &[&str]) -> Result<Self> {
        let [size, sha256, url] = parts else { bail!("a line of the note is damaged") };
        let size = number(size)?;
        ensure!(size <= MAX_PACKAGE, "the package is too large");
        Ok(Self { size, sha256: hash_of(sha256)?, url: url.to_string() })
    }

    fn text(&self) -> String {
        format!("{} {} {}", self.size, hex(&self.sha256), self.url)
    }
}

impl Edition {
    /// What is signed.
    pub fn text(&self) -> String {
        let mut t = format!("{HEAD_2}\nversion {}\nchannel {}\npackage {}\n", self.version, self.channel.name(), self.package.text());
        for f in &self.files {
            t += &format!("file {} {} {}\n", f.name, f.size, hex(&f.sha256));
        }
        for p in &self.patches {
            t += &format!("patch {} {} {}\n", p.from, hex(&p.base), p.piece.text());
        }
        t
    }

    /// Reads a note that one of `keys` signed. Nothing in it is looked at before its
    /// signature is.
    pub fn read(note: &[u8], keys: &[Vec<u8>]) -> Result<Self> {
        ensure!(note.len() <= MAX_EDITION, "the note is too long");
        let text = signed(note, keys)?;
        let mut lines = text.lines();
        ensure!(lines.next() == Some(HEAD_2), "the note is of another kind");
        let mut field = |name: &str| -> Result<Vec<&str>> {
            let l = lines.next().and_then(|l| l.strip_prefix(name)?.strip_prefix(' '));
            Ok(l.with_context(|| format!("the note has no {name}"))?.split(' ').collect())
        };
        let version = field("version")?.join(" ").parse()?;
        let channel = field("channel")?.join(" ").parse()?;
        let package = Piece::read(&field("package")?)?;
        let (mut files, mut patches) = (Vec::<Installed>::new(), Vec::new());
        for l in lines {
            match l.split(' ').collect::<Vec<_>>()[..] {
                ["file", name, size, sha256] => {
                    ensure!(crate::FILES.contains(&name), "the note has a file of another program ({name})");
                    ensure!(!files.iter().any(|f| f.name == name), "the note has a file twice");
                    let size = number(size)?;
                    ensure!(size <= crate::package::MAX_FILE, "a file is too large");
                    files.push(Installed { name: name.into(), size, sha256: hash_of(sha256)? });
                }
                ["patch", from, base, ref piece @ ..] => {
                    patches.push(Patch { from: from.parse()?, base: hash_of(base)?, piece: Piece::read(piece)? });
                }
                _ => bail!("a line of the note is damaged"),
            }
        }
        ensure!(files.len() <= MAX_FILES && patches.len() <= MAX_PATCHES, "the note is too long");
        for need in [crate::BROWSER, crate::SETUP] {
            ensure!(files.iter().any(|f| f.name == need), "the note has no {need}");
        }
        Ok(Self { version, channel, package, files, patches })
    }

    pub fn file(&self, name: &str) -> Option<&Installed> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// The text of a note, if one of `keys` signed it.
fn signed<'a>(note: &'a [u8], keys: &[Vec<u8>]) -> Result<&'a str> {
    let note = std::str::from_utf8(note).context("the note isn't text")?;
    let (text, signature) = note.rsplit_once("signature ").context("the note isn't signed")?;
    let signature = unhex(signature).context("the note isn't signed")?;
    let good = |key: &Vec<u8>| UnparsedPublicKey::new(&ED25519, key).verify(text.as_bytes(), &signature).is_ok();
    ensure!(keys.iter().any(good), "the note isn't signed by Oxide's makers");
    Ok(text)
}

/// The keys this program was built with: the one releases are signed with, and the one in
/// reserve if there is one. A note signed with either counts.
pub fn built_in_keys() -> Vec<Vec<u8>> {
    let key = |k: Option<&str>| k.and_then(unhex).filter(|k| k.len() == 32);
    [key(option_env!("OXIDE_UPDATE_KEY")), key(option_env!("OXIDE_RESERVE_KEY"))].into_iter().flatten().collect()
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

    fn edition() -> Edition {
        let file = |name: &str| Installed { name: name.into(), size: 5, sha256: [1; 32] };
        let piece = |url: &str| Piece { size: 10, sha256: [7; 32], url: url.into() };
        Edition {
            version: Version(0, 3, 1),
            channel: Channel::Early,
            package: piece("https://a.example/x.exe"),
            files: crate::FILES.map(file).to_vec(),
            patches: vec![Patch { from: Version(0, 3, 0), base: [2; 32], piece: piece("https://a.example/x.patch") }],
        }
    }

    #[test]
    fn the_second_note_is_read_only_whole_and_signed() {
        let (ours, reserve, other) = (key(), key(), key());
        let sign = |k: &Ed25519KeyPair, t: &str| format!("{t}signature {}\n", hex(k.sign(t.as_bytes()).as_ref()));
        let keys = [&ours, &reserve].map(|k| k.public_key().as_ref().to_vec());
        let (e, text) = (edition(), edition().text());
        for k in [&ours, &reserve] {
            assert_eq!(Edition::read(sign(k, &text).as_bytes(), &keys).unwrap(), e);
        }
        let changed = |a: &str, b: &str| {
            assert!(text.contains(a), "{a}");
            sign(&ours, &text.replacen(a, b, 1))
        };
        let note = sign(&ours, &text);
        let bad = [
            sign(&other, &text),
            text.clone(),
            note.replace("0.3.1", "0.3.2"),
            changed("oxide-release 2", "oxide-release 1"),
            changed("early", "nightly"),
            changed("file oxide.exe", "file ../oxide.exe"),
            changed("file V8.txt", "file evil.dll"),
            changed("file V8.txt", "file oxide.exe"),
            changed("file oxide.exe", "file "),
            changed("package 10", "package 99999999999999"),
            changed("package 10", "package -10"),
            changed("0707", "07"),
            sign(&ours, &format!("{text}more\n")),
            sign(&ours, text.split_once("file oxide.exe").unwrap().0),
        ];
        for (i, b) in bad.iter().enumerate() {
            assert!(Edition::read(b.as_bytes(), &keys).is_err(), "{i}: {b}");
        }
        for cut in 0..note.len() - 1 {
            assert!(Edition::read(&note.as_bytes()[..cut], &keys).is_err(), "cut at {cut}");
        }
        assert!(Edition::read(note.as_bytes(), &[]).is_err());
        // Neither kind of note is taken for the other.
        assert!(Release::read(note.as_bytes(), &keys[0]).is_err());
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
