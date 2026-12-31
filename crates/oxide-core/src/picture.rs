//! Decoding pictures, in the page's process.
//!
//! The browser fetches a picture and never looks inside it: a decoder that is led astray by
//! a file is one in the sandbox. [`Pictures`] takes the browser's jobs ([`PictureJob`]) on
//! threads of its own, so that scripts and pictures don't wait for each other, and answers
//! with pixels, which the browser checks ([`crate::image`]).
//!
//! Of a moving picture (GIF, WebP, APNG) the first frame goes out like any picture; the
//! browser asks for the others as it is about to show them. What is held here: the files
//! themselves ([`MAX_FILES`]), and where the decoders are in them ([`MAX_LIVE`]). One that
//! had to give way starts over when it is asked again.

pub mod avif;
#[doc(hidden)]
pub mod samples;

use std::collections::HashMap;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::ipc::{Blob, FromPage};
use crate::renderer::Link;

/// The longest side of a picture's pixels; larger ones are made smaller.
pub const MAX_DIM: u32 = 4096;
/// Bytes of moving pictures' files held for one renderer's pages.
const MAX_FILES: usize = 256 << 20;
/// Bytes their decoders may take, those that are ready to go on.
const MAX_LIVE: usize = 256 << 20;
/// Decoded bytes from which pictures are decoded one at a time.
const LARGE: u64 = 32 << 20;
/// Threads that go through moving pictures.
const MOVIES: usize = 2;
/// What the threads here are called: a panic on one costs a picture, not the page.
pub const THREAD: &str = "oxide-picture";

/// What the browser wants done with a picture (browser → renderer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PictureJob {
    /// Decode it: answered with [`FromPage::Picture`].
    Decode { id: u64, bytes: Arc<Blob>, kind: PictureKind },
    /// Send these frames of it, a moving one: [`FromPage::Frame`] for each, or
    /// [`FromPage::FrameEnd`].
    Frames { id: u64, from: u32, count: u32 },
    /// It isn't shown any more.
    Forget(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PictureKind {
    Raster,
    /// An SVG file.
    Svg,
    /// An SVG to draw with this many pixels on its longer side.
    SvgAt(u32),
    /// No picture, but unpacked in the same way: a web font (WOFF, WOFF2). Its pixels are the
    /// font's file as programs take it.
    Font,
}

/// A decoded picture (renderer → browser). Premultiplied RGBA.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Picture {
    /// Its own size in CSS px, and that of its pixels.
    pub width: f32,
    pub height: f32,
    pub raster_width: u32,
    pub raster_height: u32,
    pub pixels: Blob,
    pub moving: Option<Movement>,
    /// An SVG that only says what shape it has: as a background it is as large as fits.
    pub shape_only: bool,
}

/// How a moving picture moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Movement {
    /// How often it runs (`None`: without end).
    pub plays: Option<u32>,
    /// How long its first frame shows (ms).
    pub delay: u32,
}

/// The threads that decode the pictures of a renderer's pages.
#[derive(Default)]
pub struct Pictures {
    stills: Option<Sender<Still>>,
    movies: Vec<Sender<Movie>>,
}

struct Still {
    doc: u64,
    link: Arc<dyn Link>,
    id: u64,
    bytes: Arc<Blob>,
    kind: PictureKind,
}

/// For a thread of moving pictures. (By document and number.)
enum Movie {
    Keep((u64, u64), Arc<Blob>),
    Frames {
        of: (u64, u64),
        link: Arc<dyn Link>,
        from: u32,
        count: u32,
    },
    Forget((u64, u64)),
    /// The document is gone.
    Close(u64),
}

impl Pictures {
    /// Starts on a job of document `doc`, which `link` speaks for.
    pub fn take(&mut self, doc: u64, link: Arc<dyn Link>, job: PictureJob) {
        self.start();
        match job {
            PictureJob::Decode { id, bytes, kind } => {
                if let Some(tx) = &self.stills {
                    let _ = tx.send(Still { doc, link, id, bytes, kind });
                }
            }
            PictureJob::Frames { id, from, count } => self.movie(id, Movie::Frames { of: (doc, id), link, from, count }),
            PictureJob::Forget(id) => self.movie(id, Movie::Forget((doc, id))),
        }
    }

