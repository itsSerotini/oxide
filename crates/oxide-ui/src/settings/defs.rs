//! Every setting there is.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::commands::Command;
use crate::icons::Icon;
use crate::tokens::ThemeMode;

use super::{Def, Kind, engines, look};

/// The parts of the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Section {
    #[default]
    General,
    Look,
    Layout,
    Shortcuts,
    Search,
    Pages,
    Privacy,
    Passwords,
    Blocker,
    Downloads,
    Data,
    Info,
}

impl Section {
    pub const ALL: [Section; 12] = [
        Section::General,
        Section::Look,
        Section::Layout,
        Section::Shortcuts,
        Section::Search,
        Section::Pages,
        Section::Privacy,
        Section::Passwords,
        Section::Blocker,
        Section::Downloads,
        Section::Data,
        Section::Info,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Look => "Appearance",
            Section::Layout => "Layout",
            Section::Shortcuts => "Shortcuts",
            Section::Search => "Search",
            Section::Pages => "Pages",
            Section::Privacy => "Privacy and sites",
            Section::Passwords => "Passwords",
            Section::Blocker => "Ad blocker",
            Section::Downloads => "Downloads",
            Section::Data => "Export and reset",
            Section::Info => "Info",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Section::General => Icon::Settings,
            Section::Look => Icon::Sun,
            Section::Layout => Icon::PanelLeft,
            Section::Shortcuts => Icon::Command,
            Section::Search => Icon::Search,
            Section::Pages => Icon::Globe,
            Section::Privacy => Icon::Lock,
            Section::Passwords => Icon::Key,
            Section::Blocker => Icon::Shield,
            Section::Downloads => Icon::Download,
            Section::Data => Icon::Copy,
            Section::Info => Icon::Info,
        }
    }

    /// What it is called in an address: `oxide://settings/look`.
    pub fn slug(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Look => "look",
            Section::Layout => "layout",
            Section::Shortcuts => "shortcuts",
            Section::Search => "search",
            Section::Pages => "pages",
            Section::Privacy => "privacy",
            Section::Passwords => "passwords",
            Section::Blocker => "blocker",
            Section::Downloads => "downloads",
            Section::Data => "data",
            Section::Info => "info",
        }
    }
}

const PAGE: &[(&str, &str)] = &[("newtab", "New tab page"), ("blank", "Empty page"), ("own", "My own address")];
const COOKIES: &[(&str, &str)] = &[("all", "Allow all"), ("no-third", "Not from other sites"), ("none", "Block all")];
const AUTOPLAY: &[(&str, &str)] = &[("allow", "Play"), ("muted", "Play without sound"), ("block", "Don't play")];
const POPUPS: &[(&str, &str)] = &[("ask", "Block and tell me"), ("allow", "Allow")];
const ASKED: &[(&str, &str)] = &[("ask", "Ask me"), ("allow", "Allow"), ("block", "Never")];
const HTTPS: &[(&str, &str)] = &[("only", "Only secure"), ("first", "Secure if possible"), ("off", "As the link says")];

const HTTPS_WARNING: &str = "Pages can then come over connections that anyone on the way can read and change: \
                             passwords, messages, and what the page itself does.";

const NOTICES_WARNING: &str = "Every site you visit can then show notifications, with any text in them, also those that \
                               pretend to be something else.";

const CLIPBOARD_WARNING: &str = "Sites can then read what you copied elsewhere, a password for example, as soon as you click in \
                                 their page.";

const MANAGERS: &[(&str, &str)] = &[("oxide", "Oxide Password Manager"), ("keepassxc", "KeePassXC"), ("none", "None")];
const MATCH: &[(&str, &str)] = &[("exact", "Only on the very same address"), ("site", "On the whole site")];
const LOCK: &[(&str, &str)] = &[("1", "1 minute"), ("5", "5 minutes"), ("15", "15 minutes"), ("60", "1 hour"), ("never", "Never")];

const MATCH_WARNING: &str = "A password for one address of a site is then offered on all others of it, also on those that \
                             belong to somebody else: a user's page on a site that has many.";

const PLAIN_WARNING: &str = "Anyone on the way can read a password that is filled in there, and change the page so that it \
                             goes elsewhere.";

const VERIFY_WARNING: &str = "Whoever sits at this computer while you are signed in can then see, copy and export all your \
                              passwords with a few clicks.";

const LOCK_WARNING: &str = "Your main password then opens your passwords until you close the window.";

