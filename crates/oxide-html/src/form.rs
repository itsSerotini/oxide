//! Form-control state that is not part of the DOM tree: the "dirty" values of text
//! fields (what the user typed or a script assigned to `.value`), plus the focused
//! element and its caret. The page thread owns it; layout reads it to draw values and
//! the caret.

use std::collections::HashMap;

use crate::{Document, NodeId};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormState {
    /// Values that differ from the default (`value` attribute / textarea text).
    pub values: HashMap<NodeId, String>,
    /// The focused element (any focusable element, not only text fields).
    pub focus: Option<NodeId>,
    /// Caret position in the focused field, in chars.
    pub caret: usize,
    /// The other end of the focused field's selection (`None`: nothing selected).
    #[serde(default)]
    pub anchor: Option<usize>,
    /// Text being composed with an input method (IME), shown at the caret until it's
    /// committed.
    #[serde(default)]
    pub preedit: Option<String>,
}

impl FormState {
    /// The current value of a text control: its dirty value, else its default.
    pub fn value(&self, doc: &Document, n: NodeId) -> String {
        if let Some(v) = self.values.get(&n) {
            return v.clone();
        }
        default_value(doc, n)
    }

    /// The selected range (start, end) in `n`, if it's focused and has a selection.
    pub fn selection_in(&self, n: NodeId) -> Option<(usize, usize)> {
        let a = self.anchor.filter(|_| self.focus == Some(n))?;
        (a != self.caret).then(|| (a.min(self.caret), a.max(self.caret)))
    }

    /// The caret if `n` is the focused element.
    pub fn caret_in(&self, n: NodeId) -> Option<usize> {
        (self.focus == Some(n)).then_some(self.caret)
    }
}

/// For an `<input>` of a date or time type: how a value is written.
pub fn date_format(doc: &Document, n: NodeId) -> Option<&'static str> {
    let e = doc.element(n).filter(|e| &*e.name == "input")?;
    Some(match e.attr("type")?.to_ascii_lowercase().as_str() {
        "date" => "yyyy-mm-dd",
        "time" => "hh:mm",
        "month" => "yyyy-mm",
        "week" => "yyyy-Www",
        "datetime-local" => "yyyy-mm-ddThh:mm",
        _ => return None,
    })
}