    pub fn close(&mut self, doc: u64) {
        for tx in &self.movies {
            let _ = tx.send(Movie::Close(doc));
        }
    }

    fn movie(&self, id: u64, m: Movie) {
        if let Some(tx) = self.movies.get(id as usize % MOVIES) {
            let _ = tx.send(m);
        }
    }

    fn start(&mut self) {
        if self.stills.is_some() {
            return;
        }
        let thread = |name: String| std::thread::Builder::new().name(name).stack_size(16 << 20);
        for i in 0..MOVIES {
            let (tx, rx) = channel();
            let _ = thread(format!("{THREAD}-movie-{i}")).spawn(move || run_movies(rx));
            self.movies.push(tx);
        }
        let (tx, rx) = channel::<Still>();
        let rx = Arc::new(Mutex::new(rx));
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 4);
        for i in 0..threads {
            let (rx, movies) = (rx.clone(), self.movies.clone());
            let _ = thread(format!("{THREAD}-{i}")).spawn(move || {
                loop {
                    let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(s) = next else { return };
                    let picture = catch_unwind(AssertUnwindSafe(|| decode(&s.bytes, s.kind))).ok().flatten();
                    // Before the answer: frames may be asked for as soon as it is there.
                    if picture.as_ref().is_some_and(|p| p.moving.is_some())
                        && let Some(tx) = movies.get(s.id as usize % MOVIES)
                    {
                        let _ = tx.send(Movie::Keep((s.doc, s.id), s.bytes));
                    }
                    s.link.send(FromPage::Picture(s.id, picture.map(Box::new)));
                }
            });
        }
        self.stills = Some(tx);
    }
}

/// A moving picture's file, and the decoder that is somewhere in it.
struct Reel {
    bytes: Arc<Blob>,
    /// With the number of the frame that comes next, and what it takes (bytes, about).
    live: Option<(image::Frames<'static>, u32, usize)>,
    used: u64,
}

fn run_movies(rx: Receiver<Movie>) {
    let mut reels: HashMap<(u64, u64), Reel> = HashMap::new();
    let mut now = 0u64;
    for m in rx {
        now += 1;
        match m {
            Movie::Keep(of, bytes) => {
                reels.insert(of, Reel { bytes, live: None, used: now });
                while reels.values().map(|r| r.bytes.0.len()).sum::<usize>() > MAX_FILES / MOVIES
                    && let Some(oldest) = reels.iter().filter(|(k, _)| **k != of).min_by_key(|(_, r)| r.used).map(|(k, _)| *k)
                {
                    reels.remove(&oldest);
                }
            }
            Movie::Forget(of) => {
                reels.remove(&of);
            }
            Movie::Close(doc) => reels.retain(|(d, _), _| *d != doc),
            Movie::Frames { of, link, from, count } => {
                let Some(reel) = reels.get_mut(&of) else {
                    link.send(FromPage::FrameEnd { id: of.1, total: 0 });
                    continue;
                };
                reel.used = now;
                let play = AssertUnwindSafe(|| reel.play(of.1, from, count, &*link));
                if catch_unwind(play).is_err() {
                    reels.remove(&of);
                    link.send(FromPage::FrameEnd { id: of.1, total: from });
                }
                let live = |r: &Reel| r.live.as_ref().map_or(0, |l| l.2);
                while reels.values().map(live).sum::<usize>() > MAX_LIVE / MOVIES
                    && let Some((_, oldest)) = reels.iter_mut().filter(|(k, r)| **k != of && r.live.is_some()).min_by_key(|(_, r)| r.used)
                {
                    oldest.live = None;
                }
            }
        }
    }
}

impl Reel {
    /// Sends `count` frames from number `from` on.
    fn play(&mut self, id: u64, from: u32, count: u32, link: &dyn Link) {
        if self.live.as_ref().is_none_or(|l| l.1 > from) {
            self.live = frames(&self.bytes).map(|(f, _)| (f, 0, 0));
        }
        let Some((frames, next, size)) = &mut self.live else {
            return link.send(FromPage::FrameEnd { id, total: 0 });
        };
        while *next < from.saturating_add(count) {
            // A file that breaks off ends there.
            let Some(Ok(frame)) = frames.next() else {
                link.send(FromPage::FrameEnd { id, total: *next });
                self.live = None;
                return;
            };
            let index = *next;
            *next += 1;
            // The frame before, and what this one is made of.
            *size = frame.buffer().as_raw().len() * 3;
            if index >= from {
                let delay = delay(&frame);
                let mut pixels = frame.into_buffer();
                premultiply(&mut pixels);
                link.send(FromPage::Frame { id, index, delay, pixels: Blob(pixels.into_raw()) });
            }
        }
    }
}

fn delay(f: &image::Frame) -> u32 {
    let (n, d) = f.delay().numer_denom_ms();
    n / d.max(1)
}

/// The bytes of a file, to be read by a decoder that outlives who has them.
struct Shared(Arc<Blob>);

impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0.0
    }
}

