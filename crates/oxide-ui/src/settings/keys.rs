//! Keyboard shortcuts: how they are written, and which one a key press is.

use winit::event::KeyEvent;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

use crate::commands::Command;

use super::Settings;

/// A key with what is held.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// As [`KEYS`] writes it, or a letter, digit or `F1`….
    pub key: String,
}

/// Keys that aren't letters or digits: the name, what it is without its name, and how it
/// is shown.
const KEYS: &[(&str, &str)] = &[
    ("Tab", "Tab"),
    ("Enter", "↵"),
    ("Space", "Space"),
    ("Backspace", "Backspace"),
    ("Delete", "Del"),
    ("Insert", "Ins"),
    ("Home", "Home"),
    ("End", "End"),
    ("PageUp", "PgUp"),
    ("PageDown", "PgDn"),
    ("Left", "←"),
    ("Right", "→"),
    ("Up", "↑"),
    ("Down", "↓"),
    ("Comma", ","),
    ("Period", "."),
    ("Slash", "/"),
    ("Backslash", "\\"),
    ("Semicolon", ";"),
    ("Quote", "'"),
    ("Backquote", "`"),
    ("Minus", "-"),
    ("Equal", "="),
    ("Plus", "+"),
    ("BracketLeft", "["),
    ("BracketRight", "]"),
];

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n))
}

impl Chord {
    pub fn parse(s: &str) -> Option<Chord> {
        Self::parse_parts(s, false).filter(Chord::is_allowed)
    }

    /// Like [`Chord::parse`], without requiring a modifier or function key (also accepts `Escape`).
    pub fn parse_key(s: &str) -> Option<Chord> {
        Self::parse_parts(s, true)
    }

    fn parse_parts(s: &str, any: bool) -> Option<Chord> {
        let mut c = Chord { ctrl: false, alt: false, shift: false, key: String::new() };
        let mut parts = s.split('+').peekable();
        while let Some(p) = parts.next() {
            if parts.peek().is_some() {
                let held = match p {
                    "Ctrl" => &mut c.ctrl,
                    "Alt" => &mut c.alt,
                    "Shift" => &mut c.shift,
                    _ => return None,
                };
                if std::mem::replace(held, true) {
                    return None;
                }
            } else {
                let known = KEYS.iter().any(|(k, _)| *k == p) || is_function_key(p) || (any && p == "Escape");
                let one = p.len() == 1 && p.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
                if !known && !one {
                    return None;
                }
                c.key = p.to_string();
            }
        }
        Some(c)
    }

    /// Whether it can be a shortcut: keys alone are for typing and for moving about.
    pub fn is_allowed(&self) -> bool {
        self.ctrl || self.alt || is_function_key(&self.key)
    }

    /// Turns a parsed chord back into the key, typed text and modifiers a real press carries.
    pub fn to_key(&self) -> (Key, Option<String>, ModifiersState) {
        use NamedKey as N;
        let mut mods = ModifiersState::empty();
        if self.ctrl {
            mods |= ModifiersState::CONTROL;
        }
        if self.alt {
            mods |= ModifiersState::ALT;
        }
        if self.shift {
            mods |= ModifiersState::SHIFT;
        }
        let named = match self.key.as_str() {
            "Tab" => Some(N::Tab),
            "Enter" => Some(N::Enter),
            "Space" => Some(N::Space),
            "Escape" => Some(N::Escape),
            "Backspace" => Some(N::Backspace),
            "Delete" => Some(N::Delete),
            "Insert" => Some(N::Insert),
            "Home" => Some(N::Home),
            "End" => Some(N::End),
            "PageUp" => Some(N::PageUp),
            "PageDown" => Some(N::PageDown),
            "Left" => Some(N::ArrowLeft),
            "Right" => Some(N::ArrowRight),
            "Up" => Some(N::ArrowUp),
            "Down" => Some(N::ArrowDown),
            "F1" => Some(N::F1),
            "F2" => Some(N::F2),
            "F3" => Some(N::F3),
            "F4" => Some(N::F4),
            "F5" => Some(N::F5),
            "F6" => Some(N::F6),
            "F7" => Some(N::F7),
            "F8" => Some(N::F8),
            "F9" => Some(N::F9),
            "F10" => Some(N::F10),
            "F11" => Some(N::F11),
            "F12" => Some(N::F12),
            "F13" => Some(N::F13),
            "F14" => Some(N::F14),
            "F15" => Some(N::F15),
            "F16" => Some(N::F16),
            "F17" => Some(N::F17),
            "F18" => Some(N::F18),
            "F19" => Some(N::F19),
            "F20" => Some(N::F20),
            "F21" => Some(N::F21),
            "F22" => Some(N::F22),
            "F23" => Some(N::F23),
            "F24" => Some(N::F24),
            _ => None,
        };
        let (key, text) = if let Some(n) = named {
            let text = (n == N::Space && !self.ctrl && !self.alt).then(|| " ".into());
            (Key::Named(n), text)
        } else {
            let s = KEYS
                .iter()
                .find(|(k, _)| *k == self.key)
                .map(|(_, shown)| (*shown).to_string())
                .unwrap_or_else(|| if self.shift { self.key.clone() } else { self.key.to_ascii_lowercase() });
            let text = (!self.ctrl && !self.alt).then(|| s.clone());
            (Key::Character(s.into()), text)
        };
        (key, text, mods)
    }

