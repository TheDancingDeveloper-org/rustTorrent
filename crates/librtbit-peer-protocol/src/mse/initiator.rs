use super::{
    CryptoMethods, DH_KEY_LEN, Established, Hash20, InBuf, MAX_PAD_LEN, MseError, PrivateKey,
    Progress, PublicKey, Rc4, VC, cipher_a, cipher_b, find, req1_hash, req2_hash, req3_hash, xor20,
};
use crate::mse::CryptoMethod;

/// Everything the initiator needs, including its randomness, so that tests
/// can run with fixed values.
pub struct InitiatorParams {
    /// Random private exponent Xa (at least 160 bits).
    pub private_key: PrivateKey,
    /// The torrent's info hash.
    pub skey: Hash20,
    /// Methods we offer in `crypto_provide`.
    pub provide: CryptoMethods,
    /// Random padding after Ya (0..=512 bytes of random data).
    pub pad_a: Vec<u8>,
    /// Padding inside the encrypted request (0..=512 bytes; usually zeros).
    pub pad_c: Vec<u8>,
    /// Initial payload (IA), normally our BitTorrent handshake. May be empty.
    pub initial_payload: Vec<u8>,
}

enum State {
    WaitYb {
        params: InitiatorParams,
    },
    ScanVc {
        skey: Hash20,
        provide: CryptoMethods,
        encryptor: Rc4,
        decryptor: Rc4,
        pattern: [u8; 8],
    },
    ReadSelect {
        skey: Hash20,
        provide: CryptoMethods,
        encryptor: Rc4,
        decryptor: Rc4,
    },
    ReadPadD {
        skey: Hash20,
        method: CryptoMethod,
        encryptor: Rc4,
        decryptor: Rc4,
        len: usize,
    },
    Finished,
}

/// The connecting side (A) of the MSE handshake.
pub struct Initiator {
    state: State,
    input: InBuf,
    output: Vec<u8>,
}

impl Initiator {
    /// Start a handshake. Step 1 (`Ya ‖ PadA`) is queued in the output.
    pub fn new(params: InitiatorParams) -> Result<Self, MseError> {
        if params.pad_a.len() > MAX_PAD_LEN || params.pad_c.len() > MAX_PAD_LEN {
            return Err(MseError::PadTooLong);
        }
        assert!(
            params.initial_payload.len() <= u16::MAX as usize,
            "initial payload too long"
        );
        let mut output = Vec::with_capacity(DH_KEY_LEN + params.pad_a.len());
        output.extend_from_slice(&params.private_key.public_key().0);
        output.extend_from_slice(&params.pad_a);
        Ok(Self {
            state: State::WaitYb { params },
            input: InBuf::default(),
            output,
        })
    }

