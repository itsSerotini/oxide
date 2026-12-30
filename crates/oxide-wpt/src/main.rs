//! Runs a subset of web-platform-tests in Oxide, without a window, and compares with what
//! is recorded in `expectations.txt`.
//!
//! ```text
//! cargo run --release -p oxide-wpt                    run all, fail on regressions
//! cargo run --release -p oxide-wpt -- --update        run all, record the results
//! cargo run --release -p oxide-wpt -- dom/nodes -v    run some, print what fails
//! ```
//!
//! The tests aren't in this repository: `subset.txt` names a commit of theirs and the
//! folders to run, which git fetches into `target/wpt` the first time. Only `testharness.js`
//! tests run (they report results themselves; comparing pictures would need a GPU).
//!
//! Tests that need simulated input (`testdriver.js`) are left out.
//!
//! Each test is a page in a tab of its own, with a sandboxed renderer process, as in the app.

mod browser;
mod expect;
mod server;
mod suite;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use expect::Outcome;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "usage: oxide-wpt [--update] [-v|--verbose] [--jobs N] [--dir WPT_CHECKOUT] [FILTER]...

  --update   record the results in expectations.txt (each test runs twice: only what
             passes both times is expected to pass)
  -v         print the tests that fail, and why
  --jobs     tests to run at the same time (default: half the processors)
  --dir      use this checkout instead of fetching one
  FILTER     only tests whose path contains one of these";

/// Test pages that take this long are named.
const SLOW: Duration = Duration::from_secs(5);

struct Options {
    update: bool,
    verbose: bool,
    jobs: usize,
    dir: Option<PathBuf>,
    filters: Vec<String>,
}

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--renderer") {
        oxide_js::measure::unlimited();
        std::process::exit(oxide_core::renderer::main());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("off")),
        )
        .with_writer(std::io::stderr)
        .init();
    // Tests that play media do so silently.
    oxide_core::media::AUDIO_OUTPUT.store(false, Ordering::Relaxed);

    let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
    let mut opts = Options { update: false, verbose: false, jobs: (cpus / 2).max(2), dir: None, filters: Vec::new() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--update" => opts.update = true,
            "-v" | "--verbose" => opts.verbose = true,
            "--jobs" => opts.jobs = args.next().and_then(|n| n.parse().ok()).filter(|n| *n > 0).unwrap_or(opts.jobs),
            "--dir" => opts.dir = args.next().map(PathBuf::from),
            f if !f.starts_with('-') => opts.filters.push(f.to_string()),
            _ => anyhow::bail!(USAGE),
        }
    }

    let start = Instant::now();
    let suite = suite::Suite::open(opts.dir.as_deref())?;
    let tests: Vec<String> =
        suite.tests.iter().filter(|t| opts.filters.is_empty() || opts.filters.iter().any(|f| t.contains(f.as_str()))).cloned().collect();
    let recorded = expect::load()?;
    // Pages where nothing passed have nothing to lose, and those that wait for a timeout
    // took half the time for few subtests.
    let compare = !opts.update && !opts.verbose && opts.filters.is_empty();
    let hopeless = |t: &String| compare && recorded.get(t).is_some_and(|e| !e.is_worth_running());
    let (skipped, tests): (Vec<String>, Vec<String>) = tests.into_iter().partition(hopeless);
    println!("{} test pages, {} at a time ({} left out: they passed nothing or timed out)", tests.len(), opts.jobs, skipped.len());
    let mut results = run_all(&suite, &tests, opts.jobs);

    if opts.verbose {
        for (path, r) in &results {
            println!("{path}: {}", r.summary());
            for t in r.tests.iter().filter(|t| !t.passed) {
                println!("    {}: {}", t.name, t.message);
            }
        }
    }
    let passed: usize = results.values().map(Outcome::passed).sum();
    let total: usize = results.values().map(|r| r.tests.len()).sum();
    println!("{passed} of {total} subtests pass, in {} test pages ({:.0?})", results.len(), start.elapsed());

    if opts.update {
        println!("running them again, to leave out what passes only sometimes");
        for (path, second) in run_all(&suite, &tests, opts.jobs) {
            if let Some(first) = results.get_mut(&path) {
                first.keep_common(&second);
            }
        }
        let whole = opts.filters.is_empty();
        expect::save(recorded, &results, whole)?;
        println!("recorded in {}", expect::path().display());
        return Ok(());
    }

    let worse = |results: &BTreeMap<String, Outcome>| -> Vec<String> {
        results.iter().filter(|(p, r)| recorded.get(*p).is_some_and(|e| !e.lost(r).is_empty())).map(|(p, _)| p.clone()).collect()
    };
    // A busy machine may be to blame: what got worse has to do so three times, the last
    // two alone.
    let mut bad = worse(&results);
    for _ in 0..2 {
        if !bad.is_empty() {
            println!("{} test pages got worse; trying them again", bad.len());
            results = run_all(&suite, &bad, 2);
            bad = worse(&results);
        }
    }
    let gone: Vec<&String> = recorded.keys().filter(|p| opts.filters.is_empty() && !suite.tests.contains(*p)).collect();
    for p in &gone {
        println!("GONE {p}: recorded, but not in the subset");
    }
    for p in &bad {
        let (e, r) = (&recorded[p], &results[p]);
        println!("WORSE {p}: {} (recorded: {} pass)", r.summary(), e.passes());
        for i in e.lost(r) {
            match r.tests.get(i) {
                Some(t) => println!("    {}: {}", t.name, t.message),
                None => println!("    subtest {} no longer runs", i + 1),
            }
        }
    }
    if !bad.is_empty() || !gone.is_empty() {
        anyhow::bail!("{} test pages stopped passing what they did", bad.len() + gone.len());
    }
    println!("nothing that passed stopped passing");
    Ok(())
}

/// Runs tests on `jobs` threads, each with a browser and a web server of its own.
fn run_all(suite: &suite::Suite, tests: &[String], jobs: usize) -> BTreeMap<String, Outcome> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::new());
    std::thread::scope(|s| {
        for _ in 0..jobs.min(tests.len()) {
            s.spawn(|| {
                let mut browser = browser::Browser::new(suite.root.clone());
                while let Some(path) = tests.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let start = Instant::now();
                    let outcome = browser.run(path);
                    if start.elapsed() > SLOW {
                        println!("slow: {path} {} after {:.0?}", outcome.summary(), start.elapsed());
                    }
                    results.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), outcome);
                }
            });
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner())
}
