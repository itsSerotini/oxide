//! New passwords.

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::secret::Secret;

/// What a new password is to be like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub length: usize,
    pub symbols: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self { length: 20, symbols: true }
    }
}

impl Rules {
    pub const SHORTEST: usize = 8;
    pub const LONGEST: usize = 100;

    /// The same for a field that takes only so many characters, or no fewer.
    pub fn within(self, min: Option<usize>, max: Option<usize>) -> Self {
        let length = self.length.max(min.unwrap_or(0)).min(max.filter(|m| *m > 0).unwrap_or(usize::MAX));
        Self { length: length.clamp(4, Self::LONGEST), ..self }
    }
}

// (Without those that look alike: l and I and 1, O and 0.)
const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &[u8] = b"23456789";
const SYMBOLS: &[u8] = b"-_.!@#$%*+=?";

/// A number below `n`, each as likely as the others.
fn below(n: usize) -> usize {
    debug_assert!((1..=256).contains(&n));
    let most = 256 - 256 % n;
    loop {
        let [b] = crate::secret::random::<1>();
        if usize::from(b) < most {
            return usize::from(b) % n;
        }
    }
}

/// A random password with something of each kind, as many sites want it.
pub fn password(rules: Rules) -> Secret {
    let length = rules.length.clamp(4, Rules::LONGEST);
    let kinds: &[&[u8]] = if rules.symbols { &[LOWER, UPPER, DIGITS, SYMBOLS] } else { &[LOWER, UPPER, DIGITS] };
    let all: Vec<u8> = kinds.concat();
    let mut out = Zeroizing::new(Vec::with_capacity(length));
    loop {
        out.clear();
        out.extend((0..length).map(|_| all[below(all.len())]));
        // (Another try as a whole: to put one in by force would make some places less random.)
        if kinds.iter().all(|k| out.iter().any(|c| k.contains(c))) {
            return Secret::new(String::from_utf8_lossy(&out));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_as_long_as_asked_and_have_something_of_each() {
        let mut seen = std::collections::HashSet::new();
        for length in 4..=60 {
            let p = password(Rules { length, symbols: true });
            assert_eq!(p.show().len(), length);
            for kind in [LOWER, UPPER, DIGITS, SYMBOLS] {
                assert!(p.show().bytes().any(|c| kind.contains(&c)));
            }
            assert!(seen.insert(p.show().to_string()));
            let p = password(Rules { length, symbols: false });
            assert!(p.show().bytes().all(|c| c.is_ascii_alphanumeric()));
        }
    }

    #[test]
    fn a_field_has_a_say_in_the_length() {
        let r = Rules::default();
        assert_eq!(r.within(None, None).length, 20);
        assert_eq!(r.within(None, Some(12)).length, 12);
        assert_eq!(r.within(Some(30), None).length, 30);
        assert_eq!(r.within(Some(500), Some(0)).length, Rules::LONGEST);
        assert_eq!(r.within(None, Some(1)).length, 4);
    }

    #[test]
    fn every_character_is_as_likely() {
        let mut n = [0u32; 25];
        for _ in 0..25_000 {
            n[below(25)] += 1;
        }
        assert!(n.iter().all(|n| (750..1250).contains(n)), "{n:?}");
    }
}
