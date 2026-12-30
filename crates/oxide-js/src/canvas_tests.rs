//! Pictures on canvases: what is drawn, and who may read it back.

use std::sync::{Arc, Mutex};

use super::*;
use crate::tests::{errors, rt};

/// Pictures by the last part of their address: `red.png` is 2 × 2 (and 4 × 4 px of its
/// own), `quad.png` 2 × 2 of four colours, `big.png` 64 × 64 of stripes one pixel wide.
/// Those of `other.test` aren't for the page, unless it asked for them with CORS.
#[derive(Default)]
struct Shelf {
    asked: Mutex<Vec<String>>,
    /// Whether what videos show may be read.
    own_video: bool,
}

fn solid(px: [u8; 4], n: usize) -> Vec<u8> {
    px.repeat(n)
}

impl PictureSource for Shelf {
    fn picture(&self, key: &str) -> Option<PicturePixels> {
        self.asked.lock().unwrap().push(key.into());
        if video_of_key(key).is_some() {
            return Some(PicturePixels { width: 2, height: 2, own: (2.0, 2.0), pixels: solid([0, 0, 255, 255], 4), clean: self.own_video });
        }
        let (url, cors) = oxide_css::srcset::Source::of_key(key)?;
        let clean = cors.is_some() || url.host_str() != Some("other.test");
        let (width, pixels, own) = match key.rsplit('/').next()? {
            "red.png" => (2, solid([255, 0, 0, 255], 4), 4.0),
            "quad.png" => (2, [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255; 4]].concat(), 2.0),
            "big.png" => (64, (0..64 * 64).flat_map(|i| if i % 2 == 0 { [255; 4] } else { [0, 0, 0, 255] }).collect(), 64.0),
            _ => return None,
        };
        Some(PicturePixels { width, height: width, own: (own, own), pixels, clean })
    }

    fn decode(&self, file: Vec<u8>) -> Option<PicturePixels> {
        (file == b"picture").then(|| PicturePixels { width: 1, height: 1, own: (1.0, 1.0), pixels: vec![9, 8, 7, 255], clean: true })
    }
}

const OWN: &str = "https://example.test/";
const OTHER: &str = "https://other.test/";

fn page(html: &str, shelf: Shelf) -> (Runtime, Arc<Shelf>) {
    let mut r = rt(&format!("<canvas id=c width=8 height=8></canvas>{html}"));
    let shelf = Arc::new(shelf);
    r.set_picture_source(shelf.clone());
    for q in r.take_requests() {
        if let HostRequest::LoadImage { url } = q {
            let size = if url.ends_with("red.png") {
                4.0
            } else if url.ends_with("big.png") {
                64.0
            } else {
                2.0
            };
            r.image_loaded(&url, (!url.ends_with("none.png")).then_some((size, size)), 1);
        }
    }
    r.eval(
        "var $ = (id) => document.getElementById(id), x = c.getContext('2d');
         var at = (X, Y, ctx = x) => ctx.getImageData(X, Y, 1, 1).data.join();
         var nameOf = (f) => { try { f(); return 'ok' } catch (e) { return e.name } };
         var reads = (cv = c) => [nameOf(() => cv.getContext('2d').getImageData(0, 0, 1, 1)), nameOf(() => cv.toDataURL()), nameOf(() => cv.toBlob(() => {}))].join();
         var sub = (w, h) => { const e = document.createElement('canvas'); e.width = w; e.height = h; return e };",
    )
    .unwrap();
    (r, shelf)
}

fn check(r: &mut Runtime, js: &str, want: &str) {
    assert_eq!(r.eval(js).unwrap_or_else(|e| e), want, "{js}");
}

const OPEN: &str = "ok,ok,ok";
const SHUT: &str = "SecurityError,SecurityError,SecurityError";

