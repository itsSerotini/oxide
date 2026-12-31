//! WOFF2 fonts (<https://www.w3.org/TR/WOFF2/>) back to TrueType and OpenType: one brotli
//! stream with all tables, of which the outlines (`glyf`, `loca`) and the widths (`hmtx`)
//! can be packed in ways of their own.

use std::io::Read;

const GLYF: [u8; 4] = *b"glyf";
const LOCA: [u8; 4] = *b"loca";
const HMTX: [u8; 4] = *b"hmtx";

/// Tables that are named by their number.
const TAGS: &[u8; 63 * 4] = b"cmapheadhheahmtxmaxpnameOS/2postcvt fpgmglyflocaprepCFF VORGEBDTEBLCgasphdmxkern\
LTSHPCLTVDMXvheavmtxBASEGDEFGPOSGSUBEBSCJSTFMATHCBDTCBLCCOLRCPALSVG sbixacntavarbdatblocbslncvarfdscfeatfmtxfvar\
gvarhstyjustlcarmortmorxopbdproptrakZapfSilfGlatGlocFeatSill";

/// Bytes read from the start on; `None` past the end.
#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> Option<i16> {
        self.u16().map(|v| v as i16)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// `UIntBase128`: seven bits a byte.
    fn base128(&mut self) -> Option<usize> {
        let mut n = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if (i == 0 && b == 0x80) || n >> 25 != 0 {
                return None;
            }
            n = n << 7 | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Some(n as usize);
            }
        }
        None
    }

    /// `255UInt16`: small numbers in one byte.
    fn short(&mut self) -> Option<u16> {
        Some(match self.u8()? {
            253 => self.u16()?,
            255 => u16::from(self.u8()?) + 253,
            254 => u16::from(self.u8()?) + 506,
            n => u16::from(n),
        })
    }
}

/// A table of the font, as it is in the file.
struct Packed<'a> {
    tag: [u8; 4],
    is_packed: bool,
    data: &'a [u8],
}

/// The font in `file`, which may be `most` bytes large. Of a collection, the first font.
pub(crate) fn decode(file: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut r = Reader(file);
    if r.take(4)? != b"wOF2" {
        return None;
    }
    let mut flavor = r.u32()?;
    r.u32()?;
    let count = r.u16()? as usize;
    r.take(6)?;
    let compressed = r.u32()? as usize;
    r.take(24)?;

    let mut entries = Vec::with_capacity(count.min(256));
    let mut total = 0usize;
    for _ in 0..count {
        let flags = r.u8()?;
        let tag: [u8; 4] = match (flags & 0x3f) as usize {
            0x3f => r.take(4)?.try_into().ok()?,
            n => TAGS[n * 4..n * 4 + 4].try_into().ok()?,
        };
        let size = r.base128()?;
        // Outlines are packed unless it says otherwise.
        let is_packed = match (tag, flags >> 6) {
            (GLYF | LOCA, 0) | (HMTX, 1) => true,
            (GLYF | LOCA, 3) | (_, 0) => false,
            _ => return None,
        };
        let size = if is_packed { r.base128()? } else { size };
        entries.push((tag, is_packed, total, size));
        total = total.checked_add(size).filter(|t| *t <= most)?;
    }
    if &flavor.to_be_bytes() == b"ttcf" {
        r.u32()?;
        r.short()?;
        let tables = r.short()?;
        flavor = r.u32()?;
        let own = (0..tables).map(|_| entries.get(r.short()? as usize).copied()).collect::<Option<Vec<_>>>()?;
        entries = own;
    }
    let mut all = Vec::new();
    let stream = r.0.get(..compressed).unwrap_or(r.0);
    brotli_decompressor::Decompressor::new(stream, 4096).take(total as u64).read_to_end(&mut all).ok()?;
    let packed = entries.into_iter().map(|(tag, is_packed, at, size)| Some(Packed { tag, is_packed, data: all.get(at..at + size)? }));
    let packed = packed.collect::<Option<Vec<_>>>()?;
    let table = |tag: &[u8; 4]| packed.iter().find(|t| t.tag == *tag);

    let mut outlines = match table(&GLYF) {
        Some(t) if t.is_packed => Some(outlines(t.data, most)?),
        _ => None,
    };
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(packed.len());
    for t in &packed {
        let data = match t.tag {
            GLYF if t.is_packed => std::mem::take(&mut outlines.as_mut()?.glyf),
            LOCA if t.is_packed => {
                let starts = &outlines.as_ref()?.starts;
                starts.iter().flat_map(|s| s.to_be_bytes()).collect()
            }
            HMTX if t.is_packed => {
                let of_all = Reader(table(b"hhea")?.data.get(34..)?).u16()?;
                widths(t.data, of_all as usize, &outlines.as_ref()?.left)?
            }
            _ => t.data.to_vec(),
        };
        tables.push((t.tag, data));
    }
    if outlines.is_some() {
        // `loca` is always in its long form here: outlines can be larger than they were.
        let head = &mut tables.iter_mut().find(|t| &t.0 == b"head")?.1;
        head.get_mut(50..52)?.copy_from_slice(&[0, 1]);
    }
    tables.sort_by_key(|t| t.0);
    tables.dedup_by_key(|t| t.0);
    let tables: Vec<_> = tables.into_iter().map(|(tag, data)| (tag, sum(&data), data)).collect();
    Some(crate::fonts::sfnt(flavor, &tables)).filter(|f| f.len() <= most)
}

