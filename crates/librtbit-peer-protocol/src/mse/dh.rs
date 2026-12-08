//! Diffie-Hellman over the 768-bit MSE prime with generator 2, using
//! `crypto-bigint`'s constant-time Montgomery exponentiation.

use crypto_bigint::{
    Odd, U768,
    modular::{FixedMontyForm, FixedMontyParams},
};

use super::MseError;

/// Length of a public key or shared secret on the wire.
pub const DH_KEY_LEN: usize = 96;

/// The MSE prime P (768 bits).
pub(crate) const P: U768 = U768::from_be_hex(concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A63A36210000000000090563",
));

const G: U768 = U768::from_u8(2);

fn params() -> FixedMontyParams<{ U768::LIMBS }> {
    let p = Option::<Odd<U768>>::from(Odd::new(P)).expect("P is odd");
    FixedMontyParams::new_vartime(p)
}

fn modpow(base: &U768, exp: &U768) -> U768 {
    FixedMontyForm::new(base, &params()).pow(exp).retrieve()
}

/// A private exponent. The spec asks for at least 160 random bits.
#[derive(Clone)]
pub struct PrivateKey(U768);

impl PrivateKey {
    /// Build from big-endian bytes (at most 96). Callers supply randomness,
    /// normally 20 bytes or more from a CSPRNG.
    pub fn from_be_bytes(bytes: &[u8]) -> Self {
        assert!(bytes.len() <= DH_KEY_LEN, "private key too long");
        let mut buf = [0u8; DH_KEY_LEN];
        buf[DH_KEY_LEN - bytes.len()..].copy_from_slice(bytes);
        Self(U768::from_be_slice(&buf))
    }

    /// `G^X mod P`.
    pub fn public_key(&self) -> PublicKey {
        PublicKey(to_bytes(&modpow(&G, &self.0)))
    }

    /// `Y^X mod P`. Rejects degenerate public keys (0, 1, P-1 and ≥ P), which
    /// would pin the shared secret to a known value.
    pub fn shared_secret(&self, other: &PublicKey) -> Result<SharedSecret, MseError> {
        let y = U768::from_be_slice(&other.0);
        let p_minus_1 = P.wrapping_sub(&U768::ONE);
        if y <= U768::ONE || y >= p_minus_1 {
            return Err(MseError::InvalidPublicKey);
        }
        Ok(SharedSecret(to_bytes(&modpow(&y, &self.0))))
    }
}

fn to_bytes(v: &U768) -> [u8; DH_KEY_LEN] {
    v.to_be_bytes().into()
}

/// A public key as sent on the wire (96 bytes, big-endian, left-padded).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PublicKey(pub [u8; DH_KEY_LEN]);

/// The shared secret S (96 bytes, big-endian, left-padded).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SharedSecret(pub [u8; DH_KEY_LEN]);

impl SharedSecret {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
