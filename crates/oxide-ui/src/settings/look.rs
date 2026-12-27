//! How the window looks: turns the `look.` settings into a [`Theme`], and themes as sets of
//! those settings.

use std::collections::BTreeMap;

use oxide_gfx::Color;

use crate::tokens::{DesignTokens, Palette, Spacing, Theme, ThemeMode};

use super::{Settings, defs};

/// A colour of the palette: its name in settings, and what it is for.
pub struct Tone {
    pub name: &'static str,
    pub title: &'static str,
    pub detail: &'static str,
    pub of: fn(&mut Palette) -> &mut Color,
}

macro_rules! tones {
    ($($name:literal $title:literal $detail:literal $of:expr;)*) => {
        &[$(Tone { name: $name, title: $title, detail: $detail, of: $of },)*]
    };
}

pub const TONES: &[Tone] = tones! {
    "canvas" "Page background" "Behind Oxide's own pages, like this one" |p| &mut p.bg_canvas;
    "sidebar" "Window background" "The sidebar and the top bar" |p| &mut p.bg_sidebar;
    "surface" "Fields and cards" "The address field, buttons and pinned tabs" |p| &mut p.bg_surface;
    "elevated" "Raised surfaces" "The active tab, menus and panels" |p| &mut p.bg_elevated;
    "hover" "Pointed at" "Rows under the pointer" |p| &mut p.bg_hover;
    "text" "Text" "Titles and what is active" |p| &mut p.text_primary;
    "text-quiet" "Quiet text" "Explanations and tabs in the background" |p| &mut p.text_secondary;
    "text-faint" "Faint text" "Hints and headings" |p| &mut p.text_tertiary;
    "line" "Lines" "Around fields and between parts" |p| &mut p.border;
    "line-strong" "Strong lines" "Around buttons and panels" |p| &mut p.border_strong;
    "accent" "Accent" "Main buttons, progress and the keyboard's place" |p| &mut p.accent;
    "on-accent" "Text on the accent" "Empty: worked out from the accent" |p| &mut p.on_accent;
    "danger" "Danger" "The close button of the window, and warnings" |p| &mut p.danger;
    "on-danger" "Text on danger" "" |p| &mut p.on_danger;
    "scrim" "Dimming" "Over the window behind the palette" |p| &mut p.scrim;
    "shadow" "Shadows" "Under panels and menus" |p| &mut p.shadow;
    "site-1" "Site icon 1" "Letters of sites in the list of tabs" |p| &mut p.monogram[0];
    "site-2" "Site icon 2" "" |p| &mut p.monogram[1];
    "site-3" "Site icon 3" "" |p| &mut p.monogram[2];
    "site-4" "Site icon 4" "" |p| &mut p.monogram[3];
    "site-5" "Site icon 5" "" |p| &mut p.monogram[4];
    "site-6" "Site icon 6" "" |p| &mut p.monogram[5];
};

/// `#RGB`, `#RRGGBB` or `#RRGGBBAA`, with or without the `#`.
pub fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim();
    let h = h.strip_prefix('#').unwrap_or(h);
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let at = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    let c =
        |r: u8, g: u8, b: u8, a: u8| Color::rgba(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, f32::from(a) / 255.0);
    match h.len() {
        3 => {
            let d = |i: usize| u8::from_str_radix(&h[i..=i], 16).ok().map(|v| v * 17);
            Some(c(d(0)?, d(1)?, d(2)?, 255))
        }
        6 => Some(c(at(0)?, at(2)?, at(4)?, 255)),
        8 => Some(c(at(0)?, at(2)?, at(4)?, at(6)?)),
        _ => None,
    }
}

pub fn color_text(c: Color) -> String {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    match q(c.a) {
        255 => format!("#{:02X}{:02X}{:02X}", q(c.r), q(c.g), q(c.b)),
        a => format!("#{:02X}{:02X}{:02X}{a:02X}", q(c.r), q(c.g), q(c.b)),
    }
}

/// Hue (0–360), saturation and lightness (0–1).
pub fn to_hsl(c: Color) -> [f32; 3] {
    let (max, min) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d < 1e-5 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-5);
    let h = if max == c.r {
        ((c.g - c.b) / d).rem_euclid(6.0)
    } else if max == c.g {
        (c.b - c.r) / d + 2.0
    } else {
        (c.r - c.g) / d + 4.0
    };
    [h * 60.0, s.min(1.0), l]
}

pub fn of_hsl([h, s, l]: [f32; 3]) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    Color::rgba(r + m, g + m, b + m, 1.0)
}

fn luminance(c: Color) -> f32 {
    let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
}

/// How well two colours can be told apart (WCAG 2: 1 to 21; text wants 4.5).
pub fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn mode_name(mode: ThemeMode) -> &'static str {
    if mode == ThemeMode::Dark { "dark" } else { "light" }
}