fn sum(data: &[u8]) -> u32 {
    let word = |c: &[u8]| c.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (24 - 8 * i));
    data.chunks(4).map(word).fold(0, u32::wrapping_add)
}

struct Outlines {
    glyf: Vec<u8>,
    /// Where each begins in `glyf`, and where the last ends.
    starts: Vec<u32>,
    /// The left edge of each.
    left: Vec<i16>,
}

/// The table of outlines from its packed form (§5.1), where each kind of number is in a
/// stream of its own.
fn outlines(data: &[u8], most: usize) -> Option<Outlines> {
    let mut r = Reader(data);
    r.u16()?;
    let options = r.u16()?;
    let count = r.u16()? as usize;
    r.u16()?;
    let sizes: [usize; 7] = std::array::from_fn(|_| r.u32().map_or(usize::MAX, |n| n as usize));
    let mut stream = |i: usize| r.take(sizes[i]).map(Reader);
    let (mut contours, mut points, mut flags, mut glyph) = (stream(0)?, stream(1)?, stream(2)?, stream(3)?);
    let (mut composite, mut boxes, mut instructions) = (stream(4)?, stream(5)?, stream(6)?);
    let has_box = boxes.take(count.div_ceil(32) * 4)?;
    // (Whole bytes, where the bits for the boxes are in groups of four.)
    let overlaps = if options & 1 != 0 { r.take(count.div_ceil(8))? } else { &[] };
    let bit = |bits: &[u8], i: usize| bits.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0);

    let mut out = Outlines { glyf: Vec::new(), starts: Vec::with_capacity(count + 1), left: Vec::with_capacity(count) };
    let (mut ends, mut kinds, mut xs, mut ys) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for i in 0..count {
        let start = out.glyf.len();
        if start > most {
            return None;
        }
        out.starts.push(start as u32);
        let number = contours.i16()?;
        let glyf = &mut out.glyf;
        if number == 0 {
            if bit(has_box, i) {
                return None;
            }
            out.left.push(0);
            continue;
        }
        glyf.extend(number.to_be_bytes());
        if number < 0 {
            if !bit(has_box, i) {
                return None;
            }
            glyf.extend(boxes.take(8)?);
            let mut instructed = false;
            loop {
                let mut ahead = composite;
                let f = ahead.u16()?;
                let args = if f & 1 != 0 { 4 } else { 2 };
                let scale = if f & 8 != 0 {
                    2
                } else if f & 0x40 != 0 {
                    4
                } else if f & 0x80 != 0 {
                    8
                } else {
                    0
                };
                glyf.extend(composite.take(4 + args + scale)?);
                instructed |= f & 0x100 != 0;
                if f & 0x20 == 0 {
                    break;
                }
            }
            if instructed {
                let n = glyph.short()?;
                glyf.extend(n.to_be_bytes());
                glyf.extend(instructions.take(n as usize)?);
            }
        } else {
            [&mut ends, &mut kinds, &mut xs, &mut ys].into_iter().for_each(Vec::clear);
            let (mut x, mut y, mut end) = (0i16, 0i16, 0u16);
            let (mut least, mut largest) = ((i16::MAX, i16::MAX), (i16::MIN, i16::MIN));
            let overlap = if bit(overlaps, i) { 0x40 } else { 0 };
            for _ in 0..number {
                let n = points.short()?;
                end = end.checked_add(n)?;
                ends.extend(end.checked_sub(1)?.to_be_bytes());
                for _ in 0..n {
                    let flag = flags.u8()?;
                    let (dx, dy) = step(flag & 0x7f, &mut glyph)?;
                    (x, y) = (x.wrapping_add(dx), y.wrapping_add(dy));
                    least = (least.0.min(x), least.1.min(y));
                    largest = (largest.0.max(x), largest.1.max(y));
                    let kind = u8::from(flag & 0x80 == 0) | overlap | part(dx, &mut xs, 0x02, 0x10) | part(dy, &mut ys, 0x04, 0x20);
                    kinds.push(kind);
                }
            }
            if bit(has_box, i) {
                glyf.extend(boxes.take(8)?);
            } else if kinds.is_empty() {
                glyf.extend([0; 8]);
            } else {
                [least.0, least.1, largest.0, largest.1].iter().for_each(|v| glyf.extend(v.to_be_bytes()));
            }
            glyf.extend(&ends);
            let n = glyph.short()?;
            glyf.extend(n.to_be_bytes());
            glyf.extend(instructions.take(n as usize)?);
            [&kinds, &xs, &ys].into_iter().for_each(|v| glyf.extend(v));
        }
        out.left.push(i16::from_be_bytes([glyf[start + 2], glyf[start + 3]]));
        glyf.resize(glyf.len().next_multiple_of(4), 0);
    }
    out.starts.push(out.glyf.len() as u32);
    Some(out)
}

