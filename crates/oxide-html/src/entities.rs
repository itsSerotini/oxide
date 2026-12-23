//! Character references: numeric ones (with the Windows-1252 remapping the standard
//! requires for 0x80–0x9F) and all 2,231 named ones (`entities.txt`, the standard's table).

use std::collections::HashMap;
use std::sync::OnceLock;

/// Names as they may follow `&`: with their `;`, and without where that's allowed.
fn named() -> &'static HashMap<&'static str, String> {
    static TABLE: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let chars = |v: &str| v.split(' ').filter_map(|c| char::from_u32(u32::from_str_radix(c, 16).ok()?)).collect();
        include_str!("entities.txt").lines().filter_map(|l| l.split_once('\t')).map(|(name, v)| (name, chars(v))).collect()
    })
}

/// The longest name.
const MAX_NAME: usize = 32;

/// The replacement for a numeric reference, per the spec's table.
pub fn numeric(code: u32) -> char {
    const C1: [u32; 32] = [
        0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90,
        0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
    ];
    let code = match code {
        0 => 0xFFFD,
        0x80..=0x9F => C1[(code - 0x80) as usize],
        0xD800..=0xDFFF => 0xFFFD,
        c if c > 0x10FFFF => 0xFFFD,
        c => c,
    };
    char::from_u32(code).unwrap_or('\u{FFFD}')
}

/// Decodes a reference starting just after `&` in `s`. Returns the replacement and the
/// number of bytes consumed (excluding `&`), or `None` to leave the `&` literal.
pub fn decode(s: &str, in_attribute: bool) -> Option<(Replacement, usize)> {
    let b = s.as_bytes();
    if b.first() == Some(&b'#') {
        let (hex, start) = match b.get(1) {
            Some(b'x' | b'X') => (true, 2),
            _ => (false, 1),
        };
        let digits = b[start..].iter().take_while(|c| if hex { c.is_ascii_hexdigit() } else { c.is_ascii_digit() }).count();
        if digits == 0 {
            return None;
        }
        let text = &s[start..start + digits];
        let code = u32::from_str_radix(text, if hex { 16 } else { 10 }).unwrap_or(u32::MAX);
        let mut used = start + digits;
        if b.get(used) == Some(&b';') {
            used += 1;
        }
        return Some((Replacement::Char(numeric(code)), used));
    }
    let len = b.iter().take_while(|c| c.is_ascii_alphanumeric()).count().min(MAX_NAME);
    let table = named();
    if b.get(len) == Some(&b';')
        && let Some(r) = table.get(&s[..=len])
    {
        return Some((Replacement::Str(r), len + 1));
    }
    // Old names also work without a semicolon, the longest first (`&copy2024`).
    let (end, r) = (2..=len).rev().find_map(|end| table.get(&s[..end]).map(|r| (end, r)))?;
    // In attributes, `&amp=` and `&ampx` stay as they are.
    if in_attribute && b.get(end).is_some_and(|c| *c == b'=' || c.is_ascii_alphanumeric()) {
        return None;
    }
    Some((Replacement::Str(r), end))
}

pub enum Replacement {
    Char(char),
    Str(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(named().len(), 2231);
        assert!(named().keys().all(|k| k.len() <= MAX_NAME + 1));
        let text = |s: &str, attr| match decode(s, attr) {
            Some((Replacement::Str(r), n)) => format!("{r}{}", &s[n..]),
            _ => format!("&{s}"),
        };
        assert_eq!(text("Gopf;x", false), "𝔾x");
        assert_eq!(text("notit;", false), "¬it;");
        assert_eq!(text("notin;", false), "∉");
        assert_eq!(text("copy=1", true), "&copy=1");
        assert_eq!(text("Gopf", false), "&Gopf");
    }

    #[test]
    fn numeric_c1_remap() {
        assert_eq!(numeric(0x80), '€');
        assert_eq!(numeric(0x41), 'A');
        assert_eq!(numeric(0), '\u{FFFD}');
    }
}
