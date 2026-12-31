//! The pictures of a page: fetching them, and keeping what they came to.
//!
//! Images load after the document is shown: the page is laid out with whatever sizes the
//! markup gives, then each decoded image is published into the page's image map and the
//! UI re-lays out (intrinsic sizes) and repaints.
//!
//! The browser only fetches. What a file holds is found out in the page's process
//! ([`crate::picture`]): jobs go there through the store's [`Desk`], and what comes back is
//! checked before it is used, as anything a page's process says. Moving pictures are played
//! by [`ImageStore::show`], which paints ask what there is to see now.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine;
use oxide_css::media::MediaContext;
use oxide_css::srcset::Chosen;
use oxide_css::style::Display;
use oxide_html::{Document, NodeId};
use oxide_net::{Destination, NetClient, Referrer, Request};
use url::Url;

use crate::ipc::{Blob, PicturePixels};
use crate::page::Page;
use crate::picture::{MAX_DIM, Movement, Picture, PictureJob, PictureKind};

/// Images fetched per page.
const MAX_IMAGES: usize = 2000;
const CONCURRENCY: usize = 12;
/// Most bytes of decoded pixels one page may have.
const MAX_BYTES: usize = 2 << 30;
/// Files a page's process has to decode at a time, and their bytes: more wait here, as it
/// is stopped if it falls too far behind (one larger file goes alone).
const MOST_JOBS: usize = 64;
const MOST_JOB_BYTES: usize = 64 << 20;
/// Bytes of files that may wait here. A process that decodes nothing gets no more.
const MOST_WAITING: usize = 256 << 20;
/// How many may wait, however small (a page draws at most 2000 SVGs at a time).
const MOST_WAITERS: usize = 10_000;

/// Bytes of moving pictures' frames that all pages may hold together. Past the first, no
/// picture keeps the frames it has shown; past the second, none gets new ones.
const FRAMES_KEPT: usize = 128 << 20;
const FRAMES_MOST: usize = 256 << 20;
/// Bytes of frames one picture keeps, so that it needn't be decoded each time around.
const PICTURE_KEPT: usize = 32 << 20;
/// Bytes of frames a picture has decoded ahead (at least two frames, at most eight).
const AHEAD: usize = 16 << 20;
/// Bytes of the last frame up to which a picture that has ended keeps it out of view.
const LAST_KEPT: usize = 4 << 20;
/// Longest a moving picture is out of view before its frames go.
const UNSEEN: f64 = 10.0;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Bytes of frames held now.
static FRAMES: AtomicUsize = AtomicUsize::new(0);

/// A fresh image id (a new id makes the GPU upload new pixels).
pub fn new_image_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// The image-store key of a `<canvas>` element's bitmap.
pub fn canvas_key(node: oxide_html::NodeId) -> String {
    format!("oxide-canvas:{}", node.0)
}

/// A decoded image: premultiplied RGBA8 pixels plus its intrinsic CSS size.
#[derive(Debug)]
pub struct DecodedImage {
    /// Unique for the process lifetime; keys GPU textures.
    pub id: u64,
    /// Bumped when the pixels change in place (video frames keep one id).
    pub version: u64,
    /// Intrinsic size in CSS px (for SVG, the document size, not the raster size).
    pub width: f32,
    pub height: f32,
    pub raster_width: u32,
    pub raster_height: u32,
    /// Premultiplied RGBA8, `raster_width * raster_height * 4` bytes.
    pub pixels: Arc<[u8]>,
    /// The page may read what it shows (its own origin's, or one that lets it).
    pub clean: bool,
    /// An SVG without a size of its own ([`Picture::shape_only`]).
    pub shape_only: bool,
}

/// What a page's process says a picture is, if it can be one.
fn checked(p: Picture, clean: bool) -> Option<(DecodedImage, Option<Movement>)> {
    let (w, h) = (p.raster_width, p.raster_height);
    let own = |v: f32| v > 0.0 && v <= 1e7;
    let sound = w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM && own(p.width) && own(p.height);
    (sound && p.pixels.0.len() == w as usize * h as usize * 4).then(|| {
        let img = DecodedImage {
            id: new_image_id(),
            version: 0,
            width: p.width,
            height: p.height,
            raster_width: w,
            raster_height: h,
            pixels: p.pixels.0.into(),
            clean,
            shape_only: p.shape_only,
        };
        (img, p.moving)
    })
}

/// One of the browser's own SVGs with its longer side `px` pixels. (Pages' are drawn in
/// their own processes.)
pub fn own_svg(svg: &'static [u8], px: u32) -> Option<DecodedImage> {
    let picture = crate::picture::decode(&Arc::new(Blob(svg.to_vec())), PictureKind::SvgAt(px))?;
    checked(picture, true).map(|(img, _)| img)
}

/// Who waits for a picture.
type Done = Box<dyn FnOnce(Option<Picture>) + Send>;
/// Takes jobs to the page's process.
type Carry = Arc<dyn Fn(PictureJob) + Send + Sync>;

/// Where pictures wait to be decoded by the page's process, which may not run yet.
#[derive(Default)]
struct Desk(Mutex<Jobs>);

#[derive(Default)]
struct Jobs {
    carry: Option<Carry>,
    /// There won't be a process any more.
    closed: bool,
    waiting: VecDeque<(u64, Arc<Blob>, PictureKind, Done)>,
    /// The bytes of those.
    waiting_bytes: usize,
    /// Those the process has, with their bytes.
    given: HashMap<u64, (usize, Done)>,
    bytes: usize,
}

impl std::fmt::Debug for Desk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Desk")
    }
}

impl Desk {
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Has `bytes` decoded, which are `id` from then on.
    fn decode(&self, id: u64, bytes: Vec<u8>, kind: PictureKind, done: Done) {
        let mut jobs = self.jobs();
        let full =
            !jobs.waiting.is_empty() && jobs.waiting_bytes.saturating_add(bytes.len()) > MOST_WAITING || jobs.waiting.len() >= MOST_WAITERS;
        if jobs.closed || full {
            drop(jobs);
            return done(None);
        }
        jobs.waiting_bytes += bytes.len();
        jobs.waiting.push_back((id, Arc::new(Blob(bytes)), kind, done));
        drop(jobs);
        self.give();
    }