/// Writes one part of a step between points as `glyf` has them, and gives the bits that say
/// how: `short` for one byte, `same` for its sign, or alone for no step.
fn part(d: i16, to: &mut Vec<u8>, short: u8, same: u8) -> u8 {
    match d {
        0 => return same,
        -255..=255 => to.push(d.unsigned_abs() as u8),
        _ => to.extend(d.to_be_bytes()),
    }
    match d {
        1..=255 => short | same,
        -255..=-1 => short,
        _ => 0,
    }
}

/// The step to the next point: how many bytes and bits it takes goes by `kind` (§5.2).
fn step(kind: u8, r: &mut Reader) -> Option<(i16, i16)> {
    let k = i32::from(kind);
    let mut byte = || r.u8().map(i32::from);
    let sign = |bits: i32, v: i32| if bits & 1 != 0 { v } else { -v };
    let (dx, dy) = match k {
        0..10 => (0, sign(k, ((k & 14) << 7) + byte()?)),
        10..20 => (sign(k, (((k - 10) & 14) << 7) + byte()?), 0),
        20..84 => {
            let (n, b) = (k - 20, byte()?);
            (sign(k, 1 + (n & 0x30) + (b >> 4)), sign(k >> 1, 1 + ((n & 0x0c) << 2) + (b & 0x0f)))
        }
        84..120 => {
            let n = k - 84;
            (sign(k, 1 + ((n / 12) << 8) + byte()?), sign(k >> 1, 1 + (((n % 12) >> 2) << 8) + byte()?))
        }
        120..124 => {
            let (a, b, c) = (byte()?, byte()?, byte()?);
            (sign(k, (a << 4) + (b >> 4)), sign(k >> 1, ((b & 0x0f) << 8) + c))
        }
        _ => (sign(k, (byte()? << 8) + byte()?), sign(k >> 1, (byte()? << 8) + byte()?)),
    };
    Some((dx as i16, dy as i16))
}

