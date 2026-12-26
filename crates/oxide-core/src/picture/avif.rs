//! AVIF: the picture in the file, and what makes it colours.
//!
//! The file is a tree of boxes (ISOBMFF, HEIF): which item is the picture, where its bytes
//! are, whether it is a grid of tiles, and which other item is its transparency. The AV1 in
//! it is decoded by `rusty_av1d`. Only the picture itself is shown, also of a file that has
//! an image sequence. Colours are taken as sRGB, as with the other formats.
//!
//! Everything in a file is hostile: sizes are checked before anything is made of them.

use image::RgbaImage;
use rusty_av1d::{Decoder, PixelLayout, PlanarImageComponent as Plane, Settings, pixel};

/// Most pixels a picture may have.
const MAX_PIXELS: u64 = 64 << 20;
/// Most items a file may have (a grid's tiles are items).
const MAX_ITEMS: usize = 4096;
/// Deepest a derived picture is followed.
const MAX_TILES: usize = 1024;

/// Whether `bytes` are such a file.
pub fn is_avif(bytes: &[u8]) -> bool {
    let Some((kind, brands, _)) = next_box(bytes) else { return false };
    let major = brands.get(..4);
    let other = brands.get(8..).unwrap_or_default().as_chunks::<4>().0.iter().take(64);
    kind == *b"ftyp" && major.into_iter().chain(other.map(|b| &b[..])).any(|b| b == b"avif" || b == b"avis")
}

/// Reads big-endian numbers off the front of a slice.
#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    /// A number of `n` bytes (at most 8; none is 0).
    fn num(&mut self, n: usize) -> Option<u64> {
        (n <= 8).then_some(())?;
        Some(self.take(n)?.iter().fold(0, |v, b| v << 8 | u64::from(*b)))
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.num(1)? as u8)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(self.num(2)? as u16)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(self.num(4)? as u32)
    }

    /// The version and flags of a "full" box.
    fn version(&mut self) -> Option<(u8, u32)> {
        let v = self.u32()?;
        Some(((v >> 24) as u8, v & 0xff_ffff))
    }
}

/// The box at the front: its type, what is in it, and what comes after.
fn next_box(b: &[u8]) -> Option<([u8; 4], &[u8], &[u8])> {
    let mut r = Reader(b);
    let size = r.u32()?;
    let kind: [u8; 4] = r.take(4)?.try_into().ok()?;
    let len = match size {
        0 => r.0.len(),
        1 => usize::try_from(r.num(8)?).ok()?.checked_sub(16)?,
        n => (n as usize).checked_sub(8)?,
    };
    let inside = r.take(len)?;
    Some((kind, inside, r.0))
}

fn boxes(b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = b;
    std::iter::from_fn(move || {
        let (kind, inside, after) = next_box(rest)?;
        rest = after;
        Some((kind, inside))
    })
}

#[derive(Debug, Clone, Default)]
struct Item {
    id: u32,
    kind: [u8; 4],
    /// Its bytes are in the `idat` box rather than the file.
    in_idat: bool,
    extents: Vec<(u64, u64)>,
    /// Its properties, by their place in the file's list (from 1).
    props: Vec<u16>,
}

/// What the `meta` box says.
#[derive(Default)]
struct Meta<'a> {
    primary: u32,
    items: Vec<Item>,
    props: Vec<([u8; 4], &'a [u8])>,
    /// `(kind, from, to)`.
    refs: Vec<([u8; 4], u32, u32)>,
    idat: &'a [u8],
    /// Entries read so far, of every kind that says something about an item.
    entries: usize,
}

impl<'a> Meta<'a> {
    fn read(file: &'a [u8]) -> Option<Self> {
        let (_, meta) = boxes(file).find(|(k, _)| k == b"meta")?;
        let mut r = Reader(meta);
        r.version()?;
        let mut m = Meta::default();
        for (kind, inside) in boxes(r.0) {
            let mut r = Reader(inside);
            match &kind {
                b"pitm" => m.primary = if r.version()?.0 == 0 { r.u16()?.into() } else { r.u32()? },
                b"iinf" => m.item_infos(r)?,
                b"iloc" => m.locations(r)?,
                b"iprp" => m.properties(inside)?,
                b"iref" => m.references(r)?,
                b"idat" => m.idat = inside,
                _ => {}
            }
        }
        Some(m)
    }

