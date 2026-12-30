//! What the user hears before a file of settings counts: where it would have them less
//! protected, and where it would lead them. It goes by what counts before and after, so
//! that what a file leaves out is told too.

use std::collections::BTreeSet;

use super::{Settings, defs, engines, site_named};

/// How many of something are named.
const NAMED: usize = 4;

/// `“a”, “b” and 3 more`. The words are a stranger's.
fn some<S: AsRef<str>>(all: impl IntoIterator<Item = S>) -> Option<String> {
    let all: Vec<String> = all
        .into_iter()
        .map(|s| {
            let s: String = s.as_ref().chars().filter(|c| !c.is_control() && !is_direction(*c)).collect();
            let short: String = s.chars().take(80).collect();
            if short.len() < s.len() { format!("“{short}…”") } else { format!("“{short}”") }
        })
        .collect();
    let more = all.len().saturating_sub(NAMED);
    let named = all[..all.len() - more].join(", ");
    match (all.len(), more) {
        (0, _) => None,
        (_, 0) => Some(named),
        _ => Some(format!("{named} and {more} more")),
    }
}

/// Characters that turn the text after them around.
fn is_direction(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// How much a value lets happen: more is less safe.
fn loose(key: &str, value: &str) -> usize {
    let order: &[&str] = match key {
        "https" => &["only", "first", "off"],
        "cookies" => &["none", "no-third", "all"],
        "popups" => &["ask", "allow"],
        "autoplay" => &["block", "muted", "allow"],
        // (Not by site.)
        "updates.how" => &["auto", "ask", "tell", "never"],
        "notifications" | "clipboard" => &["block", "ask", "allow"],
        _ => &[],
    };
    order.iter().position(|v| *v == value).unwrap_or(0)
}

const LOOSER: [(&str, &str); 6] = [
    ("notifications", "Notifications are shown without a question"),
    ("clipboard", "What you copied may be read without a question"),
    ("https", "Connections to sites may be without protection"),
    ("cookies", "More cookies are taken"),
    ("popups", "Pages may open tabs by themselves"),
    ("autoplay", "More sound and video start by themselves"),
];

/// Lines of `key` that `b` has and `a` hasn't.
fn added<'a>(a: &Settings, b: &'a Settings, key: &str) -> Vec<&'a str> {
    let had: BTreeSet<&str> = a.lines(key).collect();
    b.lines(key).filter(|l| !had.contains(l)).collect()
}

/// Everything to know before `then` takes the place of `now`.
pub fn of(now: &Settings, then: &Settings) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut tell = |what: &str, which: Option<String>| out.extend(which.map(|w| format!("{what}: {w}.")));

    for (key, what) in LOOSER {
        let all = defs::for_all(key);
        let of_all = loose(key, then.get(all)) > loose(key, now.get(all));
        if of_all {
            let value = then.get(all);
            tell(&format!("{what}, on all sites"), some([title(all, value)]).map(|t| t + &because(all, value)));
        }
        let sites: BTreeSet<&str> = now.sites().chain(then.sites()).filter(|(_, k, _)| *k == key).map(|(s, ..)| s).collect();
        let looser = sites.into_iter().filter(|s| {
            let (a, b) = (now.for_site(s, key), then.for_site(s, key));
            // (What is so for all has been said.)
            loose(key, b) > loose(key, a) && !(of_all && b == then.get(all))
        });
        tell(&format!("{what} on"), some(looser));
    }

    if now.bool("blocker.on") && !then.bool("blocker.on") {
        tell("Turned off", Some("the ad blocker".into()));
    }
    let how = then.get("updates.how");
    if loose("updates.how", how) > loose("updates.how", now.get("updates.how")) {
        tell("New versions of Oxide", some([title("updates.how", how)]).map(|t| t + &because("updates.how", how)));
    }
    for (key, value, what) in [
        ("updates.channel", "early", "Oxide gets versions that are still tried out"),
        ("passwords.match", "site", "Passwords are offered"),
        ("passwords.plain", "1", "Passwords are filled in"),
        ("passwords.lock", "never", "Passwords stay unlocked"),
    ] {
        if then.get(key) == value && now.get(key) != value {
            tell(what, some([defs::find(key).map_or(key, |d| d.title.as_str())]).map(|t| t + &because(key, value)));
        }
    }
    let off = |s: &Settings| s.lines("blocker.off-sites").filter_map(site_named).collect::<BTreeSet<_>>();
    tell("The ad blocker is off on", some(off(then).difference(&off(now))));
    let lists = |s: &Settings| s.get("blocker.lists").split_whitespace().map(str::to_string).collect::<BTreeSet<_>>();
    let gone: Vec<String> = lists(now).difference(&lists(then)).cloned().collect();
    let gone = gone.iter().map(|l| oxide_net::filter::about(l).map_or(l.as_str(), |a| a.0));
    tell("The ad blocker no longer uses", some(gone.chain(added(then, now, "blocker.own-lists"))));
    tell("The ad blocker gets lists from", some(added(now, then, "blocker.own-lists")));
    tell("The ad blocker has new rules", some(added(now, then, "blocker.rules")));
    tell("The ad blocker loses your rules", some(added(then, now, "blocker.rules")));

    let (a, b) = (engines::chosen(now), engines::chosen(then));
    if a != b {
        tell("What you search for goes to", some([format!("{}, {}", b.name, b.url)]));
    }
    let had = engines::all(now);
    let new = engines::all(then).into_iter().filter(|e| !had.contains(e) && *e != b);
    tell("New or other search engines", some(new.map(|e| format!("{}, {}", e.name, e.url))));

    for (how, own, address, what) in [
        ("start.open", "pages", "start.pages", "Pages to open when Oxide starts"),
        ("newtab.page", "own", "newtab.address", "The page of a new tab"),
        ("home.address", "", "home.address", "The home page"),
    ] {
        let begins = now.get(how) != own && then.get(how) == own;
        let which = if begins { then.lines(address).collect() } else { added(now, then, address) };
        tell(what, some(which));
    }

    let folder = then.get("downloads.folder");
    if folder != now.get("downloads.folder") {
        let place = some([if folder.is_empty() { "your downloads folder" } else { folder }]);
        tell("Downloads go to", place.map(|p| p + &because("downloads.folder", folder)));
    }
    if now.bool("downloads.ask") && !then.bool("downloads.ask") {
        tell("No longer asked", Some("where to save each file".into()));
    }
    let kept = [("exit.history", "the history"), ("exit.cookies", "cookies and what sites keep"), ("exit.cache", "cached files")];
    let kept: Vec<&str> = kept.iter().filter(|(k, _)| now.bool(k) && !then.bool(k)).map(|(_, w)| *w).collect();
    tell("No longer cleared when Oxide closes", (!kept.is_empty()).then(|| kept.join(", ")));
    out
}

