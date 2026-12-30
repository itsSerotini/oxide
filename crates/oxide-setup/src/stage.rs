//! The next version, made ready beside the one in use: its files in `Next\`, each compared
//! with its hash in the signed note, and that note, which is written last. With the note
//! there, the version is ready; without it, `Next\` is what is left of an attempt.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest;

use crate::package::Package;
use crate::release::{Edition, Installed, MAX_EDITION};
use crate::{BROWSER, FILES, NEXT, NOTE, delta};

pub fn next(dir: &Path) -> PathBuf {
    dir.join(NEXT)
}

/// The version that is ready in `dir`, Oxide's folder, and its note. The note's signature is
/// checked; the files are when they are used.
pub fn ready(dir: &Path, keys: &[Vec<u8>]) -> Option<(Edition, Vec<u8>)> {
    let mut note = Vec::new();
    File::open(next(dir).join(NOTE)).ok()?.take(MAX_EDITION as u64 + 1).read_to_end(&mut note).ok()?;
    Some((Edition::read(&note, keys).ok()?, note))
}

/// Takes away what is in `Next\`, the note first: without it, the rest is nothing. All that can
/// go does, also when a file is in use: the setup program there, while it runs.
pub fn clear(dir: &Path) -> std::io::Result<()> {
    let next = next(dir);
    if !crate::own_folder(&next) {
        return Ok(());
    }
    let part = format!("{NOTE}.new");
    crate::gone(fs::remove_file(next.join(NOTE)))?;
    let mut done = Ok(());
    for name in [&part[..]].into_iter().chain(FILES) {
        done = done.and(crate::gone(fs::remove_file(next.join(name))));
    }
    crate::remove_empty(&next);
    done
}

