//! How things are locked: AES-256-GCM (aws-lc, as the browser's connections use it), each time
//! with a new random nonce, bound to what the thing is; and a key made from a password with
//! Argon2id.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use zeroize::Zeroizing;

use crate::secret::{Key, Secret, random};

/// The tag at the end.
const TAG: usize = 16;

fn cipher(key: &Key) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key.bytes()).expect("the key has 32 bytes"))
}

/// Locks `plain`. It only opens again with the same `what`.
pub fn seal(key: &Key, what: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE_LEN] = random();
    // (Room for all of it at once: a buffer that grew would leave its old self behind.)
    let mut out = Vec::with_capacity(NONCE_LEN + plain.len() + TAG);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(plain);
    let tag = cipher(key)
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(what), &mut out[NONCE_LEN..])
        .expect("it isn't too long");
    out.extend_from_slice(tag.as_ref());
    out
}

/// `None`: another key, another `what`, or damaged.
pub fn open(key: &Key, what: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (nonce, rest) = sealed.split_at_checked(NONCE_LEN)?;
    let mut buf = Zeroizing::new(rest.to_vec());
    let n = cipher(key).open_in_place(Nonce::try_assume_unique_for_key(nonce).ok()?, Aad::from(what), &mut buf).ok()?.len();
    buf.truncate(n);
    Some(buf)
}

/// How much work a try at a main password is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    /// Memory in KiB.
    pub memory: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Cost {
    /// More than three times what OWASP asks for (19 MiB, two passes): a few tenths of a second.
    pub const USUAL: Self = Self { memory: 64 << 10, passes: 3, lanes: 1 };

    /// Whether a file may ask for it. (One that wants all the memory there is, or minutes, was
    /// made by somebody else.)
    fn is_sane(self) -> bool {
        (8..=256 << 10).contains(&self.memory) && (1..=10).contains(&self.passes) && (1..=8).contains(&self.lanes)
    }

    pub fn bytes(self) -> [u8; 12] {
        let mut b = [0; 12];
        for (at, n) in [self.memory, self.passes, self.lanes].into_iter().enumerate() {
            b[at * 4..][..4].copy_from_slice(&n.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8; 12]) -> Option<Self> {
        let n = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Some(Self { memory: n(0), passes: n(4), lanes: n(8) }).filter(|c| c.is_sane())
    }
}

/// The key a password gives.
pub fn from_password(password: &Secret, salt: &[u8; 16], cost: Cost) -> Option<Key> {
    let params = argon2::Params::new(cost.memory, cost.passes, cost.lanes, Some(32)).ok()?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Key::empty();
    argon.hash_password_into(password.show().as_bytes(), salt, key.bytes_mut()).ok()?;
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_locked_opens_only_as_what_it_was() {
        let (key, other) = (Key::random(), Key::random());
        let sealed = seal(&key, b"a", b"text");
        assert_eq!(&**open(&key, b"a", &sealed).unwrap(), b"text");
        assert!(open(&key, b"b", &sealed).is_none() && open(&other, b"a", &sealed).is_none());
        assert_ne!(seal(&key, b"a", b"text"), sealed, "a new nonce each time");
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(open(&key, b"a", &bad).is_none());
            assert!(open(&key, b"a", &sealed[..i]).is_none());
        }
    }

    #[test]
    fn a_key_depends_on_password_salt_and_cost() {
        let cost = Cost { memory: 64, passes: 1, lanes: 1 };
        let k = |p: &str, s: u8, c| *from_password(&Secret::new(p), &[s; 16], c).unwrap().bytes();
        let one = k("a", 1, cost);
        assert_eq!(one, k("a", 1, cost));
        assert!(one != k("b", 1, cost) && one != k("a", 2, cost) && one != k("a", 1, Cost { passes: 2, ..cost }));
        assert_eq!(Cost::from_bytes(&Cost::USUAL.bytes()), Some(Cost::USUAL));
        assert_eq!(Cost::from_bytes(&[0xff; 12]), None);
        assert_eq!(Cost::from_bytes(&[0; 12]), None);
    }
}
