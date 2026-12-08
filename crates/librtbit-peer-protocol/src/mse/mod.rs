//! Message Stream Encryption / Protocol Encryption (MSE/PE).
//!
//! A sans-IO implementation of the BitTorrent MSE handshake, written from the
//! public protocol description. Nothing here does IO or depends on an async
//! runtime: callers feed received bytes into an [`Initiator`] or [`Receiver`],
//! send whatever [`take_output`](Initiator::take_output) returns, and stop once
//! the state machine reports an [`Established`] session.
//!
//! Handshake outline (A is the initiator, B the receiver):
//!
//! 1. A→B: `Ya`, `PadA`
//! 2. B→A: `Yb`, `PadB`
//! 3. A→B: `HASH('req1', S)`, `HASH('req2', SKEY) xor HASH('req3', S)`,
//!    `ENCRYPT(VC, crypto_provide, len(PadC), PadC, len(IA))`, `ENCRYPT(IA)`
//! 4. B→A: `ENCRYPT(VC, crypto_select, len(PadD), PadD)`
//!
//! A encrypts with `RC4(SHA1('keyA', S, SKEY))`, B with
//! `RC4(SHA1('keyB', S, SKEY))`; both discard the first 1024 keystream bytes.
//!
//! RC4 is cryptographically broken. MSE uses it for obfuscation, not
//! confidentiality.

mod dh;
mod initiator;
mod rc4;
mod receiver;

#[cfg(test)]
mod tests;

pub use dh::{DH_KEY_LEN, PrivateKey, PublicKey, SharedSecret};
pub use initiator::{Initiator, InitiatorParams};
pub use rc4::Rc4;
pub use receiver::{Receiver, ReceiverParams, SkeyResolver};

use sha1::{Digest, Sha1};

/// Maximum length of any of the random pads (PadA..PadD).
pub const MAX_PAD_LEN: usize = 512;
/// The verification constant: 8 zero bytes.
pub const VC: [u8; 8] = [0; 8];
/// Number of keystream bytes both sides discard before use.
pub const RC4_DISCARD: usize = 1024;

/// A 20-byte SHA-1 digest.
pub type Hash20 = [u8; 20];

/// A set of crypto methods, as carried in `crypto_provide` / `crypto_select`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct CryptoMethods(pub u32);

impl CryptoMethods {
    /// Header obfuscation only; the payload after the handshake is plaintext.
    pub const PLAINTEXT: Self = Self(0x01);
    /// The payload after the handshake is RC4-encrypted.
    pub const RC4: Self = Self(0x02);
    /// Both methods.
    pub const BOTH: Self = Self(0x03);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// The method the receiver selected, which applies to the stream after the
/// handshake.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum CryptoMethod {
    Plaintext,
    Rc4,
}

impl CryptoMethod {
    pub const fn bits(self) -> CryptoMethods {
        match self {
            CryptoMethod::Plaintext => CryptoMethods::PLAINTEXT,
            CryptoMethod::Rc4 => CryptoMethods::RC4,
        }
    }
}

/// Handshake failures. None of these mean the peer misbehaved in a way that
/// warrants a ban; the connection should just be closed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MseError {
    #[error("pad longer than {MAX_PAD_LEN} bytes")]
    PadTooLong,
    #[error("synchronisation marker not found within the allowed window")]
    SyncOverrun,
    #[error("no torrent matches the requested SKEY")]
    UnknownSkey,
    #[error("verification constant mismatch")]
    BadVc,
    #[error("crypto_select must have exactly one bit set, got {0:#x}")]
    BadSelect(u32),
    #[error("crypto_select {0:#x} was not offered")]
    SelectNotOffered(u32),
    #[error("no common crypto method")]
    NoCommonMethod,
    #[error("invalid public key")]
    InvalidPublicKey,
    #[error("stream ended before the handshake completed")]
    Truncated,
    #[error("handshake already finished or failed")]
    Finished,
}

/// The result of a completed handshake.
pub struct Established {
    /// The method that applies to the payload from now on.
    pub method: CryptoMethod,
    /// Cipher for bytes we send. Already past the handshake; only use it when
    /// `method` is [`CryptoMethod::Rc4`].
    pub encryptor: Rc4,
    /// Cipher for bytes we receive. Same rule as `encryptor`.
    pub decryptor: Rc4,
    /// The SKEY (info hash) the handshake was bound to.
    pub skey: Hash20,
    /// Receiver only: the initial payload (IA) the initiator sent, decrypted.
    /// Always empty on the initiator side.
    pub initial_payload: Vec<u8>,
    /// Bytes received after the end of the handshake, exactly as they arrived
    /// (still RC4 ciphertext when `method` is RC4).
    pub leftover: Vec<u8>,
}

impl std::fmt::Debug for Established {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Established")
            .field("method", &self.method)
            .field("initial_payload_len", &self.initial_payload.len())
            .field("leftover_len", &self.leftover.len())
            .finish_non_exhaustive()
    }
}

/// Progress after feeding bytes into a state machine.
#[derive(Debug)]
pub enum Progress {
    /// More input is needed. Send any pending output first.
    NeedMore,
    /// The handshake is complete. Send any pending output first.
    Done(Box<Established>),
}

pub(crate) fn hash(parts: &[&[u8]]) -> Hash20 {
    let mut h = Sha1::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// `HASH('req1', S)`: the receiver's synchronisation marker.
pub fn req1_hash(s: &SharedSecret) -> Hash20 {
    hash(&[b"req1", s.as_bytes()])
}

/// `HASH('req2', SKEY)`. A receiver can index its torrents by this value so
/// that [`SkeyResolver`] lookups are O(1).
pub fn req2_hash(skey: &Hash20) -> Hash20 {
    hash(&[b"req2", skey])
}

pub(crate) fn req3_hash(s: &SharedSecret) -> Hash20 {
    hash(&[b"req3", s.as_bytes()])
}

pub(crate) fn xor20(a: &Hash20, b: &Hash20) -> Hash20 {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// The cipher the initiator (A) encrypts with, keystream already discarded.
pub fn cipher_a(s: &SharedSecret, skey: &Hash20) -> Rc4 {
    Rc4::new_discarded(&hash(&[b"keyA", s.as_bytes(), skey]))
}

/// The cipher the receiver (B) encrypts with, keystream already discarded.
pub fn cipher_b(s: &SharedSecret, skey: &Hash20) -> Rc4 {
    Rc4::new_discarded(&hash(&[b"keyB", s.as_bytes(), skey]))
}

/// Simple input buffer shared by both state machines.
#[derive(Default)]
pub(crate) struct InBuf {
    buf: Vec<u8>,
    pos: usize,
}

impl InBuf {
    pub fn push(&mut self, data: &[u8]) {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    pub fn available(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    pub fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.available().len() < n {
            return None;
        }
        let start = self.pos;
        self.pos += n;
        Some(&self.buf[start..self.pos])
    }

    pub fn skip(&mut self, n: usize) {
        self.pos += n;
        debug_assert!(self.pos <= self.buf.len());
    }

    pub fn into_rest(mut self) -> Vec<u8> {
        self.buf.drain(..self.pos);
        self.buf
    }
}

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