/// The setting of a colour of the palette.
pub fn tone_key(mode: ThemeMode, name: &str) -> String {
    format!("look.{}.{name}", mode_name(mode))
}

fn base(mode: ThemeMode) -> Palette {
    if mode == ThemeMode::Dark { Palette::DARK } else { Palette::LIGHT }
}

/// The colour as Oxide comes.
pub fn default_tone(mode: ThemeMode, t: &Tone) -> String {
    if t.name == "on-accent" { String::new() } else { color_text(*(t.of)(&mut base(mode))) }
}

fn palette(s: &Settings, mode: ThemeMode) -> Palette {
    let mut p = base(mode);
    for t in TONES {
        let key = tone_key(mode, t.name);
        if !s.is_default(&key)
            && let Some(c) = parse_color(s.get(&key))
        {
            *(t.of)(&mut p) = c;
        }
    }
    if let Some(c) = parse_color(s.get("look.accent")).filter(|_| !s.is_default("look.accent"))
        && s.is_default(&tone_key(mode, "accent"))
    {
        p.accent = c;
    }
    // What is written on another accent has to be readable.
    if s.is_default(&tone_key(mode, "on-accent")) && p.accent != base(mode).accent {
        let (dark, light) = (Palette::DARK.on_accent, Color::WHITE);
        p.on_accent = if contrast(p.accent, dark) >= contrast(p.accent, light) { dark } else { light };
    }
    p
}

/// Whether the window is to do without most of its motion.
pub fn reduced_motion(s: &Settings) -> bool {
    match s.get("look.motion") {
        "system" => oxide_core::reduced_motion(),
        "all" => false,
        _ => true,
    }
}

/// The mode the user chose, or the system's.
pub fn mode(s: &Settings, system: ThemeMode) -> ThemeMode {
    match s.get("look.mode") {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => system,
    }
}

/// The theme the settings make.
pub fn theme(s: &Settings, mode: ThemeMode, reduced: bool) -> Theme {
    let mut theme = Theme::new(mode);
    let t: &mut DesignTokens = &mut theme.tokens;
    t.palette = palette(s, mode);

    let text = s.number("look.text-size") / 100.0;
    if text != 1.0 {
        let k = &mut t.type_;
        let all =
            [&mut k.title, &mut k.body, &mut k.meta, &mut k.url, &mut k.label, &mut k.badge, &mut k.input, &mut k.heading, &mut k.display];
        for style in all {
            style.size = (style.size * text * 2.0).round() / 2.0;
            style.line_height = Spacing::snap(style.line_height * text).max(style.size.ceil());
        }
        t.icon.size = (t.icon.size * text.clamp(0.9, 1.5) / 2.0).round() * 2.0;
    }
    let room = match s.get("look.density") {
        "compact" => -Spacing::GRID,
        "roomy" => Spacing::GRID,
        _ => 0.0,
    };
    let z = &mut t.size;
    // What holds text grows with it.
    let grown = |v: f32| Spacing::snap(v * text.max(1.0) + room);
    for v in [&mut z.titlebar, &mut z.tab, &mut z.group_header, &mut z.omnibox, &mut z.essential, &mut z.palette_row] {
        *v = grown(*v);
    }
    for v in [&mut z.icon_button, &mut z.sidebar_footer, &mut z.palette_input] {
        *v = Spacing::snap(*v * text.max(1.0) + room.max(0.0));
    }
    z.titlebar = z.titlebar.max(z.icon_button + Spacing::GRID);
    z.viewport_inset = s.number("look.frame");

    let round = s.number("look.corners") / 100.0;
    let r = &mut t.radius;
    for v in [&mut r.xs, &mut r.sm, &mut r.md, &mut r.lg] {
        *v = (*v * round).round();
    }
    if round == 0.0 {
        r.full = 0.0;
    }

    let m = &mut t.motion;
    let slower = 100.0 / s.number("look.motion-speed").max(1.0);
    for v in [&mut m.fast, &mut m.base, &mut m.slow, &mut m.scroll] {
        *v *= slower;
    }
    if reduced {
        (m.slow, m.base, m.scroll) = (0.0, 0.0, 0.0);
    }
    if s.get("look.motion") == "none" {
        m.fast = 0.0;
        // The caret stands still.
        m.caret_blink = f32::INFINITY;
        t.state.pressed_scale = 1.0;
    }
    theme
}

/// A private window is not to be taken for another one, whatever theme the user has.
pub fn private(t: &mut Theme) {
    let (tint, much) = if t.mode == ThemeMode::Dark { (0x6B4FA0, 0.34) } else { (0x8E6FD0, 0.24) };
    let p = &mut t.tokens.palette;
    for c in [&mut p.bg_sidebar, &mut p.bg_hover] {
        *c = c.mix(Color::hex(tint), much);
    }
}

