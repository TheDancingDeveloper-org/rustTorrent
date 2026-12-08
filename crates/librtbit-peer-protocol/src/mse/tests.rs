//! MSE tests. Where each expected value comes from is stated on the test.

use num_bigint::BigUint;
use sha1::{Digest, Sha1};

use super::*;

const SKEY: Hash20 = *b"0123456789abcdefghij";
const OTHER_SKEY: Hash20 = *b"zyxwvutsrqponmlkjihg";
const XA: [u8; 20] = [0x11; 20];
const XB: [u8; 20] = [0x5a; 20];

fn resolver(req2: &Hash20) -> Option<Hash20> {
    (*req2 == req2_hash(&SKEY)).then_some(SKEY)
}

fn initiator(provide: CryptoMethods, ia: &[u8]) -> Initiator {
    Initiator::new(InitiatorParams {
        private_key: PrivateKey::from_be_bytes(&XA),
        skey: SKEY,
        provide,
        pad_a: vec![0xaa; 37],
        pad_c: vec![0; 5],
        initial_payload: ia.to_vec(),
    })
    .unwrap()
}

fn receiver<R: SkeyResolver>(allowed: CryptoMethods, r: R) -> Receiver<R> {
    Receiver::new(
        ReceiverParams {
            private_key: PrivateKey::from_be_bytes(&XB),
            allowed,
            pad_b: vec![0xbb; 211],
            pad_d: vec![0; 3],
        },
        r,
    )
    .unwrap()
}

/// Independent reference: big-endian `base^exp mod P` with num-bigint.
fn ref_modpow(base: &BigUint, exp: &[u8]) -> [u8; 96] {
    let p = BigUint::from_bytes_be(
        &hex::decode(concat!(
            "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
            "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
            "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
            "E485B576625E7EC6F44C42E9A63A36210000000000090563",
        ))
        .unwrap(),
    );
    let v = base.modpow(&BigUint::from_bytes_be(exp), &p).to_bytes_be();
    let mut out = [0u8; 96];
    out[96 - v.len()..].copy_from_slice(&v);
    out
}

fn ref_sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut h = Sha1::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn ref_shared() -> SharedSecret {
    let ya = ref_modpow(&BigUint::from(2u8), &XA);
    SharedSecret(ref_modpow(&BigUint::from_bytes_be(&ya), &XB))
}

type Outcome = Result<Box<Established>, MseError>;

/// Pump bytes between A and B until both finish or one fails. Returns both
/// outcomes and the bytes each side sent.
fn run(
    mut a: Initiator,
    mut b: Receiver<impl SkeyResolver>,
) -> (Outcome, Outcome, Vec<u8>, Vec<u8>) {
    let (mut a_res, mut b_res) = (None, None);
    let (mut a_sent, mut b_sent) = (Vec::new(), Vec::new());
    for _ in 0..10 {
        let out = a.take_output();
        a_sent.extend_from_slice(&out);
        if b_res.is_none() && !out.is_empty() {
            match b.feed(&out) {
                Ok(Progress::Done(e)) => b_res = Some(Ok(e)),
                Ok(Progress::NeedMore) => {}
                Err(e) => b_res = Some(Err(e)),
            }
        }
        let out = b.take_output();
        b_sent.extend_from_slice(&out);
        if a_res.is_none() && !out.is_empty() {
            match a.feed(&out) {
                Ok(Progress::Done(e)) => a_res = Some(Ok(e)),
                Ok(Progress::NeedMore) => {}
                Err(e) => a_res = Some(Err(e)),
            }
        }
        if a_res.is_some() && b_res.is_some() {
            break;
        }
        if matches!(b_res, Some(Err(_))) {
            a_res.get_or_insert(Err(a.on_eof()));
        }
    }
    (
        a_res.expect("initiator did not finish"),
        b_res.expect("receiver did not finish"),
        a_sent,
        b_sent,
    )
}

// ---------- RC4: RFC 6229 section 2 test vectors ----------

fn keystream(key: &[u8], offset: usize, len: usize) -> Vec<u8> {
    let mut c = Rc4::new(key);
    let mut buf = vec![0u8; offset + len];
    c.apply(&mut buf);
    buf.split_off(offset)
}

#[test]
fn rc4_rfc6229_40bit_key() {
    // RFC 6229, key length 40 bits, key 0x0102030405, offsets 0 and 16.
    let key = hex::decode("0102030405").unwrap();
    assert_eq!(
        hex::encode(keystream(&key, 0, 32)),
        "b2396305f03dc027ccc3524a0a1118a86982944f18fc82d589c403a47a0d0919"
    );
}

