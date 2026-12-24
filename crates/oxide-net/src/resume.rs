//! Going on with a file that came only in part (RFC 9110 §13.1.5, §14).
//!
//! Two parts are joined only if the server vouches that they are of the same file: the
//! request says which version the first part is of (`If-Range`), and the answer has to be
//! exactly the rest of that version, from the same place. Anything else counts as another
//! file, which is had from its start.

use http::{StatusCode, header};
use url::Url;

use crate::client::{Request, Response};

/// How much older than its answer a file must be for its date to name one version of it: it
/// could otherwise have changed again within the same second. (§8.8.2.2; clocks differ.)
const SETTLED: i64 = 60;
/// Longer ones aren't kept.
const MAX_VALIDATOR: usize = 512;

/// What names one version of a file: a strong `ETag`, or the time it last changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validator(String);

impl Validator {
    /// Reads one that was kept. Only what [`Validator::of`] can give is one.
    pub fn parse(s: &str) -> Option<Self> {
        let tag = s.len() >= 2 && s.starts_with('"') && s.ends_with('"') && !s[1..s.len() - 1].contains('"');
        let clean = s.len() <= MAX_VALIDATOR && s.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
        (clean && (tag || http_date(s).is_some())).then(|| Self(s.to_string()))
    }

    /// Of an answer that has all of a file. `None`: nothing in it is good for that.
    pub fn of(head: &Response) -> Option<Self> {
        // (A weak tag says that two files mean the same, not that they are the same.)
        if let Some(tag) = text(head, header::ETAG).filter(|t| !t.starts_with("W/")) {
            return Self::parse(tag);
        }
        let changed = text(head, header::LAST_MODIFIED)?;
        let now = http_date(text(head, header::DATE)?)?;
        (http_date(changed)? <= now - SETTLED).then(|| Self::parse(changed)).flatten()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether an answer is of this version.
    fn is_of(&self, head: &Response) -> bool {
        if self.0.starts_with('"') {
            // It has to be there (§15.3.7).
            text(head, header::ETAG) == Some(&self.0)
        } else {
            text(head, header::LAST_MODIFIED).is_none_or(|d| d == self.0)
        }
    }
}

/// A file of which the start is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partial {
    pub validator: Validator,
    /// The address that gave it, after all redirects: [`place_of`].
    pub place: String,
    /// So many bytes are there.
    pub have: u64,
    /// So many it has, if that was known.
    pub total: Option<u64>,
}

/// Where a file comes from, to tell whether it is still the same place: without the query,
/// which is new each time where addresses are signed, and holds what is secret of them.
pub fn place_of(url: &Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

impl Partial {
    /// What is needed to go on with a file later, from the answer that began it.
    /// `encoded`: its bytes aren't those of the file.
    pub fn of(head: &Response, total: Option<u64>, encoded: bool) -> Option<Self> {
        let refuses = text(head, header::ACCEPT_RANGES).is_some_and(|v| v.eq_ignore_ascii_case("none"));
        if head.status != StatusCode::OK || encoded || refuses {
            return None;
        }
        Some(Self { validator: Validator::of(head)?, place: place_of(&head.url), have: 0, total })
    }

    /// Asks for the rest only, or for all if it is another file by now.
    pub fn ask(&self, mut req: Request) -> Request {
        req.browser_headers.push(("range".into(), format!("bytes={}-", self.have)));
        req.browser_headers.push(("if-range".into(), self.validator.0.clone()));
        req
    }

    /// Whether an answer is the rest of this very file: its length then.
    pub fn goes_on(&self, head: &Response) -> Option<u64> {
        if head.status != StatusCode::PARTIAL_CONTENT || place_of(&head.url) != self.place || !self.validator.is_of(head) {
            return None;
        }
        let (first, last, total) = content_range(text(head, header::CONTENT_RANGE)?)?;
        let right = first == self.have && last.checked_add(1) == Some(total) && self.total.is_none_or(|t| t == total);
        let sent = text(head, header::CONTENT_LENGTH).and_then(|v| v.parse::<u64>().ok());
        (right && sent.is_none_or(|n| n == total - first)).then_some(total)
    }
}

fn text(head: &Response, name: header::HeaderName) -> Option<&str> {
    let mut all = head.headers.get_all(name).iter();
    let one = all.next()?.to_str().ok()?.trim();
    // Said twice, it says nothing.
    all.next().is_none().then_some(one)
}

/// `bytes 100-199/200`.
fn content_range(v: &str) -> Option<(u64, u64, u64)> {
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u64>().ok()).flatten();
    let (unit, rest) = v.split_once(' ')?;
    let (range, total) = rest.trim().split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let (first, last, total) = (number(first)?, number(last)?, number(total)?);
    (unit.eq_ignore_ascii_case("bytes") && first <= last && last < total).then_some((first, last, total))
}