    /// Bytes to send to the peer now.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Feed bytes received from the peer.
    pub fn feed(&mut self, data: &[u8]) -> Result<Progress, MseError> {
        if matches!(self.state, State::Finished) {
            return Err(MseError::Finished);
        }
        self.input.push(data);
        loop {
            // On error, the state stays `Finished`.
            match std::mem::replace(&mut self.state, State::Finished) {
                State::WaitYb { params } => {
                    let Some(yb) = self.input.take(DH_KEY_LEN) else {
                        self.state = State::WaitYb { params };
                        return Ok(Progress::NeedMore);
                    };
                    let yb = PublicKey(yb.try_into().unwrap());
                    let s = params.private_key.shared_secret(&yb)?;
                    let skey = params.skey;

                    let out = &mut self.output;
                    out.extend_from_slice(&req1_hash(&s));
                    out.extend_from_slice(&xor20(&req2_hash(&skey), &req3_hash(&s)));
                    let start = out.len();
                    out.extend_from_slice(&VC);
                    out.extend_from_slice(&params.provide.0.to_be_bytes());
                    out.extend_from_slice(&(params.pad_c.len() as u16).to_be_bytes());
                    out.extend_from_slice(&params.pad_c);
                    out.extend_from_slice(&(params.initial_payload.len() as u16).to_be_bytes());
                    out.extend_from_slice(&params.initial_payload);
                    let mut encryptor = cipher_a(&s, &skey);
                    encryptor.apply(&mut out[start..]);

                    let decryptor = cipher_b(&s, &skey);
                    let mut pattern = VC;
                    cipher_b(&s, &skey).apply(&mut pattern);
                    self.state = State::ScanVc {
                        skey,
                        provide: params.provide,
                        encryptor,
                        decryptor,
                        pattern,
                    };
                }
                State::ScanVc {
                    skey,
                    provide,
                    encryptor,
                    mut decryptor,
                    pattern,
                } => {
                    let window = MAX_PAD_LEN + VC.len();
                    let avail = self.input.available();
                    let limit = avail.len().min(window);
                    match find(&avail[..limit], &pattern) {
                        Some(pos) => {
                            self.input.skip(pos + VC.len());
                            let mut vc = pattern;
                            decryptor.apply(&mut vc);
                            debug_assert_eq!(vc, VC);
                            self.state = State::ReadSelect {
                                skey,
                                provide,
                                encryptor,
                                decryptor,
                            };
                        }
                        None if avail.len() >= window => return Err(MseError::SyncOverrun),
                        None => {
                            self.state = State::ScanVc {
                                skey,
                                provide,
                                encryptor,
                                decryptor,
                                pattern,
                            };
                            return Ok(Progress::NeedMore);
                        }
                    }
                }
                State::ReadSelect {
                    skey,
                    provide,
                    encryptor,
                    mut decryptor,
                } => {
                    let Some(raw) = self.input.take(6) else {
                        self.state = State::ReadSelect {
                            skey,
                            provide,
                            encryptor,
                            decryptor,
                        };
                        return Ok(Progress::NeedMore);
                    };
                    let mut b: [u8; 6] = raw.try_into().unwrap();
                    decryptor.apply(&mut b);
                    let select = u32::from_be_bytes(b[..4].try_into().unwrap());
                    let method = match select {
                        0x01 => CryptoMethod::Plaintext,
                        0x02 => CryptoMethod::Rc4,
                        other if other.count_ones() != 1 => {
                            return Err(MseError::BadSelect(other));
                        }
                        other => return Err(MseError::SelectNotOffered(other)),
                    };
                    if !provide.contains(method.bits()) {
                        return Err(MseError::SelectNotOffered(select));
                    }
                    let len = u16::from_be_bytes([b[4], b[5]]) as usize;
                    if len > MAX_PAD_LEN {
                        return Err(MseError::PadTooLong);
                    }
                    self.state = State::ReadPadD {
                        skey,
                        method,
                        encryptor,
                        decryptor,
                        len,
                    };
                }
                State::ReadPadD {
                    skey,
                    method,
                    encryptor,
                    mut decryptor,
                    len,
                } => {
                    let Some(pad) = self.input.take(len) else {
                        self.state = State::ReadPadD {
                            skey,
                            method,
                            encryptor,
                            decryptor,
                            len,
                        };
                        return Ok(Progress::NeedMore);
                    };
                    let mut pad = pad.to_vec();
                    decryptor.apply(&mut pad);
                    let leftover = std::mem::take(&mut self.input).into_rest();
                    return Ok(Progress::Done(Box::new(Established {
                        method,
                        encryptor,
                        decryptor,
                        skey,
                        initial_payload: Vec::new(),
                        leftover,
                    })));
                }
                State::Finished => return Err(MseError::Finished),
            }
        }
    }

    /// Call when the peer closed the stream. Always an error: a finished
    /// handshake has already returned [`Progress::Done`].
    pub fn on_eof(&mut self) -> MseError {
        self.state = State::Finished;
        MseError::Truncated
    }
}