// ---------------------------------------------------------------------------------------
// Themes

/// The settings a theme is made of.
pub fn is_part(key: &str) -> bool {
    key.starts_with("look.") && !matches!(key, "look.mode" | "look.themes" | "look.pages")
}

/// A theme: a name, and the settings that aren't as Oxide comes.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub name: String,
    pub values: BTreeMap<String, String>,
}

/// The most themes a user can save.
pub const MAX_THEMES: usize = 100;

/// The theme the window has now.
pub fn current(s: &Settings, name: &str) -> Look {
    let part = |(k, v): (&str, &str)| is_part(k).then(|| (k.to_string(), v.to_string()));
    Look { name: name.trim().chars().take(60).collect(), values: s.changed().into_iter().filter_map(part).collect() }
}

/// Makes the window look like this, and nothing of what it was before.
pub fn wear(s: &mut Settings, look: &Look) {
    for d in defs::all().iter().filter(|d| is_part(&d.key)) {
        match look.values.get(&d.key) {
            Some(v) if s.set(&d.key, v) => {}
            _ => s.reset(&d.key),
        }
    }
}

/// Whether the window looks like this now.
pub fn is_worn(s: &Settings, look: &Look) -> bool {
    let now = s.changed().into_iter().filter(|(k, _)| is_part(k));
    now.eq(look.values.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

/// Themes that come with Oxide.
pub fn presets() -> &'static [Look] {
    static ALL: std::sync::LazyLock<Vec<Look>> = std::sync::LazyLock::new(|| {
        let tinted = |name: &str, hue: f32, sat: f32, accent: &str| {
            let mut values = BTreeMap::from([("look.accent".to_string(), accent.to_string())]);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                for t in TONES
                    .iter()
                    .filter(|t| ["canvas", "sidebar", "surface", "elevated", "hover", "text", "text-quiet", "text-faint"].contains(&t.name))
                {
                    let [_, _, l] = to_hsl(*(t.of)(&mut base(mode)));
                    let strong = if t.name.starts_with("text") { 0.5 } else { 1.0 };
                    let c = color_text(of_hsl([hue, sat * strong, l]));
                    if c != default_tone(mode, t) {
                        values.insert(tone_key(mode, t.name), c);
                    }
                }
            }
            Look { name: name.into(), values }
        };
        let of = |name: &str, all: &[(&str, &str)]| Look {
            name: name.into(),
            values: all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        };
        vec![
            of("Oxide", &[]),
            tinted("Midnight", 225.0, 0.28, "#7C9CFF"),
            tinted("Forest", 150.0, 0.16, "#5DB075"),
            tinted("Sand", 38.0, 0.22, "#C98A2B"),
            tinted("Plum", 300.0, 0.16, "#C77DD8"),
            tinted("Rose", 345.0, 0.18, "#E0607E"),
            of(
                "High contrast",
                &[
                    ("look.accent", "#FFD400"),
                    ("look.dark.canvas", "#000000"),
                    ("look.dark.sidebar", "#000000"),
                    ("look.dark.surface", "#000000"),
                    ("look.dark.elevated", "#141414"),
                    ("look.dark.hover", "#2A2A2A"),
                    ("look.dark.text", "#FFFFFF"),
                    ("look.dark.text-quiet", "#F0F0F0"),
                    ("look.dark.text-faint", "#D0D0D0"),
                    ("look.dark.line", "#FFFFFF99"),
                    ("look.dark.line-strong", "#FFFFFF"),
                    ("look.light.accent", "#0B3FBF"),
                    ("look.light.sidebar", "#FFFFFF"),
                    ("look.light.surface", "#FFFFFF"),
                    ("look.light.hover", "#E0E0E0"),
                    ("look.light.text", "#000000"),
                    ("look.light.text-quiet", "#1A1A1A"),
                    ("look.light.text-faint", "#3A3A3A"),
                    ("look.light.line", "#00000099"),
                    ("look.light.line-strong", "#000000"),
                ],
            ),
            of("Square", &[("look.corners", "0"), ("look.density", "compact"), ("look.frame", "0")]),
        ]
    });
    &ALL
}

/// The themes the user saved.
pub fn saved(s: &Settings) -> Vec<Look> {
    parse_saved(s.get("look.themes")).unwrap_or_default()
}

pub fn parse_saved(text: &str) -> Option<Vec<Look>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let list = v.as_array().filter(|l| l.len() <= MAX_THEMES)?;
    list.iter().map(|t| super::file::theme_of(t).map(|(t, _)| t)).collect()
}

fn put_saved(s: &mut Settings, all: &[Look]) -> bool {
    let list: Vec<serde_json::Value> = all.iter().map(super::file::theme_value).collect();
    let text = if list.is_empty() { String::new() } else { serde_json::Value::Array(list).to_string() };
    s.set("look.themes", &text)
}

