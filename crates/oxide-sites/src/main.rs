//! Compares Oxide with Edge on the sites in `sites.txt`: opens each in both at the same
//! size, takes pictures at the top and further down, and puts them side by side.
//!
//! ```text
//! cargo build --release && cargo run --release -p oxide-sites             all of them
//! cargo run --release -p oxide-sites -- amazon uol                        some
//! cargo run --release -p oxide-sites -- my=https://example.com/           another address
//! ```
//!
//! The pictures go to `target/sites`: `<name>.png` (Edge on the left, Oxide on the right),
//! `small/<name>.png` at half the size, `<name>.log` with what the page's scripts said, and
//! `index.html` with all of them and their marks. The marks are given by a person who looks
//! at the pictures: they are in `marks.txt`.
//!
//! `--times N` measures instead how long each browser takes until the page is there
//! (`times.rs`), N times in each, in turn, and writes `target/sites/times.csv`.
//!
//! Nothing is typed, clicked or sent, and both browsers start with an empty profile.

mod edge;
mod oxide;
mod times;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use image::{Rgba, RgbaImage, imageops};

const USAGE: &str = "usage: oxide-sites [--oxide FILE] [--edge FILE] [--out FOLDER] [--jobs N] [--wait SECONDS] [--only oxide|edge] [--top] [--times N] [NAME | NAME=ADDRESS]...

  --oxide  the program to compare (default: target/release/oxide)
  --out    where the pictures go (default: target/sites)
  --jobs   sites open at the same time (default: 3)
  --wait   seconds from opening a site to its first picture (default: 15)
  --only   takes new pictures in one of the browsers and keeps the others
  --top    only the top of the page
  --times  how long until the page is there, N times in each browser (with names)";

/// The size of the page, in both.
const SIZE: (u32, u32) = (1280, 800);
/// How far down the pictures are taken.
const DOWN: [f32; 3] = [0.0, 1600.0, 4000.0];
/// From scrolling to the picture: what comes into view is fetched then.
const REST: Duration = Duration::from_secs(4);
const GAP: u32 = 16;

struct Options {
    oxide: PathBuf,
    edge: PathBuf,
    out: PathBuf,
    jobs: usize,
    wait: Duration,
    only: Option<String>,
    down: &'static [f32],
}

fn main() -> anyhow::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let mut opts = Options {
        oxide: target.join("release").join(format!("oxide{}", std::env::consts::EXE_SUFFIX)),
        edge: r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe".into(),
        out: target.join("sites"),
        jobs: 3,
        wait: Duration::from_secs(15),
        only: None,
        down: &DOWN,
    };
    let mut names = Vec::new();
    let mut runs = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().context(USAGE);
        match a.as_str() {
            "--oxide" => opts.oxide = value()?.into(),
            "--edge" => opts.edge = value()?.into(),
            "--out" => opts.out = value()?.into(),
            "--jobs" => opts.jobs = value()?.parse::<usize>()?.clamp(1, 8),
            "--wait" => opts.wait = Duration::from_secs(value()?.parse()?),
            "--only" => opts.only = Some(value()?).filter(|b| b == "oxide" || b == "edge"),
            "--top" => opts.down = &DOWN[..1],
            "--times" => runs = Some(value()?.parse::<usize>()?.clamp(1, 20)),
            name if !name.starts_with('-') => names.push(a),
            _ => anyhow::bail!(USAGE),
        }
    }
    let list = std::fs::read_to_string(root.join("crates/oxide-sites/sites.txt"))?;
    let all = sites(&list);
    let chosen: Vec<(String, String)> = match names.is_empty() {
        true => all.clone(),
        false => names
            .iter()
            .map(|n| match n.split_once('=') {
                Some((name, url)) => Ok((name.into(), url.into())),
                None => all.iter().find(|s| s.0 == *n).cloned().with_context(|| format!("no site is called {n}")),
            })
            .collect::<anyhow::Result<_>>()?,
    };
    std::fs::create_dir_all(opts.out.join("small"))?;
    std::fs::create_dir_all(opts.out.join("parts"))?;
    let scratch = std::env::temp_dir().join(format!("oxide-sites-{}", std::process::id()));

    let with = |browser: &str| opts.only.as_deref().is_none_or(|o| o == browser);
    if let Some(runs) = runs {
        // (Without names it would be all of them, some of which don't like to be asked often.)
        ensure!(!names.is_empty(), "--times wants the names of the sites");
        if with("oxide") {
            ensure!(opts.oxide.exists(), "{} isn't there: run `cargo build --release` first", opts.oxide.display());
        }
        let measured = times::measure(&opts, &chosen, runs, &scratch);
        let _ = std::fs::remove_dir_all(&scratch);
        return measured;
    }
    let edge = if with("edge") { Some(edge::Edge::start(&opts.edge, scratch.join("edge"))?) } else { None };
    if with("oxide") {
        ensure!(opts.oxide.exists(), "{} isn't there: run `cargo build --release` first", opts.oxide.display());
    }
    let next = AtomicUsize::new(0);
    let print = Mutex::new(());
    std::thread::scope(|s| {
        for _ in 0..opts.jobs {
            s.spawn(|| {
                while let Some((name, url)) = chosen.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let since = Instant::now();
                    let (a, b) = std::thread::scope(|s| {
                        let a = edge.as_ref().map(|e| s.spawn(|| in_edge(e, name, url, &opts)));
                        let b = with("oxide").then(|| in_oxide(name, url, &opts, scratch.join(name)));
                        (a.map(|a| a.join().unwrap_or_else(|_| Err(anyhow::anyhow!("a panic")))), b)
                    });
                    let joined = side_by_side(name, &opts);
                    let _one = print.lock();
                    print!("{name:<16} {:>3} s", since.elapsed().as_secs());
                    for (who, err) in [("Edge", a.and_then(Result::err)), ("Oxide", b.and_then(Result::err)), ("both", joined.err())] {
                        if let Some(err) = err {
                            print!("  {who}: {err:#}");
                        }
                    }
                    println!();
                }
            });
        }
    });
    drop(edge);
    let _ = std::fs::remove_dir_all(&scratch);
    let marks = std::fs::read_to_string(root.join("crates/oxide-sites/marks.txt")).unwrap_or_default();
    std::fs::write(opts.out.join("index.html"), index(&all, &marks, &opts.out))?;
    println!("{}", opts.out.join("index.html").display());
    Ok(())
}

