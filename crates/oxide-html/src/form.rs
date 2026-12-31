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
        sanitize(doc, n, self.values.get(&n).cloned().unwrap_or_else(|| default_value(doc, n)))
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

/// Whether `n` is out of reach for the user: it, or something around it, is `inert`.
pub fn is_inert(doc: &Document, n: NodeId) -> bool {
    let up = |n: &NodeId| doc.node(*n).parent.or_else(|| doc.shadow_host(*n));
    std::iter::successors(Some(n), up).any(|n| doc.element(n).is_some_and(|e| e.attr("inert").is_some()))
}

/// Whether keys do more in a control than text editing and activation (`forms.js` has them).
pub fn has_own_keys(doc: &Document, n: NodeId) -> bool {
    let own = |t: String| matches!(&*t, "range" | "file" | "color" | "date" | "time" | "month" | "week" | "datetime-local");
    list_rows(doc, n).is_some() || input_type(doc, n).is_some_and(own)
}

/// Whether `n` can take focus by click or Tab (simplified HTML focusability).
pub fn is_focusable(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else { return false };
    if e.attr("disabled").is_some() || !doc.is_connected(n) || is_inert(doc, n) {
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

/// The type of an `<input>`, in lower case.
pub fn input_type(doc: &Document, n: NodeId) -> Option<String> {
    let e = doc.element(n).filter(|e| &*e.name == "input")?;
    Some(e.attr("type").map_or_else(|| "text".to_string(), str::to_ascii_lowercase))
}

/// A "valid floating-point number" (HTML §2.3.4.3).
pub fn number(text: &str) -> Option<f64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let starts = digits.starts_with(|c: char| c.is_ascii_digit() || c == '.');
    let plain = text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
    (starts && plain && !text.ends_with('.') && !text.contains(".e") && !text.contains(".E"))
        .then(|| text.parse::<f64>().ok())
        .flatten()
        .filter(|v| v.is_finite())
}

/// What a slider goes through. Every number is finite, and `min <= max`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slider {
    pub min: f64,
    pub max: f64,
    /// `None`: any value will do.
    pub step: Option<f64>,
    /// Steps are counted from here.
    base: f64,
    /// How many digits after the point its values have.
    digits: usize,
}

impl Slider {
    fn of(attr: &dyn Fn(&str) -> Option<String>) -> Self {
        let get = |name: &str| attr(name).and_then(|v| number(v.trim()));
        let min = get("min").unwrap_or(0.0);
        let max = get("max").unwrap_or(100.0).max(min);
        let step_text = attr("step").unwrap_or_default();
        let any = step_text.trim().eq_ignore_ascii_case("any");
        let step = number(step_text.trim()).filter(|s| *s > 0.0);
        let base = get("min").or_else(|| get("value")).unwrap_or(0.0);
        let digits_of = |v: f64| format!("{v}").split_once('.').map_or(0, |(_, d)| d.len());
        let digits = digits_of(step.unwrap_or(1.0)).max(digits_of(base)).min(17);
        Self { min, max, step: if any { None } else { Some(step.unwrap_or(1.0)) }, base, digits }
    }

    /// The value it can have that is closest to `v`.
    pub fn fit(&self, v: f64) -> f64 {
        let v = if v.is_finite() { v.clamp(self.min, self.max) } else { self.min };
        // Steps too small to be told apart are none.
        let Some(step) = self.step.filter(|s| *s > 1e-12 * v.abs().max(self.base.abs()).max(1.0)) else { return v };
        let place = |n: f64| self.base + n * step;
        let n = ((v - self.base) / step + 0.5).floor();
        let n = if place(n) > self.max { ((self.max - self.base) / step).floor() } else { n };
        let n = if place(n) < self.min { ((self.min - self.base) / step).ceil() } else { n };
        let at = place(n);
        if at.is_finite() && (self.min..=self.max).contains(&at) { at } else { v }
    }

    /// Where a value is on the way from `min` to `max` (0 to 1).
    pub fn place(&self, v: f64) -> f64 {
        // (Halves: the difference of two huge numbers may be none.)
        let whole = self.max / 2.0 - self.min / 2.0;
        if whole > 0.0 { ((v / 2.0 - self.min / 2.0) / whole).clamp(0.0, 1.0) } else { 0.0 }
    }

    pub fn write(&self, v: f64) -> String {
        if self.step.is_none() {
            return format!("{v}");
        }
        let text = format!("{v:.*}", self.digits);
        let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
        if text == "-0" { "0".into() } else { text.to_string() }
    }
}

/// What a `<progress>` or `<meter>` shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gauge {
    /// How far along it is, from 0 to 1 (`None`: nobody knows).
    pub place: Option<f32>,
    /// Of a `<meter>`: how good that is, 0 for the best and 2 for the worst.
    pub worse: Option<u8>,
}