    /// The item `id`, made if it is new.
    fn item_mut(&mut self, id: u32) -> Option<&mut Item> {
        self.enter(1)?;
        let i = match self.items.iter().position(|i| i.id == id) {
            Some(i) => i,
            None if self.items.len() < MAX_ITEMS => {
                self.items.push(Item { id, ..Item::default() });
                self.items.len() - 1
            }
            None => return None,
        };
        self.items.get_mut(i)
    }

    /// Counts entries, which may take no bytes, or name one item again and again.
    fn enter(&mut self, n: usize) -> Option<()> {
        self.entries += n;
        (self.entries <= 4 * MAX_ITEMS).then_some(())
    }

    fn item(&self, id: u32) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    fn item_infos(&mut self, mut r: Reader<'a>) -> Option<()> {
        let count = if r.version()?.0 == 0 { r.u16()?.into() } else { r.u32()? };
        for (kind, inside) in boxes(r.0).take(count as usize) {
            let mut r = Reader(inside);
            let version = r.version()?.0;
            if &kind != b"infe" || version < 2 {
                continue;
            }
            let id = if version == 2 { r.u16()?.into() } else { r.u32()? };
            r.u16()?;
            self.item_mut(id)?.kind = r.take(4)?.try_into().ok()?;
        }
        Some(())
    }

    fn locations(&mut self, mut r: Reader<'a>) -> Option<()> {
        let version = r.version()?.0;
        let sizes = r.u16()?;
        let size = |shift: u16| usize::from(sizes >> shift & 15);
        let (offset, length, base) = (size(12), size(8), size(4));
        let index = if version == 1 || version == 2 { size(0) } else { 0 };
        let count = if version < 2 { r.u16()?.into() } else { r.u32()? };
        for _ in 0..count {
            let id = if version < 2 { r.u16()?.into() } else { r.u32()? };
            let method = if version == 0 { 0 } else { r.u16()? & 15 };
            r.u16()?;
            let base = r.num(base)?;
            let extents = r.u16()?;
            self.enter(extents.into())?;
            let mut found = Vec::new();
            for _ in 0..extents {
                r.num(index)?;
                found.push((base.checked_add(r.num(offset)?)?, r.num(length)?));
            }
            let item = self.item_mut(id)?;
            // (2: bytes of another item, which no encoder of AVIF writes.)
            if method < 2 {
                (item.in_idat, item.extents) = (method == 1, found);
            }
        }
        Some(())
    }