    /// As it is kept.
    pub fn text(&self) -> String {
        let held = [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")];
        held.iter().filter(|h| h.0).map(|h| h.1).collect::<String>() + &self.key
    }

    /// Its keys, as they are shown.
    pub fn caps(&self) -> Vec<&str> {
        let held = [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift")];
        let key = KEYS.iter().find(|(k, _)| *k == self.key).map_or(self.key.as_str(), |(_, shown)| shown);
        held.iter().filter(|h| h.0).map(|h| h.1).chain([key]).collect()
    }

    /// What a key press can be, the best first: what the key says on the user's layout,
    /// then, if that is no letter or digit, where it is.
    pub fn of_press(event: &KeyEvent, mods: ModifiersState) -> Vec<Chord> {
        let typed = event.text.as_ref().is_some_and(|t| t.chars().any(|c| !c.is_control() && !c.is_ascii()));
        Self::of_key(&event.logical_key, event.physical_key, mods, typed)
    }

    pub fn of_key(logical: &Key, physical: PhysicalKey, mods: ModifiersState, typed: bool) -> Vec<Chord> {
        let (ctrl, alt, shift) = (mods.control_key() || mods.super_key(), mods.alt_key(), mods.shift_key());
        // Ctrl with Alt is AltGr on many layouts: what types a letter isn't a shortcut.
        if ctrl && alt && typed {
            return Vec::new();
        }
        let said = match logical {
            Key::Character(s) => {
                let mut cs = s.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
                    (Some(c), None) => KEYS
                        .iter()
                        .find(|(k, shown)| !matches!(*k, "Left" | "Right" | "Up" | "Down") && shown.chars().eq([c]))
                        .map(|(k, _)| k.to_string()),
                    _ => None,
                }
            }
            Key::Named(n) => named(*n),
            _ => None,
        };
        let letter = said.as_ref().is_some_and(|k| k.len() == 1 || matches!(logical, Key::Named(_)));
        let place = match physical {
            PhysicalKey::Code(c) if !letter => by_place(c),
            _ => None,
        };
        let of = |key| Chord { ctrl, alt, shift, key };
        let mut out: Vec<Chord> = Vec::new();
        // (`+` takes Shift on many layouts, which isn't part of the shortcut then.)
        if let Some(k @ ("Plus" | "Quote" | "Backquote")) = said.as_deref().filter(|_| shift) {
            out.push(Chord { ctrl, alt, shift: false, key: k.into() });
        }
        for c in said.into_iter().chain(place).map(of) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out.retain(Chord::is_allowed);
        out
    }
}

fn named(n: NamedKey) -> Option<String> {
    let s = match n {
        NamedKey::ArrowLeft => "Left".into(),
        NamedKey::ArrowRight => "Right".into(),
        NamedKey::ArrowUp => "Up".into(),
        NamedKey::ArrowDown => "Down".into(),
        n => format!("{n:?}"),
    };
    (KEYS.iter().any(|(k, _)| *k == s) || is_function_key(&s)).then_some(s)
}

fn by_place(c: KeyCode) -> Option<String> {
    let name = format!("{c:?}");
    let name = name.strip_prefix("Key").or(name.strip_prefix("Digit")).or(name.strip_prefix("Numpad")).unwrap_or(&name);
    let name = match name {
        "Add" => "Plus",
        "Subtract" => "Minus",
        n => n,
    };
    let one = name.len() == 1 && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    (one || KEYS.iter().any(|(k, _)| *k == name)).then(|| name.to_string())
}

/// Shortcuts of one command.
const MOST: usize = 8;

/// The shortcuts in a value, as they are kept. `None` if one of them can't be.
pub fn clean(v: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for w in v.split_whitespace() {
        let c = Chord::parse(w)?.text();
        if !out.contains(&c) {
            out.push(c);
        }
    }
    (out.len() <= MOST).then(|| out.join(" "))
}

/// The key of a command's setting.
pub fn setting(c: Command) -> String {
    format!("keys.{}", c.id())
}

/// The shortcuts of a command.
pub fn of(s: &Settings, c: Command) -> Vec<Chord> {
    if c.id().is_empty() {
        return Vec::new();
    }
    s.get(&setting(c)).split_whitespace().filter_map(Chord::parse).collect()
}

/// Its first shortcut in words (empty: it has none).
pub fn shown(s: &Settings, c: Command) -> String {
    of(s, c).first().map(|c| c.caps().join(" ")).unwrap_or_default()
}

/// The command that one of `chords` stands for.
pub fn command(s: &Settings, chords: &[Chord]) -> Option<Command> {
    chords.iter().find_map(|want| Command::ALL.iter().copied().find(|c| of(s, *c).contains(want)))
}

/// Other commands with this shortcut.
pub fn clashes(s: &Settings, c: Command, chord: &Chord) -> Vec<Command> {
    Command::ALL.iter().copied().filter(|o| *o != c && of(s, *o).contains(chord)).collect()
}

/// Gives a command a shortcut, besides those it has or (`only`) in place of them, and takes
/// it from the others.
pub fn give(s: &mut Settings, c: Command, chord: &Chord, only: bool) {
    let mut all = if only { Vec::new() } else { of(s, c) };
    if !all.contains(chord) {
        // No room: the others keep theirs.
        if all.len() >= MOST {
            return;
        }
        all.push(chord.clone());
    }
    for other in clashes(s, c, chord) {
        take(s, other, chord);
    }
    put(s, c, &all);
}

/// Takes a shortcut from a command.
pub fn take(s: &mut Settings, c: Command, chord: &Chord) {
    let rest: Vec<Chord> = of(s, c).into_iter().filter(|x| x != chord).collect();
    put(s, c, &rest);
}

fn put(s: &mut Settings, c: Command, all: &[Chord]) {
    s.set(&setting(c), &all.iter().map(Chord::text).collect::<Vec<_>>().join(" "));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(logical: &str, physical: KeyCode, mods: ModifiersState) -> Option<Command> {
        let chords = Chord::of_key(&Key::Character(logical.into()), PhysicalKey::Code(physical), mods, !logical.is_ascii());
        command(&Settings::default(), &chords)
    }

    #[test]
    fn shortcuts_are_read_and_written() {
        for s in ["Ctrl+T", "Ctrl+Alt+Shift+Delete", "F11", "Alt+Left", "Ctrl+Comma", "Shift+F5"] {
            assert_eq!(Chord::parse(s).map(|c| c.text()).as_deref(), Some(s));
        }
        for bad in ["", "T", "Shift+T", "Ctrl+", "Ctrl+Ctrl+T", "Win+T", "Ctrl+t", "Ctrl+Nope", "F99", "Tab"] {
            assert!(Chord::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(Chord::parse("Ctrl+Shift+Delete").unwrap().caps(), ["Ctrl", "Shift", "Del"]);
        assert_eq!(clean("Ctrl+T  Ctrl+T F5").as_deref(), Some("Ctrl+T F5"));
    }

    #[test]
    fn no_shortcut_is_there_twice() {
        let s = Settings::default();
        for c in Command::ALL {
            for chord in of(&s, *c) {
                assert!(clashes(&s, *c, &chord).is_empty(), "{c:?} {chord:?}");
            }
        }
    }

    #[test]
    fn keys_count_by_what_they_say_then_by_where_they_are() {
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(press("t", KeyCode::KeyT, ctrl), Some(Command::NewTab));
        // Dvorak: the key at T says Y, which opens no tab.
        assert_eq!(press("y", KeyCode::KeyT, ctrl), None);
        // Greek: it says no letter that shortcuts have.
        assert_eq!(press("τ", KeyCode::KeyT, ctrl), Some(Command::NewTab));
        // French: digits take Shift.
        assert_eq!(press("&", KeyCode::Digit1, ModifiersState::ALT), Some(Command::SwitchWorkspace(0)));
        // Brazilian: another sign is at Backslash.
        assert_eq!(press("]", KeyCode::Backslash, ctrl), Some(Command::ToggleSplit));
        // `+` with and without Shift.
        assert_eq!(press("+", KeyCode::Equal, ctrl | ModifiersState::SHIFT), Some(Command::ZoomIn));
        assert_eq!(press("=", KeyCode::Equal, ctrl), Some(Command::ZoomIn));
        assert_eq!(press("t", KeyCode::KeyT, ModifiersState::empty()), None);
        // AltGr reaches Oxide without Ctrl and Alt, and types; both of them are a shortcut.
        let mut s = Settings::default();
        s.set("keys.reload", "Ctrl+Alt+Q");
        let slash = |mods| {
            let chords = Chord::of_key(&Key::Character("/".into()), PhysicalKey::Code(KeyCode::KeyQ), mods, false);
            command(&s, &chords)
        };
        assert_eq!(slash(ModifiersState::empty()), None);
        assert_eq!(slash(ctrl | ModifiersState::ALT), Some(Command::Reload));
        // Polish: AltGr and S types a letter.
        assert_eq!(press("ś", KeyCode::KeyS, ctrl | ModifiersState::ALT), None);
    }

    #[test]
    fn a_shortcut_moves_from_one_command_to_another() {
        let mut s = Settings::default();
        let t = Chord::parse("Ctrl+T").unwrap();
        assert_eq!(clashes(&s, Command::Reload, &t), [Command::NewTab]);
        give(&mut s, Command::Reload, &t, false);
        assert_eq!(command(&s, std::slice::from_ref(&t)), Some(Command::Reload));
        assert!(of(&s, Command::NewTab).is_empty() && of(&s, Command::Reload).len() == 3);
        for c in [Command::Reload, Command::NewTab] {
            s.reset(&setting(c));
        }
        assert_eq!(command(&s, &[t]), Some(Command::NewTab));
    }
}
