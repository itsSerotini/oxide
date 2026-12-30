//! What is different between two versions of a program: a patch, from which and the old
//! version the new one is made again (after Colin Percival's bsdiff).
//!
//! A program that changed a little differs in many places by a little: addresses move. So a
//! patch is a row of steps: so many bytes of the old file with something added to each, so
//! many new ones, and where in the old file it goes on. It is packed as part of a
//! [`crate::package`].
//!
//! The patch is signed, and what comes of it is compared with a hash that is signed, too.
//! Still nothing here trusts it: every length is checked.

use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{Context, Result, ensure};

/// The ending of a patch's name, after that of the file it makes.
pub const ENDING: &str = ".bsd";

/// Makes `new`, of `size` bytes, from `old` and `patch`.
pub fn apply(old: &mut (impl Read + Seek), patch: &mut impl Read, size: u64, new: &mut impl Write) -> Result<()> {
    let have = old.seek(SeekFrom::End(0))?;
    let (mut at, mut made) = (0u64, 0u64);
    let (mut a, mut b) = (vec![0; 64 << 10], vec![0; 64 << 10]);
    while made < size {
        let mut head = [0; 24];
        patch.read_exact(&mut head).context("the patch is cut short")?;
        let part = |i: usize| u64::from_le_bytes(std::array::from_fn(|k| head[i * 8 + k]));
        let (add, copy, seek) = (part(0), part(1), signed(part(2)));
        // (A step may do nothing but move. That can't go on for ever: it takes from the patch.)
        let whole = add.checked_add(copy).filter(|n| *n <= size - made);
        let whole = whole.context("the patch is damaged")?;
        ensure!(at.checked_add(add).is_some_and(|end| end <= have), "the patch is for another file");
        old.seek(SeekFrom::Start(at))?;
        let mut left = add;
        while left > 0 {
            let n = left.min(a.len() as u64) as usize;
            old.read_exact(&mut a[..n])?;
            patch.read_exact(&mut b[..n]).context("the patch is cut short")?;
            a[..n].iter_mut().zip(&b[..n]).for_each(|(a, b)| *a = a.wrapping_add(*b));
            new.write_all(&a[..n])?;
            left -= n as u64;
        }
        let got = std::io::copy(&mut patch.by_ref().take(copy), new)?;
        ensure!(got == copy, "the patch is cut short");
        made += whole;
        at = (at + add).checked_add_signed(seek).context("the patch is damaged")?;
    }
    Ok(())
}

/// A number with its sign in the highest bit, as bsdiff writes them.
fn signed(n: u64) -> i64 {
    let size = (n & !(1 << 63)) as i64;
    if n >> 63 == 0 { size } else { -size }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn step(add: &[u8], copy: &[u8], seek: i64) -> Vec<u8> {
        let head = [add.len() as u64, copy.len() as u64, seek.unsigned_abs() | (u64::from(seek < 0) << 63)];
        head.iter().flat_map(|n| n.to_le_bytes()).chain(add.iter().copied()).chain(copy.iter().copied()).collect()
    }

    fn run(old: &[u8], patch: &[u8], size: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        apply(&mut Cursor::new(old), &mut &patch[..], size, &mut out).map(|()| out)
    }

    #[test]
    fn a_patch_makes_the_new_file() {
        let patch = [step(&[0, 1, 0], b"xy", -3), step(&[0, 0], b"", 0)].concat();
        assert_eq!(run(b"abcdef", &patch, 7).unwrap(), b"accxyab");
    }

    #[test]
    fn one_made_by_bsdiff_does_too() {
        // Something like a program: runs that repeat, with numbers in them that move.
        let old: Vec<u8> = (0..60_000u32).flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 13).to_le_bytes()).collect();
        let mut new = old[..100_000].to_vec();
        new.extend_from_slice(b"something else altogether");
        new.extend(old[90_000..].iter().enumerate().map(|(i, b)| if i % 97 == 0 { b.wrapping_add(4) } else { *b }));
        let mut patch = Vec::new();
        bsdiff::diff(&old, &new, &mut patch).unwrap();
        assert!(run(&old, &patch, new.len() as u64).unwrap() == new);
    }

    #[test]
    fn a_hostile_patch_leads_nowhere() {
        let huge = |n: [u64; 3]| n.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
        for (patch, size) in [
            (vec![], 1),
            (step(&[0; 9], b"", 0), 9),  // more than the old file has
            (step(&[0; 3], b"", 0), 2),  // more than there is to be
            (step(&[], &[], 0), 1),      // nothing, for ever
            (huge([u64::MAX, 1, 0]), 5), // round the corner
            (huge([1, u64::MAX, 0]), 5),
            ([step(&[0], b"", -9), step(&[0], b"", 0)].concat(), 2), // before the beginning
            ([step(&[0], b"", i64::MAX), step(&[0], b"", 0)].concat(), 2),
            (step(&[0; 3], b"xyz", 0)[..28].to_vec(), 6), // cut short
        ] {
            assert!(run(b"abcdef", &patch, size).is_err(), "{patch:?}");
        }
    }
}