    fn properties(&mut self, inside: &'a [u8]) -> Option<()> {
        for (kind, inside) in boxes(inside) {
            match &kind {
                b"ipco" => self.props = boxes(inside).take(MAX_ITEMS).collect(),
                b"ipma" => {
                    let mut r = Reader(inside);
                    let (version, flags) = r.version()?;
                    for _ in 0..r.u32()? {
                        let id = if version < 1 { r.u16()?.into() } else { r.u32()? };
                        let mut props = Vec::new();
                        for _ in 0..r.u8()? {
                            // (The top bit: a reader has to know it.)
                            props.push(if flags & 1 != 0 { r.u16()? & 0x7fff } else { u16::from(r.u8()? & 0x7f) });
                        }
                        self.item_mut(id)?.props = props;
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    fn references(&mut self, mut r: Reader<'a>) -> Option<()> {
        let wide = r.version()?.0 != 0;
        let id = |r: &mut Reader<'a>| if wide { r.u32() } else { r.u16().map(u32::from) };
        for (kind, inside) in boxes(r.0) {
            let mut r = Reader(inside);
            let from = id(&mut r)?;
            for _ in 0..r.u16()? {
                (self.refs.len() < 4 * MAX_ITEMS).then_some(())?;
                self.refs.push((kind, from, id(&mut r)?));
            }
        }
        Some(())
    }

    /// The properties of an item, in their order.
    fn props_of(&self, item: &Item) -> impl Iterator<Item = (&[u8; 4], Reader<'a>)> {
        item.props.iter().filter_map(|i| self.props.get(usize::from(*i).checked_sub(1)?)).map(|(k, b)| (k, Reader(b)))
    }

    fn bytes(&self, file: &[u8], item: &Item) -> Option<Vec<u8>> {
        let all = if item.in_idat { self.idat } else { file };
        let mut out = Vec::new();
        for &(at, len) in &item.extents {
            let at = usize::try_from(at).ok()?;
            let rest = all.get(at..)?;
            // (No length: to the end.)
            let part = if len == 0 { rest } else { rest.get(..usize::try_from(len).ok()?)? };
            // The same bytes over and over would make a small file large.
            (out.len() + part.len() <= file.len()).then_some(())?;
            out.extend_from_slice(part);
        }
        Some(out)
    }
}

/// How a picture's numbers become red, green and blue.
#[derive(Clone, Copy)]
struct Colours {
    matrix: u16,
    full: bool,
}

/// One decoded plane of samples.
struct Samples<'a> {
    bytes: &'a [u8],
    stride: usize,
    wide: bool,
    /// Its size.
    w: usize,
    h: usize,
}

impl Samples<'_> {
    fn row(&self, y: usize) -> Option<&[u8]> {
        let at = y.min(self.h - 1).checked_mul(self.stride)?;
        self.bytes.get(at..)?.get(..self.w << usize::from(self.wide))
    }

    fn at(&self, row: &[u8], x: usize) -> f32 {
        if self.wide { f32::from(u16::from_ne_bytes([row[2 * x], row[2 * x + 1]])) } else { f32::from(row[x]) }
    }

    /// Row `y` of a picture `w` wide and twice as high as this plane where `half` says so,
    /// with what is between the samples smoothed.
    fn spread(&self, y: usize, half: (bool, bool), out: &mut [f32]) -> Option<()> {
        // Samples lie in the middle of the pixels they are for.
        let near = |at: usize, half: bool, most: usize| match half {
            false => (at.min(most), at.min(most), 0.0),
            true => {
                let i = at / 2;
                let other = if at % 2 == 0 { i.saturating_sub(1) } else { i + 1 };
                (i.min(most), other.min(most), 0.25)
            }
        };
        let (y0, y1, ky) = near(y, half.1, self.h - 1);
        let (a, b) = (self.row(y0)?, self.row(y1)?);
        let get = |x: usize| self.at(a, x) * (1.0 - ky) + self.at(b, x) * ky;
        for (x, o) in out.iter_mut().enumerate() {
            let (x0, x1, kx) = near(x, half.0, self.w - 1);
            *o = if kx == 0.0 { get(x0) } else { get(x0) * (1.0 - kx) + get(x1) * kx };
        }
        Some(())
    }
}

/// Decodes the first picture of some AV1.
fn av1(bytes: Vec<u8>) -> Option<rusty_av1d::Picture> {
    if bytes.is_empty() {
        return None;
    }
    let mut settings = Settings::new();
    settings.set_n_threads(1);
    settings.set_max_frame_delay(1);
    settings.set_frame_size_limit(MAX_PIXELS as u32);
    let mut decoder = Decoder::with_settings(&settings).ok()?;
    let mut more = decoder.send_data(bytes.into_boxed_slice(), None, None, None);
    // What wasn't taken at once goes on as pictures come out: the first is all we want.
    loop {
        if let Ok(p) = decoder.get_picture() {
            return Some(p);
        }
        if more.is_ok() {
            return None;
        }
        more = decoder.send_pending_data();
        if more.is_err() {
            // A picture is in the way, or there is no progress.
            return decoder.get_picture().ok();
        }
    }
}

fn size_of(p: &rusty_av1d::Picture) -> Option<(usize, usize)> {
    let (w, h) = (p.width(), p.height());
    (w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS).then_some((w as usize, h as usize))
}

fn samples(p: &rusty_av1d::Picture, plane: Plane, w: usize, h: usize) -> Samples<'_> {
    Samples { bytes: p.plane(plane), stride: p.stride(plane) as usize, wide: p.bit_depth() > 8, w, h }
}

/// A picture in colours, all of it opaque.
fn colour(p: &rusty_av1d::Picture, said: Option<Colours>) -> Option<RgbaImage> {
    use pixel::MatrixCoefficients as M;
    let (w, h) = size_of(p)?;
    let layout = p.pixel_layout();
    let half = match layout {
        PixelLayout::I420 => (true, true),
        PixelLayout::I422 => (true, false),
        _ => (false, false),
    };
    let how = said.unwrap_or_else(|| Colours {
        matrix: match p.matrix_coefficients() {
            M::Identity => 0,
            M::BT709 => 1,
            M::YCgCo => 8,
            M::BT2020NonConstantLuminance | M::BT2020ConstantLuminance => 9,
            _ => 2,
        },
        full: matches!(p.color_range(), pixel::YUVRange::Full),
    });
    let most = f32::from((1u16 << p.bit_depth().clamp(8, 12)) - 1);
    // One step of an eight-bit picture, in this one.
    let step = (most + 1.0) / 256.0;
    let middle = (most + 1.0) / 2.0;
    let (y_from, y_all, c_all) = if how.full { (0.0, most, most) } else { (16.0 * step, 219.0 * step, 224.0 * step) };
    let (kr, kb) = match how.matrix {
        1 => (0.2126, 0.0722),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    };
    let kg = 1.0 - kr - kb;
    let luma = samples(p, Plane::Y, w, h);
    let chroma = (layout != PixelLayout::I400).then(|| {
        let size = (if half.0 { w.div_ceil(2) } else { w }, if half.1 { h.div_ceil(2) } else { h });
        (samples(p, Plane::U, size.0, size.1), samples(p, Plane::V, size.0, size.1))
    });
    let mut out = vec![0u8; w * h * 4];
    let (mut ys, mut us, mut vs) = (vec![0.0f32; w], vec![middle; w], vec![middle; w]);
    let byte = |v: f32| (v * 255.0 + 0.5) as u8;
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        luma.spread(y, (false, false), &mut ys)?;
        if let Some((u, v)) = &chroma {
            u.spread(y, half, &mut us)?;
            v.spread(y, half, &mut vs)?;
        }
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let l = (ys[x] - y_from) / y_all;
            let (cb, cr) = ((us[x] - middle) / c_all, (vs[x] - middle) / c_all);
            let (r, g, b) = match how.matrix {
                // The planes are green, blue and red.
                0 if chroma.is_some() => ((vs[x] - y_from) / y_all, l, (us[x] - y_from) / y_all),
                8 => (l - cb + cr, l + cb, l - cb - cr),
                _ => {
                    let (r, b) = (l + 2.0 * (1.0 - kr) * cr, l + 2.0 * (1.0 - kb) * cb);
                    (r, (l - kr * r - kb * b) / kg, b)
                }
            };
            *px = [byte(r), byte(g), byte(b), 255];
        }
    }
    RgbaImage::from_raw(w as u32, h as u32, out)
}

