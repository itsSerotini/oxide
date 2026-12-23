//! Image fetching and decoding.
//!
//! Images load after the document is shown: the page is laid out with whatever sizes the
//! markup gives, then each decoded image is published into the page's image map and the
//! UI re-lays out (intrinsic sizes) and repaints. Raster formats decode with `image`
//! (PNG, JPEG, GIF first frame, WebP, ICO, BMP); SVG is rasterised with `resvg`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use oxide_css::style::Display;
use oxide_html::{Document, NodeId};
use oxide_net::{Asker, Destination, NetClient, Request};
use url::Url;

use crate::page::Page;

/// Largest raster dimension uploaded to the GPU.
const MAX_DIM: u32 = 4096;
/// Images fetched per page.
const MAX_IMAGES: usize = 160;
const CONCURRENCY: usize = 8;
/// Most bytes of decoded pixels one page may have.
const MAX_BYTES: usize = 2 << 30;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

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
}

/// Images published for a page, keyed by absolute URL.
#[derive(Debug, Default)]
pub struct ImageStore {
    map: Mutex<HashMap<String, Arc<DecodedImage>>>,
    /// Bytes of all their pixels.
    bytes: std::sync::atomic::AtomicUsize,
    /// URLs that couldn't be fetched or decoded (pages get an `error` event for them).
    failed: Mutex<std::collections::HashSet<String>>,
    version: AtomicU64,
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

