#![no_main]

//! Feeds arbitrary bytes into the MSE receiver (and initiator) state machines
//! in chunks. They must return an error or ask for more, never panic.

use libfuzzer_sys::fuzz_target;
use peer_binary_protocol::mse::{
    CryptoMethods, Hash20, Initiator, InitiatorParams, PrivateKey, Receiver, ReceiverParams,
    req2_hash,
};

const SKEY: Hash20 = [7; 20];

fuzz_target!(|data: &[u8]| {
    let Some((&split, data)) = data.split_first() else {
        return;
    };
    let chunk = usize::from(split).max(1);

    let resolver = |r: &Hash20| (*r == req2_hash(&SKEY)).then_some(SKEY);
    let mut receiver = Receiver::new(
        ReceiverParams {
            private_key: PrivateKey::from_be_bytes(&[0x5a; 20]),
            allowed: CryptoMethods(u32::from(split & 3)),
            pad_b: Vec::new(),
            pad_d: Vec::new(),
        },
        resolver,
    )
    .unwrap();
    for c in data.chunks(chunk) {
        if receiver.feed(c).is_err() {
            break;
        }
        let _ = receiver.take_output();
    }

    let mut initiator = Initiator::new(InitiatorParams {
        private_key: PrivateKey::from_be_bytes(&[0x11; 20]),
        skey: SKEY,
        provide: CryptoMethods(u32::from(split >> 6)),
        pad_a: Vec::new(),
        pad_c: Vec::new(),
        initial_payload: b"ia".to_vec(),
    })
    .unwrap();
    for c in data.chunks(chunk) {
        if initiator.feed(c).is_err() {
            break;
        }
        let _ = initiator.take_output();
    }
});