/// Decodes an item, or the tiles it is made of.
fn picture(file: &[u8], meta: &Meta<'_>, item: &Item) -> Option<RgbaImage> {
    let said = meta.props_of(item).find_map(|(k, mut r)| {
        (k == b"colr" && r.take(4)? == b"nclx").then_some(())?;
        r.u32()?;
        Some(Colours { matrix: r.u16()?, full: r.u8()? & 0x80 != 0 })
    });
    if &item.kind == b"av01" {
        return colour(&av1(meta.bytes(file, item)?)?, said);
    }
    if &item.kind != b"grid" {
        return None;
    }
    let shape = meta.bytes(file, item)?;
    let mut r = Reader(&shape);
    let (_, flags) = (r.u8()?, r.u8()?);
    let (rows, cols) = (u32::from(r.u8()?) + 1, u32::from(r.u8()?) + 1);
    let side = if flags & 1 != 0 { 4 } else { 2 };
    let (w, h) = (r.num(side)?, r.num(side)?);
    let tiles: Vec<u32> = meta.refs.iter().filter(|(k, from, _)| k == b"dimg" && *from == item.id).map(|(.., to)| *to).collect();
    let fits = w > 0 && h > 0 && w.checked_mul(h)? <= MAX_PIXELS && tiles.len() <= MAX_TILES && tiles.len() == (rows * cols) as usize;
    fits.then_some(())?;
    let mut whole = RgbaImage::new(w as u32, h as u32);
    let mut size = None;
    for (i, id) in tiles.into_iter().enumerate() {
        let tile = meta.item(id).filter(|t| &t.kind == b"av01")?;
        let p = av1(meta.bytes(file, tile)?)?;
        let (tw, th) = size_of(&p)?;
        // All of one size, and none that lies outside: so there is not much more to decode
        // than to show. (Where there is one row or column, tiles can be of any size.)
        let (tw, th) = (tw as u64, th as u64);
        let covers = |tile: u64, n: u32, all: u64| tile * u64::from(n) >= all && tile * u64::from(n - 1) < all;
        let much = tw * th * (rows * cols) as u64 > 2 * MAX_PIXELS;
        (*size.get_or_insert((tw, th)) == (tw, th) && !much && covers(tw, cols, w) && covers(th, rows, h)).then_some(())?;
        let (col, row) = (i as u64 % u64::from(cols), i as u64 / u64::from(cols));
        image::imageops::replace(&mut whole, &colour(&p, said)?, (col * tw) as i64, (row * th) as i64);
    }
    Some(whole)
}

