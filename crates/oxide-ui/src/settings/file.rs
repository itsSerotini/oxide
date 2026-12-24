//! Settings and themes as files. What a file says is as trustworthy as a page: its size,
//! its shape and every value are checked, and the user hears what it would turn off before
//! any of it counts.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::look::Look;
use super::{Settings, defs, find, site_named};

/// The most a file may be.
pub const MAX_FILE: usize = 4 << 20;
const VERSION: u64 = 1;
/// The most sites a file may have something for.
const MAX_SITES: usize = 10_000;

/// Every setting that isn't the default, and those of sites.
pub fn export(s: &Settings) -> String {
    let values: Map<String, Value> = s.changed().into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    let mut sites: BTreeMap<&str, Map<String, Value>> = BTreeMap::new();
    for (site, key, value) in s.sites() {
        sites.entry(site).or_default().insert(key.into(), value.into());
    }
    pretty(&json!({ "oxide": "settings", "version": VERSION, "values": values, "sites": sites }))
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// What a file would do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Import {
    pub values: Vec<(String, String)>,
    pub sites: Vec<(String, String, String)>,
    /// How many entries were left out: unknown, or no possible values.
    pub ignored: usize,
    /// What it gives up that counts now.
    pub warnings: Vec<&'static str>,
}

fn parse(text: &str, what: &str) -> Result<Value, String> {
    if text.len() > MAX_FILE {
        return Err("The file is too large.".into());
    }
    // (`serde_json` itself refuses what is nested deeply.)
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| "This isn't a file from Oxide.".to_string())?;
    let is = v.get("oxide").and_then(Value::as_str).unwrap_or_default();
    if is != what {
        return Err(match is {
            "theme" => "This file is a theme. It can be opened under Appearance.".into(),
            "settings" => "This file has all settings. It can be opened under Export and reset.".into(),
            _ => "This isn't a file from Oxide.".into(),
        });
    }
    if v.get("version").and_then(Value::as_u64).is_none_or(|n| n > VERSION) {
        return Err("This file is from a newer Oxide.".into());
    }
    Ok(v)
}

/// Reads a file of [`export`]. Nothing counts until [`Import::apply`].
pub fn read(text: &str, now: &Settings) -> Result<Import, String> {
    let v = parse(text, "settings")?;
    let mut out = Import::default();
    for (key, value) in v.get("values").and_then(Value::as_object).into_iter().flatten() {
        match find(key).and_then(|d| Some((d, d.kind.clean(value.as_str()?)?))) {
            Some((d, v)) => {
                if v != now.get(key)
                    && let Some(w) = (d.warn)(&v)
                {
                    out.warnings.push(w);
                }
                out.values.push((key.clone(), v));
            }
            None => out.ignored += 1,
        }
    }
    let sites = v.get("sites").and_then(Value::as_object).into_iter().flatten();
    for (site, of) in sites.take(MAX_SITES) {
        let named = site_named(site);
        let site = named.as_ref().unwrap_or(site);
        for (key, value) in of.as_object().into_iter().flatten() {
            let good = value.as_str().and_then(|v| defs::site_kind(key)?.clean(v)).filter(|_| named.is_some());
            match good {
                Some(v) => {
                    let all = find(defs::for_all(key)).expect("a setting for sites has one for all");
                    if let Some(w) = (all.warn)(&v).filter(|w| now.for_site(site, key) != v && !out.warnings.contains(w)) {
                        out.warnings.push(w);
                    }
                    out.sites.push((site.clone(), key.clone(), v));
                }
                None => out.ignored += 1,
            }
        }
    }
    if out.values.is_empty() && out.sites.is_empty() && out.ignored > 0 {
        return Err("Nothing in this file is a setting that Oxide has.".into());
    }
    Ok(out)
}

impl Import {
    /// Makes the settings those of the file: what it doesn't name is as Oxide comes.
    pub fn apply(&self, s: &mut Settings) {
        let named: BTreeMap<&str, &str> = self.values.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        for d in defs::all() {
            match named.get(d.key.as_str()) {
                Some(v) => drop(s.set(&d.key, v)),
                None => s.reset(&d.key),
            }
        }
        let old: Vec<(String, String)> = s.sites().map(|(site, key, _)| (site.to_string(), key.to_string())).collect();
        for (site, key) in old {
            if !self.sites.iter().any(|(s, k, _)| (s, k) == (&site, &key)) {
                s.set_site(&site, &key, None);
            }
        }
        for (site, key, value) in &self.sites {
            s.set_site(site, key, Some(value));
        }
    }
}

// ---- themes ------------------------------------------------------------------------------

pub fn theme_value(t: &Look) -> Value {
    json!({ "oxide": "theme", "version": VERSION, "name": t.name, "values": t.values })
}

