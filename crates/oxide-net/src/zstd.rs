//! `Content-Encoding: zstd` (RFC 8878), as the bytes come.
//!
//! `ruzstd` decodes a block that is there as a whole. Which bytes that takes is found out here,
//! from the few in front of each frame and block that say so.

use std::io::{Error, ErrorKind, Result, Write};

use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

/// How far back a body may refer. Senders have to keep to it on the web (RFC 9659), so nobody
/// can make a browser hold more.
const WINDOW: u64 = 8 << 20;

pub(crate) struct Zstd<W> {
    decoder: FrameDecoder,
    /// What came and isn't decoded yet.
    waiting: Vec<u8>,
    at: At,
    pub to: W,
}

enum At {
    /// The start of a frame.
    Frame,
    /// A block of one, which may have a checksum at its end.
    Block { checksum: bool },
    /// So many bytes that mean nothing.
    Skipped(usize),
}

fn bad(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorKind::InvalidData, e.to_string())
}

impl<W: Write> Zstd<W> {
    pub fn new(to: W) -> Self {
        let mut decoder = FrameDecoder::new();
        decoder.set_max_window_size(WINDOW);
        Self { decoder, waiting: Vec::new(), at: At::Frame, to }
    }

    pub fn push(&mut self, b: &[u8]) -> Result<()> {
        self.waiting.extend_from_slice(b);
        let waiting = std::mem::take(&mut self.waiting);
        let mut rest = &waiting[..];
        while self.step(&mut rest)? {}
        self.waiting = rest.to_vec();
        Ok(())
    }

    /// All has come. An error if there should have been more.
    pub fn finish(&self) -> Result<()> {
        match self.at {
            At::Frame if self.waiting.is_empty() => Ok(()),
            _ => Err(ErrorKind::UnexpectedEof.into()),
        }
    }

    /// Takes the next part off `rest`, if all of it is there.
    fn step(&mut self, rest: &mut &[u8]) -> Result<bool> {
        match self.at {
            At::Skipped(n) => {
                let now = n.min(rest.len());
                *rest = &rest[now..];
                self.at = if n == now { At::Frame } else { At::Skipped(n - now) };
                Ok(n == now)
            }
            At::Frame => {
                let Some(magic) = rest.first_chunk::<4>().map(|m| u32::from_le_bytes(*m)) else { return Ok(false) };
                if magic & 0xffff_fff0 == 0x184d_2a50 {
                    let Some(n) = rest.get(4..8).and_then(|n| n.first_chunk::<4>()) else { return Ok(false) };
                    self.at = At::Skipped(u32::from_le_bytes(*n) as usize);
                    *rest = &rest[8..];
                    return Ok(true);
                }
                if magic != 0xfd2f_b528 {
                    return Err(bad("it isn't zstd"));
                }
                let Some(&says) = rest.get(4) else { return Ok(false) };
                let single = says & 0x20 != 0;
                let size = [usize::from(single), 2, 4, 8][usize::from(says >> 6)];
                let dictionary = [0, 1, 2, 4][usize::from(says & 3)];
                let len = 5 + usize::from(!single) + dictionary + size;
                let Some((mut head, after)) = rest.split_at_checked(len) else { return Ok(false) };
                self.decoder.reset(&mut head).map_err(bad)?;
                self.at = At::Block { checksum: says & 4 != 0 };
                *rest = after;
                Ok(true)
            }
            At::Block { checksum } => {
                let [a, b, c, ..] = **rest else { return Ok(false) };
                let head = u32::from_le_bytes([a, b, c, 0]);
                let last = head & 1 != 0;
                // (One byte again and again.)
                let body = if head >> 1 & 3 == 1 { 1 } else { head as usize >> 3 };
                let sum = if last && checksum { 4 } else { 0 };
                let Some((mut block, after)) = rest.split_at_checked(3 + body + sum) else {
                    // No block is longer than 128 KB: nobody has us collect more.
                    return if body > 128 << 10 { Err(bad("a block is too long")) } else { Ok(false) };
                };
                // (The checksum isn't compared: what comes over TLS came whole.)
                self.decoder.decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1)).map_err(bad)?;
                self.decoder.collect_to_writer(&mut self.to)?;
                if last {
                    self.at = At::Frame;
                }
                *rest = after;
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    use super::*;

    fn text() -> Vec<u8> {
        (0..40_000u32).flat_map(|i| format!("line {} of it\n", i * i % 977).into_bytes()).collect()
    }

    fn decode(data: &[u8], step: usize) -> Result<Vec<u8>> {
        let mut z = Zstd::new(Vec::new());
        data.chunks(step).try_for_each(|c| z.push(c))?;
        z.finish()?;
        Ok(z.to)
    }

    #[test]
    fn it_comes_in_any_pieces() {
        let text = text();
        let mut data = compress_to_vec(&text[..], CompressionLevel::Fastest);
        for step in [1, 7, 4096, usize::MAX] {
            assert!(decode(&data, step).unwrap() == text, "in pieces of {step}");
        }
        // Some that means nothing, and another frame after it.
        data.extend([0x5a, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3]);
        data.extend(compress_to_vec(&b"more"[..], CompressionLevel::Uncompressed));
        assert!(decode(&data, 5).unwrap() == [&text[..], b"more"].concat());
        assert_eq!(decode(&[], 1).unwrap(), b"");
    }

    #[test]
    fn what_is_broken_is_an_error() {
        let text = text();
        let good = compress_to_vec(&text[..], CompressionLevel::Fastest);
        assert!(decode(b"not zstd at all", 4).is_err());
        for cut in [1, 4, 6, 20, good.len() - 1] {
            assert_eq!(decode(&good[..cut], 64).unwrap_err().kind(), ErrorKind::UnexpectedEof, "{cut}");
        }
        // A window of 2 GB, and one that is allowed.
        let frame = |window: u8| [0x28, 0xb5, 0x2f, 0xfd, 0, window, 1, 0, 0];
        assert!(decode(&frame(21 << 3), 64).is_err());
        assert_eq!(decode(&frame(13 << 3), 64).unwrap(), b"");
        // Whatever is changed: an answer or an error, and nothing else.
        let mut seed = 7u64;
        for _ in 0..300 {
            let mut data = good.clone();
            for _ in 0..4 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let at = (seed >> 33) as usize % data.len().min(3000);
                data[at] ^= (seed >> 20) as u8;
            }
            let _ = decode(&data, 5000);
        }
    }
}
