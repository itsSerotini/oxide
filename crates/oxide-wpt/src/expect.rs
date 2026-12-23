//! Results, and `expectations.txt`, which records them.
//!
//! A line per test page: how it ended, how many subtests it has, and the numbers of those
//! that don't pass (`dom/nodes/x.html OK 12 3,7-9`). `-v` prints their names.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::Context;

pub struct SubTest {
    pub name: String,
    pub passed: bool,
    pub message: String,
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect()
}

/// How a test page ended.
pub struct Outcome {
    /// `OK`; `ERROR` (outside of a subtest), `TIMEOUT`, `PRECONDITION`; `CRASH`.
    pub status: String,
    pub tests: Vec<SubTest>,
}

impl Outcome {
    /// Of a page that sent no results.
    pub fn lost(status: &str) -> Self {
        Self { status: status.into(), tests: Vec::new() }
    }

    /// What `report.js` sends.
    pub fn from_report(body: &[u8]) -> Self {
        let mut fields = url::form_urlencoded::parse(body);
        let status = match fields.next().as_ref().map(|(k, _)| &**k) {
            Some("0") => "OK",
            Some("2") => "TIMEOUT",
            Some("3") => "PRECONDITION",
            _ => "ERROR",
        };
        let tests = fields
            .map(|(k, v)| {
                let (name, message) = v.split_once('\0').unwrap_or((&v, ""));
                SubTest { name: name.to_string(), passed: k == "pass", message: one_line(message) }
            })
            .collect();
        Self { status: status.into(), tests }
    }

    pub fn passed(&self) -> usize {
        self.tests.iter().filter(|t| t.passed).count()
    }

    pub fn summary(&self) -> String {
        format!("{}, {} of {} pass", self.status, self.passed(), self.tests.len())
    }

    /// Counts as passing only what passes in `other` too.
    pub fn keep_common(&mut self, other: &Self) {
        if other.tests.len() < self.tests.len() {
            self.tests.truncate(other.tests.len());
            self.status.clone_from(&other.status);
        }
        for (a, b) in self.tests.iter_mut().zip(&other.tests) {
            a.passed &= b.passed;
        }
    }

    fn record(&self) -> Recorded {
        let failing = self.tests.iter().enumerate().filter(|(_, t)| !t.passed).map(|(i, _)| i).collect();
        Recorded { status: self.status.clone(), total: self.tests.len(), failing }
    }
}

/// A line of `expectations.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    status: String,
    total: usize,
    /// Subtests that don't pass, from 0.
    failing: BTreeSet<usize>,
}

impl Recorded {
    pub fn passes(&self) -> usize {
        self.total - self.failing.len()
    }

    pub fn is_worth_running(&self) -> bool {
        self.passes() > 0 && self.status != "TIMEOUT"
    }

    /// The subtests that passed and don't any more.
    pub fn lost(&self, now: &Outcome) -> Vec<usize> {
        (0..self.total).filter(|i| !self.failing.contains(i) && !now.tests.get(*i).is_some_and(|t| t.passed)).collect()
    }

    fn parse(line: &str) -> Option<(String, Self)> {
        // Variants may have spaces.
        let mut parts = line.rsplitn(4, ' ');
        let (failing, total, status, path) = (parts.next()?, parts.next()?.parse().ok()?, parts.next()?, parts.next()?);
        let mut set = BTreeSet::new();
        for r in failing.split(',').filter(|r| *r != "-") {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
            if a == 0 || b > total {
                return None;
            }
            set.extend(a - 1..b);
        }
        Some((path.to_string(), Self { status: status.to_string(), total, failing: set }))
    }
}

impl std::fmt::Display for Recorded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} ", self.status, self.total)?;
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for &i in &self.failing {
            match ranges.last_mut() {
                Some((_, b)) if *b == i => *b = i + 1,
                _ => ranges.push((i + 1, i + 1)),
            }
        }
        if ranges.is_empty() {
            return f.write_str("-");
        }
        let text: Vec<String> = ranges.iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect();
        f.write_str(&text.join(","))
    }
}

pub fn path() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("expectations.txt")
}

pub fn load() -> anyhow::Result<BTreeMap<String, Recorded>> {
    let text = std::fs::read_to_string(path()).unwrap_or_default();
    let lines = text.lines().filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines.map(|l| Recorded::parse(l).with_context(|| format!("expectations.txt: bad line `{l}`"))).collect()
}

/// Writes `results` over what was recorded for the same tests; `whole`: nothing else is.
pub fn save(mut recorded: BTreeMap<String, Recorded>, results: &BTreeMap<String, Outcome>, whole: bool) -> anyhow::Result<()> {
    if whole {
        recorded.clear();
    }
    recorded.extend(results.iter().map(|(p, r)| (p.clone(), r.record())));
    let mut text = String::from("# test page, how it ends, subtests, those that don't pass. Written by `oxide-wpt --update`.\n");
    for (p, r) in &recorded {
        text += &format!("{p} {r}\n");
    }
    std::fs::write(path(), text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(passes: &[bool]) -> Outcome {
        let tests = passes.iter().map(|&passed| SubTest { name: String::new(), passed, message: String::new() }).collect();
        Outcome { status: "OK".into(), tests }
    }

    #[test]
    fn lines_round_trip() {
        for line in ["a/b.html OK 3 -", "a/b.html?x=1 y TIMEOUT 12 1,3-5,12", "c.html CRASH 0 -"] {
            let (path, r) = Recorded::parse(line).unwrap();
            assert_eq!(format!("{path} {r}"), line);
        }
        assert!(Recorded::parse("a OK 3 4").is_none() && Recorded::parse("a OK x -").is_none());
        load().unwrap();
    }

    #[test]
    fn only_what_passed_can_be_lost() {
        let r = outcome(&[true, false, true]).record();
        assert_eq!(r.lost(&outcome(&[true, true, true])), [0; 0]);
        assert_eq!(r.lost(&outcome(&[true, false, false])), [2]);
        assert_eq!(r.lost(&Outcome::lost("CRASH")), [0, 2]);
        let mut twice = outcome(&[true, true]);
        twice.keep_common(&outcome(&[true, false]));
        assert_eq!(twice.passed(), 1);
    }

    #[test]
    fn reports() {
        let r = Outcome::from_report(b"0=&pass=a%00&fail=b%00expected+1%0Amore");
        assert_eq!((r.summary().as_str(), r.tests[1].message.as_str()), ("OK, 1 of 2 pass", "expected 1 more"));
    }
}