/// The frames of a file, and how often they run; `None` if it can't have several.
fn frames(bytes: &Arc<Blob>) -> Option<(image::Frames<'static>, Option<u32>)> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    let read = Cursor::new(Shared(bytes.clone()));
    let plays = |c: image::metadata::LoopCount| match c {
        image::metadata::LoopCount::Infinite => None,
        image::metadata::LoopCount::Finite(n) => Some(n.get()),
    };
    match image::guess_format(&bytes.0).ok()? {
        ImageFormat::Gif => {
            let mut d = GifDecoder::new(read).ok()?;
            d.set_limits(limits()).ok()?;
            Some((d.into_frames(), gif_plays(&bytes.0)))
        }
        ImageFormat::WebP => {
            let mut d = WebPDecoder::new(read).ok()?;
            d.set_limits(limits()).ok()?;
            if !d.has_animation() {
                return None;
            }
            // The page shows through, whatever the file wants behind it.
            let _ = d.set_background_color(image::Rgba([0; 4]));
            let plays = plays(d.loop_count());
            Some((d.into_frames(), plays))
        }
        ImageFormat::Png => {
            let d = PngDecoder::with_limits(read, limits()).ok()?;
            if !d.is_apng().ok()? {
                return None;
            }
            let d = d.apng().ok()?;
            let plays = plays(d.loop_count());
            Some((d.into_frames(), plays))
        }
        _ => None,
    }
}

/// How often a GIF runs: once, unless an extension says how often it is *repeated*.
fn gif_plays(bytes: &[u8]) -> Option<u32> {
    let after = |name: &[u8]| bytes.windows(name.len()).position(|w| w == name).map(|i| &bytes[i + name.len()..]);
    let Some(rest) = after(b"NETSCAPE2.0").or_else(|| after(b"ANIMEXTS1.0")) else { return Some(1) };
    match rest {
        [3, 1, 0, 0, ..] => None,
        [3, 1, lo, hi, ..] => Some(u32::from(u16::from_le_bytes([*lo, *hi])) + 1),
        _ => Some(1),
    }
}

/// (512 MiB for what a decoder needs, by default.)
fn limits() -> image::Limits {
    image::Limits::default()
}

/// Decodes a picture; `None` for unsupported or corrupt data.
pub fn decode(bytes: &Arc<Blob>, kind: PictureKind) -> Option<Picture> {
    match kind {
        PictureKind::Raster => decode_raster(bytes),
        PictureKind::Svg => decode_svg(&bytes.0, None),
        PictureKind::SvgAt(px) => decode_svg(&bytes.0, Some(px)),
        PictureKind::Font => {
            let pixels = Blob(crate::fonts::decode(&bytes.0)?);
            Some(Picture { width: 0.0, height: 0.0, raster_width: 0, raster_height: 0, pixels, moving: None, shape_only: false })
        }
    }
}

/// Lets one large picture be decoded at a time.
fn alone(pixels: u64) -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE: Mutex<()> = Mutex::new(());
    (pixels.saturating_mul(4) > LARGE).then(|| ONE.lock().unwrap_or_else(|e| e.into_inner()))
}