const FOLDER_WARNING: &str = "Files are then kept on another computer, which sees them and that you save them.";

/// (The setup program has the same: `oxide_setup::window::flow::UPDATES`.)
const UPDATES: &[(&str, &str)] =
    &[("auto", "Come by themselves"), ("ask", "Ask me first"), ("tell", "Only tell me"), ("never", "Never look for them")];

const UPDATES_WARNING: &str = "New versions close security holes. Without them, pages that attack browsers have an easier time \
                               with yours, and more so every month.";

const EARLY_WARNING: &str = "They were tried out less than others: something may not work, until the next one comes.";

fn no_warning(_: &str) -> Option<&'static str> {
    None
}

/// Whether an address can be opened by the browser itself.
fn is_address(s: &str) -> bool {
    let known = |u: &oxide_net::Url| matches!(u.scheme(), "http" | "https" | "oxide");
    oxide_core::as_address(s).is_some_and(|a| oxide_net::Url::parse(&a).is_ok_and(|u| known(&u)))
}

fn is_list_address(s: &str) -> bool {
    s.len() <= 2048 && oxide_net::Url::parse(s).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some())
}

/// `en-GB`, `pt`, `zh-Hant-TW`.
fn is_language(s: &str) -> bool {
    s.len() <= 35
        && s.split('-').enumerate().all(|(i, p)| {
            let (min, max) = if i == 0 { (2, 3) } else { (1, 8) };
            (min..=max).contains(&p.len()) && p.bytes().all(|b| if i == 0 { b.is_ascii_alphabetic() } else { b.is_ascii_alphanumeric() })
        })
}

/// A rule of the user's for the ad blocker: like those in lists, and no comment.
fn is_rule(s: &str) -> bool {
    s.len() <= 4096 && !s.starts_with(['!', '['])
}

/// Setting, group, title, detail, more words, kind, default.
type Row = (&'static str, &'static str, &'static str, &'static str, &'static str, Kind, &'static str);

