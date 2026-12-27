//! What must not be seen: wiped when it goes, and never part of a log or an error.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

/// A password, or a text that goes with one.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// The text itself. Whoever asks for it answers for the copies they make.
    pub fn show(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// A key of 32 bytes.
#[derive(Clone)]
pub struct Key(Zeroizing<[u8; 32]>);

impl Key {
    pub fn random() -> Self {
        Self(Zeroizing::new(random()))
    }

    pub(crate) fn empty() -> Self {
        Self(Zeroizing::new([0; 32]))
    }

    pub fn from_slice(b: &[u8]) -> Option<Self> {
        let mut k = Zeroizing::new([0; 32]);
        if b.len() != 32 {
            return None;
        }
        k.copy_from_slice(b);
        Some(Self(k))
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8; 32] {
        &mut self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(…)")
    }
}

/// Random bytes of the system. Without them nothing of this can be done at all.
pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system gives random bytes");
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_secret_is_written_out() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?} {:?} {:?}", Some(&s), Key::random()), "Secret(…) Some(Secret(…)) Key(…)");
    }
}
