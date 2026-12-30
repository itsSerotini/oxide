//! What the user has set. Every setting has a type, a default and a check ([`Def`]); a
//! value that isn't its default is kept in the profile's `settings` table as text, and one
//! for a site in `site_settings`.
//!
//! - **Values are checked wherever they come from**: the settings page, a file, or a
//!   profile that another build or a fault wrote. What doesn't pass is as if it weren't
//!   there, so the default counts.
//! - **[`Settings`] is what counts now.** Parts of the browser that need a value read it
//!   there each frame; `app.rs` tells the others (network, pages, downloads) when
//!   [`Settings::revision`] is new.
//! - **Pages can't reach any of this**: `oxide://settings` is drawn by the window itself, and
//!   no page can open an `oxide:` address (`oxide_core::Browser`).

pub mod defs;
pub mod engines;
pub mod file;
pub mod keys;
pub mod look;
mod news;

use std::collections::{BTreeMap, HashMap};

pub use defs::{Section, all, find};

/// What a setting can be.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Bool,
    /// One of these: the value, and what it is called.
    Choice(&'static [(&'static str, &'static str)]),
    Number {
        min: f32,
        max: f32,
        step: f32,
        unit: &'static str,
    },
    /// `#RRGGBB` or `#RRGGBBAA`. `auto`: may be empty, and is worked out then.
    Color {
        auto: bool,
    },
    /// The name of a font family, or empty.
    Font,
    Text {
        hint: &'static str,
        check: fn(&str) -> bool,
    },
    /// One entry a line. Those that don't pass the check aren't kept.
    Lines {
        hint: &'static str,
        check: fn(&str) -> bool,
    },
    /// The full path of a folder, or empty.
    Folder,
    /// Keyboard shortcuts ([`keys::Chord`]), separated by spaces.
    Keys,
    /// Some of these words, in the user's order, separated by spaces.
    Items(fn() -> &'static [&'static str]),
    /// For something with a place of its own on the page.
    Own(fn(&str) -> bool),
}

/// How new versions come. Before 0.3.0 it was [`NO_UPDATES`]: off (`0`) or not there. That one is
/// kept in step in the profile, so that a version before finds it if it comes back.
const UPDATES: &str = "updates.how";
const NO_UPDATES: &str = "updates.auto";

/// The most one value may be, in bytes.
pub const MAX_VALUE: usize = 256 << 10;
/// The most entries a list may have.
const MAX_LINES: usize = 20_000;

impl Kind {
    /// The value as it is kept, or `None` if it can't be one.
    pub fn clean(&self, value: &str) -> Option<String> {
        if value.len() > MAX_VALUE || value.contains('\0') {
            return None;
        }
        let v = value.trim();
        let one_line = |max: usize| v.len() <= max && !v.chars().any(char::is_control);
        match self {
            Kind::Bool => match v {
                "1" | "true" => Some("1".into()),
                "0" | "false" => Some("0".into()),
                _ => None,
            },
            Kind::Choice(of) => of.iter().any(|(k, _)| *k == v).then(|| v.to_string()),
            Kind::Number { min, max, .. } => {
                let n: f32 = v.parse().ok()?;
                (n.is_finite() && (*min..=*max).contains(&n)).then(|| number(n))
            }
            Kind::Color { auto } if v.is_empty() => auto.then(String::new),
            Kind::Color { .. } => look::parse_color(v).map(look::color_text),
            Kind::Font => one_line(200).then(|| v.to_string()),
            Kind::Text { check, .. } => (one_line(8192) && check(v)).then(|| v.to_string()),
            Kind::Lines { check, .. } => {
                let mut seen = std::collections::HashSet::new();
                let good = |l: &&str| !l.is_empty() && !l.chars().any(char::is_control) && check(l) && seen.insert(l.to_string());
                Some(v.lines().map(str::trim).filter(good).take(MAX_LINES).collect::<Vec<_>>().join("\n"))
            }
            Kind::Folder => (one_line(1024) && (v.is_empty() || std::path::Path::new(v).is_absolute())).then(|| v.to_string()),
            Kind::Keys => keys::clean(v),
            Kind::Items(of) => {
                let known = of();
                let mut out: Vec<&str> = Vec::new();
                for w in v.split_whitespace() {
                    // (A newer build may know more: the rest still counts.)
                    if known.contains(&w) && !out.contains(&w) {
                        out.push(w);
                    }
                }
                Some(out.join(" "))
            }
            Kind::Own(check) => check(v).then(|| v.to_string()),
        }
    }

