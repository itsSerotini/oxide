//! Moving pictures for tests, made on the spot: every frame is one colour.

use std::io::Cursor;

use image::{Delay, Frame, ImageFormat, Rgba, RgbaImage};

pub struct Sample<'a> {
    pub size: (u32, u32),
    /// Each frame's colour, and how long it shows (ms).
    pub frames: &'a [([u8; 4], u32)],
    /// How often it runs (0: without end).
    pub plays: u16,
}

impl Sample<'_> {
    fn stills(&self) -> impl Iterator<Item = (RgbaImage, u32)> + '_ {
        self.frames.iter().map(|(c, ms)| (RgbaImage::from_pixel(self.size.0, self.size.1, Rgba(*c)), *ms))
    }

    pub fn gif(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = image::codecs::gif::GifEncoder::new(&mut out);
        // (A GIF says how often it is repeated.)
        let repeat = match self.plays {
            0 => Some(image::codecs::gif::Repeat::Infinite),
            1 => None,
            n => Some(image::codecs::gif::Repeat::Finite(n - 1)),
        };
        if let Some(r) = repeat {
            e.set_repeat(r).unwrap();
        }
        for (img, ms) in self.stills() {
            e.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(ms, 1))).unwrap();
        }
        drop(e);
        out
    }

    pub fn webp(&self) -> Vec<u8> {
        let chunk = |name: &[u8; 4], data: &[u8]| {
            let mut c = [name, &(data.len() as u32).to_le_bytes()[..], data].concat();
            c.extend(std::iter::repeat_n(0, data.len() % 2));
            c
        };
        let u24 = |v: u32| v.to_le_bytes()[..3].to_vec();
        let size = [u24(self.size.0 - 1), u24(self.size.1 - 1)].concat();
        let mut body = b"WEBP".to_vec();
        // Alpha and animation.
        body.extend(chunk(b"VP8X", &[&[0x12, 0, 0, 0][..], &size].concat()));
        body.extend(chunk(b"ANIM", &[&[255; 4][..], &self.plays.to_le_bytes()].concat()));
        for (img, ms) in self.stills() {
            let mut file = Cursor::new(Vec::new());
            img.write_to(&mut file, ImageFormat::WebP).unwrap();
            // What follows the file's own header: the picture's chunk.
            let at = [&[0; 6][..], &size, &u24(ms), &[0b10]].concat();
            body.extend(chunk(b"ANMF", &[&at[..], &file.get_ref()[12..]].concat()));
        }
        chunk(b"RIFF", &body)
    }

    pub fn apng(&self) -> Vec<u8> {
        let chunk = |name: &[u8; 4], data: &[u8]| {
            let named = [name, data].concat();
            [&(data.len() as u32).to_be_bytes()[..], &named, &crc(&named).to_be_bytes()].concat()
        };
        let (w, h) = (self.size.0.to_be_bytes(), self.size.1.to_be_bytes());
        let (mut out, mut number) = (Vec::new(), 0u32);
        for (i, (img, ms)) in self.stills().enumerate() {
            let mut file = Cursor::new(Vec::new());
            img.write_to(&mut file, ImageFormat::Png).unwrap();
            let file = file.into_inner();
            if i == 0 {
                // The signature and the header.
                out.extend(&file[..33]);
                out.extend(chunk(b"acTL", &[(self.frames.len() as u32).to_be_bytes(), u32::from(self.plays).to_be_bytes()].concat()));
            }
            let control = [&number.to_be_bytes()[..], &w, &h, &[0; 8], &(ms as u16).to_be_bytes(), &1000u16.to_be_bytes(), &[0, 0]];
            out.extend(chunk(b"fcTL", &control.concat()));
            number += 1;
            let mut rest = &file[33..];
            while rest.len() >= 12 {
                let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
                let (name, data) = (&rest[4..8], &rest[8..8 + len]);
                if name == b"IDAT" && i == 0 {
                    out.extend(chunk(b"IDAT", data));
                } else if name == b"IDAT" {
                    out.extend(chunk(b"fdAT", &[&number.to_be_bytes()[..], data].concat()));
                    number += 1;
                }
                rest = &rest[12 + len..];
            }
        }
        out.extend(chunk(b"IEND", &[]));
        out
    }
}

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |c, b| (0..8).fold(c ^ u32::from(*b), |c, _| (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())))
}
