//! Locks a key with the user's account on this computer (Windows: DPAPI). Any program that
//! runs under that account can open it again, which the settings say.

use crate::secret::Key;

/// What locks a key without a password of its own.
pub trait Account: Send {
    /// `None`: this system has no such thing.
    fn lock(&self, key: &Key, with: &[u8]) -> Option<Vec<u8>>;
    /// `None`: it isn't of this account, or damaged.
    fn open(&self, locked: &[u8], with: &[u8]) -> Option<Key>;
}

/// The account of the user who runs this.
pub struct OfSystem;

#[cfg(not(windows))]
impl Account for OfSystem {
    fn lock(&self, _: &Key, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    fn open(&self, _: &[u8], _: &[u8]) -> Option<Key> {
        None
    }
}

#[cfg(windows)]
impl Account for OfSystem {
    fn lock(&self, key: &Key, with: &[u8]) -> Option<Vec<u8>> {
        dpapi(true, key.bytes(), with).map(|b| b.to_vec())
    }

    fn open(&self, locked: &[u8], with: &[u8]) -> Option<Key> {
        Key::from_slice(&dpapi(false, locked, with)?)
    }
}

#[cfg(windows)]
fn dpapi(lock: bool, data: &[u8], with: &[u8]) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
    use zeroize::Zeroize;
    let blob = |b: &[u8]| Some(CRYPT_INTEGER_BLOB { cbData: u32::try_from(b.len()).ok()?, pbData: b.as_ptr().cast_mut() });
    let (data, with) = (blob(data)?, blob(with)?);
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let none = std::ptr::null();
    // SAFETY: the two inputs outlive the calls, which only read them; what comes out is copied,
    // wiped and freed as it is meant to be.
    unsafe {
        let good = match lock {
            true => CryptProtectData(&data, none, &with, none.cast(), none.cast(), CRYPTPROTECT_UI_FORBIDDEN, &mut out),
            false => CryptUnprotectData(&data, std::ptr::null_mut(), &with, none.cast(), none.cast(), CRYPTPROTECT_UI_FORBIDDEN, &mut out),
        };
        if good == 0 || out.pbData.is_null() {
            return None;
        }
        let there = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = zeroize::Zeroizing::new(there.to_vec());
        there.zeroize();
        LocalFree(out.pbData.cast());
        Some(copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_key_comes_back_only_with_what_it_was_locked_with() {
        let key = Key::random();
        let locked = OfSystem.lock(&key, b"one").unwrap();
        assert!(!locked.windows(8).any(|w| key.bytes().windows(8).any(|k| k == w)));
        assert_eq!(OfSystem.open(&locked, b"one").unwrap().bytes(), key.bytes());
        assert!(OfSystem.open(&locked, b"two").is_none());
        let mut bad = locked.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(OfSystem.open(&bad, b"one").is_none() && OfSystem.open(&[], b"one").is_none());
    }
}
