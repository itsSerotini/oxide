//! Native primitives for URLs, text encodings and digests, shared by pages and workers.

use encoding_rs::{Encoding, UTF_8};
use url::{Url, quirks};

use crate::engine::{Call, Native, Result, Value};

fn parts(u: &Url) -> Value {
    Value::list([
        quirks::href(u),
        quirks::protocol(u),
        quirks::host(u),
        quirks::hostname(u),
        quirks::port(u),
        quirks::pathname(u),
        quirks::search(u),
        quirks::hash(u),
        &quirks::origin(u),
        quirks::username(u),
        quirks::password(u),
    ])
}

/// `urlParts(url, base)` → [href, protocol, host, hostname, port, pathname, search, hash,
/// origin, username, password], or `null` for an invalid URL.
fn url_parts(c: &mut Call) -> Result<Value> {
    let (input, base) = (c.str(0)?, c.str(1)?);
    let parsed = if base.is_empty() { Url::parse(&input) } else { Url::parse(&base).and_then(|b| b.join(&input)) };
    Ok(parsed.ok().as_ref().map(parts).into())
}

/// `urlSet(url, part, value)`: the setters of `URL` → the parts, or `null` if refused.
fn url_set(c: &mut Call) -> Result<Value> {
    let (url, part, value) = (c.str(0)?, c.str(1)?, c.str(2)?);
    let Ok(mut u) = Url::parse(&url) else { return Ok(Value::Null) };
    let ok = match &*part {
        "protocol" => quirks::set_protocol(&mut u, &value),
        "username" => quirks::set_username(&mut u, &value),
        "password" => quirks::set_password(&mut u, &value),
        "host" => quirks::set_host(&mut u, &value),
        "hostname" => quirks::set_hostname(&mut u, &value),
        "port" => quirks::set_port(&mut u, &value),
        "pathname" => {
            quirks::set_pathname(&mut u, &value);
            Ok(())
        }
        "search" => {
            quirks::set_search(&mut u, &value);
            Ok(())
        }
        "hash" => {
            quirks::set_hash(&mut u, &value);
            Ok(())
        }
        _ => Err(()),
    };
    Ok(ok.ok().map(|()| parts(&u)).into())
}

fn encoding(label: &str) -> Option<&'static Encoding> {
    // The replacement encoding is for pages, never for `TextDecoder`.
    Encoding::for_label_no_replacement(label.as_bytes())
}

/// `encodingName(label)`: the encoding a label means, or `null`.
fn encoding_name(c: &mut Call) -> Result<Value> {
    Ok(encoding(&c.str(0)?).map(|e| e.name().to_ascii_lowercase()).into())
}

/// `decodeText(encoding, bytes, fatal, keepBom)` → text, or `null` if `fatal` and invalid.
fn decode_text(c: &mut Call) -> Result<Value> {
    let enc = encoding(&c.str(0)?).unwrap_or(UTF_8);
    let bytes = c.bytes(1)?.unwrap_or_default();
    let (fatal, keep_bom) = (c.truthy(2), c.truthy(3));
    let mut body = &bytes[..];
    if !keep_bom
        && let Some((bom, n)) = Encoding::for_bom(body)
        && bom == enc
    {
        body = &body[n..];
    }
    let (text, bad) = enc.decode_without_bom_handling(body);
    Ok(if fatal && bad { Value::Null } else { Value::from(&*text) })
}

/// How many bytes at the end of `b` start a character the rest hasn't arrived of.
fn tail(enc: &'static Encoding, b: &[u8]) -> usize {
    if enc == UTF_8 {
        for n in 1..=3.min(b.len()) {
            let lead = b[b.len() - n];
            if lead & 0xc0 == 0x80 {
                continue;
            }
            let whole = match lead {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 1,
            };
            return if whole > n { n } else { 0 };
        }
        return 0;
    }
    if enc.is_single_byte() {
        return 0;
    }
    // Decoding as if more were to come leaves an unfinished character out; the shortest
    // tail without which nothing is left out is that character.
    let len = |b: &[u8], last: bool| {
        let mut d = enc.new_decoder_without_bom_handling();
        let mut out = String::with_capacity(d.max_utf8_buffer_length(b.len()).unwrap_or(0));
        let _ = d.decode_to_string(b, &mut out, last);
        out
    };
    let so_far = len(b, false);
    (0..=3.min(b.len())).find(|n| len(&b[..b.len() - n], true) == so_far).unwrap_or(0)
}

/// `incompleteTail(encoding, bytes)`.
fn incomplete_tail(c: &mut Call) -> Result<Value> {
    let enc = encoding(&c.str(0)?).unwrap_or(UTF_8);
    let bytes = c.bytes(1)?.unwrap_or_default();
    Ok(tail(enc, &bytes).into())
}

/// `digest(name, bytes)` → the hash, or `null` for an algorithm Web Crypto doesn't have.
fn digest(c: &mut Call) -> Result<Value> {
    use aws_lc_rs::digest as d;
    let algorithm = match &*c.str(0)? {
        "SHA-1" => &d::SHA1_FOR_LEGACY_USE_ONLY,
        "SHA-256" => &d::SHA256,
        "SHA-384" => &d::SHA384,
        "SHA-512" => &d::SHA512,
        _ => return Ok(Value::Null),
    };
    let bytes = c.bytes(1)?.unwrap_or_default();
    Ok(Value::Bytes(d::digest(algorithm, &bytes).as_ref().to_vec()))
}

pub(crate) const NATIVES: &[(&str, Native, usize)] = &[
    ("digest", digest, 2),
    ("urlParts", url_parts, 2),
    ("urlSet", url_set, 3),
    ("encodingName", encoding_name, 1),
    ("decodeText", decode_text, 4),
    ("incompleteTail", incomplete_tail, 2),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_cut_off_at_the_end_are_held_back() {
        let e = "é€😀".as_bytes();
        assert_eq!((0..=e.len()).map(|n| tail(UTF_8, &e[..n])).collect::<Vec<_>>(), [0, 1, 0, 1, 2, 0, 1, 2, 3, 0]);
        assert_eq!(tail(encoding_rs::UTF_16LE, b"a\0b"), 1);
        assert_eq!(tail(encoding_rs::UTF_16LE, &[0x3d, 0xd8]), 2);
        assert_eq!(tail(encoding_rs::SHIFT_JIS, &[0x82, 0xa0, 0x82]), 1);
        assert_eq!(tail(encoding_rs::WINDOWS_1252, &[0x82]), 0);
    }
}