#[test]
fn rc4_rfc6229_128bit_key() {
    // RFC 6229, key length 128 bits, key 0x0102030405060708090a0b0c0d0e0f10, offset 0.
    let key = hex::decode("0102030405060708090a0b0c0d0e0f10").unwrap();
    assert_eq!(
        hex::encode(keystream(&key, 0, 16)),
        "9ac7cc9a609d1ef7b2932899cde41b97"
    );
}

#[test]
fn rc4_discard_drops_1024_bytes() {
    // Discard length per the MSE spec; compared against the plain keystream.
    let key = [7u8; 20];
    let mut c = Rc4::new_discarded(&key);
    let mut buf = [0u8; 32];
    c.apply(&mut buf);
    assert_eq!(buf.to_vec(), keystream(&key, 1024, 32));
}

// ---------- DH ----------

#[test]
fn dh_small_exponents() {
    // G = 2: 2^1 = 2, 2^2 = 4, 2^10 = 1024 (well below P).
    for (x, y) in [(1u8, 2u32), (2, 4), (10, 1024)] {
        let mut expect = [0u8; 96];
        expect[92..].copy_from_slice(&y.to_be_bytes());
        assert_eq!(PrivateKey::from_be_bytes(&[x]).public_key().0, expect);
    }
}

#[test]
fn dh_fixed_keys_match_independent_bigint() {
    // Expected Ya, Yb and S are computed here with num-bigint (independent of
    // crypto-bigint) from the fixed exponents XA and XB.
    let a = PrivateKey::from_be_bytes(&XA);
    let b = PrivateKey::from_be_bytes(&XB);
    let ya = a.public_key();
    let yb = b.public_key();
    assert_eq!(ya.0, ref_modpow(&BigUint::from(2u8), &XA));
    assert_eq!(yb.0, ref_modpow(&BigUint::from(2u8), &XB));
    let s_a = a.shared_secret(&yb).unwrap();
    let s_b = b.shared_secret(&ya).unwrap();
    assert_eq!(s_a, s_b);
    assert_eq!(s_a, ref_shared());
}

#[test]
fn dh_rejects_degenerate_public_keys() {
    let a = PrivateKey::from_be_bytes(&XA);
    let mut one = [0u8; 96];
    one[95] = 1;
    let p_minus_1: [u8; 96] = dh::P
        .wrapping_sub(&crypto_bigint::U768::ONE)
        .to_be_bytes()
        .into();
    for y in [[0u8; 96], one, p_minus_1, [0xff; 96]] {
        assert_eq!(
            a.shared_secret(&PublicKey(y)),
            Err(MseError::InvalidPublicKey)
        );
    }
}

#[test]
fn key_derivation_matches_spec() {
    // keyA/keyB = SHA1('keyA'|'keyB', S, SKEY), RC4 with 1024 bytes discarded;
    // reference built from sha1 + raw keystream.
    let s = ref_shared();
    for (label, mut c) in [
        (&b"keyA"[..], cipher_a(&s, &SKEY)),
        (&b"keyB"[..], cipher_b(&s, &SKEY)),
    ] {
        let key = ref_sha1(&[label, &s.0, &SKEY]);
        let mut got = [0u8; 64];
        c.apply(&mut got);
        assert_eq!(got.to_vec(), keystream(&key, 1024, 64));
    }
}

// ---------- golden transcript ----------

/// Decode A's step-3 message independently and check every field.
fn check_initiator_transcript(a_sent: &[u8], provide: u32, ia: &[u8]) {
    let s = ref_shared();
    let mut off = 96 + 37;
    assert_eq!(&a_sent[..96], &ref_modpow(&BigUint::from(2u8), &XA));
    assert_eq!(&a_sent[96..off], &[0xaa; 37]);
    assert_eq!(&a_sent[off..off + 20], &ref_sha1(&[b"req1", &s.0]));
    off += 20;
    let r2 = ref_sha1(&[b"req2", &SKEY]);
    let r3 = ref_sha1(&[b"req3", &s.0]);
    let x: Vec<u8> = r2.iter().zip(r3).map(|(a, b)| a ^ b).collect();
    assert_eq!(&a_sent[off..off + 20], &x[..]);
    off += 20;
    let mut rest = a_sent[off..].to_vec();
    let ks = keystream(&ref_sha1(&[b"keyA", &s.0, &SKEY]), 1024, rest.len());
    rest.iter_mut().zip(ks).for_each(|(b, k)| *b ^= k);
    let mut want = vec![0u8; 8];
    want.extend_from_slice(&provide.to_be_bytes());
    want.extend_from_slice(&[0, 5, 0, 0, 0, 0, 0]);
    want.extend_from_slice(&(ia.len() as u16).to_be_bytes());
    want.extend_from_slice(ia);
    assert_eq!(rest, want);
}

