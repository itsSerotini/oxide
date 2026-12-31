//! `--times`: how long each browser takes until a page is there.
//!
//! Edge and Oxide are started in turn, each time with a new profile, and a picture of the top
//! of the page is taken every half second for 25 seconds. The page is **there** from the first
//! picture on whose blocks are as in the last one; what still changes in the last seconds
//! (carousels, videos, advertisements) isn't counted.

use std::path::Path;
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::{Options, edge, oxide};

/// How long the pictures are taken for, and how often.
const WHOLE: Duration = Duration::from_secs(25);
const EVERY: Duration = Duration::from_millis(500);
/// What still changes this late doesn't count.
const LATE: Duration = Duration::from_secs(5);
/// The side of the blocks that are compared.
const BLOCK: u32 = 16;
/// How much of what counts has to be as at the end.
const ENOUGH: f32 = 0.95;

/// A picture, and how long after the address was given it was asked for.
pub struct Shot {
    pub at: Duration,
    pub picture: RgbaImage,
}

/// What one run came to, in seconds.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Run {
    pub there: f32,
    /// The first picture that wasn't all one colour.
    pub first: Option<f32>,
}

/// Whether the block at `(bx, by)` is the same in both (apart from the last bits of colours).
fn same_block(a: &RgbaImage, b: &RgbaImage, bx: u32, by: u32) -> bool {
    for y in (by * BLOCK)..((by + 1) * BLOCK).min(a.height()) {
        for x in (bx * BLOCK)..((bx + 1) * BLOCK).min(a.width()) {
            let (p, q) = (a.get_pixel(x, y), b.get_pixel(x, y));
            if p.0.iter().zip(q.0).any(|(p, q)| p.abs_diff(q) > 8) {
                return false;
            }
        }
    }
    true
}

/// Whether there is nothing to see but one colour.
fn blank(p: &RgbaImage) -> bool {
    let first = p.pixels().next().copied();
    first.is_none_or(|f| p.pixels().all(|q| q.0.iter().zip(f.0).all(|(q, f)| q.abs_diff(f) <= 8)))
}

/// When the page was there, going by its pictures in the order they were taken.
pub fn judge(shots: &[Shot]) -> Option<Run> {
    let last = shots.last()?;
    let size = last.picture.dimensions();
    let (across, down) = (size.0.div_ceil(BLOCK), size.1.div_ceil(BLOCK));
    let same_size = |s: &Shot| s.picture.dimensions() == size;
    let settled_from = last.at.saturating_sub(LATE);
    let late: Vec<&Shot> = shots.iter().filter(|s| s.at >= settled_from && same_size(s)).collect();
    let counted: Vec<(u32, u32)> = (0..down)
        .flat_map(|y| (0..across).map(move |x| (x, y)))
        .filter(|&(x, y)| late.windows(2).all(|w| same_block(&w[0].picture, &w[1].picture, x, y)))
        .collect();
    let as_at_the_end = |s: &Shot| {
        same_size(s) && {
            let same = counted.iter().filter(|&&(x, y)| same_block(&s.picture, &last.picture, x, y)).count();
            same as f32 >= ENOUGH * counted.len() as f32
        }
    };
    // The last picture that wasn't as at the end: from the next one on it was there.
    let from = shots.iter().rposition(|s| !as_at_the_end(s)).map_or(0, |i| i + 1);
    let there = shots.get(from).unwrap_or(last).at.as_secs_f32();
    let first = shots.iter().find(|s| !blank(&s.picture)).map(|s| s.at.as_secs_f32());
    Some(Run { there, first })
}

pub fn median(mut values: Vec<f32>) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    let n = values.len();
    match n {
        0 => None,
        n if n % 2 == 1 => Some(values[n / 2]),
        n => Some((values[n / 2 - 1] + values[n / 2]) / 2.0),
    }
}

/// Takes pictures with `take` until the time is up.
fn watch(start: Instant, mut take: impl FnMut() -> anyhow::Result<RgbaImage>) -> anyhow::Result<Vec<Shot>> {
    let mut shots = Vec::new();
    let mut next = Duration::ZERO;
    let mut failed = None;
    while start.elapsed() < WHOLE {
        std::thread::sleep(next.saturating_sub(start.elapsed()));
        let at = start.elapsed();
        // (A browser that is changing pages may have none to give just then.)
        match take() {
            Ok(picture) => shots.push(Shot { at, picture }),
            Err(e) => failed = Some(e),
        }
        next = at + EVERY;
    }
    // Ones that stopped coming long before the end say nothing about when it was there.
    match (shots.last(), failed) {
        (Some(last), _) if last.at + LATE >= WHOLE => Ok(shots),
        (_, Some(e)) => Err(e),
        _ => Ok(shots),
    }
}

fn in_edge(opts: &Options, url: &str, folder: &Path) -> anyhow::Result<Vec<Shot>> {
    let edge = edge::Edge::start(&opts.edge, folder.to_path_buf())?;
    let mut tab = edge.tab()?;
    let start = Instant::now();
    tab.open(url)?;
    let shots = watch(start, || tab.picture());
    tab.close();
    shots
}

