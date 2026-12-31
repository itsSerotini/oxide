//! What servers answered to CORS preflights (Fetch §4.9): a page that sends many requests of a
//! kind that needs asking doesn't ask before each. In memory only, and it goes with the HTTP
//! cache.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// As long as other browsers keep an answer, whatever the server says; and how long one counts
/// that doesn't say.
const LONGEST: Duration = Duration::from_secs(2 * 60 * 60);
const UNSAID: Duration = Duration::from_secs(5);
/// Answers kept.
const MOST: usize = 500;

/// Who asked for what: an answer is for nobody else.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Asked {
    /// The origin of the page the user is on, so that pages of two sites can't tell from the
    /// time a request takes that both use a third.
    pub top: String,
    pub origin: String,
    pub url: String,
    /// The request sends cookies.
    pub credentials: bool,
}

/// What a server lets other origins do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowed {
    /// Lower-case, like the headers.
    pub methods: Vec<String>,
    pub headers: Vec<String>,
}

impl Allowed {
    /// Whether that covers a request with this method and these headers (lower-case, those that
    /// need asking).
    pub fn covers(&self, method: &str, headers: &[String], credentials: bool) -> bool {
        // (With cookies a star is only a star.)
        let has = |list: &[String], what: &str| list.iter().any(|l| l.eq_ignore_ascii_case(what) || !credentials && l == "*");
        (matches!(method, "GET" | "HEAD" | "POST") || has(&self.methods, method)) && headers.iter().all(|h| has(&self.headers, h))
    }
}

#[derive(Default)]
pub(crate) struct Preflights(HashMap<Asked, (Instant, Allowed)>);

impl Preflights {
    pub fn get(&self, asked: &Asked, now: Instant) -> Option<Allowed> {
        self.0.get(asked).filter(|(until, _)| now < *until).map(|(_, a)| a.clone())
    }

    /// Keeps an answer for `age` (the server's `Access-Control-Max-Age` in seconds).
    pub fn keep(&mut self, asked: Asked, allowed: Allowed, age: Option<&str>, now: Instant) {
        let age = match age.map(|a| a.trim().parse::<i64>()) {
            Some(Ok(a)) => Duration::from_secs(a.max(0) as u64).min(LONGEST),
            _ => UNSAID,
        };
        if age.is_zero() {
            self.0.remove(&asked);
            return;
        }
        if self.0.len() >= MOST {
            self.0.retain(|_, (until, _)| now < *until);
        }
        if self.0.len() >= MOST {
            self.0.clear();
        }
        self.0.insert(asked, (now + age, allowed));
    }

    pub fn forget(&mut self, asked: &Asked) {
        self.0.remove(asked);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(url: &str) -> Asked {
        Asked { top: "https://a.test".into(), origin: "https://a.test".into(), url: url.into(), credentials: false }
    }

    #[test]
    fn answers_are_kept_as_long_as_they_say() {
        let (mut p, now) = (Preflights::default(), Instant::now());
        let after = |s| now + Duration::from_secs(s);
        for (age, there, gone) in [(Some("60"), 59, 60), (None, 4, 5), (Some("soon"), 4, 5), (Some("999999999999"), 7199, 7200)] {
            p.keep(asked("x"), Allowed::default(), age, now);
            assert!(p.get(&asked("x"), after(there)).is_some() && p.get(&asked("x"), after(gone)).is_none(), "{age:?}");
        }
        p.keep(asked("x"), Allowed::default(), Some("-1"), now);
        assert!(p.get(&asked("x"), now).is_none());
        // Only for who asked.
        p.keep(asked("x"), Allowed::default(), Some("60"), now);
        for other in [
            Asked { top: "https://b.test".into(), ..asked("x") },
            Asked { origin: "https://b.test".into(), ..asked("x") },
            Asked { credentials: true, ..asked("x") },
            asked("y"),
        ] {
            assert!(p.get(&other, now).is_none());
        }
        (0..2000).for_each(|i| p.keep(asked(&i.to_string()), Allowed::default(), Some("60"), now));
        assert!(p.0.len() <= MOST);
    }

    #[test]
    fn an_answer_covers_what_it_names() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let some = Allowed { methods: list(&["put"]), headers: list(&["x-a"]) };
        assert!(some.covers("PUT", &list(&["x-a"]), true) && some.covers("GET", &[], true));
        assert!(!some.covers("DELETE", &[], false) && !some.covers("PUT", &list(&["x-a", "x-b"]), false));
        let all = Allowed { methods: list(&["*"]), headers: list(&["*"]) };
        assert!(all.covers("DELETE", &list(&["x-b"]), false) && !all.covers("DELETE", &[], true));
        assert!(!all.covers("GET", &list(&["x-b"]), true));
    }
}