fn check_receiver_transcript(b_sent: &[u8], select: u32) {
    let s = ref_shared();
    assert_eq!(&b_sent[..96], &ref_modpow(&BigUint::from(2u8), &XB));
    assert_eq!(&b_sent[96..96 + 211], &[0xbb; 211]);
    let mut rest = b_sent[96 + 211..].to_vec();
    let ks = keystream(&ref_sha1(&[b"keyB", &s.0, &SKEY]), 1024, rest.len());
    rest.iter_mut().zip(ks).for_each(|(b, k)| *b ^= k);
    let mut want = vec![0u8; 8];
    want.extend_from_slice(&select.to_be_bytes());
    want.extend_from_slice(&[0, 3, 0, 0, 0]);
    assert_eq!(rest, want);
}

#[test]
fn golden_transcript_rc4() {
    let ia = b"\x13BitTorrent protocol-and-the-rest";
    let (a, b, a_sent, b_sent) = run(
        initiator(CryptoMethods::BOTH, ia),
        receiver(CryptoMethods::BOTH, resolver),
    );
    let (mut a, mut b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.method, CryptoMethod::Rc4);
    assert_eq!(b.method, CryptoMethod::Rc4);
    assert_eq!(b.skey, SKEY);
    assert_eq!(b.initial_payload, ia);
    check_initiator_transcript(&a_sent, 0x03, ia);
    check_receiver_transcript(&b_sent, 0x02);

    // The streams continue in both directions after the handshake.
    let mut msg = *b"payload A->B";
    a.encryptor.apply(&mut msg);
    b.decryptor.apply(&mut msg);
    assert_eq!(&msg, b"payload A->B");
    let mut msg = *b"payload B->A";
    b.encryptor.apply(&mut msg);
    a.decryptor.apply(&mut msg);
    assert_eq!(&msg, b"payload B->A");
}

#[test]
fn golden_transcript_plaintext() {
    let ia = b"hello";
    let (a, b, a_sent, b_sent) = run(
        initiator(CryptoMethods::BOTH, ia),
        receiver(CryptoMethods::PLAINTEXT, resolver),
    );
    assert_eq!(a.unwrap().method, CryptoMethod::Plaintext);
    let b = b.unwrap();
    assert_eq!(b.method, CryptoMethod::Plaintext);
    assert_eq!(b.initial_payload, ia);
    check_initiator_transcript(&a_sent, 0x03, ia);
    check_receiver_transcript(&b_sent, 0x01);
}

#[test]
fn byte_at_a_time_and_leftover() {
    // Feed every byte separately, with trailing payload bytes glued onto the
    // last message of each side; they must come back as `leftover`.
    let mut a = initiator(CryptoMethods::BOTH, b"ia");
    let mut b = receiver(CryptoMethods::BOTH, resolver);
    let feed_bytes = |data: &[u8], f: &mut dyn FnMut(&[u8]) -> Result<Progress, MseError>| {
        let mut done = None;
        for byte in data {
            if let Progress::Done(e) = f(std::slice::from_ref(byte)).unwrap() {
                done = Some(e);
            }
        }
        done
    };
    assert!(feed_bytes(&a.take_output(), &mut |d| b.feed(d)).is_none());
    assert!(feed_bytes(&b.take_output(), &mut |d| a.feed(d)).is_none());
    let mut step3 = a.take_output();
    step3.extend_from_slice(b"XYZ");
    let be = b.feed(&step3).unwrap();
    let Progress::Done(be) = be else { panic!() };
    assert_eq!(be.leftover, b"XYZ");
    let ae = feed_bytes(&b.take_output(), &mut |d| a.feed(d)).expect("initiator done");
    assert_eq!(ae.method, CryptoMethod::Rc4);
    assert!(ae.leftover.is_empty());
}

#[test]
fn leftover_on_initiator() {
    let mut a = initiator(CryptoMethods::BOTH, b"ia");
    let mut b = receiver(CryptoMethods::BOTH, resolver);
    b.feed(&a.take_output()).unwrap();
    a.feed(&b.take_output()).unwrap();
    b.feed(&a.take_output()).unwrap();
    let mut step4 = b.take_output();
    step4.extend_from_slice(b"tail");
    let Progress::Done(e) = a.feed(&step4).unwrap() else {
        panic!("not done")
    };
    assert_eq!(e.leftover, b"tail");
    assert_eq!(a.feed(b"x").unwrap_err(), MseError::Finished);
}

// ---------- negative ----------