/// The table of widths from its packed form (§5.4): distances from the left that are the
/// left edges of the outlines aren't in it. The first `of_all` have a width of their own.
fn widths(data: &[u8], of_all: usize, left: &[i16]) -> Option<Vec<u8>> {
    let mut r = Reader(data);
    let flags = r.u8()?;
    let mut widths = Reader(r.take(of_all * 2)?);
    let mut out = Vec::with_capacity(of_all * 2 + left.len() * 2);
    for (i, edge) in left.iter().enumerate() {
        let has_width = i < of_all;
        if has_width {
            out.extend(widths.take(2)?);
        }
        let is_edge = flags & if has_width { 1 } else { 2 } != 0;
        out.extend(if is_edge { *edge } else { r.i16()? }.to_be_bytes());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be(v: &[i16]) -> Vec<u8> {
        v.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// Nine glyphs: the first a triangle, the others empty.
    fn packed(overlaps: &[u8]) -> Vec<u8> {
        let mut contours = be(&[1]);
        contours.resize(18, 0);
        // On 10,20 (one byte), 10,320 (up), 310,320 (right); no instructions.
        let streams: [Vec<u8>; 7] = [contours, vec![3], vec![27, 1 + 2, 10 + 1 + 2], vec![0x93, 44, 44, 0], vec![], vec![0; 4], vec![]];
        let mut out = be(&[0, i16::from(!overlaps.is_empty()), 9, 0]);
        streams.iter().for_each(|s| out.extend((s.len() as u32).to_be_bytes()));
        streams.iter().for_each(|s| out.extend(s));
        out.extend(overlaps);
        out
    }

    #[test]
    fn outlines_are_unpacked() {
        let got = outlines(&packed(&[0x80, 0]), 1000).unwrap();
        assert_eq!(got.left, [10, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(got.starts[..3], [0, 24, 24]);
        assert_eq!(got.glyf[..14], be(&[1, 10, 20, 310, 320, 2, 0]));
        // Steps of 10, 20; 0, 300; 300, 0.
        assert_eq!(got.glyf[14..], [0x77, 0x51, 0x61, 10, 1, 44, 20, 1, 44, 0]);
        assert_eq!(outlines(&packed(&[]), 1000).unwrap().glyf[14], 0x37, "no bits of overlaps");
        assert!(outlines(&packed(&[0x80]), 1000).is_none(), "cut short");
    }

    #[test]
    fn widths_are_unpacked() {
        let data = [&[1][..], &be(&[500, 600]), &be(&[7])].concat();
        assert_eq!(widths(&data, 2, &[10, 20, 30]).unwrap(), be(&[500, 10, 600, 20, 7]));
        let all = [&[0][..], &be(&[500]), &be(&[1, 2])].concat();
        assert_eq!(widths(&all, 1, &[10, 20]).unwrap(), be(&[500, 1, 2]));
        assert!(widths(&all, 2, &[10, 20]).is_none());
    }

    #[test]
    fn broken_files_are_refused() {
        assert!(decode(b"wOF2", 1000).is_none());
        let mut file = vec![0u8; 60];
        file[..4].copy_from_slice(b"wOF2");
        file[13] = 9;
        assert!(decode(&file, 1000).is_none());
    }
}
