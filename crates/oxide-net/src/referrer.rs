//! `Referer`: which page a request comes from (W3C Referrer Policy). Many servers give
//! fonts, pictures and videos only to pages of their own.

use url::Url;

/// How much of its address a document tells the servers it asks. A page can choose less than
/// the usual, but never more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Referrer {
    /// All of it to its own origin, the origin to others (`strict-origin-when-cross-origin`).
    #[default]
    Usual,
    /// The origin, to everyone.
    Origin,
    /// All of it to its own origin, nothing to others.
    Own,
    Nothing,
}

impl Referrer {
    /// What a `Referrer-Policy` header or `<meta name=referrer>` asks for: the last word that
    /// is known counts.
    pub fn parse(s: &str) -> Option<Self> {
        s.split(',').rev().find_map(|w| match w.trim().to_ascii_lowercase().as_str() {
            "no-referrer" | "never" => Some(Self::Nothing),
            "same-origin" => Some(Self::Own),
            "origin" | "strict-origin" => Some(Self::Origin),
            "no-referrer-when-downgrade"
            | "origin-when-cross-origin"
            | "origin-when-crossorigin"
            | "strict-origin-when-cross-origin"
            | "unsafe-url"
            | "default"
            | "always" => Some(Self::Usual),
            _ => None,
        })
    }

    /// The header of a request by the document at `from` to `to`.
    pub fn header(self, from: &Url, to: &Url) -> Option<String> {
        if !matches!(from.scheme(), "http" | "https") || from.scheme() == "https" && to.scheme() != "https" {
            return None;
        }
        let same = from.origin() == to.origin();
        match self {
            Self::Nothing => None,
            Self::Own if !same => None,
            Self::Usual | Self::Own if same => {
                let mut u = from.clone();
                u.set_fragment(None);
                let _ = u.set_username("");
                let _ = u.set_password(None);
                Some(u.into())
            }
            _ => Some(from.origin().ascii_serialization() + "/"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn others_learn_the_origin_at_most() {
        let u = |s: &str| Url::parse(s).unwrap();
        let page = u("https://me:pw@a.test/x?q=1#here");
        let header = |policy: &str, to: &str| Referrer::parse(policy).unwrap_or_default().header(&page, &u(to)).unwrap_or_default();
        for policy in ["", "unsafe-url", "no-referrer, strict-origin-when-cross-origin", "origin, what"] {
            let own = if policy.starts_with("origin,") { "https://a.test/" } else { "https://a.test/x?q=1" };
            assert_eq!(header(policy, "https://a.test/f"), own, "{policy}");
            assert_eq!(header(policy, "https://b.test/f"), "https://a.test/", "{policy}");
            assert_eq!(header(policy, "http://a.test/f"), "", "{policy}");
        }
        assert_eq!((header("same-origin", "https://b.test/"), header("no-referrer", "https://a.test/")), (String::new(), String::new()));
        assert_eq!(Referrer::Usual.header(&u("file:///c:/secret"), &page), None);
    }
}