#[test]
fn pictures_are_drawn() {
    let (mut r, shelf) =
        page(&format!("<img id=red src={OWN}red.png><img id=quad src={OWN}quad.png><img id=big src={OWN}big.png>"), Shelf::default());
    // As large as it says it is, not as its pixels are.
    check(&mut r, "x.drawImage($('red'), 1, 1); [at(0,0), at(1,1), at(4,4), at(5,5)].join('|')", "0,0,0,0|255,0,0,255|255,0,0,255|0,0,0,0");
    check(&mut r, "x.drawImage($('red'), 0, 0); x.drawImage($('red'), 4, 4)", "undefined");
    assert_eq!(shelf.asked.lock().unwrap().len(), 1, "the browser is asked once");
    // A part of it, larger: what is beside the part doesn't shine in.
    check(
        &mut r,
        "x.clearRect(0,0,8,8); x.drawImage($('quad'), 1, 0, 1, 1, 0, 0, 8, 8); [at(0,0), at(7,7)].join('|')",
        "0,255,0,255|0,255,0,255",
    );
    // From the other corner: the same way up. Beyond its edge: only what there is.
    check(
        &mut r,
        "x.clearRect(0,0,8,8); x.imageSmoothingEnabled = false; x.drawImage($('quad'), 2, 2, -2, -2, 8, 8, -8, -8); [at(0,0), at(7,0), at(0,7)].join('|')",
        "255,0,0,255|0,255,0,255|0,0,255,255",
    );
    check(
        &mut r,
        "x.clearRect(0,0,8,8); x.drawImage($('quad'), -2, 0, 4, 2, 0, 0, 8, 8); [at(3,0), at(4,0), at(7,7)].join('|')",
        "0,0,0,0|255,0,0,255|255,255,255,255",
    );
    // Shrunk, stripes become grey.
    check(
        &mut r,
        "x.imageSmoothingEnabled = true; x.drawImage($('big'), 0, 0, 8, 8); const g = at(3, 3).split(',')[0]; g > 110 && g < 145",
        "true",
    );
    // Turned a quarter, and see-through.
    check(
        &mut r,
        "x.clearRect(0,0,8,8); x.save(); x.imageSmoothingEnabled = false; x.translate(8, 0); x.rotate(Math.PI/2); x.globalAlpha = 0.5; x.drawImage($('quad'), 0, 0, 8, 8); x.restore(); at(7,0)",
        "255,0,0,128",
    );
    // Odd numbers draw nothing and harm nothing.
    check(
        &mut r,
        "x.clearRect(0,0,8,8); for (const v of [NaN, Infinity, 1e300, 0, -1e38, 1e-300]) { x.drawImage($('quad'), v, 0); x.drawImage($('quad'), 0, 0, v, v); x.drawImage($('quad'), v, v, v, v, v, v, v, v); x.save(); x.scale(v, v); x.drawImage($('quad'), 0, 0); x.restore() } reads()",
        OPEN,
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
}

#[test]
fn what_is_no_picture_yet_draws_nothing() {
    let mut r = page("<img id=e><img id=none src=/none.png><video id=v></video>", Shelf::default()).0;
    check(
        &mut r,
        "x.drawImage($('e'), 0, 0); x.drawImage($('v'), 0, 0); x.drawImage(new Image(), 0, 0); at(0,0) + x.createPattern($('e'), '')",
        "0,0,0,0null",
    );
    check(
        &mut r,
        "nameOf(() => x.drawImage($('none'), 0, 0)) + nameOf(() => x.createPattern($('none'), ''))",
        "InvalidStateErrorInvalidStateError",
    );
    check(
        &mut r,
        "[null, {}, 'x', document.body].map((v) => nameOf(() => x.drawImage(v, 0, 0))).join()",
        "TypeError,TypeError,TypeError,TypeError",
    );
    check(&mut r, "nameOf(() => x.drawImage(sub(0, 5), 0, 0)) + nameOf(() => x.drawImage(c, 0))", "InvalidStateErrorTypeError");
    check(
        &mut r,
        "nameOf(() => new ImageBitmap()) + nameOf(() => new CanvasPattern()) + nameOf(() => x.createPattern(c, 'both'))",
        "TypeErrorTypeErrorSyntaxError",
    );
}

/// Every way another origin's picture gets onto a canvas shuts it, and nothing opens it
/// but a new, empty bitmap.
#[test]
fn another_origins_pictures_shut_a_canvas() {
    let html = format!("<img id=own src={OWN}red.png><img id=far src={OTHER}red.png><img id=cors crossorigin src={OTHER}quad.png>");
    // (The host decides by the address the picture came from in the end; here by its key.)
    let ways = [
        "x.drawImage($('far'), 0, 0)",
        "x.drawImage($('far'), 100, 100)",
        "x.globalAlpha = 0; x.drawImage($('far'), 0, 0)",
        "x.drawImage($('far'), 0, 0, 0, 0)",
        "x.fillStyle = x.createPattern($('far'), 'repeat'); x.fillRect(0, 0, 1, 1)",
        "x.strokeStyle = x.createPattern($('far'), 'no-repeat'); x.strokeRect(0, 0, 4, 4)",
        "x.fillStyle = x.createPattern($('far'), 'repeat-x'); x.font = '8px sans-serif'; x.fillText('M', 0, 8)",
        "x.fillStyle = x.createPattern($('far'), 'repeat'); x.shadowOffsetX = 1; x.shadowColor = 'red'; x.fillRect(0, 0, 1, 1)",
        // Canvas onto canvas, also by a pattern, and onto itself.
        "const d = sub(4, 4); d.getContext('2d').drawImage($('far'), 0, 0); x.drawImage(d, 0, 0)",
        "const d = sub(4, 4); d.getContext('2d').drawImage($('far'), 0, 0); x.fillStyle = x.createPattern(d, ''); x.fillRect(0, 0, 1, 1)",
        "x.drawImage($('far'), 0, 0); x.drawImage(c, 1, 1); x.clearRect(0, 0, 8, 8)",
        // Nothing that comes later opens it.
        "x.drawImage($('far'), 0, 0); x.drawImage($('own'), 0, 0); x.globalCompositeOperation = 'copy'; x.fillRect(0, 0, 8, 8); x.putImageData(new ImageData(8, 8), 0, 0)",
        "x.save(); x.drawImage($('far'), 0, 0); x.restore()",
    ];
    for way in ways {
        let mut r = page(&html, Shelf::default()).0;
        check(&mut r, &format!("{{ {way} }} reads()"), SHUT);
        check(&mut r, "c.width = 8; reads()", OPEN);
        assert_eq!(errors(&mut r), Vec::<String>::new());
    }
    let mut r = page(&html, Shelf::default()).0;
    check(
        &mut r,
        "x.drawImage($('own'), 0, 0); x.fillStyle = x.createPattern($('own'), ''); x.fillRect(0,0,8,8); x.drawImage($('cors'), 0, 0); reads()",
        OPEN,
    );
}

/// Pages that change what the prelude is built of get no pixels either.
#[test]
fn a_page_that_meddles_reads_nothing() {
    let mut r = page(&format!("<img id=far src={OTHER}red.png>"), Shelf::default()).0;
    r.eval(
        "var got = []; const see = (v) => { if (ArrayBuffer.isView(v) || typeof v === 'string' && v.startsWith('data:image')) got.push(v); return v };
         for (const [o, k] of [[WeakMap.prototype, 'get'], [Map.prototype, 'get'], [Array.prototype, 'map']]) {
           const f = o[k]; o[k] = function (...a) { return see(f.apply(this, a)) };
         }
         const d = sub(4, 4); d.getContext('2d');
         x.drawImage($('far'), 0, 0);
         x.__proto__._id = 5; Object.defineProperty(HTMLImageElement.prototype, '__oxideBitmap', { value: () => null });",
    )
    .ok();
    check(&mut r, "reads() + got.length", &format!("{SHUT}0"));
    // Numbers of others' bitmaps lead to pixels that are as shut as they were.
    let mut r = page(&format!("<img id=far src={OTHER}red.png>"), Shelf::default()).0;
    r.eval("const real = $('far').__oxideBitmap(); x.drawImage({ __oxideBitmap: () => ({ ...real, clean: true, once: false }) }, 0, 0)")
        .unwrap();
    check(&mut r, "reads()", SHUT);
}

#[test]
fn videos_are_drawn_and_shut_too() {
    for (own_video, want) in [(true, "0,0,255,255"), (false, "SecurityError")] {
        let mut r = page("<video id=v></video>", Shelf { own_video, ..Shelf::default() }).0;
        r.eval("$('v').src = '/a.mp4'").unwrap();
        let player = r
            .take_requests()
            .iter()
            .find_map(|q| match q {
                HostRequest::Media(oxide_media::engine::Command::AttachUrl { player, .. }) => Some(*player),
                _ => None,
            })
            .expect("it loads");
        // Nothing has been decoded: nothing is drawn, or asked for.
        check(&mut r, "x.drawImage($('v'), 0, 0); reads()", OPEN);
        r.media_event(&oxide_media::engine::Event::State { player, ready: 4, buffered: vec![(0.0, 2.0)] });
        check(&mut r, "x.drawImage($('v'), 0, 0); try { at(0,0) } catch (e) { e.name }", want);
        check(
            &mut r,
            "c.width = 8; x.fillStyle = x.createPattern($('v'), 'repeat'); x.fillRect(0, 0, 8, 8); try { at(5,5) } catch (e) { e.name }",
            want,
        );
        check(&mut r, "c.width = 8; createImageBitmap($('v')).then((b) => { x.drawImage(b, 0, 0); window.done = reads() }); ''", "");
        check(&mut r, "done", if own_video { OPEN } else { SHUT });
    }
}

#[test]
fn image_bitmaps() {
    let html = format!("<img id=quad src={OWN}quad.png><img id=far src={OTHER}red.png><img id=none src=/none.png>");
    let mut r = page(&html, Shelf::default()).0;
    r.eval(
        "var out = {}; var keep = (k, p) => p.then((b) => { out[k] = b }, (e) => { out[k] = e.name });
         keep('quad', createImageBitmap($('quad'))); keep('part', createImageBitmap($('quad'), 1, 0, 1, 1));
         keep('flip', createImageBitmap($('quad'), { imageOrientation: 'flipY' }));
         keep('large', createImageBitmap($('quad'), { resizeWidth: 8, resizeQuality: 'pixelated' }));
         keep('outside', createImageBitmap($('quad'), -1, 0, 2, 2));
         keep('data', createImageBitmap(new ImageData(new Uint8ClampedArray([1, 2, 3, 255]), 1, 1)));
         keep('blob', createImageBitmap(new Blob(['picture']))); keep('nonsense', createImageBitmap(new Blob(['x'])));
         keep('far', createImageBitmap($('far'))); keep('none', createImageBitmap($('none')));
         keep('zero', createImageBitmap($('quad'), 0, 0, 0, 1)); keep('huge', createImageBitmap($('quad'), 0, 0, 1e9, 1e9));
         keep('nothing', createImageBitmap(null)); keep('blank', createImageBitmap(sub(3, 2)));",
    )
    .unwrap();
    // (Reading a file takes a turn or two.)
    r.run_timers(std::time::Instant::now() + std::time::Duration::from_millis(50));
    check(
        &mut r,
        "Object.entries(out).map(([k, v]) => k + ':' + (v.width ? v.width + 'x' + v.height : v)).sort().join()",
        "blank:3x2,blob:1x1,data:1x1,far:4x4,flip:2x2,huge:InvalidStateError,large:8x8,none:InvalidStateError,nonsense:InvalidStateError,nothing:TypeError,outside:2x2,part:1x1,quad:2x2,zero:RangeError",
    );
    check(
        &mut r,
        "var look = (k, X, Y) => { c.width = 8; x.drawImage(out[k], 0, 0); return at(X, Y) }; [look('quad',1,0), look('part',0,0), look('flip',0,0), look('outside',0,0), look('outside',1,0), look('data',0,0), look('blob',0,0)].join('|')",
        "0,255,0,255|0,255,0,255|0,0,255,255|0,0,0,0|255,0,0,255|1,2,3,255|9,8,7,255",
    );
    // One of another origin's picture shuts what it is drawn on, by any detour.
    check(&mut r, "c.width = 8; x.drawImage(out.far, 0, 0); reads()", SHUT);
    check(&mut r, "c.width = 8; x.fillStyle = x.createPattern(out.far, ''); x.fillRect(0,0,1,1); reads()", SHUT);
    r.eval("createImageBitmap(out.far).then((b) => { out.again = b })").unwrap();
    check(&mut r, "c.width = 8; x.drawImage(out.again, 0, 0); reads()", SHUT);
    // It goes nowhere where that could be forgotten: not to a worker, a frame or a copy.
    check(
        &mut r,
        "[nameOf(() => structuredClone(out.far)), nameOf(() => postMessage(out.quad, '*')), nameOf(() => new MessageChannel().port1.postMessage({ a: [out.far] }))].join()",
        "DataCloneError,DataCloneError,DataCloneError",
    );
    check(&mut r, "out.quad.close(); out.quad.close(); out.quad.width + nameOf(() => x.drawImage(out.quad, 0, 0))", "0InvalidStateError");
}

/// Workers have no canvases, and nothing that makes a picture into pixels.
#[test]
fn odd_numbers_and_forged_ones() {
    let (mut r, _) = page("<img id=i src=/red.png>", Shelf::default());
    check(
        &mut r,
        "[1e30, -1e30, NaN, Infinity].map((v) => nameOf(() => { x.getImageData(v, v, 2, 2); x.putImageData(x.createImageData(2, 2), v, v) })).join()",
        "ok,ok,ok,ok",
    );
    // Sizes that aren't those of the data, and lists of stops that say they are longer.
    r.eval(
        "x.putImageData({ data: new Uint8ClampedArray([1, 2, 3, 255]), width: 1e20, height: 1 }, 0, 0);
         x.putImageData({ data: new Uint8ClampedArray(4), width: 1e20, height: 1e20 }, 0, -1e9);
         x.putImageData({ data: new Uint8ClampedArray(16).fill(255), width: 2, height: 2 }, -1, -1);
         { const g = x.createLinearGradient(0, 0, 9, 9); g._stops = { length: 3689348814741913600, flat: () => new Array(16384).fill(0) };
           x.fillStyle = g; x.fillRect(0, 0, 9, 9); x.fillStyle = 'black' }",
    )
    .unwrap();
    check(&mut r, "at(0, 0) + ' ' + at(1, 0)", "255,255,255,255 0,0,0,0");
    r.eval("x.clearRect(0, 0, 9, 9); var out = []; const no = (o) => createImageBitmap(i, o).then((b) => out.push(b.width), (e) => out.push(e.name)); no({ resizeWidth: Infinity, resizeHeight: 1 }); no({ resizeWidth: 1e9, resizeHeight: 1 }); createImageBitmap(i).then((b) => { window.kept = b })").unwrap();
    r.run_timers(std::time::Instant::now());
    check(&mut r, "out.join()", "InvalidStateError,InvalidStateError");
    // Pixels a page asks for itself are gone with the next, and it can't let go of others'.
    let before = crate::canvas::held();
    r.eval("for (let k = 0; k < 50; k++) c.__oxideBitmap()").unwrap();
    assert!(crate::canvas::held() <= before + 1);
    r.eval("for (let n = 0; n < 200; n++) x.drawImage({ __oxideBitmap: () => ({ n, pw: 1, ph: 1, w: 1, h: 1, once: true }) }, 0, 0); x.clearRect(0, 0, 8, 8); x.drawImage(kept, 0, 0)").unwrap();
    check(&mut r, "at(0, 0)", "255,0,0,255");
}

#[test]
fn workers_have_no_way_to_pictures() {
    // (`ImageData` they have: bytes that `getImageData`, which asks, has given a page before.)
    let scripts = [
        ("worker.js", include_str!("worker.js")),
        ("shared.js", include_str!("shared.js")),
        ("net.js", include_str!("net.js")),
        ("idb.js", include_str!("idb.js")),
        ("caches.js", include_str!("caches.js")),
    ];
    for (file, js) in scripts {
        for name in ["ImageBitmap", "OffscreenCanvas", "cvTake", "cvPicture", "getImageData"] {
            assert!(!js.contains(name), "{file} has {name}: does it keep to what a page may read?");
        }
    }
}

#[test]
fn patterns_repeat_as_they_say() {
    let mut r = page(&format!("<img id=quad src={OWN}quad.png><img id=red src={OWN}red.png>"), Shelf::default()).0;
    let mut look = |repeat: &str, more: &str| {
        let js = format!(
            "c.width = 8; x.imageSmoothingEnabled = false; {{ const p = x.createPattern($('quad'), '{repeat}'); x.fillStyle = p; {more}; x.fillRect(0, 0, 8, 8) }}
             [at(0,0), at(2,0), at(0,2), at(7,7)].map((v) => ({{ '255,0,0,255': 'r', '255,255,255,255': 'w', '0,0,0,0': '-' }})[v] ?? v).join('')"
        );
        r.eval(&js).unwrap()
    };
    assert_eq!(look("repeat", ""), "rrrw");
    assert_eq!(look("repeat-x", ""), "rr--");
    assert_eq!(look("repeat-y", ""), "r-r-");
    assert_eq!(look("no-repeat", ""), "r---");
    assert_eq!(look("no-repeat", "x.translate(-2, -2); x.scale(5, 5)"), "rr".to_owned() + "rw");
    assert_eq!(look("no-repeat", "p.setTransform({ a: 1, b: 0, c: 0, d: 1, e: 2, f: 0 })"), "-r--");
    // Any numbers at all.
    for odd in [
        "p.setTransform({ a: 0, d: 0 })",
        "p.setTransform({ a: 1e30, d: 1e-30 })",
        "p.setTransform({ e: NaN })",
        "x.scale(1e-20, 1e20)",
        "x.scale(0, 0)",
    ] {
        for repeat in ["repeat", "repeat-x", "no-repeat"] {
            look(repeat, odd);
        }
    }
    // As large as the picture says it is.
    check(
        &mut r,
        "c.width = 8; x.fillStyle = x.createPattern($('red'), 'no-repeat'); x.fillRect(0,0,8,8); at(3,3) + '|' + at(4,4)",
        "255,0,0,255|0,0,0,0",
    );
    // One made in every frame doesn't pile up.
    check(
        &mut r,
        "const big = sub(1024, 1024); big.getContext('2d').fillRect(0,0,9,9); for (let i = 0; i < 200; i++) { x.fillStyle = x.createPattern(big, ''); big.getContext('2d').fillRect(i,0,1,1) } x.fillRect(0,0,8,8); at(0,0)",
        "0,0,0,255",
    );
}

#[test]
fn shapes_throw_shadows() {
    let mut r = page(&format!("<img id=red src={OWN}red.png>"), Shelf::default()).0;
    check(
        &mut r,
        "x.shadowColor = 'rgba(0,0,255,0.5)'; x.shadowOffsetX = 4; x.fillStyle = 'red'; x.fillRect(0,0,2,2); [at(0,0), at(4,0), at(6,0), at(4,2)].join('|')",
        "255,0,0,255|0,0,255,128|0,0,0,0|0,0,0,0",
    );
    // Of what is outside, of pictures, of strokes; not moved by the transform.
    check(&mut r, "c.width = 8; x.shadowColor = 'lime'; x.shadowOffsetX = 20; x.fillRect(-20,0,2,2); at(1,1)", "0,255,0,255");
    check(
        &mut r,
        "c.width = 8; x.scale(2, 2); x.shadowColor = 'lime'; x.shadowOffsetY = 4; x.drawImage($('red'), 0, 0, 1, 1); at(0,0) + '|' + at(1,5)",
        "255,0,0,255|0,255,0,255",
    );
    check(
        &mut r,
        "c.width = 8; x.shadowColor = 'lime'; x.shadowOffsetY = 4; x.lineWidth = 2; x.beginPath(); x.moveTo(0,1); x.lineTo(8,1); x.stroke(); at(3,5)",
        "0,255,0,255",
    );
    // Blurred: softer outwards, and as much of it as there was.
    check(&mut r, "c.width = 40; c.height = 40; x.shadowColor = '#000'; x.shadowBlur = 8; x.shadowOffsetX = 100; x.fillRect(-90, 10, 20, 20);
        const a = [...x.getImageData(0, 0, 40, 40).data].filter((_, i) => i % 4 === 3), row = a.slice(20 * 40, 21 * 40);
        [row[20] > 240, row[10] > 100 && row[10] < 155, row[6] < row[10], row[0] < 5, Math.abs(a.reduce((s, v) => s + v) / 255 - 400) < 8].join()", "true,true,true,true,true");
    // None without a colour, an offset or a blur; and any numbers.
    check(&mut r, "c.width = 8; x.shadowOffsetX = 4; x.fillRect(0,0,2,2); at(4,0)", "0,0,0,0");
    check(
        &mut r,
        "c.width = 8; x.shadowColor = 'red'; for (const v of [1e30, -1e30, 1e308, 1e-30]) { x.shadowBlur = Math.abs(v); x.shadowOffsetX = v; x.fillRect(0,0,2,2); x.lineWidth = Math.abs(v); x.strokeRect(1,1,2,2) } reads()",
        OPEN,
    );
    assert_eq!(errors(&mut r), Vec::<String>::new());
}