    /// The first line of a list that wouldn't be kept.
    pub fn bad_line<'a>(&self, value: &'a str) -> Option<&'a str> {
        let Kind::Lines { check, .. } = self else { return None };
        value.lines().map(str::trim).find(|l| !l.is_empty() && !check(l))
    }
}

/// A number without needless digits.
pub fn number(n: f32) -> String {
    let n = (f64::from(n) * 100.0).round() / 100.0;
    format!("{n}")
}

/// One setting.
#[derive(Debug, Clone)]
pub struct Def {
    pub key: String,
    pub section: Section,
    /// The heading it is under in its section.
    pub group: &'static str,
    pub title: String,
    pub detail: &'static str,
    /// More words to find it by.
    pub words: &'static str,
    pub kind: Kind,
    pub default: String,
    /// What changing it gives up, for each value that does.
    pub warn: fn(&str) -> Option<&'static str>,
}

impl Def {
    /// How well a search for `words` (lower case) finds it; `None`: it doesn't.
    pub fn found_by(&self, words: &[String]) -> Option<u32> {
        let title = self.title.to_lowercase();
        let rest = format!("{} {} {} {} {}", self.section.title(), self.group, self.detail, self.words, self.key).to_lowercase();
        let choices = match self.kind {
            Kind::Choice(of) => of.iter().map(|(_, l)| l.to_lowercase()).collect::<Vec<_>>().join(" "),
            _ => String::new(),
        };
        let mut score = 0;
        for w in words {
            score += match (title.find(w.as_str()), rest.contains(w.as_str()) || choices.contains(w.as_str())) {
                (Some(0), _) => 4,
                (Some(_), _) => 3,
                (None, true) => 1,
                (None, false) => return None,
            };
        }
        Some(score)
    }
}

/// A change to be written to the profile (`None`: back to the default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    All { key: String, value: Option<String> },
    Site { site: String, key: String, value: Option<String> },
}

#[derive(Debug, Default, Clone)]
pub struct Settings {
    /// Checked values that aren't the default.
    values: HashMap<String, String>,
    sites: BTreeMap<(String, String), String>,
    changes: Vec<Change>,
    revision: u64,
}

impl Settings {
    /// From the rows of a profile.
    pub fn of(values: impl IntoIterator<Item = (String, String)>, sites: impl IntoIterator<Item = (String, String, String)>) -> Self {
        let mut me = Self::default();
        me.replace(values, sites);
        me
    }

    /// Takes over what the profile says now. Changes that aren't written yet stay. Returns
    /// whether anything is different.
    pub fn replace(
        &mut self,
        values: impl IntoIterator<Item = (String, String)>,
        sites: impl IntoIterator<Item = (String, String, String)>,
    ) -> bool {
        let mut new = Settings::default();
        let mut never = false;
        for (key, value) in values {
            never |= (key.as_str(), value.as_str()) == (NO_UPDATES, "0");
            let Some(def) = find(&key) else { continue };
            match def.kind.clean(&value) {
                Some(v) if v != def.default => drop(new.values.insert(key, v)),
                Some(_) => {}
                None => tracing::warn!(key, "a damaged setting: the default counts"),
            }
        }
        if never {
            new.values.entry(UPDATES.into()).or_insert_with(|| "never".into());
        }
        for (site, key, value) in sites {
            if let (true, Some(v)) = (names_site(&site), defs::site_kind(&key).and_then(|k| k.clean(&value))) {
                new.sites.insert((site, key), v);
            }
        }
        for c in self.changes.iter().filter(|c| !matches!(c, Change::All { key, .. } if key == NO_UPDATES)) {
            new.put(c.clone());
        }
        let differs = new.values != self.values || new.sites != self.sites;
        if differs {
            (self.values, self.sites) = (new.values, new.sites);
            self.revision += 1;
        }
        differs
    }

    /// New with every change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The changes to write since the last call.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// These couldn't be stored: they still have to be.
    pub fn keep_changes(&mut self, mut unsaved: Vec<Change>) {
        unsaved.append(&mut self.changes);
        self.changes = unsaved;
    }

    fn put(&mut self, change: Change) {
        match change {
            Change::All { key, value: Some(v) } => drop(self.values.insert(key, v)),
            Change::All { key, value: None } => drop(self.values.remove(&key)),
            Change::Site { site, key, value: Some(v) } => drop(self.sites.insert((site, key), v)),
            Change::Site { site, key, value: None } => drop(self.sites.remove(&(site, key))),
        }
    }

    fn change(&mut self, change: Change) {
        self.put(change.clone());
        if let Change::All { key, value } = &change
            && key == UPDATES
        {
            let off = value.as_deref() == Some("never");
            self.changes.push(Change::All { key: NO_UPDATES.into(), value: off.then(|| "0".into()) });
        }
        self.changes.push(change);
        self.revision += 1;
    }