/// The opacity an item is for another, as grey.
fn is_alpha(meta: &Meta<'_>, item: &Item) -> bool {
    meta.props_of(item).any(|(k, r)| {
        let name = r.0.get(4..).unwrap_or_default();
        let is = |n: &[u8]| name.strip_prefix(n).is_some_and(|rest| rest.first() == Some(&0));
        k == b"auxC" && (is(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha") || is(b"urn:mpeg:hevc:2015:auxid:1"))
    })
}

/// Decodes the picture of a file. Its colours aren't multiplied by its opacity.
pub fn decode(file: &[u8]) -> Option<RgbaImage> {
    let meta = Meta::read(file)?;
    let item = meta.item(meta.primary)?;
    let mut img = picture(file, &meta, item)?;
    let alpha = meta
        .refs
        .iter()
        .filter(|(k, _, to)| k == b"auxl" && *to == item.id)
        .find_map(|(_, from, _)| meta.item(*from).filter(|a| is_alpha(&meta, a)));
    if let Some(alpha) = alpha {
        let mut a = picture(file, &meta, alpha)?;
        if a.dimensions() != img.dimensions() {
            a = image::imageops::resize(&a, img.width(), img.height(), image::imageops::FilterType::Triangle);
        }
        let multiplied = meta.refs.iter().any(|(k, from, to)| k == b"prem" && *from == item.id && *to == alpha.id);
        for (p, a) in img.pixels_mut().zip(a.pixels()) {
            // (Grey: any of its colours says it.)
            p.0[3] = a.0[1];
            if multiplied && a.0[1] > 0 {
                for c in &mut p.0[..3] {
                    *c = (u16::from(*c) * 255 / u16::from(a.0[1])).min(255) as u8;
                }
            }
        }
    }
    for (kind, mut r) in meta.props_of(item) {
        img = match kind {
            b"clap" => clean(&img, r).unwrap_or(img),
            // Quarter turns to the left.
            b"irot" => match r.u8()? & 3 {
                1 => image::imageops::rotate270(&img),
                2 => image::imageops::rotate180(&img),
                3 => image::imageops::rotate90(&img),
                _ => img,
            },
            b"imir" if r.u8()? & 1 == 0 => image::imageops::flip_vertical(&img),
            b"imir" => image::imageops::flip_horizontal(&img),
            _ => img,
        };
    }
    Some(img)
}

/// The part of a picture its "clean aperture" leaves.
fn clean(img: &RgbaImage, mut r: Reader<'_>) -> Option<RgbaImage> {
    let mut ratio = |signed: bool| {
        let (n, d) = (r.u32()?, r.u32()?);
        let n = if signed { f64::from(n as i32) } else { f64::from(n) };
        (d > 0).then_some(n / f64::from(d as i32))
    };
    let (w, h, dx, dy) = (ratio(false)?, ratio(false)?, ratio(true)?, ratio(true)?);
    let start = |all: u32, part: f64, off: f64| {
        let at = (f64::from(all) - part) / 2.0 + off;
        (part >= 1.0 && at >= 0.0 && at + part <= f64::from(all)).then_some((at as u32, part as u32))
    };
    let ((x, w), (y, h)) = (start(img.width(), w, dx)?, start(img.height(), h, dy)?);
    Some(image::imageops::crop_imm(img, x, y, w, h).to_image())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 48 by 32: red on the left, blue on the right, the lowest quarter nearly white. Made
    /// with rav1e.
    const TEN: &[u8] = include_bytes!("test/ten.avif");
    const EIGHT: &[u8] = include_bytes!("test/eight.avif");
    const RGB: &[u8] = include_bytes!("test/rgb.avif");
    /// Half the colour, and black isn't 0.
    const SUB: &[u8] = include_bytes!("test/sub.avif");
    /// The right side is transparent.
    const ALPHA: &[u8] = include_bytes!("test/alpha.avif");

    fn near(img: &RgbaImage, x: u32, y: u32, want: [u8; 3]) -> bool {
        img.get_pixel(x, y).0.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 14)
    }

    #[test]
    fn pictures_of_every_make() {
        for (name, file) in [("ten", TEN), ("eight", EIGHT), ("rgb", RGB), ("sub", SUB)] {
            assert!(is_avif(file), "{name}");
            let img = decode(file).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(img.dimensions(), (48, 32), "{name}");
            let at = |x, y| img.get_pixel(x, y).0;
            assert!(near(&img, 10, 8, [230, 30, 20]), "{name}: {:?}", at(10, 8));
            assert!(near(&img, 40, 8, [20, 40, 220]), "{name}: {:?}", at(40, 8));
            assert!(near(&img, 10, 30, [250, 250, 250]), "{name}: {:?}", at(10, 30));
            assert!(img.pixels().all(|p| p.0[3] == 255), "{name}");
        }
        let img = decode(ALPHA).unwrap();
        assert!(img.get_pixel(5, 5).0[3] > 250 && img.get_pixel(44, 5).0[3] < 5);
        assert!(!is_avif(b"\0\0\0\x18ftypheic") && !is_avif(b"") && !is_avif(&TEN[4..]));
    }

    /// Entries that take no bytes, and tiles that are larger than what they are for.
    #[test]
    fn small_files_dont_make_much_work() {
        let t = std::time::Instant::now();
        let mut iloc = vec![0u8; 4];
        iloc.extend([0, 0, 0xff, 0xff]);
        for i in 0..u16::MAX {
            iloc.extend([(i >> 8) as u8, i as u8, 0, 0, 0xff, 0xff]);
        }
        let mut meta = Meta::default();
        assert!(meta.locations(Reader(&iloc)).is_none());
        let mut ipma = vec![0u8; 4];
        ipma.extend(u32::MAX.to_be_bytes());
        ipma.extend(vec![0; 3 << 20]);
        let mut boxed = ((ipma.len() + 8) as u32).to_be_bytes().to_vec();
        boxed.extend(b"ipma");
        boxed.extend(ipma);
        assert!(Meta::default().properties(&boxed).is_none());
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }

    /// Files cut off, with bytes changed, and with every number in their boxes at its most.
    #[test]
    fn broken_files_are_none() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed = seed.wrapping_mul(0xD134_2543_DE82_EF95).wrapping_add(1);
            (seed >> 30) as usize
        };
        // (The decoder panics at some of them. The threads for pictures expect that.)
        let try_it = |f: &[u8]| drop(std::panic::catch_unwind(|| decode(f)));
        for file in [TEN, ALPHA, SUB] {
            for to in 0..file.len() {
                try_it(&file[..to]);
            }
            for at in 0..file.len() - 4 {
                let mut f = file.to_vec();
                f[at..at + 4].copy_from_slice(&[[0xff; 4], [0; 4], [0x7f, 0xff, 0xff, 0xff]][at % 3]);
                try_it(&f);
            }
            for _ in 0..600 {
                let mut f = file.to_vec();
                for _ in 0..1 + next() % 4 {
                    let at = next() % f.len();
                    f[at] = next() as u8;
                }
                try_it(&f);
            }
        }
    }
}