fn rows() -> Vec<(Section, Vec<Row>)> {
    use Kind::*;
    let number = |min, max, step, unit| Number { min, max, step, unit };
    vec![
        (
            Section::General,
            vec![
                (
                    "start.open",
                    "When Oxide starts",
                    "Open",
                    "",
                    "startup launch restore session",
                    Choice(&[("session", "The tabs of last time"), ("newtab", "A new tab"), ("pages", "These pages")]),
                    "session",
                ),
                (
                    "start.pages",
                    "When Oxide starts",
                    "Pages to open",
                    "One address a line, for “These pages”.",
                    "startup homepage",
                    Lines { hint: "https://example.com", check: is_address },
                    "",
                ),
                (
                    "newtab.how",
                    "New tabs",
                    "A new tab opens",
                    "",
                    "ctrl t",
                    Choice(&[("palette", "The search field"), ("page", "A page")]),
                    "palette",
                ),
                ("newtab.page", "New tabs", "Page of a new tab", "", "homepage", Choice(PAGE), "newtab"),
                (
                    "newtab.address",
                    "New tabs",
                    "My own address",
                    "For “My own address” above.",
                    "homepage url",
                    Text { hint: "https://example.com", check: |s| s.is_empty() || is_address(s) },
                    "",
                ),
                (
                    "home.address",
                    "Home",
                    "Home page",
                    "Where the home button and Alt+Home go. Empty: the new tab page.",
                    "homepage start",
                    Text { hint: "https://example.com", check: |s| s.is_empty() || is_address(s) },
                    "",
                ),
                (
                    "tabs.sleep",
                    "Tabs",
                    "Put background tabs to sleep after",
                    "A sleeping tab uses no memory and loads again when you look at it. 0: never.",
                    "hibernate suspend memory",
                    number(0.0, 1440.0, 5.0, "min"),
                    "10",
                ),
                (
                    "updates.how",
                    "New versions",
                    "New versions of Oxide",
                    "An installed Oxide gets them in the background, and uses them once you have closed all its windows. It never restarts by itself.",
                    "update upgrade automatic version",
                    Choice(UPDATES),
                    "auto",
                ),
                (
                    "updates.channel",
                    "New versions",
                    "Which versions",
                    "",
                    "update beta preview channel",
                    Choice(&[("stable", "Those for everyone"), ("early", "Early ones, too")]),
                    "stable",
                ),
                (
                    "updates.metered",
                    "New versions",
                    "Also over connections that cost by use",
                    "Those that Windows calls metered. Off: they wait for another connection.",
                    "update mobile data metered",
                    Bool,
                    "0",
                ),
                (
                    "updates.news",
                    "New versions",
                    "Say when Oxide was updated",
                    "Once, with a way to read what is new.",
                    "update what's new changelog",
                    Bool,
                    "1",
                ),
            ],
        ),
        (
            Section::Look,
            vec![
                (
                    "look.mode",
                    "Theme",
                    "Light or dark",
                    "",
                    "dark mode light mode theme appearance night",
                    Choice(&[("system", "As the system"), ("light", "Light"), ("dark", "Dark")]),
                    "system",
                ),
                ("look.themes", "Theme", "Saved themes", "", "", Own(|s| look::parse_saved(s).is_some()), ""),
                (
                    "look.accent",
                    "Theme",
                    "Accent colour",
                    "Main buttons, progress and the keyboard's place.",
                    "highlight",
                    Color { auto: true },
                    "",
                ),
                ("look.font", "Text", "Font of the window", "", "typeface ui", Font, ""),
                ("look.mono-font", "Text", "Font of addresses and numbers", "", "typeface monospace", Font, ""),
                ("look.text-size", "Text", "Text size of the window", "", "font scale bigger larger", number(75.0, 200.0, 5.0, "%"), "100"),
                (
                    "look.density",
                    "Shape",
                    "Space between things",
                    "",
                    "density compact spacing",
                    Choice(&[("compact", "Compact"), ("normal", "Normal"), ("roomy", "Roomy")]),
                    "normal",
                ),
                ("look.corners", "Shape", "Round corners", "0: square.", "radius rounding", number(0.0, 200.0, 10.0, "%"), "100"),
                ("look.frame", "Shape", "Frame around pages", "", "border inset margin", number(0.0, 24.0, 1.0, "px"), "4"),
                (
                    "look.motion",
                    "Motion",
                    "Motion",
                    "Pages hear of “less” and “none” as reduced motion.",
                    "animation reduced transitions",
                    Choice(&[("system", "As the system"), ("all", "All"), ("less", "Less"), ("none", "None")]),
                    "system",
                ),
                ("look.motion-speed", "Motion", "Speed of motion", "", "animation fast slow", number(25.0, 400.0, 25.0, "%"), "100"),
                (
                    "look.calm",
                    "Motion",
                    "Draw little endless animations less often",
                    "A dot that pulses all day, 30 times a second; one that turns, 60 times. Saves power.",
                    "animation spinner battery energy frame rate",
                    Bool,
                    "1",
                ),
                (
                    "look.pages",
                    "Theme",
                    "Pages are told to be",
                    "Sites that have both designs follow it.",
                    "prefers-color-scheme dark websites",
                    Choice(&[("light", "Light"), ("dark", "Dark"), ("window", "As the window")]),
                    "light",
                ),
            ],
        ),
        (
            Section::Layout,
            vec![
                (
                    "layout.tabs",
                    "Tabs and address",
                    "Tabs are",
                    "",
                    "sidebar vertical horizontal position",
                    Choice(&[("left", "On the left"), ("right", "On the right"), ("top", "Along the top")]),
                    "left",
                ),
                (
                    "layout.address",
                    "Tabs and address",
                    "The address is",
                    "With tabs along the top it is always there.",
                    "omnibox url bar",
                    Choice(&[("side", "Over the tabs"), ("top", "In the top bar")]),
                    "side",
                ),
                ("layout.side-width", "Tabs and address", "Width of the sidebar", "", "", number(200.0, 400.0, 4.0, "px"), "248"),
                ("layout.side-open", "Tabs and address", "Show the sidebar", "", "hide collapse", Bool, "1"),
                (
                    "layout.top",
                    "Buttons",
                    "Top bar",
                    "",
                    "toolbar customize icons",
                    Items(crate::layout::button_names),
                    "shield star settings split more",
                ),
                (
                    "layout.nav",
                    "Buttons",
                    "Beside the address",
                    "Over the tabs, or on the left of the top bar.",
                    "toolbar customize back forward reload",
                    Items(crate::layout::button_names),
                    "sidebar back forward reload",
                ),
                (
                    "layout.foot",
                    "Buttons",
                    "Foot of the sidebar",
                    "",
                    "toolbar customize",
                    Items(crate::layout::button_names),
                    "downloads palette theme",
                ),
                ("layout.pinned", "Parts", "Pinned tabs", "", "essentials favourites", Bool, "1"),
                ("layout.bookmarks", "Parts", "Bookmarks bar", "Under the top bar.", "favourites links toolbar", Bool, "0"),
                (
                    "bookmarks.folder",
                    "Parts",
                    "New bookmarks go to",
                    "",
                    "favourites star folder",
                    Choice(&[("bar", "Bookmarks bar"), ("other", "Other bookmarks")]),
                    "bar",
                ),
                ("layout.workspaces", "Parts", "Workspaces", "", "", Bool, "1"),
                ("layout.title", "Parts", "Title and address of the page in the top bar", "", "", Bool, "1"),
                ("layout.frame-time", "Parts", "Time each picture takes", "", "fps performance badge", Bool, "1"),
            ],
        ),
        (
            Section::Search,
            vec![
                (
                    "search.engine",
                    "Search",
                    "Search with",
                    "For what you type that is no address.",
                    "default google duckduckgo bing",
                    Text { hint: "", check: |s| !s.is_empty() },
                    "DuckDuckGo",
                ),
                (
                    "search.complete",
                    "Address",
                    "Finish addresses while I type",
                    "With those you visited or bookmarked. They stay on this computer.",
                    "autocomplete suggestions omnibox history",
                    Bool,
                    "1",
                ),
                (
                    "search.own",
                    "Search",
                    "My own engines",
                    "One a line: name | keyword | address, with %s for the words. Typing the keyword first searches there.",
                    "custom keyword",
                    Lines { hint: "Rust docs | r | https://doc.rust-lang.org/std/?search=%s", check: |l| engines::parse(l).is_some() },
                    "",
                ),
            ],
        ),
        (
            Section::Pages,
            vec![
                (
                    "page.zoom",
                    "Size",
                    "Zoom",
                    "For all sites that have none of their own.",
                    "scale bigger magnify",
                    number(30.0, 500.0, 10.0, "%"),
                    "100",
                ),
                (
                    "find.case",
                    "Find in page",
                    "Match capitals and accents",
                    "Off: “cafe” finds “Café” too.",
                    "search text case sensitive ctrl f",
                    Bool,
                    "0",
                ),
                ("page.font-size", "Text", "Text size", "Where a page doesn't say.", "font bigger", number(6.0, 72.0, 1.0, "px"), "16"),
                (
                    "page.min-size",
                    "Text",
                    "Smallest text",
                    "0: whatever pages say.",
                    "font minimum tiny",
                    number(0.0, 32.0, 1.0, "px"),
                    "0",
                ),
                (
                    "page.font",
                    "Text",
                    "Usual font",
                    "For pages without one of their own, and “serif”.",
                    "typeface serif standard",
                    Font,
                    "",
                ),
                ("page.sans-font", "Text", "Sans-serif font", "", "typeface", Font, ""),
                ("page.mono-font", "Text", "Fixed-width font", "", "typeface monospace code", Font, ""),
                (
                    "page.languages",
                    "Language",
                    "Languages you read",
                    "The best first, one a line. Sites hear of them with every request.",
                    "locale accept-language translate",
                    Lines { hint: "pt-BR", check: is_language },
                    "en-US\nen",
                ),
            ],
        ),
        (
            Section::Privacy,
            vec![
                (
                    "privacy.https",
                    "Connections",
                    "Connections to sites",
                    "",
                    "https-only encryption http tls security",
                    Choice(HTTPS),
                    "only",
                ),
                (
                    "privacy.http3",
                    "Connections",
                    "Use HTTP/3 where a site offers it",
                    "Faster on poor connections. Where a network lets none through, pages load as without it.",
                    "quic udp speed protocol",
                    Bool,
                    "1",
                ),
                (
                    "privacy.ahead",
                    "Connections",
                    "Get what a page says it will need",
                    "Pages name sites and files they are about to use. They are asked a moment sooner.",
                    "preload preconnect prefetch dns speed",
                    Bool,
                    "1",
                ),
                (
                    "privacy.cookies",
                    "Cookies",
                    "Cookies",
                    "Those of other sites on a page are always kept apart from page to page.",
                    "tracking third party storage",
                    Choice(COOKIES),
                    "all",
                ),
                (
                    "exit.history",
                    "When Oxide closes",
                    "Clear the history",
                    "The list of downloads goes too. Open tabs stay, without the pages before.",
                    "exit quit delete private",
                    Bool,
                    "0",
                ),
                (
                    "exit.cookies",
                    "When Oxide closes",
                    "Clear cookies and what sites keep",
                    "Signs you out.",
                    "exit quit delete private storage",
                    Bool,
                    "0",
                ),
                ("exit.cache", "When Oxide closes", "Clear cached files", "", "exit quit delete private", Bool, "0"),
                (
                    "privacy.autoplay",
                    "What pages may do",
                    "Sound and video that start by themselves",
                    "Until you click or type in the page.",
                    "autoplay media mute",
                    Choice(AUTOPLAY),
                    "allow",
                ),
                (
                    "privacy.popups",
                    "What pages may do",
                    "Tabs that open by themselves",
                    "Those you didn't click for.",
                    "popup pop-up window",
                    Choice(POPUPS),
                    "ask",
                ),
                (
                    "privacy.notifications",
                    "What pages may do",
                    "Show notifications",
                    "Only while the page is open. Never in private windows, since Windows keeps them.",
                    "permission notify alerts messages",
                    Choice(ASKED),
                    "ask",
                ),
                (
                    "privacy.clipboard",
                    "What pages may do",
                    "Read what you copied",
                    "And only right after you click in the page. Pasting with Ctrl+V always works.",
                    "permission clipboard paste copy",
                    Choice(ASKED),
                    "ask",
                ),
            ],
        ),
        (
            Section::Passwords,
            vec![
                (
                    "passwords.manager",
                    "Password manager",
                    "Password manager",
                    "Where Oxide looks for passwords and keeps new ones. Changing it deletes nothing: each one keeps what it has.",
                    "keepassxc keepass google bitwarden 1password login",
                    Choice(MANAGERS),
                    "oxide",
                ),
                (
                    "passwords.fill",
                    "In pages",
                    "Show your passwords at sign-in fields",
                    "If off, only as you press the down arrow in the field. In private windows that is always so.",
                    "autofill login fill",
                    Bool,
                    "1",
                ),
                (
                    "passwords.offer",
                    "In pages",
                    "Ask to keep new passwords",
                    "After you have signed in, signed up or changed one. Never in private windows.",
                    "save remember login",
                    Bool,
                    "1",
                ),
                ("passwords.match", "In pages", "Offer a password", "", "origin domain subdomain site", Choice(MATCH), "exact"),
                (
                    "passwords.plain",
                    "In pages",
                    "Also without a secure connection",
                    "Pages of this computer always count as secure.",
                    "http https insecure",
                    Bool,
                    "0",
                ),
                (
                    "passwords.length",
                    "New passwords",
                    "Length",
                    "Of those that Oxide makes for you. A page may allow fewer.",
                    "generator strong random",
                    number(8.0, 64.0, 1.0, ""),
                    "20",
                ),
                ("passwords.symbols", "New passwords", "With symbols like # and ?", "", "generator strong random", Bool, "1"),
                (
                    "passwords.verify",
                    "Oxide Password Manager",
                    "Ask who you are before a password is shown",
                    "Before you see, copy or export one: with Windows Hello, your Windows password, or your main password.",
                    "hello fingerprint pin verify",
                    Bool,
                    "1",
                ),
                (
                    "passwords.lock",
                    "Oxide Password Manager",
                    "Ask for the main password again after",
                    "If you have set one, and haven't used your passwords for that long.",
                    "master lock timeout",
                    Choice(LOCK),
                    "15",
                ),
            ],
        ),
        (
            Section::Blocker,
            vec![
                ("blocker.on", "Ad blocker", "Block ads and trackers", "", "adblock adblocker advertising tracking", Bool, "1"),
                (
                    "blocker.off-sites",
                    "Ad blocker",
                    "Not on these sites",
                    "One a line.",
                    "adblock whitelist allow exceptions",
                    Lines { hint: "example.com", check: |s| super::is_site(s) },
                    "",
                ),
                (
                    "blocker.lists",
                    "Lists",
                    "Lists",
                    "",
                    "adblock filters easylist cookie banners annoyances",
                    Items(oxide_net::filter::list_names),
                    "easylist easyprivacy",
                ),
                (
                    "blocker.own-lists",
                    "Lists",
                    "Lists from other addresses",
                    "One a line, https only, and no more than 32. In the format of Adblock Plus.",
                    "adblock filters subscribe url custom",
                    Lines { hint: "https://example.com/list.txt", check: is_list_address },
                    "",
                ),
                (
                    "blocker.rules",
                    "Lists",
                    "My own rules",
                    "One a line. ||ads.example.com^ blocks a server, example.com##.banner hides an element, @@ at the start allows.",
                    "adblock filters custom element hiding",
                    Lines { hint: "||ads.example.com^", check: is_rule },
                    "",
                ),
            ],
        ),
        (
            Section::Downloads,
            vec![
                ("downloads.folder", "Downloads", "Folder", "Empty: your downloads folder.", "save location directory path", Folder, ""),
                (
                    "downloads.save-as",
                    "Downloads",
                    "Folder for Save As",
                    "Where the window opens: the last folder you saved something in. Empty: your downloads folder.",
                    "save location directory path remember",
                    Folder,
                    "",
                ),
                ("downloads.ask", "Downloads", "Ask where to save each file", "", "location prompt", Bool, "0"),
            ],
        ),
    ]
}

