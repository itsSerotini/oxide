//! A setup program is this crate's program with Oxide's files behind it, where Windows
//! doesn't look. A signature (Authenticode) may follow them: they are found from the front.

use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest;
use serde::{Deserialize, Serialize};

use crate::release::Version;

const MAGIC: &[u8; 8] = b"OXIDEPK1";
const MAX_INDEX: u32 = 64 << 10;
/// The most one file may be.
pub const MAX_FILE: u64 = 1 << 30;

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    version: String,
    files: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    packed: u64,
    pub sha256: [u8; 32],
}

/// The end of a program's own bytes: that of its last section.
fn end_of_program(f: &mut (impl Read + Seek)) -> Result<u64> {
    let mut at = |pos: u64, n: usize| -> Result<Vec<u8>> {
        let mut b = vec![0; n];
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut b)?;
        Ok(b)
    };
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let dos = at(0, 64)?;
    ensure!(&dos[..2] == b"MZ", "not a program");
    let pe = u64::from(u32_at(&dos, 60));
    let head = at(pe, 24)?;
    ensure!(&head[..4] == b"PE\0\0", "not a program");
    let sections = usize::from(u16::from_le_bytes([head[6], head[7]]));
    let optional = u64::from(u16::from_le_bytes([head[20], head[21]]));
    let table = at(pe + 24 + optional, sections * 40)?;
    let ends = table
        .as_chunks::<40>()
        .0
        .iter()
        .map(|s| (u64::from(u32_at(s, 16)), u64::from(u32_at(s, 20))))
        .filter(|s| s.0 > 0)
        .map(|s| s.0 + s.1);
    ends.max().context("a program without sections")
}