#[test]
fn unknown_skey() {
    let (_, b, _, _) = run(
        initiator(CryptoMethods::BOTH, b""),
        receiver(CryptoMethods::BOTH, |_: &Hash20| None),
    );
    assert_eq!(b.unwrap_err(), MseError::UnknownSkey);
}

#[test]
fn wrong_skey_gives_bad_vc() {
    // A resolver that maps to the wrong torrent derives the wrong keys, so
    // the decrypted VC is not zero.
    let (_, b, _, _) = run(
        initiator(CryptoMethods::BOTH, b""),
        receiver(CryptoMethods::BOTH, |_: &Hash20| Some(OTHER_SKEY)),
    );
    assert_eq!(b.unwrap_err(), MseError::BadVc);
}

#[test]
fn pad_params_over_512_rejected() {
    let r = Initiator::new(InitiatorParams {
        private_key: PrivateKey::from_be_bytes(&XA),
        skey: SKEY,
        provide: CryptoMethods::BOTH,
        pad_a: vec![0; 513],
        pad_c: vec![],
        initial_payload: vec![],
    });
    assert_eq!(r.err().unwrap(), MseError::PadTooLong);
    let r = Receiver::new(
        ReceiverParams {
            private_key: PrivateKey::from_be_bytes(&XB),
            allowed: CryptoMethods::BOTH,
            pad_b: vec![],
            pad_d: vec![0; 513],
        },
        resolver,
    );
    assert_eq!(r.err().unwrap(), MseError::PadTooLong);
}

/// A's step 3 built by hand, so fields can be out of spec.
fn craft_step3(vc: [u8; 8], provide: u32, pad_c_len: u16) -> Vec<u8> {
    let s = ref_shared();
    let mut out = ref_sha1(&[b"req1", &s.0]).to_vec();
    let r2 = ref_sha1(&[b"req2", &SKEY]);
    let r3 = ref_sha1(&[b"req3", &s.0]);
    out.extend(r2.iter().zip(r3).map(|(a, b)| a ^ b));
    let mut enc = vc.to_vec();
    enc.extend_from_slice(&provide.to_be_bytes());
    enc.extend_from_slice(&pad_c_len.to_be_bytes());
    let ks = keystream(&ref_sha1(&[b"keyA", &s.0, &SKEY]), 1024, enc.len());
    enc.iter_mut().zip(ks).for_each(|(b, k)| *b ^= k);
    out.extend(enc);
    out
}

/// B's step 4 built by hand.
fn craft_step4(select: u32, pad_d_len: u16) -> Vec<u8> {
    let s = ref_shared();
    let mut enc = vec![0u8; 8];
    enc.extend_from_slice(&select.to_be_bytes());
    enc.extend_from_slice(&pad_d_len.to_be_bytes());
    let ks = keystream(&ref_sha1(&[b"keyB", &s.0, &SKEY]), 1024, enc.len());
    enc.iter_mut().zip(ks).for_each(|(b, k)| *b ^= k);
    enc
}

fn receiver_after_ya() -> Receiver<fn(&Hash20) -> Option<Hash20>> {
    let mut b = receiver(
        CryptoMethods::BOTH,
        resolver as fn(&Hash20) -> Option<Hash20>,
    );
    let ya = PrivateKey::from_be_bytes(&XA).public_key();
    assert!(matches!(b.feed(&ya.0).unwrap(), Progress::NeedMore));
    b
}

fn initiator_after_yb(provide: CryptoMethods) -> Initiator {
    let mut a = initiator(provide, b"");
    let yb = PrivateKey::from_be_bytes(&XB).public_key();
    assert!(matches!(a.feed(&yb.0).unwrap(), Progress::NeedMore));
    a
}

#[test]
fn receiver_bad_vc() {
    let mut b = receiver_after_ya();
    let err = b.feed(&craft_step3([1; 8], 3, 0)).unwrap_err();
    assert_eq!(err, MseError::BadVc);
}

#[test]
fn receiver_pad_c_over_512() {
    let mut b = receiver_after_ya();
    assert_eq!(
        b.feed(&craft_step3([0; 8], 3, 513)).unwrap_err(),
        MseError::PadTooLong
    );
}

#[test]
fn initiator_pad_d_over_512() {
    let mut a = initiator_after_yb(CryptoMethods::BOTH);
    assert_eq!(
        a.feed(&craft_step4(2, 513)).unwrap_err(),
        MseError::PadTooLong
    );
}