    /// Gives the process what it has room for.
    fn give(&self) {
        loop {
            let mut guard = self.jobs();
            let jobs = &mut *guard;
            let Some(carry) = jobs.carry.clone() else { return };
            let Some(size) = jobs.waiting.front().map(|j| j.1.0.len()) else { return };
            let full = jobs.given.len() >= MOST_JOBS || jobs.bytes.saturating_add(size) > MOST_JOB_BYTES;
            if full && !jobs.given.is_empty() {
                return;
            }
            let Some((id, bytes, kind, done)) = jobs.waiting.pop_front() else { return };
            jobs.waiting_bytes -= size;
            jobs.bytes += size;
            jobs.given.insert(id, (size, done));
            drop(guard);
            carry(PictureJob::Decode { id, bytes, kind });
        }
    }

    fn answer(&self, id: u64, picture: Option<Picture>) {
        let mut jobs = self.jobs();
        // (An answer nobody asked for.)
        let Some((size, done)) = jobs.given.remove(&id) else { return };
        jobs.bytes -= size;
        drop(jobs);
        done(picture);
        self.give();
    }

    fn close(&self) {
        let jobs = std::mem::replace(&mut *self.jobs(), Jobs { closed: true, ..Jobs::default() });
        let waiting = jobs.waiting.into_iter().map(|j| j.3);
        jobs.given.into_values().map(|(_, d)| d).chain(waiting).for_each(|done| done(None));
    }
}

/// Bytes counted in [`FRAMES`].
#[derive(Debug)]
struct Held(usize);