/// The names and addresses in `sites.txt`.
fn sites(text: &str) -> Vec<(String, String)> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines.filter_map(|l| l.split_once(' ')).map(|(n, u)| (n.into(), u.trim().into())).collect()
}

fn part(out: &Path, name: &str, browser: &str, i: usize) -> PathBuf {
    out.join("parts").join(format!("{name}-{browser}-{i}.png"))
}

fn in_edge(edge: &edge::Edge, name: &str, url: &str, opts: &Options) -> anyhow::Result<()> {
    let mut tab = edge.tab()?;
    let taken = (|| {
        let since = Instant::now();
        tab.open(url)?;
        std::thread::sleep(opts.wait.saturating_sub(since.elapsed()));
        for (i, y) in opts.down.iter().copied().enumerate() {
            if i > 0 {
                tab.scroll(y)?;
                std::thread::sleep(REST);
            }
            tab.picture()?.save(part(&opts.out, name, "edge", i))?;
        }
        Ok(())
    })();
    tab.close();
    taken
}

fn in_oxide(name: &str, url: &str, opts: &Options, folder: PathBuf) -> anyhow::Result<()> {
    let long = Duration::from_secs(30);
    let mut oxide = oxide::Oxide::start(&opts.oxide, folder, &opts.out.join(format!("{name}.log")))?;
    // (A page of one's own, on this computer.)
    if url.starts_with("http://") {
        oxide.picture("set privacy.https off", long)?;
        std::thread::sleep(Duration::from_millis(500));
    }
    oxide.picture(&format!("open {url}"), long)?;
    std::thread::sleep(opts.wait);
    let mut said = String::new();
    for (i, y) in opts.down.iter().copied().enumerate() {
        if i > 0 {
            oxide.picture(&format!("scroll {y}"), long)?;
            std::thread::sleep(REST);
        }
        oxide.page()?.save(part(&opts.out, name, "oxide", i))?;
        said += &oxide.said();
        said.push('\n');
    }
    Ok(std::fs::write(opts.out.join(format!("{name}.said")), said)?)
}

/// Edge on the left, Oxide on the right; the top above, then what is further down.
fn side_by_side(name: &str, opts: &Options) -> anyhow::Result<()> {
    let (out, count) = (&*opts.out, opts.down.len());
    let (w, h) = SIZE;
    let mut whole = RgbaImage::from_pixel(2 * w + GAP, count as u32 * (h + GAP) - GAP, Rgba([255, 0, 200, 255]));
    for i in 0..count {
        for (x, browser) in [(0, "edge"), (w + GAP, "oxide")] {
            let Ok(p) = image::open(part(out, name, browser, i)) else { continue };
            // (The screen's scale may not be 1.)
            let p = if p.width().abs_diff(w) > 2 { p.resize(w, h, imageops::FilterType::Triangle) } else { p };
            imageops::replace(&mut whole, &p.crop_imm(0, 0, w, h), x.into(), (i as u32 * (h + GAP)).into());
        }
    }
    whole.save(out.join(format!("{name}.png")))?;
    let small = imageops::resize(&whole, whole.width() / 2, whole.height() / 2, imageops::FilterType::Triangle);
    Ok(small.save(out.join("small").join(format!("{name}.png")))?)
}

/// A page with all pictures and what `marks.txt` says of them.
fn index(sites: &[(String, String)], marks: &str, out: &Path) -> String {
    let mut html = String::from(
        "<!doctype html><meta charset=utf-8><title>Oxide and Edge</title><style>body{font:15px system-ui;margin:2em}\
         img{width:100%;border:1px solid #ccc}</style><h1>Edge on the left, Oxide on the right</h1>\n",
    );
    for (name, url) in sites.iter().filter(|s| out.join(format!("{}.png", s.0)).exists()) {
        let mark = marks.lines().find_map(|l| l.strip_prefix(name.as_str())?.strip_prefix(' ')).unwrap_or("").trim();
        let mark = mark.replace('&', "&amp;").replace('<', "&lt;");
        html += &format!("<h2 id={name}>{name}</h2><p>{url}<br>{mark}<p><a href={name}.png><img loading=lazy src=small/{name}.png></a>\n");
    }
    html
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_list_can_be_read() {
        let all = super::sites(include_str!("../sites.txt"));
        assert_eq!(all.len(), 50);
        let names: std::collections::HashSet<_> = all.iter().map(|s| &s.0).collect();
        assert_eq!(names.len(), 50);
        assert!(all.iter().all(|s| s.1.starts_with("https://")));
    }
}
