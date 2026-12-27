//! The checkout of web-platform-tests, and which tests are in it.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

const SUBSET: &str = include_str!("../subset.txt");
const REPOSITORY: &str = "https://github.com/web-platform-tests/wpt.git";

pub struct Suite {
    pub root: PathBuf,
    /// Paths of test pages (with `?variant`s), sorted.
    pub tests: Vec<String>,
}

/// What `subset.txt` says.
struct Subset<'a> {
    commit: &'a str,
    folders: Vec<&'a str>,
    support: Vec<&'a str>,
    skipped: Vec<&'a str>,
}

impl<'a> Subset<'a> {
    fn parse(text: &'a str) -> Self {
        let mut s = Self { commit: "", folders: Vec::new(), support: Vec::new(), skipped: Vec::new() };
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            if let Some(c) = line.strip_prefix("commit ") {
                s.commit = c.trim();
            } else if let Some(d) = line.strip_prefix("+ ") {
                s.support.push(d.trim());
            } else if let Some(t) = line.strip_prefix("- ") {
                s.skipped.push(t.split_whitespace().next().unwrap_or_default());
            } else {
                s.folders.push(line);
            }
        }
        s
    }
}

impl Suite {
    /// Opens a checkout, fetching the subset if none is given and it isn't there yet.
    pub fn open(dir: Option<&Path>) -> anyhow::Result<Self> {
        let subset = Subset::parse(SUBSET);
        let root = match dir {
            Some(d) => d.to_path_buf(),
            None => {
                let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wpt");
                fetch(&d, &subset)?;
                d
            }
        };
        let root = root.canonicalize()?;
        let mut tests = Vec::new();
        for folder in &subset.folders {
            find_tests(&root, folder, &mut tests)?;
        }
        tests.retain(|t| !subset.skipped.iter().any(|s| t.starts_with(s)));
        tests.sort();
        if tests.is_empty() {
            bail!("no tests in {}", root.display());
        }
        Ok(Self { root, tests })
    }
}

/// Fetches the folders of `subset` and nothing else: no history, and only the blobs
/// that get checked out.
fn fetch(dir: &Path, subset: &Subset) -> anyhow::Result<()> {
    let marker = dir.join(".oxide-subset");
    if std::fs::read_to_string(&marker).is_ok_and(|m| m == SUBSET) {
        return Ok(());
    }
    println!("fetching web-platform-tests {}", subset.commit);
    std::fs::create_dir_all(dir)?;
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let status = Command::new("git").arg("-C").arg(dir).args(args).status().context("git isn't installed")?;
        if !status.success() {
            bail!("git {} failed", args[0]);
        }
        Ok(())
    };
    git(&["init", "-q"])?;
    // Tests compare text files byte by byte.
    git(&["config", "core.autocrlf", "false"])?;
    git(&["config", "core.longpaths", "true"])?;
    git(&["fetch", "-q", "--depth", "1", "--filter=blob:none", REPOSITORY, subset.commit])?;
    // `checkout` gets the files' contents from the remote of this name.
    if git(&["remote", "get-url", "origin"]).is_err() {
        git(&["remote", "add", "origin", REPOSITORY])?;
    }
    git(&["config", "remote.origin.promisor", "true"])?;
    git(&["config", "remote.origin.partialclonefilter", "blob:none"])?;
    let mut patterns = vec!["/LICENSE.md".to_string()];
    patterns.extend(subset.folders.iter().chain(&subset.support).map(|f| format!("/{f}/")));
    let mut args = vec!["sparse-checkout", "set", "--no-cone"];
    args.extend(patterns.iter().map(String::as_str));
    git(&args)?;
    git(&["checkout", "-q", "--force", subset.commit])?;
    std::fs::write(marker, SUBSET)?;
    Ok(())
}