    pub fn get(&self, key: &str) -> &str {
        match self.values.get(key) {
            Some(v) => v,
            None => {
                let def = find(key);
                debug_assert!(def.is_some(), "there is no setting {key}");
                def.map_or("", |d| &d.default)
            }
        }
    }

    pub fn bool(&self, key: &str) -> bool {
        self.get(key) == "1"
    }

    pub fn number(&self, key: &str) -> f32 {
        self.get(key).parse().unwrap_or(0.0)
    }

    pub fn lines(&self, key: &str) -> impl Iterator<Item = &str> {
        self.get(key).lines()
    }

    /// Whether `key` is as Oxide comes.
    pub fn is_default(&self, key: &str) -> bool {
        !self.values.contains_key(key)
    }

    /// Sets `key`. False if that can't be its value.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let Some(def) = find(key) else { return false };
        let Some(v) = def.kind.clean(value) else { return false };
        if v != self.get(key) {
            self.change(Change::All { key: key.into(), value: (v != def.default).then_some(v) });
        }
        true
    }

    pub fn reset(&mut self, key: &str) {
        if !self.is_default(key) {
            self.change(Change::All { key: key.into(), value: None });
        }
    }

    /// Everything as Oxide comes, sites too.
    pub fn reset_all(&mut self) {
        for key in self.values.keys().cloned().collect::<Vec<_>>() {
            self.reset(&key);
        }
        for (site, key) in self.sites.keys().cloned().collect::<Vec<_>>() {
            self.change(Change::Site { site, key, value: None });
        }
    }

    /// The settings that aren't the default, by key.
    pub fn changed(&self) -> BTreeMap<&str, &str> {
        self.values.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    // ---- sites --------------------------------------------------------------------------

    /// What was set for a site alone.
    pub fn of_site(&self, site: &str, key: &str) -> Option<&str> {
        self.sites.get(&(site.to_string(), key.to_string())).map(String::as_str)
    }

    /// What counts for a site: its own, or else what counts for all.
    pub fn for_site(&self, site: &str, key: &str) -> &str {
        self.of_site(site, key).unwrap_or_else(|| self.get(defs::for_all(key)))
    }

    /// Sets it for a site (`None`: as for all others). False if that can't be.
    pub fn set_site(&mut self, site: &str, key: &str, value: Option<&str>) -> bool {
        let Some(kind) = defs::site_kind(key).filter(|_| names_site(site)) else { return false };
        let value = match value {
            None => None,
            Some(v) => match kind.clean(v) {
                Some(v) => Some(v),
                None => return false,
            },
        };
        if self.of_site(site, key) != value.as_deref() {
            self.change(Change::Site { site: site.into(), key: key.into(), value });
        }
        true
    }

    /// Every site with something of its own: site, setting and value.
    pub fn sites(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.sites.iter().map(|((s, k), v)| (s.as_str(), k.as_str(), v.as_str()))
    }

    /// The sites whose `key` is `value`.
    pub fn sites_with<'a>(&'a self, key: &'a str, value: &'a str) -> impl Iterator<Item = &'a str> {
        self.sites().filter(move |(_, k, v)| *k == key && *v == value).map(|(s, ..)| s)
    }
}

/// Whether this can be the name of a site (`oxide_net::cookies::site_of`).
pub fn is_site(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._:[]".contains(&b))
}

/// Whether this is a site as pages have it, which `www.example.com` or one with a port isn't.
fn names_site(s: &str) -> bool {
    site_named(s).as_deref() == Some(s)
}