pub fn all() -> &'static [Def] {
    static ALL: LazyLock<Vec<Def>> = LazyLock::new(|| {
        let mut out = Vec::new();
        for (section, rows) in rows() {
            for (key, group, title, detail, words, kind, default) in rows {
                let warn = match key {
                    "updates.how" => |v: &str| (v != "auto").then_some(UPDATES_WARNING),
                    "updates.channel" => |v: &str| (v == "early").then_some(EARLY_WARNING),
                    "privacy.https" => |v: &str| (v != "only").then_some(HTTPS_WARNING),
                    "privacy.notifications" => |v: &str| (v == "allow").then_some(NOTICES_WARNING),
                    "privacy.clipboard" => |v: &str| (v == "allow").then_some(CLIPBOARD_WARNING),
                    "passwords.match" => |v: &str| (v == "site").then_some(MATCH_WARNING),
                    "passwords.plain" => |v: &str| (v == "1").then_some(PLAIN_WARNING),
                    "passwords.verify" => |v: &str| (v == "0").then_some(VERIFY_WARNING),
                    "passwords.lock" => |v: &str| (v == "never").then_some(LOCK_WARNING),
                    "downloads.folder" => |v: &str| v.starts_with(['\\', '/']).then_some(FOLDER_WARNING).filter(|_| cfg!(windows)),
                    _ => no_warning,
                };
                out.push(Def { key: key.into(), section, group, title: title.into(), detail, words, kind, default: default.into(), warn });
            }
        }
        for (mode, group) in [(ThemeMode::Dark, "Colours when dark"), (ThemeMode::Light, "Colours when light")] {
            for t in look::TONES {
                out.push(Def {
                    key: look::tone_key(mode, t.name),
                    section: Section::Look,
                    group,
                    title: t.title.into(),
                    detail: t.detail,
                    words: "color palette",
                    kind: Kind::Color { auto: t.name == "on-accent" },
                    default: look::default_tone(mode, t),
                    warn: no_warning,
                });
            }
        }
        for c in Command::ALL.iter().filter(|c| !c.id().is_empty()) {
            out.push(Def {
                key: super::keys::setting(*c),
                section: Section::Shortcuts,
                group: "Shortcuts",
                title: c.title(),
                detail: "",
                words: "keyboard keys hotkey",
                kind: Kind::Keys,
                default: c.keys().into(),
                warn: no_warning,
            });
        }
        out
    });
    &ALL
}

pub fn find(key: &str) -> Option<&'static Def> {
    static BY_KEY: LazyLock<HashMap<&'static str, &'static Def>> = LazyLock::new(|| all().iter().map(|d| (d.key.as_str(), d)).collect());
    BY_KEY.get(key).copied()
}

/// What can be set for a site alone, what it is called, and the setting for all sites.
pub const SITE: &[(&str, &str, &str)] = &[
    ("zoom", "Zoom", "page.zoom"),
    ("cookies", "Cookies", "privacy.cookies"),
    ("https", "Connections", "privacy.https"),
    ("autoplay", "Sound and video", "privacy.autoplay"),
    ("popups", "Pop-ups", "privacy.popups"),
    ("notifications", "Notifications", "privacy.notifications"),
    ("clipboard", "Reading what you copied", "privacy.clipboard"),
];

/// The setting for all sites that `key` differs from.
pub fn for_all(key: &str) -> &'static str {
    SITE.iter().find(|s| s.0 == key).map_or("", |s| s.2)
}

pub fn site_kind(key: &str) -> Option<Kind> {
    find(for_all(key)).map(|d| d.kind)
}