fn find_tests(root: &Path, folder: &str, out: &mut Vec<String>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(root.join(folder)).with_context(|| format!("no folder {folder}"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{folder}/{name}");
        if entry.file_type()?.is_dir() {
            // `tentative`: proposals. `crashtests`: no results to compare.
            if !["resources", "support", "tools", "reference", "crashtests", "tentative"].contains(&name.as_str()) {
                find_tests(root, &path, out)?;
            }
            continue;
        }
        // (The server's address counts as secure, but not all that wants `https` works with it.)
        let https = name.contains(".https.") && !folder.contains("cache-storage") && !folder.starts_with("IndexedDB");
        if name.contains(".tentative") || name.contains("-manual") || https || name.contains(".h2.") {
            continue;
        }
        let text = |p: &Path| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned();
        if name.ends_with(".html") || name.ends_with(".htm") {
            let html = text(&entry.path());
            if html.contains("testharness.js") && !html.contains("testdriver.js") {
                let variants = variants(&html);
                if variants.is_empty() {
                    out.push(path);
                } else {
                    out.extend(variants.iter().map(|v| format!("{path}{v}")));
                }
            }
        } else if let Some(base) = path.strip_suffix(".js").filter(|b| [".any", ".window", ".worker"].iter().any(|e| b.ends_with(e))) {
            let js = text(&entry.path());
            if js.contains("testdriver.js") {
                continue;
            }
            let meta = Meta::of(&js);
            let variants = if meta.variants.is_empty() { vec![""] } else { meta.variants };
            for page in pages(base, meta.global) {
                out.extend(variants.iter().map(|v| format!("{page}{v}")));
            }
        }
    }
    Ok(())
}

/// What the comments at the top of a script say about it.
#[derive(Default)]
pub struct Meta<'a> {
    pub scripts: Vec<&'a str>,
    pub variants: Vec<&'a str>,
    pub long: bool,
    pub title: Option<&'a str>,
    global: Option<&'a str>,
}

impl<'a> Meta<'a> {
    pub fn of(js: &'a str) -> Self {
        let mut m = Self::default();
        let lines = js.lines().map_while(|l| l.strip_prefix("//")).filter_map(|l| l.trim_start().strip_prefix("META:"));
        for (k, v) in lines.filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            match k.trim() {
                "script" => m.scripts.push(v),
                "variant" => m.variants.push(v),
                "timeout" => m.long = v == "long",
                "title" => m.title = Some(v),
                "global" => m.global = Some(v),
                _ => {}
            }
        }
        m
    }
}

/// The pages a script `x.any`, `x.window` or `x.worker` is run by.
fn pages(base: &str, global: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let any = base.ends_with(".any");
    let has = |names: &[&str]| global.is_none_or(|g| g.split(',').any(|g| names.contains(&g.trim())));
    if !any || has(&["window"]) {
        out.push(format!("{base}.html"));
    }
    if any && has(&["worker", "dedicatedworker"]) {
        out.push(format!("{base}.worker.html"));
    }
    out
}

/// The queries a page is tested with: `<meta name=variant content="?…">`.
fn variants(html: &str) -> Vec<String> {
    html.split("<meta ")
        .skip(1)
        .filter_map(|m| m.split_once('>').map(|(tag, _)| tag))
        .filter(|tag| tag.contains("name=\"variant\"") || tag.contains("name=variant"))
        .filter_map(|tag| {
            let v = tag.split_once("content=")?.1;
            let v = v.strip_prefix('"').and_then(|v| v.split('"').next()).unwrap_or_else(|| v.split_whitespace().next().unwrap_or(""));
            Some(v.replace("&amp;", "&"))
        })
        .filter(|v| v.is_empty() || v.starts_with('?'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_and_variants() {
        let s = Subset::parse("# x\ncommit abc\ndom/nodes\n+ fonts\n- dom/nodes/a.html  why\n");
        assert_eq!((s.commit, s.folders, s.support, s.skipped), ("abc", vec!["dom/nodes"], vec!["fonts"], vec!["dom/nodes/a.html"]));
        assert_eq!(Subset::parse(SUBSET).commit.len(), 40);
        let html = "<meta charset=utf-8><meta name=\"variant\" content=\"?a=1&amp;b\">\n<meta name=variant content=?c><meta name=timeout content=long>";
        assert_eq!(variants(html), ["?a=1&b", "?c"]);
        let m = Meta::of("// META: global=window,worker\n// META: variant=?1-9\n//META: script=/a.js\ntest();\n// META: variant=?no");
        assert_eq!((&m.variants[..], &m.scripts[..], m.long), (&["?1-9"][..], &["/a.js"][..], false));
        assert_eq!(pages("a.any", m.global), ["a.any.html", "a.any.worker.html"]);
        assert_eq!(pages("a.any", Some("dedicatedworker")), ["a.any.worker.html"]);
        assert!(pages("a.any", Some("serviceworker")).is_empty());
        assert_eq!((pages("a.window", None), pages("a.worker", None)), (vec!["a.window.html".into()], vec!["a.worker.html".into()]));
    }
}