    pub fn insert(&self, url: String, img: Arc<DecodedImage>) {
        if let Ok(mut m) = self.map.lock() {
            if !self.put(&mut m, url.clone(), img) {
                drop(m);
                return self.mark_failed(url);
            }
            self.version.fetch_add(1, Ordering::Release);
        }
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

fn looks_like_svg(bytes: &[u8], content_type: Option<&str>, url: &str) -> bool {
    if content_type.is_some_and(|c| c.contains("svg")) {
        return true;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".svg") {
        return true;
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg"))
}

/// Decodes `bytes`; `None` for unsupported or corrupt data.
pub fn decode(bytes: &[u8], content_type: Option<&str>, url: &str) -> Option<DecodedImage> {
    if looks_like_svg(bytes, content_type, url) {
        return decode_svg(bytes);
    }
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    let img = if w > MAX_DIM || h > MAX_DIM { img.resize(MAX_DIM, MAX_DIM, image::imageops::FilterType::Triangle) } else { img };
    let mut rgba = img.to_rgba8();
    let (rw, rh) = rgba.dimensions();
    premultiply(&mut rgba);
    Some(DecodedImage {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        version: 0,
        width: w as f32,
        height: h as f32,
        raster_width: rw,
        raster_height: rh,
        pixels: Arc::from(rgba.into_raw()),
    })
}

/// Rasterises an SVG at twice its intrinsic size so it stays crisp on HiDPI screens.
fn decode_svg(bytes: &[u8]) -> Option<DecodedImage> {
    use resvg::tiny_skia;
    let tree = crate::svg::tree(bytes)?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    let scale = (2.0f32).min(MAX_DIM as f32 / w.max(h));
    let side = |v: f32| ((v * scale).ceil() as u32).clamp(1, MAX_DIM);
    let (rw, rh) = (side(w), side(h));
    let mut pixmap = tiny_skia::Pixmap::new(rw, rh)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // tiny-skia pixmaps are already premultiplied RGBA8.
    Some(DecodedImage {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        version: 0,
        width: w,
        height: h,
        raster_width: rw,
        raster_height: rh,
        pixels: Arc::from(pixmap.take()),
    })
}

/// Rasterises an SVG so its longer side is `px` pixels (for icons drawn at a known size).
pub fn rasterize_svg(bytes: &[u8], px: u32) -> Option<DecodedImage> {
    use resvg::tiny_skia;
    let tree = crate::svg::tree(bytes)?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    let scale = px.clamp(1, MAX_DIM) as f32 / w.max(h);
    let (rw, rh) = ((w * scale).round().max(1.0) as u32, (h * scale).round().max(1.0) as u32);
    let mut pixmap = tiny_skia::Pixmap::new(rw, rh)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some(DecodedImage {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        version: 0,
        width: w,
        height: h,
        raster_width: rw,
        raster_height: rh,
        pixels: Arc::from(pixmap.take()),
    })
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

/// The URL an `<img>` displays: `src`, else the first `srcset` candidate.
pub fn img_source(doc: &Document, n: NodeId, base: &Url) -> Option<Url> {
    let e = doc.element(n)?;
    let src = e
        .attr("src")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| e.attr("srcset").and_then(|s| s.split(',').next()).and_then(|c| c.split_whitespace().next()).map(str::to_string))?;
    base.join(&src).ok()
}

/// Every image the page displays: `<img>` sources and CSS background/mask images.
pub fn image_urls(page: &Page) -> Vec<Url> {
    let doc = &page.document;
    let mut out: Vec<Url> = Vec::new();
    let push = |u: Url, out: &mut Vec<Url>| {
        if !out.contains(&u) && out.len() < MAX_IMAGES {
            out.push(u);
        }
    };
    for n in doc.descendants(Document::ROOT) {
        let Some(e) = doc.element(n) else { continue };
        let Some(s) = page.styles.get(n) else { continue };
        if s.display == Display::None || page.is_hidden(n) {
            continue;
        }
        if &*e.name == "img"
            && let Some(u) = img_source(doc, n, &page.base)
        {
            push(u, &mut out);
        }
        for u in [&s.background_image, &s.mask_image].into_iter().flatten().filter_map(|i| i.url()) {
            if let Ok(u) = page.base.join(u) {
                push(u, &mut out);
            }
        }
    }
    out
}

/// Fetches and decodes one image into `images`, or records that it failed. Returns its
/// intrinsic size (CSS px), `None` if it failed.
pub async fn fetch_image(net: &NetClient, url: &Url, asker: &Asker, images: &ImageStore) -> Option<(f32, f32)> {
    let key = url.to_string();
    let fetched = if url.scheme() == "data" {
        data_url(url.as_str()).map(|(b, m)| (b, Some(m)))
    } else {
        let req = Request::subresource(url.clone(), Destination::Image, asker);
        match net.fetch(req, &|_, _| {}).await {
            Ok(r) if r.status.is_success() => Some((r.body.to_vec(), r.content_type().map(str::to_string))),
            Ok(r) => {
                tracing::debug!(%url, status = %r.status, "image HTTP error");
                None
            }
            Err(e) => {
                tracing::debug!(%url, error = %e, "image failed");
                None
            }
        }
    };
    let decoded = match fetched {
        Some((bytes, ct)) => {
            let k = key.clone();
            tokio::task::spawn_blocking(move || decode(&bytes, ct.as_deref(), &k)).await.ok().flatten()
        }
        None => None,
    };
    match decoded {
        Some(img) => {
            let size = (img.width, img.height);
            images.insert(key, Arc::new(img));
            Some(size)
        }
        None => {
            tracing::debug!(url = %key, "image not loaded");
            images.mark_failed(key);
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
            if fetch_image(&net, &url, &page.asker, &page.images).await.is_some() {
                on_update();
            }
        });
    }
    while set.join_next().await.is_some() {}
    tracing::info!(url = %page.url, images = page.images.len(), "images loaded");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_urls() {
        let (b, m) = data_url("data:text/plain;base64,aGVsbG8=").unwrap();
        assert_eq!((b.as_slice(), m.as_str()), (&b"hello"[..], "text/plain"));
        let (b, m) = data_url("data:image/svg+xml,%3Csvg%3E").unwrap();
        assert_eq!((b.as_slice(), m.as_str()), (&b"<svg>"[..], "image/svg+xml"));
    }

    #[test]
    fn decodes_svg_at_2x_with_intrinsic_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#f00"/></svg>"##;
        let img = decode(svg, Some("image/svg+xml"), "x.svg").unwrap();
        assert_eq!((img.width, img.height), (10.0, 20.0));
        assert_eq!((img.raster_width, img.raster_height), (20, 40));
        assert_eq!(&img.pixels[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn decodes_png_premultiplied() {
        let mut png = Vec::new();
        let px = image::RgbaImage::from_pixel(2, 1, image::Rgba([200, 100, 0, 128]));
        px.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let img = decode(&png, Some("image/png"), "x.png").unwrap();
        assert_eq!((img.width, img.raster_width), (2.0, 2));
        assert_eq!(&img.pixels[..4], &[100, 50, 0, 128]);
    }
}