pub fn gauge(doc: &Document, n: NodeId) -> Option<Gauge> {
    let e = doc.element(n)?;
    let of = |name: &str| e.attr(name).and_then(number);
    if &*e.name == "progress" {
        let max = of("max").filter(|m| *m > 0.0).unwrap_or(1.0);
        return Some(Gauge { place: of("value").map(|v| (v / max).clamp(0.0, 1.0) as f32), worse: None });
    }
    if &*e.name != "meter" {
        return None;
    }
    let min = of("min").unwrap_or(0.0);
    let max = of("max").unwrap_or(1.0).max(min);
    let value = of("value").unwrap_or(0.0).clamp(min, max);
    let low = of("low").unwrap_or(min).clamp(min, max);
    let high = of("high").unwrap_or(max).clamp(low, max);
    let best = of("optimum").unwrap_or((min + max) / 2.0).clamp(min, max);
    let part = |v: f64| if v < low { 0i32 } else { 1 + i32::from(v > high) };
    let place = if max > min { ((value - min) / (max - min)) as f32 } else { 0.0 };
    Some(Gauge { place: Some(place), worse: Some((part(value) - part(best)).unsigned_abs() as u8) })
}

/// The range of an `<input type=range>`.
pub fn slider(doc: &Document, n: NodeId) -> Option<Slider> {
    let e = doc.element(n)?;
    (input_type(doc, n)? == "range").then(|| Slider::of(&|name| e.attr(name).map(str::to_string)))
}

/// What a control can have of the text it was given (HTML, "value sanitization").
pub fn sanitize(doc: &Document, n: NodeId, text: String) -> String {
    match input_type(doc, n).as_deref() {
        Some("range") => {
            let Some(s) = slider(doc, n) else { return text };
            let middle = s.min + (s.max / 2.0 - s.min / 2.0);
            s.write(s.fit(number(text.trim()).unwrap_or(middle)))
        }
        Some("color") => match text.trim().strip_prefix('#') {
            Some(h) if h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()) => format!("#{}", h.to_ascii_lowercase()),
            _ => "#000000".into(),
        },
        _ => text,
    }
}

/// Whether a `<select>` is a list that stays open, and how many lines of it show.
pub fn list_rows(doc: &Document, n: NodeId) -> Option<u32> {
    let e = doc.element(n).filter(|e| &*e.name == "select")?;
    let size = e.attr("size").and_then(|s| s.trim().parse::<u32>().ok()).filter(|s| *s > 0);
    let multiple = e.attr("multiple").is_some();
    (multiple || size.is_some_and(|s| s > 1)).then(|| size.unwrap_or(4).min(1000))
}

#[cfg(test)]
mod number_tests {
    use super::*;

    fn value(input: &str) -> String {
        let d = crate::parse(input);
        let n = d.find_element("input").unwrap();
        FormState::default().value(&d, n)
    }

    #[test]
    fn sliders_and_colours_only_have_values_they_can() {
        let range = |attrs: &str| value(&format!("<input type=range {attrs}>"));
        for (attrs, want) in [
            ("", "50"),
            ("value=7", "7"),
            ("value=x", "50"),
            ("value=1000", "100"),
            ("value=-4 min=-10", "-4"),
            ("min=10 max=5", "10"),
            ("min=0 max=5 value=3.4", "3"),
            ("min=0 max=5 value=3.5", "4"),
            // Without a `min`, steps count from the value it starts with.
            ("max=5 value=3.4", "3.4"),
            ("min=0 max=1 step=0.1 value=0.3", "0.3"),
            ("min=0 max=1 step=0.1 value=0.72", "0.7"),
            ("min=1 max=10 step=4 value=10", "9"),
            ("step=any value=1.234", "1.234"),
            ("min=0 step=0 value=2.2", "2"),
            ("min=0 step=-1 value=2.2", "2"),
            ("min=nan max=inf step=nan value=20", "20"),
            // Nothing a page writes takes long, or isn't a number.
            ("min=0 step=1e-300 value=3", "3"),
            ("min=0 step=1e300 value=3", "0"),
            ("min=-1e308 max=1e308 step=any", "0"),
        ] {
            assert_eq!(range(attrs), want, "{attrs}");
        }
        for (min, max, step) in [("-1e308", "1e308", "1e-308"), ("1e308", "1.1e308", "1"), ("0", "1e-320", "1e-323"), ("-0", "0", "1")] {
            let d = crate::parse(&format!("<input type=range min={min} max={max} step={step}>"));
            let s = slider(&d, d.find_element("input").unwrap()).unwrap();
            for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, 1e308, -1e308, 1e-320] {
                let at = s.fit(v);
                assert!(at.is_finite() && (s.min..=s.max).contains(&at) && (0.0..=1.0).contains(&s.place(at)), "{min} {max} {step} {v}");
                assert!(s.write(at).len() < 400);
            }
        }
        assert_eq!(value("<input type=color value='#AABBCC'>"), "#aabbcc");
        for bad in ["", "red", "#abc", "#12345g", "#1234567"] {
            assert_eq!(value(&format!("<input type=color value='{bad}'>")), "#000000");
        }
    }

    #[test]
    fn numbers_are_written_as_html_has_them() {
        for (t, v) in [("1", 1.0), ("-1.5", -1.5), (".5", 0.5), ("1e2", 100.0), ("1E-2", 0.01)] {
            assert_eq!(number(t), Some(v), "{t}");
        }
        for t in ["", "+1", "1.", "nan", "inf", "0x1", "1e999", "--1", "1.e2", " 1", "e5"] {
            assert_eq!(number(t), None, "{t}");
        }
    }
}