/// What scripts and the form get for a date or time field's text: the value it stands
/// for, or nothing while that's incomplete or no such date.
pub fn date_value(format: &str, text: &str) -> String {
    let number = |s: &str, digits: usize| (s.len() == digits && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u32>().ok())?;
    let year = |s: &str| number(s, s.len().max(4)).filter(|&y| y > 0);
    let leap = |y: u32| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let month = |s: &str| {
        let (y, m) = s.split_once('-')?;
        Some((year(y)?, number(m, 2).filter(|m| (1..=12).contains(m))?))
    };
    let date = |s: &str| {
        let (ym, d) = s.rsplit_once('-')?;
        let (y, m) = month(ym)?;
        let days = match m {
            2 => 28 + u32::from(leap(y)),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        number(d, 2).filter(|d| (1..=days).contains(d))
    };
    let time = |s: &str| {
        let mut parts = s.split(':');
        let (h, m, seconds) = (parts.next()?, parts.next()?, parts.next());
        let whole = seconds.map(|s| s.split_once('.').map_or((s, "0"), |(s, f)| (s, f)));
        let fits = number(h, 2)? < 24
            && number(m, 2)? < 60
            && parts.next().is_none()
            && whole.is_none_or(|(s, f)| number(s, 2).is_some_and(|s| s < 60) && f.len() <= 3 && number(f, f.len().max(1)).is_some());
        fits.then_some(0)
    };
    let week = |s: &str| {
        let (y, w) = s.split_once("-W")?;
        let y = year(y)?;
        // Years starting on a Thursday, and leap years on a Wednesday, have 53 weeks.
        let first = (y - 1) as u64;
        let weekday = (first + first / 4 - first / 100 + first / 400) % 7; // of 1 January, 0 = Monday
        let weeks = 52 + u32::from(weekday == 3 || (weekday == 2 && leap(y)));
        number(w, 2).filter(|w| (1..=weeks).contains(w))
    };
    let ok = match format {
        "yyyy-mm-dd" => date(text).is_some(),
        "hh:mm" => time(text).is_some(),
        "yyyy-mm" => month(text).is_some(),
        "yyyy-Www" => week(text).is_some(),
        _ => match text.split_once(['T', ' ']) {
            Some((d, t)) if date(d).is_some() && time(t).is_some() => return format!("{d}T{t}"),
            _ => false,
        },
    };
    if ok { text.to_string() } else { String::new() }
}

/// The value a control has before anyone types into it.
pub fn default_value(doc: &Document, n: NodeId) -> String {
    match doc.element(n) {
        Some(e) if &*e.name == "textarea" => doc.text_content(n),
        Some(e) => e.attr("value").unwrap_or("").to_string(),
        None => String::new(),
    }
}

/// Whether `n` is an editable text control (`<textarea>` or a text-like `<input>`).
pub fn is_text_field(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.attr("disabled").is_some() || e.attr("readonly").is_some() {
        return false;
    }
    match &*e.name {
        "textarea" => true,
        "input" => matches!(
            e.attr("type").map(str::to_ascii_lowercase).as_deref(),
            None | Some(
                "" | "text"
                    | "search"
                    | "email"
                    | "url"
                    | "tel"
                    | "password"
                    | "number"
                    | "date"
                    | "time"
                    | "month"
                    | "week"
                    | "datetime-local"
            )
        ),
        _ => false,
    }
}

/// Whether `n` can take focus by click or Tab (simplified HTML focusability).
pub fn is_focusable(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.attr("disabled").is_some() || !doc.is_connected(n) {
        return false;
    }
    if let Some(t) = e.attr("tabindex") {
        return t.trim().parse::<i32>().is_ok_and(|i| i >= 0) || !matches!(&*e.name, "div" | "span");
    }
    match &*e.name {
        "a" | "area" => e.attr("href").is_some(),
        "input" => !e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
        "button" | "select" | "textarea" | "summary" | "iframe" => true,
        _ => e.attr("contenteditable").is_some_and(|v| v.is_empty() || v.eq_ignore_ascii_case("true")),
    }
}

/// The text shown for a password field.
pub fn mask(value: &str) -> String {
    "•".repeat(value.chars().count())
}

/// Whether `n` is a password input (its value is drawn masked).
pub fn is_password(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| &*e.name == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password")))
}

#[cfg(test)]
mod date_tests {
    use super::date_value;

    #[test]
    fn only_whole_dates_and_times_are_values() {
        let ok = [
            ("yyyy-mm-dd", "2024-02-29"),
            ("hh:mm", "09:30"),
            ("hh:mm", "09:30:05.25"),
            ("yyyy-mm", "2026-12"),
            ("yyyy-Www", "2026-W53"),
            ("yyyy-mm-ddThh:mm", "2026-01-31T23:59"),
        ];
        for (format, text) in ok {
            assert_eq!(date_value(format, text), text);
        }
        assert_eq!(date_value("yyyy-mm-ddThh:mm", "2026-01-31 23:59"), "2026-01-31T23:59");
        let bad = [
            ("yyyy-mm-dd", "2023-02-29"),
            ("yyyy-mm-dd", "2026-1-01"),
            ("yyyy-mm-dd", ""),
            ("hh:mm", "24:00"),
            ("hh:mm", "9:3"),
            ("hh:mm", "09:30:05."),
            ("yyyy-mm", "2026-13"),
            ("yyyy-Www", "2025-W53"),
            ("yyyy-mm-ddThh:mm", "2026-01-31"),
        ];
        for (format, text) in bad {
            assert_eq!(date_value(format, text), "", "{text}");
        }
    }
}