/// The site of what a user types: an address or a host.
pub fn site_named(s: &str) -> Option<String> {
    let s = s.trim();
    let url = if s.contains("://") { s.to_string() } else { format!("https://{s}/") };
    let url = oxide_net::Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())?;
    Some(oxide_net::cookies::site_of(&url)).filter(|s| is_site(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> std::iter::Empty<(String, String, String)> {
        std::iter::empty()
    }

    #[test]
    fn every_default_passes_its_own_check() {
        let mut keys = std::collections::HashSet::new();
        for d in all() {
            assert_eq!(d.kind.clean(&d.default).as_deref(), Some(d.default.as_str()), "{}", d.key);
            assert!(keys.insert(&d.key), "{} is there twice", d.key);
            assert!(!d.title.is_empty());
        }
    }

    #[test]
    fn a_damaged_value_counts_as_the_default() {
        let rows = [("page.zoom", "huge"), ("page.zoom", "-3"), ("look.mode", "purple"), ("look.corners", "50"), ("from.tomorrow", "1")];
        let s = Settings::of(rows.map(|(k, v)| (k.to_string(), v.to_string())), none());
        assert_eq!((s.number("page.zoom"), s.get("look.mode"), s.number("look.corners")), (100.0, "system", 50.0));
    }

    #[test]
    fn who_wanted_no_updates_gets_none() {
        let rows = |r: &[(&str, &str)]| r.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        let how = |r: &[(&str, &str)]| Settings::of(rows(r), none()).get("updates.how").to_string();
        assert_eq!((how(&[]), how(&[(NO_UPDATES, "0")])), ("auto".into(), "never".into()));
        assert_eq!(how(&[(NO_UPDATES, "0"), ("updates.how", "ask")]), "ask");
        // Turned on again it stays so, also for a version before.
        let mut s = Settings::of(rows(&[(NO_UPDATES, "0")]), none());
        s.set("updates.how", "auto");
        s.replace(rows(&[(NO_UPDATES, "0")]), none());
        assert_eq!(s.get("updates.how"), "auto", "it isn't written yet");
        let of = |k: &str, v: Option<&str>| Change::All { key: k.into(), value: v.map(Into::into) };
        assert_eq!(s.take_changes(), [of(NO_UPDATES, None), of("updates.how", None)]);
        s.set("updates.how", "never");
        assert_eq!(s.take_changes(), [of(NO_UPDATES, Some("0")), of("updates.how", Some("never"))]);
        assert_eq!(s.changed().len(), 1);
    }

    #[test]
    fn a_default_isnt_kept() {
        let mut s = Settings::default();
        assert!(s.set("page.zoom", "120") && s.set("page.zoom", "100.0"));
        assert_eq!(
            s.take_changes(),
            [Change::All { key: "page.zoom".into(), value: Some("120".into()) }, Change::All { key: "page.zoom".into(), value: None }]
        );
        let r = s.revision();
        assert!(s.set("page.zoom", "100") && !s.set("page.zoom", "9999") && !s.set("no.such", "1"));
        assert_eq!((s.revision(), s.take_changes().len()), (r, 0), "nothing changed");
    }

    #[test]
    fn what_isnt_written_yet_survives_news_from_the_profile() {
        let mut s = Settings::default();
        s.set("page.zoom", "120");
        assert!(s.replace([("look.corners".to_string(), "0".to_string())], none()));
        assert_eq!((s.number("page.zoom"), s.number("look.corners")), (120.0, 0.0));
        s.take_changes();
        assert!(s.replace([], none()) && !s.replace([], none()));
        assert!(s.is_default("page.zoom") && s.is_default("look.corners"));
    }

    #[test]
    fn a_site_can_differ() {
        let mut s = Settings::default();
        assert_eq!(s.for_site("a.test", "zoom"), "100");
        assert!(
            s.set_site("a.test", "zoom", Some("150"))
                && !s.set_site("A B", "zoom", Some("150"))
                && !s.set_site("a.test", "zoom", Some("x"))
        );
        s.set("page.zoom", "80");
        assert_eq!((s.for_site("a.test", "zoom"), s.for_site("b.test", "zoom")), ("150", "80"));
        s.set_site("a.test", "zoom", None);
        assert_eq!(s.for_site("a.test", "zoom"), "80");
        assert_eq!(site_named("https://www.a.co.uk/x").as_deref(), Some("a.co.uk"));
        assert_eq!(site_named("Shop.Example.com").as_deref(), Some("example.com"));
        assert!(site_named("two words").is_none() && site_named("oxide://settings").is_none());
    }

    #[test]
    fn lists_keep_what_is_good() {
        let k = find("blocker.own-lists").unwrap().kind;
        let v = "https://a.test/l.txt\n\n http://b.test/x \nhttps://a.test/l.txt\nnonsense";
        assert_eq!(k.clean(v).as_deref(), Some("https://a.test/l.txt"));
        assert_eq!(k.bad_line(v), Some("http://b.test/x"));
        assert!(k.clean(&"x".repeat(MAX_VALUE + 1)).is_none());
    }

    #[test]
    fn a_search_finds_by_any_of_its_words() {
        let find = |q: &str| {
            let words: Vec<String> = q.split(' ').map(str::to_string).collect();
            all().iter().filter(|d| d.found_by(&words).is_some()).map(|d| d.key.as_str()).collect::<Vec<_>>()
        };
        assert!(find("zoom").contains(&"page.zoom"));
        assert!(find("dark mode").contains(&"look.mode"));
        assert!(find("adblock").contains(&"blocker.on"));
        assert!(find("xyzzy").is_empty());
    }
}