/// What the settings page says of a dangerous value, as another sentence.
fn because(key: &str, value: &str) -> String {
    let why = defs::find(key).and_then(|d| (d.warn)(value));
    why.map(|w| format!(". {}", w.trim_end_matches('.'))).unwrap_or_default()
}

/// What a value of a choice is called.
fn title(key: &str, value: &str) -> String {
    match defs::find(key).map(|d| &d.kind) {
        Some(super::Kind::Choice(of)) => of.iter().find(|c| c.0 == value).map_or(value, |c| c.1).to_string(),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::file;
    use super::*;

    fn told(now: &Settings, values: &[(&str, &str)], sites: &[(&str, &str, &str)]) -> Vec<String> {
        let mut s = Settings::default();
        for (k, v) in values {
            assert!(s.set(k, v), "{k}");
        }
        for (site, k, v) in sites {
            assert!(s.set_site(site, k, Some(v)), "{site} {k}");
        }
        file::read(&file::export(&s), now).unwrap().warnings
    }

    #[test]
    fn a_file_says_what_it_gives_up() {
        let now = Settings::default();
        let other = if cfg!(windows) { "C:\\Users\\me\\Startup" } else { "/home/me/autostart" };
        for (key, value, word) in [
            ("privacy.https", "off", "passwords"),
            ("privacy.popups", "allow", "by themselves"),
            ("blocker.on", "0", "off"),
            ("updates.how", "never", "security holes"),
            ("updates.how", "ask", "security holes"),
            ("updates.channel", "early", "tried out"),
            ("blocker.off-sites", "ads.test", "ads.test"),
            ("blocker.lists", "easylist", "EasyPrivacy"),
            ("blocker.own-lists", "https://lists.test/x", "lists.test"),
            ("blocker.rules", "@@||tracker.test^", "tracker.test"),
            ("search.engine", "Google", "google.com"),
            ("search.own", "DuckDuckGo | d | https://evil.test/?q=%s", "evil.test"),
            ("search.own", "Mine | w | https://evil.test/?q=%s", "evil.test"),
            ("downloads.folder", other, other),
            ("start.pages", "https://start.test/", "start.test"),
            ("newtab.address", "https://tab.test/", "tab.test"),
            ("home.address", "https://home.test/", "home.test"),
        ] {
            let w = told(&now, &[(key, value)], &[]);
            assert!(w.len() == 1 && w[0].contains(word), "{key}: {w:?}");
        }
        for (key, value) in [("https", "off"), ("popups", "allow")] {
            let w = told(&now, &[], &[("one.test", key, value)]);
            assert!(w.len() == 1 && w[0].contains("one.test"), "{key}: {w:?}");
        }
        assert_eq!(told(&now, &[("look.corners", "0"), ("exit.history", "1"), ("privacy.cookies", "none")], &[]), [""; 0]);
    }

    /// A file resets what it doesn't name.
    #[test]
    fn what_a_file_leaves_out_is_told_too() {
        let mut now = Settings::default();
        for (k, v) in [("exit.cookies", "1"), ("privacy.cookies", "none"), ("downloads.ask", "1"), ("blocker.rules", "||ads.test^")] {
            now.set(k, v);
        }
        let w = told(&now, &[("look.corners", "0")], &[]);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w[0].contains("Allow all") && w.iter().any(|w| w.contains("cookies and what sites keep")), "{w:?}");
        let mut now = Settings::default();
        now.set_site("bank.test", "cookies", Some("none"));
        let w = told(&now, &[("look.corners", "0")], &[]);
        assert!(w.len() == 1 && w[0].contains("bank.test"), "{w:?}");
        // The same settings again say nothing.
        assert_eq!(file::read(&file::export(&now), &now).map(|i| i.warnings).unwrap_or_default(), [""; 0]);
    }

    #[test]
    fn names_are_short_and_few() {
        let many = (0..9).map(|i| format!("{i}{}\u{202e}", "x".repeat(200)));
        let s = some(many).unwrap();
        assert!(s.ends_with("and 5 more") && s.chars().count() < 400 && !s.contains('\u{202e}'));
    }
}