pub fn export_theme(t: &Look) -> String {
    pretty(&theme_value(t))
}

/// Reads a theme, and how many of its entries were left out.
pub fn theme_of(v: &Value) -> Option<(Look, usize)> {
    let name: String = v.get("name")?.as_str()?.chars().filter(|c| !c.is_control()).take(60).collect();
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let (mut values, mut ignored) = (BTreeMap::new(), 0);
    for (key, value) in v.get("values")?.as_object()? {
        let def = find(key).filter(|d| super::look::is_part(&d.key));
        match def.and_then(|d| Some((d, d.kind.clean(value.as_str()?)?))) {
            Some((d, v)) if v != d.default => drop(values.insert(key.clone(), v)),
            Some(_) => {}
            None => ignored += 1,
        }
    }
    Some((Look { name: name.into(), values }, ignored))
}

pub fn read_theme(text: &str) -> Result<(Look, usize), String> {
    theme_of(&parse(text, "theme")?).ok_or_else(|| "This theme is damaged.".into())
}

#[cfg(test)]
mod tests {
    use super::super::look;
    use super::*;

    #[test]
    fn what_is_exported_comes_back() {
        let mut s = Settings::default();
        s.set("look.accent", "#00AA88");
        s.set("blocker.rules", "||ads.test^\n@@||good.test^");
        s.set("keys.new-tab", "");
        s.set_site("a.test", "zoom", Some("150"));
        let mut mine = look::current(&s, "“Mine”");
        mine.values.insert("look.corners".into(), "0".into());
        look::save(&mut s, mine);
        let file = export(&s);

        let mut other = Settings::default();
        other.set("page.zoom", "300");
        other.set_site("b.test", "cookies", Some("none"));
        let import = read(&file, &other).unwrap();
        assert_eq!((import.ignored, import.warnings.len()), (0, 0));
        import.apply(&mut other);
        assert_eq!(export(&other), file, "and nothing else stays");
        assert_eq!(look::saved(&other).len(), 1);
    }

    #[test]
    fn a_hostile_file_does_nothing_but_what_can_be_set() {
        let now = Settings::default();
        for bad in [
            String::new(),
            "{".into(),
            "[]".into(),
            "null".into(),
            "{\"oxide\":\"settings\"}".into(),
            "{\"oxide\":\"settings\",\"version\":99}".into(),
            "{\"oxide\":\"settings\",\"version\":-1}".into(),
            "{\"oxide\":\"theme\",\"version\":1,\"name\":\"x\",\"values\":{}}".into(),
            "[".repeat(100_000),
            format!("{{\"oxide\":\"settings\",\"version\":1,\"x\":\"{}\"}}", "x".repeat(MAX_FILE)),
        ] {
            assert!(read(&bad, &now).is_err());
        }
        let file = r#"{"oxide":"settings","version":1,"values":{
            "page.zoom":"1e30", "look.accent":"url(http://x)", "downloads.folder":"..\\..\\Windows", "look.corners":50,
            "downloads.ask":"1", "sandbox.off":"1", "start.pages":"javascript:alert(1)\nfile:///c:/\nhttps://ok.test/",
            "blocker.own-lists":"http://plain.test/list", "page.languages":"en\r\nX-Evil: 1", "privacy.https":"off"},
            "sites":{"../x":{"zoom":"150"},"a.test":{"zoom":"9999","nope":"1","https":"first"}}}"#;
        let i = read(file, &now).unwrap();
        let mut s = Settings::default();
        i.apply(&mut s);
        let all = s.changed();
        assert_eq!(
            all.into_iter().collect::<Vec<_>>(),
            [("downloads.ask", "1"), ("page.languages", "en"), ("privacy.https", "off"), ("start.pages", "https://ok.test/")]
        );
        assert_eq!(s.sites().collect::<Vec<_>>(), [("a.test", "https", "first")]);
        assert_eq!(i.ignored, 8);
        assert!(!i.warnings.is_empty(), "it says that HTTPS-only goes");
    }

    #[test]
    fn a_theme_file_holds_a_theme_only() {
        let mut s = Settings::default();
        s.set("look.dark.canvas", "#010203");
        s.set("page.zoom", "150");
        let look = look::current(&s, "Night");
        let (back, ignored) = read_theme(&export_theme(&look)).unwrap();
        assert_eq!((back, ignored), (look, 0));
        let sly =
            r##"{"oxide":"theme","version":1,"name":"x","values":{"look.accent":"#123456","privacy.https":"off","look.themes":"[]"}}"##;
        let (t, ignored) = read_theme(sly).unwrap();
        assert_eq!((t.values.len(), ignored), (1, 2));
        assert!(read_theme(r#"{"oxide":"theme","version":1,"name":" ","values":{}}"#).is_err());
    }
}