impl Held {
    fn new(bytes: usize) -> Self {
        FRAMES.fetch_add(bytes, Ordering::Relaxed);
        Self(bytes)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        FRAMES.fetch_sub(self.0, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct Frame {
    img: Arc<DecodedImage>,
    /// How long it shows (s).
    delay: f64,
    _held: Held,
}

/// How long a frame shows: files that say "no time at all" mean the usual.
fn delay(ms: u32) -> f64 {
    if ms <= 10 { 0.1 } else { f64::from(ms) / 1000.0 }
}

/// A moving picture: which frame shows, and those that are there.
#[derive(Debug)]
struct Reel {
    /// The picture's number for the page's process.
    job: u64,
    first: Arc<DecodedImage>,
    first_delay: f64,
    /// By number; the first isn't among them.
    frames: HashMap<u32, Frame>,
    /// How many there are, once that is known, and how often they run (`None`: always).
    total: Option<u32>,
    plays: Option<u32>,
    played: u32,
    /// The one that shows, and since when.
    index: u32,
    since: f64,
    /// It is time for the next one, which isn't there.
    waiting: bool,
    /// The first and last frame of those the process was asked for.
    asked: Option<(u32, u32)>,
    /// The memory for those that haven't come.
    room: Vec<Held>,
    /// It has come to its end.
    over: bool,
    seen: f64,
}

impl Reel {
    fn new(job: u64, first: Arc<DecodedImage>, m: Movement, now: f64) -> Self {
        Self {
            job,
            first,
            first_delay: delay(m.delay),
            frames: HashMap::new(),
            total: None,
            plays: m.plays,
            played: 0,
            index: 0,
            since: now,
            waiting: false,
            asked: None,
            room: Vec::new(),
            over: false,
            seen: f64::NEG_INFINITY,
        }
    }

    fn frame(&self, i: u32) -> Option<(&Arc<DecodedImage>, f64)> {
        if i == 0 { Some((&self.first, self.first_delay)) } else { self.frames.get(&i).map(|f| (&f.img, f.delay)) }
    }

    /// The frame `n` after the one that shows, and whether that is in another run. `None`: it stops before.
    fn after(&self, n: u32) -> Option<(u32, bool)> {
        let i = self.index.saturating_add(n);
        match self.total {
            Some(total) if i >= total => (self.plays.is_none_or(|p| self.played.saturating_add(1) < p)).then_some((i % total.max(1), true)),
            _ => Some((i, false)),
        }
    }

    /// Goes on to what shows at `now`. Returns when there is something else to see, and the
    /// frames to ask for.
    fn go(&mut self, now: f64) -> (Option<f64>, Option<(u32, u32)>) {
        // Out of view it stood still: it goes on from there.
        if self.seen == f64::NEG_INFINITY {
            self.since = now;
        }
        self.seen = now;
        let mut due = None;
        while !self.over {
            let end = self.since + self.frame(self.index).map_or(0.1, |f| f.1);
            if now < end {
                due = Some(end);
                break;
            }
            let Some((next, again)) = self.after(1) else {
                self.over = true;
                break;
            };
            if self.frame(next).is_none() {
                self.waiting = true;
                break;
            }
            // One that is late doesn't hurry.
            self.since = if std::mem::take(&mut self.waiting) || now - end > 0.5 { now } else { end };
            self.index = next;
            self.played = self.played.saturating_add(u32::from(again));
        }
        if self.over {
            let index = self.index;
            self.frames.retain(|i, _| *i == index);
            return (None, None);
        }
        let size = self.first.pixels.len().max(1);
        let ahead = (AHEAD / size).clamp(2, 8) as u32;
        if self.frames.len() * size > PICTURE_KEPT || FRAMES.load(Ordering::Relaxed) > FRAMES_KEPT {
            let near: Vec<u32> = (0..=ahead).filter_map(|n| self.after(n)).map(|(i, _)| i).collect();
            self.frames.retain(|i, _| near.contains(i));
        }
        if self.asked.is_some() {
            return (due, None);
        }
        let missing = (1..=ahead).filter_map(|n| self.after(n)).map(|(i, _)| i).find(|i| self.frame(*i).is_none());
        let Some(from) = missing else { return (due, None) };
        let most = ahead.min(self.total.map_or(u32::MAX, |t| t.saturating_sub(from))).max(1);
        let count = (0..most).take_while(|n| self.frame(from.saturating_add(*n)).is_none()).count();
        // (Of what is left, others may want some too: if there isn't enough, one has to do.)
        let left = FRAMES_MOST.saturating_sub(FRAMES.load(Ordering::Relaxed)) / size;
        let count = if left < count { left.min(1) } else { count } as u32;
        if count == 0 {
            // Others have the memory. Perhaps not for long.
            return (due.or(Some(now + 1.0)), None);
        }
        self.room = (0..count).map(|_| Held::new(size)).collect();
        self.asked = Some((from, from.saturating_add(count - 1)));
        (due, Some((from, count)))
    }

    /// Takes a frame. True if it was waited for.
    fn put(&mut self, index: u32, ms: u32, pixels: Vec<u8>) -> bool {
        // As asked, and of the picture's size.
        let Some((from, last)) = self.asked else { return false };
        let held = self.room.pop();
        if index == last {
            self.asked = None;
            self.room.clear();
        }
        // (Its room went while nobody saw it. Whoever does by now asks again.)
        let Some(held) = held else { return self.waiting && self.asked.is_none() };
        if index == 0 || index < from || index > last || pixels.len() != self.first.pixels.len() || self.over {
            return false;
        }
        let f = &self.first;
        let img = DecodedImage { version: u64::from(index), pixels: pixels.into(), ..**f };
        self.frames.insert(index, Frame { img: Arc::new(img), delay: delay(ms), _held: held });
        self.waiting
    }

    /// There are `total` frames.
    fn ends(&mut self, total: u32) -> bool {
        self.asked = None;
        self.room.clear();
        if total <= self.index.max(1) {
            self.over = true;
        } else if self.total.is_none() {
            self.total = Some(total);
        } else if self.total != Some(total) {
            // It was longer before.
            self.over = true;
        }
        self.waiting
    }
}

/// Images published for a page, keyed by absolute URL (or by
/// [`oxide_css::srcset::Chosen::key`], for those an element fetched otherwise).
#[derive(Debug, Default)]
pub struct ImageStore {
    /// Some of the page's SVGs are as large as only a layout says.
    pub(crate) by_layout: std::sync::atomic::AtomicBool,
    map: Mutex<HashMap<String, Arc<DecodedImage>>>,
    /// Bytes of all their pixels.
    bytes: AtomicUsize,
    /// URLs that couldn't be fetched or decoded (pages get an `error` event for them).
    failed: Mutex<HashSet<String>>,
    /// Those whose servers are not told where they are asked from (`referrerpolicy`).
    unsaid: Mutex<HashSet<String>>,
    version: AtomicU64,
    desk: Desk,
    /// Those of them that move.
    moving: Mutex<HashMap<String, Reel>>,
    /// The drawings under way ([`ImageStore::draw`]), with what is to be drawn after.
    drawing: Mutex<HashMap<String, Option<(String, u32)>>>,
}

impl ImageStore {
    pub fn get(&self, url: &str) -> Option<Arc<DecodedImage>> {
        self.map.lock().ok()?.get(url).cloned()
    }

    pub fn mark_failed(&self, url: String) {
        if let Ok(mut f) = self.failed.lock() {
            f.insert(url);
        }
    }

    pub fn has_failed(&self, url: &str) -> bool {
        self.failed.lock().is_ok_and(|f| f.contains(url))
    }

    /// What became of `url`: `Some(Some(size))` loaded (intrinsic CSS px), `Some(None)`
    /// failed, `None` not settled yet.
    pub fn outcome(&self, url: &str) -> Option<Option<(f32, f32)>> {
        match self.get(url) {
            Some(img) => Some(Some((img.width, img.height))),
            None if self.has_failed(url) => Some(None),
            None => None,
        }
    }

    /// Adds an image, unless the page has too much of them.
    fn put(&self, m: &mut HashMap<String, Arc<DecodedImage>>, url: String, img: Arc<DecodedImage>) -> bool {
        let old = m.get(&url).map_or(0, |i| i.pixels.len());
        let now = self.bytes.load(Ordering::Relaxed).saturating_sub(old) + img.pixels.len();
        let fits = now <= MAX_BYTES;
        if fits {
            self.bytes.store(now, Ordering::Relaxed);
            m.insert(url, img);
        }
        fits
    }

    /// Adds an image. False if the page has too much of them.
    pub fn insert(&self, url: String, img: Arc<DecodedImage>) -> bool {
        let Ok(mut m) = self.map.lock() else { return false };
        if !self.put(&mut m, url.clone(), img) {
            drop(m);
            self.mark_failed(url);
            return false;
        }
        self.version.fetch_add(1, Ordering::Release);
        true
    }

    /// Stores an image without bumping the version: for content that never changes the
    /// layout, like a `<canvas>` bitmap (its box is sized by its attributes).
    pub fn insert_quiet(&self, url: String, img: Arc<DecodedImage>) {
        if let Ok(mut m) = self.map.lock() {
            self.put(&mut m, url, img);
        }
    }

    /// Invalidates layouts without storing anything (a video's intrinsic size changed).
    pub fn touch(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Bumped on every insert, so layouts can be invalidated cheaply.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn len(&self) -> usize {
        self.map.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The page's process takes jobs from now on.
    pub fn open(&self, carry: impl Fn(PictureJob) + Send + Sync + 'static) {
        let mut jobs = self.desk.jobs();
        if !jobs.closed {
            jobs.carry = Some(Arc::new(carry));
        }
        drop(jobs);
        self.desk.give();
    }

    /// The page's process is gone, or there never was one.
    pub fn close(&self) {
        self.desk.close();
        self.reels().clear();
    }

    /// The process has decoded a picture.
    pub fn answer(&self, id: u64, picture: Option<Picture>) {
        self.desk.answer(id, picture);
    }

    /// Has a file decoded and keeps what it shows as `key`. Returns its intrinsic size (CSS
    /// px), `None` if it is no picture, or the page has too much of them.
    pub async fn decode(self: &Arc<Self>, key: String, bytes: Vec<u8>, kind: PictureKind, clean: bool) -> Option<(f32, f32)> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = new_image_id();
        self.desk.decode(id, bytes, kind, Box::new(move |p| drop(tx.send(p))));
        let decoded = rx.await.ok().flatten().and_then(|p| checked(p, clean));
        let Some((img, moving)) = decoded else {
            self.mark_failed(key);
            return None;
        };
        let (size, img) = ((img.width, img.height), Arc::new(img));
        let reel = moving.map(|m| Reel::new(id, img.clone(), m, 0.0));
        if !self.insert(key.clone(), img) {
            return None;
        }
        if let Some(r) = reel {
            self.reels().insert(key, r);
        }
        Some(size)
    }

    /// Has a web font unpacked.
    pub async fn font(&self, bytes: Vec<u8>) -> Option<Vec<u8>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.desk.decode(new_image_id(), bytes, PictureKind::Font, Box::new(move |p| drop(tx.send(p))));
        rx.await.ok().flatten().map(|p| p.pixels.0).filter(|f| crate::fonts::is_plain(f))
    }

    /// Has an SVG drawn, `px` pixels on its longer side, and keeps it as `key` in place of what
    /// is there; `drawn` is called then. While one is being drawn, only the last of those
    /// after it is.
    pub fn draw(self: &Arc<Self>, key: String, markup: String, px: u32, drawn: Arc<dyn Fn() + Send + Sync>) {
        let mut drawing = self.drawing.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(next) = drawing.get_mut(&key) {
            *next = Some((markup, px));
            return;
        }
        drawing.insert(key.clone(), None);
        drop(drawing);
        let store = Arc::downgrade(self);
        let done = move |p: Option<Picture>| {
            let Some(store) = store.upgrade() else { return };
            if let Some((img, _)) = p.and_then(|p| checked(p, true)) {
                store.insert_quiet(key.clone(), Arc::new(img));
                drawn();
            }
            let next = store.drawing.lock().unwrap_or_else(|e| e.into_inner()).remove(&key).flatten();
            if let Some((markup, px)) = next
                && !store.desk.jobs().closed
            {
                store.draw(key, markup, px, drawn);
            }
        };
        self.desk.decode(new_image_id(), markup.into_bytes(), PictureKind::SvgAt(px), Box::new(done));
    }

    fn reels(&self) -> MutexGuard<'_, HashMap<String, Reel>> {
        self.moving.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What there is to see of an image at `now` (on [`oxide_css::animate::clock`]), and when
    /// that changes. `still`: moving pictures don't move.
    pub fn show(&self, url: &str, now: f64, still: bool) -> Option<(Arc<DecodedImage>, Option<f64>)> {
        let img = self.get(url)?;
        if still {
            return Some((img, None));
        }
        let mut reels = self.reels();
        let Some(reel) = reels.get_mut(url) else { return Some((img, None)) };
        let (due, ask) = reel.go(now);
        let shown = reel.frame(reel.index).map_or(img, |(i, _)| i.clone());
        let id = reel.job;
        drop(reels);
        if let Some((from, count)) = ask {
            self.ask(PictureJob::Frames { id, from, count });
        }
        Some((shown, due))
    }

    fn ask(&self, job: PictureJob) {
        let carry = self.desk.jobs().carry.clone();
        if let Some(carry) = carry {
            carry(job);
        }
    }

    /// The process sent a frame. True if a picture that shows waits for it.
    pub fn frame(&self, id: u64, index: u32, delay: u32, pixels: Vec<u8>) -> bool {
        self.reels().values_mut().find(|r| r.job == id).is_some_and(|r| r.put(index, delay, pixels))
    }

    /// The process has found the end of a moving picture. True as with [`Self::frame`].
    pub fn frame_end(&self, id: u64, total: u32) -> bool {
        self.reels().values_mut().find(|r| r.job == id).is_some_and(|r| r.ends(total))
    }

    /// Lets go of the frames of pictures nobody has seen for a while. True if there are any
    /// others.
    pub fn tidy(&self, now: f64) -> bool {
        let mut held = false;
        for r in self.reels().values_mut().filter(|r| !r.frames.is_empty() || !r.room.is_empty()) {
            // (One that has ended keeps its last frame, unless that is a large one.)
            if r.over && r.first.pixels.len() <= LAST_KEPT {
                continue;
            }
            if now - r.seen > UNSEEN {
                // It starts over when it is seen again.
                r.frames.clear();
                r.room.clear();
                (r.index, r.played, r.over, r.waiting, r.seen) = (0, 0, false, false, f64::NEG_INFINITY);
            } else {
                held = true;
            }
        }
        held
    }

    /// An image for a canvas (of a moving one, its first frame), or what a video of the page
    /// shows ([`oxide_js::video_key`]).
    pub fn pixels(&self, players: &crate::media::MediaHub, key: &str) -> Option<PicturePixels> {
        let i = match oxide_js::video_of_key(key) {
            Some(node) => players.frame_for(node)?,
            None => self.get(key)?,
        };
        let own = (i.width, i.height);
        Some(PicturePixels { width: i.raster_width, height: i.raster_height, own, pixels: Blob(i.pixels.to_vec()), clean: i.clean })
    }
}

fn looks_like_svg(bytes: &[u8], content_type: Option<&str>, url: &str) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    let head = head.trim_start_matches('\u{feff}').trim_start();
    if head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg")) {
        return true;
    }
    // Pages have SVGs in them, and data can have anything: neither is one, whatever its address.
    let is = |t: &str| content_type.is_some_and(|c| c.to_ascii_lowercase().contains(t));
    if is("html") || is("json") || is("javascript") {
        return false;
    }
    if content_type.is_some_and(|c| c.contains("svg")) {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    path.ends_with(".svg")
}

/// What the page's process is to take a response for; `None` if it is nothing to show. The
/// process gets to read it, so what doesn't start like a picture stays here, whoever says it
/// is one.
pub fn kind_of(bytes: &[u8], content_type: Option<&str>, url: &str) -> Option<PictureKind> {
    let starts = |s: &[u8]| bytes.starts_with(s);
    let raster = starts(b"\x89PNG\r\n\x1a\n")
        || starts(b"\xff\xd8\xff")
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || (starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || (starts(b"BM") && bytes.get(6..10) == Some(&[0; 4]))
        || (starts(&[0, 0, 1, 0]) && bytes.get(4..6).is_some_and(|n| n != [0, 0]))
        || crate::picture::avif::is_avif(bytes);
    if raster {
        return Some(PictureKind::Raster);
    }
    if !looks_like_svg(bytes, content_type, url) {
        return None;
    }
    // Compressed, or with the element somewhere: not a page or data of that name.
    let head = &bytes[..bytes.len().min(64 << 10)];
    let svg = starts(&[0x1f, 0x8b]) || head.windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg") || w == b":svg");
    svg.then_some(PictureKind::Svg)
}

/// Decodes a `data:` URL's payload and media type.
pub fn data_url(url: &str) -> Option<(Vec<u8>, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let base64 = meta.ends_with(";base64");
    let mime = meta.trim_end_matches(";base64").split(';').next().unwrap_or("").to_string();
    let decoded: Vec<u8> = percent_encoding::percent_decode_str(payload).collect();
    let bytes = if base64 {
        let clean: Vec<u8> = decoded.into_iter().filter(|b| !b.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(&clean)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean))
            .ok()?
    } else {
        decoded
    };
    Some((bytes, mime))
}

/// What an `<img>` shows.
#[derive(Debug, Clone, PartialEq)]
struct Shows {
    chosen: Option<Chosen>,
    /// What it showed before, while that isn't there yet.
    before: Option<Chosen>,
    /// Its attributes, as a hash. While they stay, so does what they led to, even if the page
    /// is at another address by then.
    asked: u64,
    /// The size of the window has a part in it.
    choice: bool,
}

/// What the `<img>`s of a document show at a size of the window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sources(HashMap<NodeId, Shows>);

impl Sources {
    /// Those of `doc`, after `was` at `media` (or at another).
    pub fn of(doc: &Document, base: &Url, media: &MediaContext, was: Option<(&Self, &MediaContext)>, images: &ImageStore) -> Self {
        let mut out = HashMap::new();
        for n in doc.descendants_and_shadows(Document::ROOT) {
            let Some(e) = doc.element(n).filter(|e| &*e.name == "img") else { continue };
            let sources = oxide_css::srcset::sources(doc, n);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for e in sources.iter().copied().chain([e]) {
                ["src", "srcset", "sizes", "media", "type", "crossorigin"].map(|a| e.attr(a)).hash(&mut h);
            }
            let (asked, choice) = (h.finish(), !sources.is_empty() || e.attr("srcset").is_some());
            let old = was.and_then(|(s, m)| Some((s.0.get(&n)?, m)));
            if let Some((s, m)) = old
                && s.asked == asked
                && (!choice || m == media)
            {
                out.insert(n, s.clone());
                continue;
            }
            let chosen = oxide_css::srcset::choose(doc, n, base, media);
            if let (Some(c), Some(Referrer::Nothing)) = (&chosen, e.attr("referrerpolicy").and_then(Referrer::parse))
                && let Ok(mut u) = images.unsaid.lock()
            {
                u.insert(c.key.clone());
            }
            let showed = old.and_then(|(s, _)| s.shown(images)).filter(|_| chosen.is_some());
            out.insert(n, Shows { before: showed.filter(|c| Some(*c) != chosen.as_ref()).cloned(), chosen, asked, choice });
        }
        Self(out)
    }

    /// What `<img>` element `n` is for.
    pub fn chosen(&self, n: NodeId) -> Option<&Chosen> {
        self.0.get(&n)?.chosen.as_ref()
    }

    /// What it shows now, which can be what it was for before.
    pub fn shown(&self, n: NodeId, images: &ImageStore) -> Option<&Chosen> {
        self.0.get(&n)?.shown(images)
    }
}

impl Shows {
    fn shown(&self, images: &ImageStore) -> Option<&Chosen> {
        let there = |c: &&Chosen| images.outcome(&c.key).is_some();
        self.chosen.as_ref().filter(there).or(self.before.as_ref()).or(self.chosen.as_ref())
    }
}

/// Every image the page displays, by its key: `<img>` sources, CSS background and mask
/// images, and those in generated content. Without the lazy ones: the page's process asks for
/// those as they come near (`prelude.js`).
pub fn image_urls(page: &Page) -> Vec<String> {
    let doc = &page.document;
    let mut out: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut push = |u: String| {
        if out.len() < MAX_IMAGES && !known.contains(&u) {
            known.insert(u.clone());
            out.push(u);
        }
    };
    for n in doc.descendants_and_shadows(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        let Some(s) = page.styles.get(n) else { continue };
        if s.display == Display::None || page.is_hidden(n) {
            continue;
        }
        let lazy = || !page.no_scripts && e.attr("loading").is_some_and(|l| l.eq_ignore_ascii_case("lazy"));
        if &*e.name == "img"
            && !lazy()
            && let Some(c) = page.sources.chosen(n)
        {
            push(c.key.clone());
        }
        let generated = [page.styles.before(n), page.styles.after(n)].into_iter().flatten().map(|s| &**s);
        for u in std::iter::once(s).chain(generated).flat_map(|s| s.image_urls()) {
            if let Ok(u) = page.base.join(u) {
                push(u.into());
            }
        }
    }
    out
}

/// Fetches an image and has it decoded into the page's store, or records that it failed.
/// Returns its intrinsic size (CSS px), `None` if it failed.
pub async fn fetch_image(net: &NetClient, key: &str, page: &Page) -> Option<(f32, f32)> {
    let images = &page.images;
    let source = oxide_css::srcset::Source::of_key(key);
    let fetched = match &source {
        Some((url, _)) if url.scheme() == "data" => data_url(url.as_str()).map(|(b, m)| (b, Some(m), true)),
        Some((url, None)) => fetch_any(net, url, page).await,
        // With `crossorigin`: only if the server lets the page have it.
        Some((url, Some(credentials))) => {
            match crate::script::fetch_cors_image(net, url, *credentials, page.principal.url(), &page.asker).await {
                Ok((bytes, mime)) => Some((bytes, mime, true)),
                Err(error) => {
                    tracing::debug!(%url, error, "image refused");
                    None
                }
            }
        }
        None => None,
    };
    let known = fetched.and_then(|(bytes, mime, clean)| {
        let url = source.as_ref().map_or("", |(u, _)| u.as_str());
        let kind = kind_of(&bytes, mime.as_deref(), url)?;
        let part = source.as_ref().filter(|_| kind == PictureKind::Svg).and_then(|(u, _)| u.fragment());
        let bytes = part.and_then(|p| crate::svg::with_target(&bytes, p)).unwrap_or(bytes);
        Some((kind, bytes, clean))
    });
    let Some((kind, bytes, clean)) = known else {
        tracing::debug!(url = key, "image not loaded");
        images.mark_failed(key.to_string());
        return None;
    };
    images.decode(key.to_string(), bytes, kind, clean).await
}

/// A file, its media type, and whether it is the page's own to read: every address that led
/// to it is of its origin.
async fn fetch_any(net: &NetClient, url: &Url, page: &Page) -> Option<(Vec<u8>, Option<String>, bool)> {
    let mut req = Request::subresource(url.clone(), Destination::Image, &page.asker);
    if page.images.unsaid.lock().is_ok_and(|u| u.contains(url.as_str())) {
        req.referrer = Referrer::Nothing;
    }
    match net.fetch(req, &|_, _| {}).await {
        Ok(r) if r.status.is_success() => {
            let clean = r.way.iter().chain([&r.url]).all(|u| page.principal.has(u));
            Some((r.body.to_vec(), r.content_type().map(str::to_string), clean))
        }
        Ok(r) => {
            tracing::debug!(%url, status = %r.status, "image HTTP error");
            None
        }
        Err(e) => {
            tracing::debug!(%url, error = %e, "image failed");
            None
        }
    }
}

/// Fetches and decodes the page's images, publishing each into `page.images`.
/// `on_update` is called after each image lands.
pub async fn load_images(net: &NetClient, page: Arc<Page>, on_update: Arc<dyn Fn() + Send + Sync>) {
    let urls = image_urls(&page);
    if urls.is_empty() {
        return;
    }
    let permits = Arc::new(tokio::sync::Semaphore::new(CONCURRENCY));
    let mut set = tokio::task::JoinSet::new();
    for url in urls {
        let net = net.clone();
        let page = page.clone();
        let permits = permits.clone();
        let on_update = on_update.clone();
        set.spawn(async move {
            let Ok(_permit) = permits.acquire().await else { return };
            if fetch_image(&net, &url, &page).await.is_some() {
                on_update();
            }
        });
    }
    while set.join_next().await.is_some() {}
    tracing::info!(url = %page.url, images = page.images.len(), "images loaded");
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ipc::FromPage;
    use crate::picture::samples::Sample;
    use crate::picture::{Pictures, tests::Wire};

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    /// The frames that all stores hold are counted together.
    static COUNTED: Mutex<()> = Mutex::new(());

    /// A store whose pictures are decoded by threads here, as a page's process does.
    pub(crate) fn with_process() -> Arc<ImageStore> {
        let store = Arc::new(ImageStore::default());
        let to = Arc::downgrade(&store);
        let link = Wire(Box::new(move |m| {
            let Some(store) = to.upgrade() else { return };
            match m {
                FromPage::Picture(id, p) => store.answer(id, p.map(|p| *p)),
                FromPage::Frame { id, index, delay, pixels } => drop(store.frame(id, index, delay, pixels.0)),
                FromPage::FrameEnd { id, total } => drop(store.frame_end(id, total)),
                other => panic!("{other:?}"),
            }
        }));
        let (link, pictures) = (Arc::new(link), Mutex::new(Pictures::default()));
        store.open(move |job| pictures.lock().unwrap().take(1, link.clone(), job));
        store
    }

    fn block<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    /// Shows `a` at `now`, once what that asked for has come.
    fn at(store: &ImageStore, now: f64) -> ([u8; 4], Option<f64>) {
        let _ = store.show("a", now, false);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while store.reels().get("a").is_some_and(|r| r.asked.is_some()) {
            assert!(std::time::Instant::now() < until, "no answer");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let (img, due) = store.show("a", now, false).unwrap();
        (img.pixels[..4].try_into().unwrap(), due)
    }

    #[test]
    fn moving_pictures_go_at_their_own_speed_and_stop() {
        let _alone = COUNTED.lock();
        let s = Sample { size: (4, 4), frames: &[(RED, 100), (GREEN, 200), (BLUE, 300)], plays: 2 };
        for file in [s.gif(), s.webp(), s.apng()] {
            let store = with_process();
            assert_eq!(block(store.decode("a".into(), file, PictureKind::Raster, true)), Some((4.0, 4.0)));
            let version = store.version();
            let near = |d: Option<f64>, want: f64| assert!(d.is_some_and(|d| (d - want).abs() < 1e-5), "{d:?}, not {want}");
            for (now, colour, due) in
                [(50.0, RED, 50.1), (50.05, RED, 50.1), (50.1, GREEN, 50.3), (50.29, GREEN, 50.3), (50.3, BLUE, 50.6), (50.6, RED, 50.7)]
            {
                // (A little later: sums of these fall on either side.)
                let (c, d) = at(&store, now + (now - 50.0) * 1e-6);
                assert_eq!(c, colour, "at {now}");
                near(d, due);
            }
            assert_eq!(at(&store, 50.701).0, GREEN);
            assert_eq!(at(&store, 50.901).0, BLUE);
            // The second time was the last: nothing more to paint, ever.
            assert_eq!(at(&store, 51.201), (BLUE, None));
            assert_eq!(at(&store, 99.0), (BLUE, None));
            assert_eq!(store.version(), version, "no layout for it");
        }
    }

    #[test]
    fn out_of_view_they_stand_still_and_let_go() {
        let _alone = COUNTED.lock();
        let store = with_process();
        let s = Sample { size: (4, 4), frames: &[(RED, 100), (GREEN, 100), (BLUE, 100)], plays: 0 };
        block(store.decode("a".into(), s.gif(), PictureKind::Raster, true));
        assert!(!store.tidy(0.0), "nothing decoded before it is seen");
        assert_eq!(at(&store, 10.0).0, RED);
        assert_eq!(at(&store, 10.1).0, GREEN);
        // Not seen for three seconds: the next frame is the next, not where it would be.
        assert_eq!(at(&store, 13.0).0, BLUE);
        assert!(store.tidy(14.0) && !store.tidy(30.0));
        assert!(store.reels()["a"].frames.is_empty());
        assert_eq!(at(&store, 31.0).0, RED, "then it starts over");
        // Someone who wants no motion sees the first.
        assert_eq!(at(&store, 31.1).0, GREEN);
        let (img, due) = store.show("a", 31.1, true).unwrap();
        assert_eq!((&img.pixels[..4], due), (&RED[..], None));
        // The process is gone: the first stays.
        store.close();
        assert_eq!(store.show("a", 40.0, false).map(|(i, d)| (i.pixels[0], d)), Some((255, None)));
    }

    #[test]
    fn frames_without_a_time_get_the_usual_one() {
        let _alone = COUNTED.lock();
        let store = with_process();
        let s = Sample { size: (2, 2), frames: &[(RED, 0), (GREEN, 0)], plays: 0 };
        block(store.decode("a".into(), s.gif(), PictureKind::Raster, true));
        assert_eq!(at(&store, 5.0), (RED, Some(5.1)));
        assert_eq!((delay(0), delay(10), delay(20), delay(u32::MAX) > 1e6), (0.1, 0.1, 0.02, true));
    }

    #[test]
    fn many_large_frames_have_a_limit() {
        let _alone = COUNTED.lock();
        // 1000 by 1000, 200 frames: 800 MB, from a file of a few hundred KB.
        let frames: Vec<([u8; 4], u32)> = (0..200).map(|i| ([i as u8, 0, 0, 255], 20)).collect();
        let file = Sample { size: (1000, 1000), frames: &frames, plays: 0 }.gif();
        let (store, before) = (with_process(), FRAMES.load(Ordering::Relaxed));
        block(store.decode("a".into(), file, PictureKind::Raster, true));
        let mut most = 0;
        for i in 0..60 {
            at(&store, 1.0 + f64::from(i) * 0.02);
            most = most.max(FRAMES.load(Ordering::Relaxed) - before);
        }
        let frame = 4_000_000;
        assert!(most > 0 && most <= PICTURE_KEPT + AHEAD + frame, "{most}");
        drop(store);
        assert_eq!(FRAMES.load(Ordering::Relaxed), before, "all let go with the page");
    }

    /// A store whose process says what the test wants.
    fn hostile() -> (Arc<ImageStore>, Arc<Mutex<Vec<PictureJob>>>) {
        let (store, jobs) = (Arc::new(ImageStore::default()), Arc::new(Mutex::new(Vec::new())));
        let to = jobs.clone();
        store.open(move |job| to.lock().unwrap().push(job));
        (store, jobs)
    }

    fn says(w: u32, h: u32, own: (f32, f32), bytes: usize) -> Picture {
        let moving = Some(Movement { plays: Some(0), delay: 0 });
        Picture { width: own.0, height: own.1, raster_width: w, raster_height: h, pixels: Blob(vec![9; bytes]), moving, shape_only: false }
    }

    #[test]
    fn a_process_that_lies_about_a_picture_is_not_believed() {
        let fine = (1.0, 1.0);
        for p in [
            says(2, 2, fine, 15),
            says(2, 2, fine, 17),
            says(0, 0, fine, 0),
            says(u32::MAX, u32::MAX, fine, 4),
            says(1 << 31, 2, fine, 0),
            says(MAX_DIM + 1, 1, fine, (MAX_DIM as usize + 1) * 4),
            says(1, 1, (f32::NAN, 1.0), 4),
            says(1, 1, (1.0, f32::INFINITY), 4),
            says(1, 1, (-1.0, 1.0), 4),
            says(1, 1, (1.0, 0.0), 4),
        ] {
            assert!(checked(p.clone(), true).is_none(), "{} x {}, {} bytes", p.raster_width, p.raster_height, p.pixels.0.len());
        }
        assert!(checked(says(2, 2, fine, 16), true).is_some());
    }

    #[test]
    fn frames_nobody_asked_for_are_dropped() {
        let _alone = COUNTED.lock();
        let (store, jobs) = hostile();
        // Answers to nothing.
        store.answer(77, Some(says(1, 1, (1.0, 1.0), 4)));
        assert!(!store.frame(77, 0, 0, vec![1; 4]) && !store.frame_end(77, 9));
        let s = store.clone();
        let t = std::thread::spawn(move || block(s.decode("a".into(), vec![1], PictureKind::Raster, true)));
        let id = loop {
            if let Some(PictureJob::Decode { id, .. }) = jobs.lock().unwrap().pop() {
                break id;
            }
        };
        store.answer(id, Some(Picture { moving: Some(Movement { plays: None, delay: 20 }), ..says(1, 1, (1.0, 1.0), 4) }));
        assert_eq!(t.join().unwrap(), Some((1.0, 1.0)));
        let before = FRAMES.load(Ordering::Relaxed);
        store.frame(id, 1, 0, vec![1; 4]);
        assert_eq!(FRAMES.load(Ordering::Relaxed), before, "not asked yet");
        let (_, due) = store.show("a", 1.0, false).unwrap();
        assert_eq!(due, Some(1.02));
        let Some(PictureJob::Frames { from, count, .. }) = jobs.lock().unwrap().pop() else { panic!("asked for nothing") };
        assert!(from == 1 && (2..=8).contains(&count));
        // (Room for them is taken at once. What is no answer uses it up at most.)
        assert_eq!(FRAMES.load(Ordering::Relaxed), before + 4 * count as usize);
        for (index, bytes) in [(0, 4), (from + count, 4), (u32::MAX, 4), (2, 1 << 20)] {
            store.frame(id, index, 0, vec![1; bytes]);
        }
        assert!(FRAMES.load(Ordering::Relaxed) <= before + 4 * count as usize);
        assert!(store.reels()["a"].frames.is_empty());
        store.frame(id, 1, u32::MAX, vec![1; 4]);
        assert_eq!(store.reels()["a"].frames.len(), 1);
        // Ends that can't be, one after the other.
        for total in [0, 1, u32::MAX, 0, 3] {
            store.frame_end(id, total);
            for now in [1.5, 1e300, f64::MAX, 2.0] {
                let _ = store.show("a", now, false);
            }
        }
    }

    /// Many at once, each of which has room: together they hold no more than they may, and
    /// a picture the page has no room for isn't kept at all.
    #[test]
    fn frames_on_their_way_count() {
        let _alone = COUNTED.lock();
        let before = FRAMES.load(Ordering::Relaxed);
        let first = Arc::new(checked(says(2048, 2048, (1.0, 1.0), 2048 * 2048 * 4), true).unwrap().0);
        let mut reels: Vec<Reel> = (0..40).map(|i| Reel::new(i, first.clone(), Movement { plays: None, delay: 20 }, 0.0)).collect();
        for _ in 0..3 {
            for r in &mut reels {
                r.go(1.0);
            }
        }
        assert!(FRAMES.load(Ordering::Relaxed) - before <= FRAMES_MOST);
        assert!(reels.iter().filter(|r| r.asked.is_some()).count() >= 8);
        drop(reels);
        assert_eq!(FRAMES.load(Ordering::Relaxed), before);
    }

    #[test]
    fn out_of_view_no_picture_keeps_the_memory_of_others() {
        let _alone = COUNTED.lock();
        let (store, _jobs) = hostile();
        let before = FRAMES.load(Ordering::Relaxed);
        let first = |w: u32| Arc::new(checked(says(w, 1, (1.0, 1.0), w as usize * 4), true).unwrap().0);
        let large = first(MAX_DIM);
        // Asked for frames that never come.
        assert!(store.insert("a".into(), large.clone()));
        store.reels().insert("a".into(), Reel::new(7, large, Movement { plays: None, delay: 50 }, 0.0));
        assert_eq!(store.show("a", 1.0, false).unwrap().1, Some(1.05));
        assert!(FRAMES.load(Ordering::Relaxed) > before);
        assert!(store.tidy(5.0), "it may be seen again");
        assert_eq!(FRAMES.load(Ordering::Relaxed), before + store.reels()["a"].room.iter().map(|h| h.0).sum::<usize>());
        store.tidy(20.0);
        assert_eq!(FRAMES.load(Ordering::Relaxed), before);
        // They come after all: nothing is taken, and whoever waits by then asks again.
        store.show("a", 21.0, false);
        store.show("a", 21.1, false);
        let (from, last) = store.reels()["a"].asked.unwrap();
        for i in from..last {
            assert!(!store.frame(7, i, 0, vec![1; MAX_DIM as usize * 4]));
        }
        assert!(store.frame(7, last, 0, vec![1; MAX_DIM as usize * 4]));
        store.show("a", 21.2, false);
        assert_eq!(store.reels()["a"].room.len(), (last - from + 1) as usize);
        store.close();
        assert_eq!(FRAMES.load(Ordering::Relaxed), before);
    }

    #[test]
    fn a_page_is_no_picture_because_there_is_one_in_it() {
        let page = b"<!doctype html><title>Account</title><svg></svg>";
        for t in ["text/html; charset=utf-8", "application/json", "TEXT/HTML"] {
            assert_eq!(kind_of(page, Some(t), "https://a.example/account/x.svg"), None, "{t}");
        }
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
        for t in [None, Some("image/svg+xml"), Some("text/html"), Some("text/plain"), Some("application/octet-stream")] {
            assert_eq!(kind_of(svg, t, "https://a.example/x.svg"), Some(PictureKind::Svg), "{t:?}");
        }
    }

    #[test]
    fn a_process_that_decodes_nothing_gets_no_more_files() {
        let (store, _jobs) = hostile();
        let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..24 {
            let refused = refused.clone();
            let done = Box::new(move |_: Option<Picture>| {
                refused.fetch_add(1, Ordering::Relaxed);
            });
            store.desk.decode(new_image_id(), vec![0; 16 << 20], PictureKind::Raster, done);
        }
        // 64 MB are with it, 256 wait.
        assert_eq!(refused.load(Ordering::Relaxed), 4);
        // Nor more than so many, however small.
        let (store, _jobs) = hostile();
        for _ in 0..MOST_JOBS + MOST_WAITERS + 5 {
            let refused = refused.clone();
            let done = Box::new(move |_: Option<Picture>| {
                refused.fetch_add(1, Ordering::Relaxed);
            });
            store.desk.decode(new_image_id(), vec![], PictureKind::Raster, done);
        }
        assert_eq!(refused.load(Ordering::Relaxed), 9);
    }

    #[test]
    fn a_process_gets_so_much_at_a_time() {
        let (store, jobs) = hostile();
        for _ in 0..MOST_JOBS * 3 {
            store.desk.decode(new_image_id(), vec![0; 10], PictureKind::Raster, Box::new(|_| {}));
        }
        assert_eq!(jobs.lock().unwrap().len(), MOST_JOBS);
        let Some(PictureJob::Decode { id, .. }) = jobs.lock().unwrap().first().cloned() else { panic!() };
        store.answer(id, None);
        store.answer(id, None);
        assert_eq!(jobs.lock().unwrap().len(), MOST_JOBS + 1);
        // Whoever waits hears of its end.
        let (tx, rx) = std::sync::mpsc::channel();
        store.desk.decode(
            1,
            vec![],
            PictureKind::Raster,
            Box::new(move |p| {
                let _ = tx.send(p.is_none());
            }),
        );
        store.close();
        assert!(rx.recv().unwrap());
    }

    #[test]
    fn a_picture_shows_until_the_next_one_is_there() {
        let base = Url::parse("https://a.example/").unwrap();
        let images = ImageStore::default();
        let choose = |html: &str, width: f32, was: Option<(&Sources, &MediaContext)>| {
            let doc = oxide_html::parse(html);
            let media = MediaContext { width, ..Default::default() };
            let n = doc.find_element("img").unwrap();
            (Sources::of(&doc, &base, &media, was, &images), media, n)
        };
        let html = "<img srcset='small 100w, large 1000w' sizes='100vw'>";
        let shown = |s: &Sources, n| s.shown(n, &images).map(|c| c.url.path().to_string());
        let (narrow, media, n) = choose(html, 90.0, None);
        assert_eq!(shown(&narrow, n).as_deref(), Some("/small"));
        let dot = |clean| Arc::new(checked(says(1, 1, (1.0, 1.0), 4), clean).unwrap().0);
        images.insert(narrow.chosen(n).unwrap().key.clone(), dot(true));
        let (wide, wide_media, n) = choose(html, 900.0, Some((&narrow, &media)));
        assert_eq!(wide.chosen(n).unwrap().url.path(), "/large");
        assert_eq!(shown(&wide, n).as_deref(), Some("/small"), "until the other is there");
        images.insert(wide.chosen(n).unwrap().key.clone(), dot(true));
        assert_eq!(shown(&wide, n).as_deref(), Some("/large"));
        // Nothing new to choose: the same as before.
        assert_eq!(choose(html, 900.0, Some((&wide, &wide_media))).0, wide);
    }
}