fn in_oxide(opts: &Options, url: &str, folder: &Path, log: &Path) -> anyhow::Result<Vec<Shot>> {
    let long = Duration::from_secs(30);
    let mut oxide = oxide::Oxide::start(&opts.oxide, folder.to_path_buf(), log)?;
    // From a blank page, as Edge: the new tab page is no first picture of the site.
    oxide.picture("open about:blank", long)?;
    std::thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    oxide.picture(&format!("open {url}"), long)?;
    watch(start, || oxide.page())
}

/// Saves the picture from which on the page was there, and the last one.
fn keep(shots: &[Shot], run: Run, name: &Path) -> anyhow::Result<()> {
    let there = shots.iter().find(|s| s.at.as_secs_f32() >= run.there);
    for (what, shot) in [("there", there), ("last", shots.last())] {
        if let Some(s) = shot {
            s.picture.save(name.with_file_name(format!("{}-{what}.png", name.file_name().unwrap_or_default().to_string_lossy())))?;
        }
    }
    Ok(())
}

/// Each site `runs` times in both, one after the other.
pub fn measure(opts: &Options, sites: &[(String, String)], runs: usize, scratch: &Path) -> anyhow::Result<()> {
    let mut table = String::from("site,browser,run,first_picture_s,there_s\n");
    for (name, url) in sites {
        let mut there = [Vec::new(), Vec::new()];
        for run in 1..=runs {
            for (i, browser) in ["edge", "oxide"].into_iter().enumerate() {
                if opts.only.as_deref().is_some_and(|o| o != browser) {
                    continue;
                }
                let folder = scratch.join(format!("{name}-{browser}-{run}"));
                let result = if i == 0 {
                    in_edge(opts, url, &folder)
                } else {
                    in_oxide(opts, url, &folder, &opts.out.join(format!("{name}-{run}.log")))
                };
                let _ = std::fs::remove_dir_all(&folder);
                let result = result.and_then(|shots| {
                    let run_of = judge(&shots).ok_or_else(|| anyhow::anyhow!("no picture"))?;
                    keep(&shots, run_of, &opts.out.join("parts").join(format!("{name}-{browser}-{run}")))?;
                    Ok(run_of)
                });
                match result {
                    Ok(r) => {
                        there[i].push(r.there);
                        let first = r.first.map_or_else(String::new, |f| format!("{f:.1}"));
                        table += &format!("{name},{browser},{run},{first},{:.1}\n", r.there);
                        println!("{name:<12} {browser:<6} run {run}: first {first} s, there {:.1} s", r.there);
                    }
                    Err(e) => println!("{name:<12} {browser:<6} run {run}: {e:#}"),
                }
                std::fs::write(opts.out.join("times.csv"), &table)?;
            }
        }
        let [edge, oxide] = there.map(median);
        let text = |v: Option<f32>| v.map_or_else(|| "-".into(), |v| format!("{v:.1}"));
        let more = edge.zip(oxide).map(|(e, o)| format!("{:+.1}", o - e));
        println!("{name:<12} median: Edge {} s, Oxide {} s, difference {} s", text(edge), text(oxide), more.as_deref().unwrap_or("-"));
    }
    println!("{}", opts.out.join("times.csv").display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// A 64 × 64 picture of which the first `filled` blocks (of 16) are black.
    fn shot(seconds: f32, filled: u32, flicker: u8) -> Shot {
        let mut picture = RgbaImage::from_pixel(64, 64, Rgba([255, 255, 255, 255]));
        for n in 0..filled {
            for y in 0..BLOCK {
                for x in 0..BLOCK {
                    picture.put_pixel(n % 4 * BLOCK + x, n / 4 * BLOCK + y, Rgba([0, 0, 0, 255]));
                }
            }
        }
        // The last block changes all the time, if asked to.
        picture.put_pixel(63, 63, Rgba([flicker, 0, 0, 255]));
        Shot { at: Duration::from_secs_f32(seconds), picture }
    }

    #[test]
    fn there_from_the_first_picture_as_at_the_end() {
        let shots = [shot(0.0, 0, 255), shot(1.0, 4, 255), shot(2.0, 12, 255), shot(3.0, 12, 255), shot(9.0, 12, 255)];
        let run = judge(&shots).unwrap();
        assert_eq!(run.there, 2.0);
        assert_eq!(run.first, Some(0.0));
    }

    #[test]
    fn what_keeps_changing_does_not_count() {
        let shots = [shot(0.0, 2, 10), shot(1.0, 8, 60), shot(5.0, 8, 110), shot(7.0, 8, 160), shot(9.0, 8, 210)];
        assert_eq!(judge(&shots).unwrap().there, 1.0);
    }

    #[test]
    fn going_back_to_an_earlier_state_is_not_there() {
        let shots = [shot(0.0, 12, 255), shot(1.0, 0, 255), shot(2.0, 12, 255), shot(8.0, 12, 255)];
        assert_eq!(judge(&shots).unwrap().there, 2.0);
    }

    #[test]
    fn a_blank_page_has_no_first_picture() {
        let mut s = shot(0.0, 0, 255);
        s.picture = RgbaImage::from_pixel(64, 64, Rgba([255, 255, 255, 255]));
        assert_eq!(judge(&[s]).unwrap().first, None);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![1.0, 2.0]), Some(1.5));
    }
}
