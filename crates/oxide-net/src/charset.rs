//! Character-encoding detection (BOM → Content-Type → `<meta>` prescan → UTF-8).

use encoding_rs::{Encoding, UTF_8};
#[cfg(test)]
use encoding_rs::WINDOWS_1252;

/// Extracts `charset=` from a Content-Type value.
pub fn charset_from_content_type(ct: &str) -> Option<&'static Encoding> {
    ct.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case("charset").then(|| v.trim().trim_matches(['"', '\'']))
            .and_then(|label| Encoding::for_label(label.as_bytes()))
    })
}

/// A simplified version of the HTML "prescan a byte stream" algorithm: looks for
/// `<meta charset=…>` or `<meta http-equiv content="…charset=…">` in the first 1024 bytes.
pub fn prescan_meta(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = &bytes[..bytes.len().min(1024)];
    let lower: Vec<u8> = head.iter().map(u8::to_ascii_lowercase).collect();
    let mut i = 0;
    while let Some(pos) = find(&lower[i..], b"<meta") {
        let start = i + pos;
        let end = lower[start..].iter().position(|&b| b == b'>').map_or(lower.len(), |e| start + e);
        let tag = &lower[start..end];
        if let Some(c) = find(tag, b"charset") {
            let rest = &tag[c + 7..];
            let rest = rest.iter().skip_while(|b| b.is_ascii_whitespace()).copied().collect::<Vec<_>>();
            if let Some(rest) = rest.strip_prefix(b"=") {
                let label: Vec<u8> = rest
                    .iter()
                    .skip_while(|b| b.is_ascii_whitespace() || **b == b'"' || **b == b'\'')
                    .take_while(|b| !(b.is_ascii_whitespace() || **b == b'"' || **b == b'\'' || **b == b';' || **b == b'/'))
                    .copied()
                    .collect();
                if let Some(enc) = Encoding::for_label(&label) {
                    // A document can't declare itself UTF-16 from inside an ASCII-compatible stream.
                    return Some(if enc.is_single_byte() || enc == UTF_8 { enc } else { UTF_8 });
                }
            }
        }
        i = end;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Decodes a response body as text, following the HTML encoding-sniffing order.
pub fn decode(bytes: &[u8], content_type: Option<&str>, is_html: bool) -> (String, &'static Encoding) {
    let enc = Encoding::for_bom(bytes)
        .map(|(e, _)| e)
        .or_else(|| content_type.and_then(charset_from_content_type))
        .or_else(|| if is_html { prescan_meta(bytes) } else { None })
        .unwrap_or(UTF_8);
    let (text, used, _had_errors) = enc.decode(bytes);
    (text.into_owned(), used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_charset() {
        assert_eq!(charset_from_content_type("text/html; charset=ISO-8859-1"), Some(WINDOWS_1252));
        assert_eq!(charset_from_content_type("text/html"), None);
    }

    #[test]
    fn meta_prescan() {
        assert_eq!(prescan_meta(b"<html><head><meta charset=\"windows-1252\">"), Some(WINDOWS_1252));
        assert_eq!(
            prescan_meta(b"<meta http-equiv=Content-Type content='text/html; charset=utf-8'>"),
            Some(UTF_8)
        );
    }

    #[test]
    fn decodes_latin1() {
        let (s, _) = decode(b"caf\xe9", Some("text/plain; charset=latin1"), false);
        assert_eq!(s, "café");
    }
}