/// Keeps a theme, in place of one with its name. False if there is no room.
pub fn save(s: &mut Settings, look: Look) -> bool {
    let mut all = saved(s);
    all.retain(|t| t.name != look.name);
    all.push(look);
    all.len() <= MAX_THEMES && put_saved(s, &all)
}

pub fn forget(s: &mut Settings, name: &str) {
    let mut all = saved(s);
    all.retain(|t| t.name != name);
    put_saved(s, &all);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_read_and_written() {
        for (s, out) in [("#D96B43", "#D96B43"), ("abc", "#AABBCC"), ("#ffffff14", "#FFFFFF14"), ("#112233ff", "#112233")] {
            assert_eq!(parse_color(s).map(color_text).as_deref(), Some(out));
        }
        assert!(parse_color("red").is_none() && parse_color("#12345").is_none() && parse_color("#éé").is_none());
        for c in ["#D96B43", "#102030", "#FFFFFF", "#000000", "#00FF7F", "#8000FF"] {
            assert_eq!(color_text(of_hsl(to_hsl(parse_color(c).unwrap()))), c);
        }
    }

    #[test]
    fn as_oxide_comes_it_looks_as_designed() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let (made, designed) = (theme(&Settings::default(), mode, false), Theme::new(mode));
            assert_eq!(format!("{made:?}"), format!("{designed:?}"));
        }
    }

    #[test]
    fn every_part_of_the_look_changes_something() {
        for d in defs::all().iter().filter(|d| is_part(&d.key)) {
            let other = match d.kind {
                super::super::Kind::Choice(of) => of.iter().map(|c| c.0).filter(|c| *c != d.default).collect(),
                super::super::Kind::Color { .. } => vec!["#123456"],
                super::super::Kind::Number { .. } => vec!["10", "80"],
                // (The window's text system has the fonts.)
                _ => continue,
            };
            let changes = other.iter().any(|v| {
                let mut s = Settings::default();
                s.set(&d.key, v)
                    && [ThemeMode::Dark, ThemeMode::Light].into_iter().any(|m| {
                        format!("{:?}", theme(&s, m, reduced_motion(&s)))
                            != format!("{:?}", theme(&Settings::default(), m, reduced_motion(&Settings::default())))
                    })
            });
            assert!(changes, "{} does nothing", d.key);
        }
    }

    #[test]
    fn text_can_be_read_in_every_theme_that_comes_with_it() {
        for look in presets() {
            let mut s = Settings::default();
            wear(&mut s, look);
            assert!(is_worn(&s, look), "{}", look.name);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let p = theme(&s, mode, false).tokens.palette;
                for bg in [p.bg_canvas, p.bg_sidebar, p.bg_surface, p.bg_elevated] {
                    assert!(contrast(p.text_primary, bg) >= 7.0, "{} {mode:?}", look.name);
                    assert!(contrast(p.text_secondary, bg) >= 4.5, "{} {mode:?} {}", look.name, contrast(p.text_secondary, bg));
                }
                assert!(contrast(p.on_accent, p.accent) >= 3.0, "{} {mode:?} {}", look.name, contrast(p.on_accent, p.accent));
            }
        }
    }

    #[test]
    fn a_saved_theme_comes_back_whole() {
        let mut s = Settings::default();
        s.set("look.accent", "#00AA88");
        s.set("look.corners", "0");
        let mine = current(&s, " Mine ");
        assert!(save(&mut s, mine.clone()));
        wear(&mut s, &presets()[1]);
        assert!(!is_worn(&s, &mine) && s.is_default("look.corners"));
        let back = saved(&s);
        assert_eq!(back, std::slice::from_ref(&mine));
        wear(&mut s, &back[0]);
        assert!(is_worn(&s, &mine) && s.get("look.corners") == "0");
        forget(&mut s, "Mine");
        assert!(saved(&s).is_empty() && s.is_default("look.themes"));
    }

    #[test]
    fn text_fits_what_holds_it_at_any_size() {
        for size in ["75", "100", "150", "200"] {
            for density in ["compact", "normal", "roomy"] {
                let mut s = Settings::default();
                s.set("look.text-size", size);
                s.set("look.density", density);
                let t = theme(&s, ThemeMode::Dark, false).tokens;
                for (h, style) in [
                    (t.size.tab, t.type_.title),
                    (t.size.omnibox, t.type_.url),
                    (t.size.palette_row, t.type_.title),
                    (t.size.palette_input, t.type_.input),
                    (t.size.group_header, t.type_.label),
                ] {
                    assert!(h >= style.line_height && style.line_height >= style.size, "{size} {density}: {h} {}", style.line_height);
                }
                assert!(t.size.titlebar >= t.size.icon_button);
            }
        }
    }
}
