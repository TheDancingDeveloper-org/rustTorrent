use ::rc4::{KeyInit, StreamCipher};

use super::RC4_DISCARD;

/// RC4 keystream (RustCrypto `rc4`).
pub struct Rc4(::rc4::Rc4);

impl Rc4 {
    /// RC4 keyed with `key` (1..=256 bytes), no keystream discarded.
    pub fn new(key: &[u8]) -> Self {
        Self(::rc4::Rc4::new_from_slice(key).expect("RC4 key must be 1..=256 bytes"))
    }

    /// RC4 keyed with `key`, with the first [`RC4_DISCARD`] bytes of keystream
    /// dropped, as MSE requires.
    pub fn new_discarded(key: &[u8]) -> Self {
        let mut c = Self::new(key);
        let mut scratch = [0u8; RC4_DISCARD];
        c.apply(&mut scratch);
        c
    }

    /// XOR the next `buf.len()` keystream bytes into `buf`.
    pub fn apply(&mut self, buf: &mut [u8]) {
        self.0.apply_keystream(buf);
    }
}