/// What goes through is counted and hashed.
struct Counted<W> {
    to: W,
    hash: digest::Context,
    size: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.to.write(b)?;
        self.hash.update(&b[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// Writes one file, and checks that it is the one the note names.
fn put(to: &Path, want: &Installed, make: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let file = File::create(to).with_context(|| format!("{} can't be written", to.display()))?;
    let mut out = Counted { to: BufWriter::with_capacity(256 << 10, file), hash: digest::Context::new(&digest::SHA256), size: 0 };
    make(&mut out)?;
    out.flush()?;
    ensure!(out.size == want.size && out.hash.finish().as_ref() == want.sha256, "{} isn't what Oxide's makers signed", want.name);
    out.to.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok(())
}

/// The hash of all that is in an open file.
pub fn hash_file(f: &mut (impl Read + Seek)) -> std::io::Result<(u64, [u8; 32])> {
    f.rewind()?;
    let (mut hash, mut size, mut buf) = (digest::Context::new(&digest::SHA256), 0, vec![0; 256 << 10]);
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    let mut out = [0; 32];
    out.copy_from_slice(hash.finish().as_ref());
    Ok((size, out))
}

fn fill(dir: &Path, note: &[u8], edition: &Edition, mut one: impl FnMut(&Installed, &mut dyn Write) -> Result<()>) -> Result<()> {
    let to = next(dir);
    clear(dir)?;
    // (A link there leads to a folder that isn't Oxide's.)
    ensure!(!to.exists() || crate::own_folder(&to), "{} isn't a folder of Oxide's", to.display());
    fs::create_dir_all(&to)?;
    let mut all = || -> Result<()> {
        for f in &edition.files {
            put(&to.join(&f.name), f, |out| one(f, out))?;
        }
        let part = to.join(format!("{NOTE}.new"));
        let mut n = File::create(&part)?;
        n.write_all(note)?;
        n.sync_all()?;
        drop(n);
        Ok(fs::rename(&part, to.join(NOTE))?)
    };
    all().inspect_err(|_| drop(clear(dir)))
}

/// Makes the version of `edition` ready from its package. `note`: the signed note it was
/// read from.
pub fn from_package(dir: &Path, note: &[u8], edition: &Edition, package: impl Read + Seek) -> Result<()> {
    let mut p = Package::open(BufReader::new(package))?.context("the package is damaged")?;
    ensure!(p.version == edition.version, "the package is of another version");
    fill(dir, note, edition, |f, mut out| p.unpack(&f.name, &mut out))
}

/// The same from a patch and the files that are installed.
pub fn from_patch(dir: &Path, note: &[u8], edition: &Edition, patch: impl Read + Seek) -> Result<()> {
    let mut p = Package::open_bare(BufReader::new(patch))?.context("the patch is damaged")?;
    ensure!(p.version == edition.version, "the patch is of another version");
    let has = |p: &Package<_>, name: &str| p.files.iter().any(|f| f.name == name);
    fill(dir, note, edition, |f, mut out| {
        let of = format!("{}{}", f.name, delta::ENDING);
        if has(&p, &f.name) {
            return p.unpack(&f.name, &mut out);
        }
        let mut old = File::open(dir.join(&f.name)).with_context(|| format!("there is no {}", f.name))?;
        if !has(&p, &of) {
            // It is as it was.
            std::io::copy(&mut old, &mut out)?;
            return Ok(());
        }
        p.reading(&of, |patch| delta::apply(&mut old, &mut &mut *patch, f.size, &mut out))
    })
}

/// Whether the `oxide.exe` in `dir` is the one a patch was made for.
pub fn is_base(dir: &Path, base: &[u8; 32]) -> bool {
    File::open(dir.join(BROWSER)).and_then(|mut f| hash_file(&mut f)).is_ok_and(|(_, h)| h == *base)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::package::write_bare;
    use crate::release::{Piece, Version};

    fn sha(b: &[u8]) -> [u8; 32] {
        digest::digest(&digest::SHA256, b).as_ref().try_into().unwrap()
    }

    /// Two versions of a program, much the same.
    fn versions() -> (Vec<u8>, Vec<u8>) {
        let old: Vec<u8> = (0..60_000u32).flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 7).to_le_bytes()).collect();
        let mut new = old.clone();
        new.splice(1000..1010, *b"another thing here");
        new.truncate(new.len() - 77);
        (old, new)
    }

    fn setting(name: &str) -> (PathBuf, Edition, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("oxide-stage-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (old, new) = versions();
        fs::write(dir.join(BROWSER), &old).unwrap();
        fs::write(dir.join("V8.txt"), "licence").unwrap();
        let file = |name: &str, b: &[u8]| Installed { name: name.into(), size: b.len() as u64, sha256: sha(b) };
        let edition = Edition {
            version: Version(1, 1, 0),
            channel: Default::default(),
            package: Piece { size: 1, sha256: [0; 32], url: "x".into() },
            files: vec![file(crate::SETUP, b"setup 2"), file("V8.txt", b"licence"), file(BROWSER, &new)],
            patches: vec![],
        };
        let mut change = Vec::new();
        bsdiff::diff(&old, &new, &mut change).unwrap();
        (dir, edition, change)
    }

    fn patch(v: Version, files: &[(&str, Vec<u8>)]) -> Cursor<Vec<u8>> {
        let mut out = Vec::new();
        write_bare(v, files, &mut out).unwrap();
        Cursor::new(out)
    }

    #[test]
    fn a_patch_makes_the_next_version() {
        let (dir, edition, change) = setting("patch");
        assert!(is_base(&dir, &sha(&versions().0)) && !is_base(&dir, &[0; 32]));
        let v = edition.version;
        let of = format!("{BROWSER}{}", delta::ENDING);
        let good = patch(v, &[(crate::SETUP, b"setup 2".to_vec()), (&of, change.clone())]);
        assert!(good.get_ref().len() < versions().0.len() / 4, "{}", good.get_ref().len());
        from_patch(&dir, b"note", &edition, good.clone()).unwrap();
        let there = |n: &str| fs::read(next(&dir).join(n)).unwrap();
        assert_eq!((there(BROWSER), there("V8.txt"), there(NOTE)), (versions().1, b"licence".to_vec(), b"note".to_vec()));
        clear(&dir).unwrap();
        assert!(!next(&dir).exists());

        // Anything else leaves nothing behind.
        let mut other = change.clone();
        other[40] ^= 1;
        let bad = [
            patch(Version(1, 2, 0), &[(crate::SETUP, b"setup 2".to_vec()), (&of, change.clone())]),
            patch(v, &[(crate::SETUP, b"setup 3".to_vec()), (&of, change.clone())]),
            patch(v, &[(crate::SETUP, b"setup 2".to_vec()), (&of, other)]),
            patch(v, &[(crate::SETUP, b"setup 2".to_vec()), (&of, change[..change.len() / 2].to_vec())]),
            patch(v, &[(crate::SETUP, b"setup 2".to_vec())]),
            patch(v, &[(&of, change)]),
            Cursor::new(b"rubbish".to_vec()),
        ];
        for (i, b) in bad.into_iter().enumerate() {
            assert!(from_patch(&dir, b"note", &edition, b).is_err(), "{i}");
            assert!(!next(&dir).exists(), "{i}");
        }
        let whole = good.get_ref();
        for cut in (0..whole.len()).step_by(whole.len() / 50 + 1) {
            // (The last bytes of what is packed may have nothing in them.)
            match from_patch(&dir, b"note", &edition, Cursor::new(whole[..cut].to_vec())) {
                Ok(()) => assert!(cut > whole.len() * 9 / 10 && there(BROWSER) == versions().1, "cut at {cut}"),
                Err(_) => assert!(!next(&dir).exists(), "cut at {cut}"),
            }
        }
        // Of another program than the one that is installed.
        fs::write(dir.join(BROWSER), "something else").unwrap();
        assert!(from_patch(&dir, b"note", &edition, good).is_err());
        assert!(!next(&dir).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