/// `Sun, 06 Nov 1994 08:49:37 GMT` in seconds since 1970.
fn http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (_, s) = s.split_once(", ")?;
    let mut parts = s.split(' ');
    let mut next = || parts.next();
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<i64>().ok()).flatten();
    let day = number(next()?)?;
    let month = next()?;
    let month = MONTHS.iter().position(|m| *m == month)? as i64 + 1;
    let year = number(next()?)?;
    let mut time = next()?.splitn(3, ':').map(number);
    let (h, m, sec) = (time.next()??, time.next()??, time.next()??);
    let fits = (1..=31).contains(&day) && (1970..=9999).contains(&year) && h < 24 && m < 60 && sec <= 60;
    if !fits || next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    // Days since 1970, in years that begin in March.
    let (y, m0) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m0 * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + h * 3600 + m * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "Sun, 06 Nov 1994 08:49:37 GMT";

    fn head(status: u16, headers: &[(&str, &str)]) -> Response {
        let mut r = Response::synthetic(Url::parse("https://files.test/a/b.zip?sig=1").unwrap(), "application/zip", Vec::new());
        r.status = StatusCode::from_u16(status).unwrap();
        for (k, v) in headers {
            r.headers.append(header::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        r
    }

    #[test]
    fn dates_are_read() {
        assert_eq!(http_date(OLD), Some(784_111_777));
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(http_date("Tue, 29 Feb 2000 12:00:00 GMT"), Some(951_825_600));
        for bad in [
            "",
            "yesterday",
            "Sun, 06 Nov 1994 08:49:37",
            "Sun, 6 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:37 GMT x",
            "x, -1 Jan 1994 1:1:1 GMT",
        ] {
            assert_eq!(http_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_what_names_one_version_counts() {
        let of = |h: &[(&str, &str)]| Validator::of(&head(200, h)).map(|v| v.0);
        assert_eq!(of(&[("etag", "\"v1\""), ("last-modified", OLD)]).as_deref(), Some("\"v1\""));
        assert_eq!(of(&[("etag", "W/\"v1\"")]), None);
        assert_eq!(of(&[("etag", "\"a\""), ("etag", "\"b\"")]), None);
        assert_eq!(of(&[("etag", "v1")]), None);
        // A date alone counts if the file wasn't changed just now.
        assert_eq!(of(&[("last-modified", OLD)]), None, "nobody knows when the answer is from");
        assert_eq!(of(&[("last-modified", OLD), ("date", "Sun, 06 Nov 1994 08:49:40 GMT")]), None);
        let settled = [("last-modified", OLD), ("date", "Sun, 06 Nov 1994 09:49:37 GMT")];
        assert_eq!(of(&settled).as_deref(), Some(OLD));
        assert_eq!(of(&[settled[0], settled[1], ("etag", "W/\"v1\"")]).as_deref(), Some(OLD));
        for bad in ["", "\"", "\"a\"b\"", "\"a\r\nx: y\"", "now"] {
            assert_eq!(Validator::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn some_files_cannot_go_on() {
        let tag = ("etag", "\"v1\"");
        assert!(Partial::of(&head(200, &[tag]), Some(9), false).is_some());
        assert!(Partial::of(&head(200, &[tag]), Some(9), true).is_none(), "compressed");
        assert!(Partial::of(&head(206, &[tag]), Some(9), false).is_none());
        assert!(Partial::of(&head(200, &[tag, ("accept-ranges", "none")]), Some(9), false).is_none());
        assert!(Partial::of(&head(200, &[]), Some(9), false).is_none());
    }

    #[test]
    fn only_the_rest_of_the_same_file_goes_on() {
        let p = Partial { have: 100, ..Partial::of(&head(200, &[("etag", "\"v1\"")]), Some(200), false).unwrap() };
        let (tag, range) = (("etag", "\"v1\""), ("content-range", "bytes 100-199/200"));
        assert_eq!(p.goes_on(&head(206, &[tag, range])), Some(200));
        assert_eq!(p.goes_on(&head(206, &[tag, range, ("content-length", "100")])), Some(200));
        let bad: &[(u16, &[(&str, &str)])] = &[
            (200, &[tag, range]),
            (416, &[tag, ("content-range", "bytes */200")]),
            (206, &[tag]),
            (206, &[range]),
            (206, &[("etag", "\"v2\""), range]),
            (206, &[("etag", "W/\"v1\""), range]),
            (206, &[tag, ("content-range", "bytes 0-199/200")]),
            (206, &[tag, ("content-range", "bytes 101-199/200")]),
            (206, &[tag, ("content-range", "bytes 100-150/200")]),
            (206, &[tag, ("content-range", "bytes 100-299/300")]),
            (206, &[tag, ("content-range", "bytes 100-199/*")]),
            (206, &[tag, ("content-range", "bytes 100-18446744073709551615/200")]),
            (206, &[tag, ("content-range", "items 100-199/200")]),
            (206, &[tag, range, range]),
            (206, &[tag, range, ("content-length", "50")]),
        ];
        for (status, headers) in bad {
            assert_eq!(p.goes_on(&head(*status, headers)), None, "{status} {headers:?}");
        }
        // From elsewhere, though it calls its version the same. (Another signature is no other place.)
        let mut other = head(206, &[tag, range]);
        other.url = Url::parse("https://files.test/a/b.zip?sig=2").unwrap();
        assert!(p.goes_on(&other).is_some());
        for url in ["https://mirror.test/a/b.zip", "https://files.test/a/c.zip", "http://files.test/a/b.zip"] {
            other.url = Url::parse(url).unwrap();
            assert_eq!(p.goes_on(&other), None, "{url}");
        }
        let dated = Partial { validator: Validator::parse(OLD).unwrap(), ..p };
        assert!(dated.goes_on(&head(206, &[range])).is_some());
        assert!(dated.goes_on(&head(206, &[range, ("last-modified", OLD)])).is_some());
        assert!(dated.goes_on(&head(206, &[range, ("last-modified", "Sun, 06 Nov 1994 08:49:38 GMT")])).is_none());
    }
}