fn decode_raster(bytes: &Arc<Blob>) -> Option<Picture> {
    if avif::is_avif(&bytes.0) {
        // (How large it is shows only as it is decoded.)
        let _alone = alone(if bytes.0.len() > 256 << 10 { u64::MAX } else { 0 });
        return Some(still(DynamicImage::ImageRgba8(avif::decode(&bytes.0)?)));
    }
    if let Some((mut frames, plays)) = frames(bytes) {
        let first = frames.next()?.ok()?;
        let (w, h) = first.buffer().dimensions();
        // One that is larger than can be shown stays still.
        let more = w <= MAX_DIM && h <= MAX_DIM && matches!(frames.next(), Some(Ok(_)));
        let delay = delay(&first);
        let mut p = still(DynamicImage::ImageRgba8(first.into_buffer()));
        p.moving = more.then_some(Movement { plays, delay });
        return Some(p);
    }
    let mut decoder = ImageReader::new(Cursor::new(&bytes.0[..])).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let _alone = alone(u64::from(w) * u64::from(h));
    let turned = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(o) = turned {
        img.apply_orientation(o);
    }
    Some(still(img))
}

fn still(img: DynamicImage) -> Picture {
    let (w, h) = (img.width(), img.height());
    let img = if w > MAX_DIM || h > MAX_DIM { img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Triangle) } else { img };
    let mut rgba: RgbaImage = img.into_rgba8();
    let (raster_width, raster_height) = rgba.dimensions();
    premultiply(&mut rgba);
    Picture {
        width: w as f32,
        height: h as f32,
        raster_width,
        raster_height,
        pixels: Blob(rgba.into_raw()),
        moving: None,
        shape_only: false,
    }
}

fn premultiply(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u16;
        if a < 255 {
            p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
        }
    }
}

/// Fewest pixels on the longer side of an SVG: style sheets show small ones larger.
const LEAST_SVG: f32 = 128.0;