#[test]
fn receiver_sync_overrun() {
    // 512 bytes of PadA plus 20 bytes of non-matching marker: give up.
    let mut b = receiver_after_ya();
    assert!(matches!(b.feed(&[0u8; 531]).unwrap(), Progress::NeedMore));
    assert_eq!(b.feed(&[0u8; 1]).unwrap_err(), MseError::SyncOverrun);
}

#[test]
fn receiver_sync_at_max_pad_ok() {
    let mut b = receiver_after_ya();
    let mut msg = vec![0x77u8; 512];
    msg.extend_from_slice(&craft_step3([0; 8], 3, 0));
    msg.extend_from_slice(&[0, 0]); // IA length 0, encrypted below
    // Re-encrypt the whole encrypted part including the IA length.
    let s = ref_shared();
    let enc_start = 512 + 40;
    let mut plain = vec![0u8; 8];
    plain.extend_from_slice(&3u32.to_be_bytes());
    plain.extend_from_slice(&[0, 0, 0, 0]);
    let ks = keystream(&ref_sha1(&[b"keyA", &s.0, &SKEY]), 1024, plain.len());
    plain.iter_mut().zip(ks).for_each(|(b, k)| *b ^= k);
    msg.truncate(enc_start);
    msg.extend(plain);
    assert!(matches!(b.feed(&msg).unwrap(), Progress::Done(_)));
}

#[test]
fn initiator_sync_overrun() {
    let mut a = initiator_after_yb(CryptoMethods::BOTH);
    assert!(matches!(a.feed(&[0u8; 519]).unwrap(), Progress::NeedMore));
    assert_eq!(a.feed(&[0u8; 1]).unwrap_err(), MseError::SyncOverrun);
}

#[test]
fn truncation_at_every_point() {
    // Cut A's full output at every length: the receiver never finishes and
    // EOF reports Truncated.
    let mut a = initiator(CryptoMethods::BOTH, b"ia");
    let mut b = receiver(CryptoMethods::BOTH, resolver);
    let step1 = a.take_output();
    b.feed(&step1).unwrap();
    a.feed(&b.take_output()).unwrap();
    let mut full = step1;
    full.extend(a.take_output());
    for cut in 0..full.len() {
        let mut b = receiver(CryptoMethods::BOTH, resolver);
        assert!(
            matches!(b.feed(&full[..cut]).unwrap(), Progress::NeedMore),
            "cut {cut}"
        );
        assert_eq!(b.on_eof(), MseError::Truncated);
        assert_eq!(b.feed(b"x").unwrap_err(), MseError::Finished);
    }
}

#[test]
fn select_with_zero_or_two_bits() {
    for select in [0u32, 3] {
        let mut a = initiator_after_yb(CryptoMethods::BOTH);
        assert_eq!(
            a.feed(&craft_step4(select, 0)).unwrap_err(),
            MseError::BadSelect(select)
        );
    }
}

#[test]
fn select_not_offered() {
    let mut a = initiator_after_yb(CryptoMethods::RC4);
    assert_eq!(
        a.feed(&craft_step4(1, 0)).unwrap_err(),
        MseError::SelectNotOffered(1)
    );
    let mut a = initiator_after_yb(CryptoMethods::BOTH);
    assert_eq!(
        a.feed(&craft_step4(4, 0)).unwrap_err(),
        MseError::SelectNotOffered(4)
    );
}

#[test]
fn mode_matrix() {
    // Provide/allowed sets per mode: disabled = plaintext only (header
    // obfuscation), prefer = both, required = RC4 only (decision D3).
    use CryptoMethod::*;
    let disabled = CryptoMethods::PLAINTEXT;
    let prefer = CryptoMethods::BOTH;
    let required = CryptoMethods::RC4;
    let cases = [
        (disabled, disabled, Ok(Plaintext)),
        (disabled, prefer, Ok(Plaintext)),
        (disabled, required, Err(MseError::NoCommonMethod)),
        (prefer, disabled, Ok(Plaintext)),
        (prefer, prefer, Ok(Rc4)),
        (prefer, required, Ok(Rc4)),
        (required, disabled, Err(MseError::NoCommonMethod)),
        (required, prefer, Ok(Rc4)),
        (required, required, Ok(Rc4)),
    ];
    for (provide, allowed, want) in cases {
        let (a, b, _, _) = run(initiator(provide, b"x"), receiver(allowed, resolver));
        match want {
            Ok(m) => {
                assert_eq!(a.unwrap().method, m, "{provide:?} vs {allowed:?}");
                assert_eq!(b.unwrap().method, m);
            }
            Err(e) => {
                assert_eq!(b.unwrap_err(), e, "{provide:?} vs {allowed:?}");
                assert_eq!(a.unwrap_err(), MseError::Truncated);
            }
        }
    }
}