/// Whether `name` is a plain file name, which can't lead out of a folder.
fn plain(name: &str) -> bool {
    !name.is_empty() && name.len() < 64 && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// A program without the signature Windows found in it (Authenticode), which wouldn't be
/// true any more with files behind it. The package can be signed anew.
fn unsigned(program: &[u8]) -> Result<Vec<u8>> {
    let end = end_of_program(&mut std::io::Cursor::new(program))? as usize;
    let mut out = program.get(..end).context("not a whole program")?.to_vec();
    let pe = u32::from_le_bytes(out[60..64].try_into()?) as usize;
    let optional = usize::from(u16::from_le_bytes(out[pe + 20..pe + 22].try_into()?));
    // The certificate table's entry, in the header of a 64-bit program.
    let at = pe + 24 + 144;
    let signed = optional >= 152 && out[pe + 24..pe + 26] == [0x0b, 0x02] && out[at..at + 8] != [0; 8];
    if signed {
        out[at..at + 8].fill(0);
    }
    ensure!(signed || end == program.len(), "the setup program already has something behind it");
    Ok(out)
}

/// Writes `program` with `files` behind it.
pub fn write(program: &[u8], version: Version, files: &[(&str, Vec<u8>)], out: &mut impl Write) -> Result<()> {
    out.write_all(&unsigned(program)?)?;
    write_bare(version, files, out)
}

/// Writes `files` alone, behind nothing: a patch.
pub fn write_bare(version: Version, files: &[(&str, Vec<u8>)], out: &mut impl Write) -> Result<()> {
    let mut index = Index { version: version.to_string(), files: Vec::new() };
    let mut data = Vec::new();
    for (name, bytes) in files {
        ensure!(plain(name), "{name} is no file name");
        let from = data.len();
        let mut z = flate2::write::DeflateEncoder::new(&mut data, flate2::Compression::best());
        z.write_all(bytes)?;
        z.finish()?;
        let sha256 = digest::digest(&digest::SHA256, bytes).as_ref().try_into()?;
        index.files.push(Entry { name: name.to_string(), size: bytes.len() as u64, packed: (data.len() - from) as u64, sha256 });
    }
    let index = postcard::to_stdvec(&index)?;
    out.write_all(MAGIC)?;
    out.write_all(&u32::try_from(index.len())?.to_le_bytes())?;
    out.write_all(&index)?;
    out.write_all(&data)?;
    Ok(())
}

pub struct Package<F> {
    file: F,
    /// Where the first file's bytes are.
    data: u64,
    pub version: Version,
    pub files: Vec<Entry>,
}

impl<F: Read + Seek> Package<F> {
    /// What `file`, a program, carries. `None` if nothing.
    pub fn open(mut file: F) -> Result<Option<Self>> {
        let end = end_of_program(&mut file)?;
        Self::open_at(file, end)
    }

    /// What a file of [`write_bare`] has.
    pub fn open_bare(file: F) -> Result<Option<Self>> {
        Self::open_at(file, 0)
    }

    fn open_at(mut file: F, end: u64) -> Result<Option<Self>> {
        file.seek(SeekFrom::Start(end))?;
        let mut head = [0; 12];
        if file.read_exact(&mut head).is_err() || &head[..8] != MAGIC {
            return Ok(None);
        }
        let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        ensure!(len <= MAX_INDEX, "the package is damaged");
        let mut index = vec![0; len as usize];
        file.read_exact(&mut index).context("the package is damaged")?;
        let index: Index = postcard::from_bytes(&index).context("the package is damaged")?;
        ensure!(index.files.iter().all(|f| plain(&f.name) && f.size <= MAX_FILE), "the package is damaged");
        let twice = |(i, f): (usize, &Entry)| index.files[..i].iter().any(|g| g.name.eq_ignore_ascii_case(&f.name));
        ensure!(!index.files.iter().enumerate().any(twice), "the package is damaged");
        Ok(Some(Self { file, data: end + 12 + u64::from(len), version: index.version.parse()?, files: index.files }))
    }

    /// Gives one of its files to `f`, which has to check what it makes of it.
    pub fn reading(&mut self, name: &str, f: impl FnOnce(&mut dyn Read) -> Result<()>) -> Result<()> {
        let mut at = self.data;
        for e in &self.files {
            if e.name == name {
                self.file.seek(SeekFrom::Start(at))?;
                return f(&mut flate2::read::DeflateDecoder::new((&mut self.file).take(e.packed)).take(e.size));
            }
            at = at.checked_add(e.packed).context("the package is damaged")?;
        }
        anyhow::bail!("the package has no {name}")
    }

    /// Writes one of its files to `out`, and checks that it arrived whole.
    pub fn unpack(&mut self, name: &str, out: &mut impl Write) -> Result<()> {
        let mut at = self.data;
        for e in &self.files {
            if e.name != name {
                at = at.checked_add(e.packed).context("the package is damaged")?;
                continue;
            }
            self.file.seek(SeekFrom::Start(at))?;
            let mut from = flate2::read::DeflateDecoder::new((&mut self.file).take(e.packed)).take(e.size + 1);
            let (mut hash, mut got, mut buf) = (digest::Context::new(&digest::SHA256), 0, vec![0; 256 << 10]);
            loop {
                let n = from.read(&mut buf).context("the package is damaged")?;
                if n == 0 {
                    break;
                }
                got += n as u64;
                hash.update(&buf[..n]);
                out.write_all(&buf[..n])?;
            }
            ensure!(got == e.size && hash.finish().as_ref() == e.sha256, "the package is damaged ({name})");
            return Ok(());
        }
        anyhow::bail!("the package has no {name}")
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// The least that is a program here: headers, and one section of 16 bytes.
    fn program() -> Vec<u8> {
        let mut p = vec![0u8; 64];
        p[..2].copy_from_slice(b"MZ");
        p[60] = 64;
        p.extend_from_slice(b"PE\0\0\x64\x86\x01\0");
        p.resize(64 + 24, 0);
        let mut s = [0u8; 40];
        s[16] = 16;
        s[20] = 128;
        p.extend_from_slice(&s);
        p.resize(144, 1);
        p
    }

    fn packed() -> Vec<u8> {
        let mut out = Vec::new();
        write(&program(), Version(1, 2, 3), &[("a.txt", b"hello".to_vec()), ("b.exe", vec![9; 100_000])], &mut out).unwrap();
        out
    }

    #[test]
    fn what_goes_in_comes_out() {
        let mut bytes = packed();
        // As a signature would.
        bytes.extend_from_slice(&[3; 500]);
        let mut p = Package::open(Cursor::new(bytes)).unwrap().unwrap();
        assert_eq!(p.version, Version(1, 2, 3));
        let mut b = Vec::new();
        p.unpack("b.exe", &mut b).unwrap();
        assert_eq!(b, vec![9; 100_000]);
        assert!(p.unpack("c", &mut Vec::new()).is_err());
        assert!(Package::open(Cursor::new(program())).unwrap().is_none());
        assert!(write(&packed(), Version(1, 2, 3), &[], &mut Vec::new()).is_err(), "packed twice");
    }

    /// The program inside can be signed, and then the whole again.
    #[test]
    fn a_signature_comes_off_before_files_go_in() {
        let optional = 240;
        let mut p = program();
        p.truncate(64 + 24);
        p[64 + 20] = optional as u8;
        let mut header = vec![0u8; optional];
        header[..2].copy_from_slice(&[0x0b, 0x02]);
        p.extend_from_slice(&header);
        let (start, table) = (p.len() + 40, 64 + 24 + 144);
        let mut s = [0u8; 40];
        s[16] = 16;
        s[20..24].copy_from_slice(&(start as u32).to_le_bytes());
        p.extend_from_slice(&s);
        p.resize(start + 16, 1);
        let plain = p.clone();
        p[table..table + 4].copy_from_slice(&(plain.len() as u32).to_le_bytes());
        p[table + 4..table + 8].copy_from_slice(&500u32.to_le_bytes());
        p.extend_from_slice(&[3; 500]);
        assert_eq!(unsigned(&p).unwrap(), plain);
        let mut out = Vec::new();
        write(&p, Version(1, 2, 3), &[("a.txt", b"hello".to_vec())], &mut out).unwrap();
        out.extend_from_slice(&[4; 500]);
        assert!(Package::open(Cursor::new(out)).unwrap().is_some());
    }

    #[test]
    fn damage_is_noticed_and_nothing_leads_elsewhere() {
        let good = packed();
        for i in program().len()..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x41;
            let Ok(Some(mut p)) = Package::open(Cursor::new(bad)) else { continue };
            let (mut a, mut b) = (Vec::new(), Vec::new());
            if p.unpack("a.txt", &mut a).is_ok() && p.unpack("b.exe", &mut b).is_ok() {
                assert_eq!((a.as_slice(), b.len()), (&b"hello"[..], 100_000));
            }
        }
        for name in ["../x", "a/b", "a\\b", "", "..", "c:x", "a b", "x\0"] {
            assert!(!plain(name), "{name:?}");
        }
        for cut in 0..good.len() {
            if let Ok(Some(mut p)) = Package::open(Cursor::new(good[..cut].to_vec())) {
                assert!(p.unpack("b.exe", &mut Vec::new()).is_err());
            }
        }
    }
}