/// Draws an SVG with `px` pixels on its longer side, or at twice its own size, so that it
/// stays crisp on HiDPI screens.
fn decode_svg(bytes: &[u8], px: Option<u32>) -> Option<Picture> {
    use resvg::tiny_skia;
    let tree = crate::svg::tree(bytes)?;
    let size = tree.size();
    let (width, height) = (size.width().max(1.0), size.height().max(1.0));
    let most = MAX_DIM as f32 / width.max(height);
    let shape_only = !crate::svg::has_size(bytes);
    let least = LEAST_SVG * if shape_only { 4.0 } else { 1.0 } / width.max(height);
    let scale = px.map_or(least.max(2.0).min(most), |px| px.clamp(1, MAX_DIM) as f32 / width.max(height));
    let side = |v: f32| {
        let v = v * scale;
        (if px.is_some() { v.round() } else { v.ceil() } as u32).clamp(1, MAX_DIM)
    };
    let (raster_width, raster_height) = (side(width), side(height));
    let _alone = alone(u64::from(raster_width) * u64::from(raster_height));
    let mut pixmap = tiny_skia::Pixmap::new(raster_width, raster_height)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // (tiny-skia's are premultiplied already.)
    Some(Picture { width, height, raster_width, raster_height, pixels: Blob(pixmap.take()), moving: None, shape_only })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::samples::Sample;
    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    /// A link that hands on what a page's process says about pictures.
    pub(crate) struct Wire(pub Box<dyn Fn(FromPage) + Send + Sync>);

    impl Link for Wire {
        fn send(&self, msg: FromPage) {
            (self.0)(msg);
        }
        fn get_cookie(&self, _: &url::Url) -> String {
            String::new()
        }
        fn load_script(&self, _: &url::Url, _: bool, _: bool) -> Result<String, String> {
            Err(String::new())
        }
        fn read_file(&self, _: oxide_js::FileId, _: u64, _: u64) -> Option<Vec<u8>> {
            None
        }
        fn read_picture(&self, _: &str) -> Option<crate::ipc::PicturePixels> {
            None
        }
        fn sheet_parts(&self, _: &str) -> Option<Arc<Vec<oxide_css::sheets::SheetPart>>> {
            None
        }
        fn for_document(&self, _: u64) -> Option<Arc<dyn Link>> {
            None
        }
    }

    fn raster(bytes: Vec<u8>) -> Option<Picture> {
        decode(&Arc::new(Blob(bytes)), PictureKind::Raster)
    }

    /// A process that decodes, and what it answers.
    fn process() -> (Pictures, Arc<dyn Link>, Receiver<FromPage>) {
        let (tx, rx) = channel();
        (Pictures::default(), Arc::new(Wire(Box::new(move |m| drop(tx.send(m))))), rx)
    }

    #[test]
    fn every_kind_of_moving_picture_says_how_it_moves() {
        let s = |plays| Sample { size: (3, 2), frames: &[(RED, 70), (BLUE, 200), ([0; 4], 30)], plays };
        for (name, make) in [("gif", (|s| s.gif()) as fn(&Sample) -> Vec<u8>), ("webp", |s| s.webp()), ("apng", |s| s.apng())] {
            for (plays, want) in [(0, None), (1, Some(1)), (5, Some(5))] {
                let p = raster(make(&s(plays))).unwrap_or_else(|| panic!("{name}"));
                assert_eq!((p.raster_width, p.raster_height, &p.pixels.0[..4]), (3, 2, &RED[..]), "{name}");
                assert_eq!(p.moving, Some(Movement { plays: want, delay: 70 }), "{name}, {plays}");
            }
            // One frame doesn't move.
            let one = raster(make(&Sample { frames: &[(RED, 70)], ..s(0) })).unwrap();
            assert!(one.moving.is_none(), "{name}");
        }
    }

    #[test]
    fn frames_come_as_asked_and_end() {
        let bytes = Sample { size: (2, 2), frames: &[(RED, 70), (BLUE, 200), (RED, 0), (BLUE, 40)], plays: 0 }.gif();
        let (mut p, link, rx) = process();
        p.take(7, link.clone(), PictureJob::Decode { id: 5, bytes: Arc::new(Blob(bytes)), kind: PictureKind::Raster });
        assert!(matches!(rx.recv().unwrap(), FromPage::Picture(5, Some(p)) if p.moving.is_some()));
        let mut ask = |from, count| {
            p.take(7, link.clone(), PictureJob::Frames { id: 5, from, count });
            let mut out = Vec::new();
            while out.len() < count as usize {
                match rx.recv().unwrap() {
                    FromPage::Frame { id: 5, index, delay, pixels } => out.push((index, delay, pixels.0[0])),
                    FromPage::FrameEnd { id: 5, total } => {
                        out.push((total, u32::MAX, 0));
                        break;
                    }
                    other => panic!("{other:?}"),
                }
            }
            out
        };
        assert_eq!(ask(1, 2), [(1, 200, 0), (2, 0, 255)]);
        assert_eq!(ask(3, 1), [(3, 40, 0)]);
        // From the start again, and past the end.
        assert_eq!(ask(1, 1), [(1, 200, 0)]);
        assert_eq!(ask(3, 4), [(3, 40, 0), (4, u32::MAX, 0)]);
        assert_eq!(ask(u32::MAX, u32::MAX), [(4, u32::MAX, 0)]);
        // Forgotten, it has no frames.
        p.take(7, link.clone(), PictureJob::Forget(5));
        p.take(7, link.clone(), PictureJob::Frames { id: 5, from: 1, count: 1 });
        assert!(matches!(rx.recv().unwrap(), FromPage::FrameEnd { id: 5, total: 0 }));
    }

    #[test]
    fn broken_pictures_are_none_and_harm_nobody() {
        let s = Sample { size: (40, 30), frames: &[(RED, 70), (BLUE, 200), (RED, 30)], plays: 3 };
        let mut png = Cursor::new(Vec::new());
        RgbaImage::from_pixel(9, 9, image::Rgba(BLUE)).write_to(&mut png, ImageFormat::Png).unwrap();
        let files = [s.gif(), s.webp(), s.apng(), png.into_inner()];
        let (mut p, link, rx) = process();
        let mut n = 0;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for file in &files {
            for round in 0..400 {
                let mut bytes = file.clone();
                // Cut off somewhere, or with a few bytes changed.
                if round % 4 == 0 {
                    bytes.truncate(file.len() * round / 400);
                } else {
                    for _ in 0..=round % 3 {
                        seed = seed.wrapping_mul(0xD134_2543_DE82_EF95).wrapping_add(1);
                        let i = (seed >> 33) as usize % bytes.len();
                        bytes[i] = (seed >> 20) as u8;
                    }
                }
                n += 1;
                p.take(1, link.clone(), PictureJob::Decode { id: n, bytes: Arc::new(Blob(bytes)), kind: PictureKind::Raster });
                p.take(1, link.clone(), PictureJob::Frames { id: n, from: 1, count: 8 });
            }
        }
        let mut answers = 0;
        while answers < n {
            answers += u64::from(matches!(rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap(), FromPage::Picture(..)));
        }
    }
}
