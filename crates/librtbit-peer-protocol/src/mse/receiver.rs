use super::{
    CryptoMethod, CryptoMethods, DH_KEY_LEN, Established, Hash20, InBuf, MAX_PAD_LEN, MseError,
    PrivateKey, Progress, PublicKey, Rc4, SharedSecret, VC, cipher_a, cipher_b, find, req1_hash,
    req3_hash, xor20,
};

/// Finds the SKEY (info hash) for a `HASH('req2', SKEY)` value. Implemented
/// for closures; a session would keep a map keyed by [`super::req2_hash`].
pub trait SkeyResolver {
    fn resolve(&self, req2: &Hash20) -> Option<Hash20>;
}

impl<F: Fn(&Hash20) -> Option<Hash20>> SkeyResolver for F {
    fn resolve(&self, req2: &Hash20) -> Option<Hash20> {
        self(req2)
    }
}

/// Everything the receiver needs, including its randomness.
pub struct ReceiverParams {
    /// Random private exponent Xb (at least 160 bits).
    pub private_key: PrivateKey,
    /// Methods we accept. RC4 is chosen whenever both sides allow it.
    pub allowed: CryptoMethods,
    /// Random padding after Yb (0..=512 bytes).
    pub pad_b: Vec<u8>,
    /// Padding inside the encrypted reply (0..=512 bytes; usually zeros).
    pub pad_d: Vec<u8>,
}

struct Keys {
    skey: Hash20,
    encryptor: Rc4,
    decryptor: Rc4,
}

enum State {
    WaitYa,
    ScanReq1 {
        s: SharedSecret,
        marker: Hash20,
    },
    ReadSkey {
        s: SharedSecret,
    },
    ReadVcProvide {
        keys: Keys,
    },
    ReadPadC {
        keys: Keys,
        provide: CryptoMethods,
        len: usize,
    },
    ReadIa {
        keys: Keys,
        provide: CryptoMethods,
        len: usize,
    },
    Finished,
}

/// The accepting side (B) of the MSE handshake.
pub struct Receiver<R> {
    state: State,
    private_key: PrivateKey,
    allowed: CryptoMethods,
    pad_b: Vec<u8>,
    pad_d: Vec<u8>,
    resolver: R,
    input: InBuf,
    output: Vec<u8>,
}

impl<R: SkeyResolver> Receiver<R> {
    pub fn new(params: ReceiverParams, resolver: R) -> Result<Self, MseError> {
        if params.pad_b.len() > MAX_PAD_LEN || params.pad_d.len() > MAX_PAD_LEN {
            return Err(MseError::PadTooLong);
        }
        Ok(Self {
            state: State::WaitYa,
            private_key: params.private_key,
            allowed: params.allowed,
            pad_b: params.pad_b,
            pad_d: params.pad_d,
            resolver,
            input: InBuf::default(),
            output: Vec::new(),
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
            match std::mem::replace(&mut self.state, State::Finished) {
                State::WaitYa => {
                    let Some(ya) = self.input.take(DH_KEY_LEN) else {
                        self.state = State::WaitYa;
                        return Ok(Progress::NeedMore);
                    };
                    let ya = PublicKey(ya.try_into().unwrap());
                    let s = self.private_key.shared_secret(&ya)?;
                    self.output
                        .extend_from_slice(&self.private_key.public_key().0);
                    self.output.extend_from_slice(&self.pad_b);
                    self.state = State::ScanReq1 {
                        marker: req1_hash(&s),
                        s,
                    };
                }
                State::ScanReq1 { s, marker } => {
                    let window = MAX_PAD_LEN + marker.len();
                    let avail = self.input.available();
                    let limit = avail.len().min(window);
                    match find(&avail[..limit], &marker) {
                        Some(pos) => {
                            self.input.skip(pos + marker.len());
                            self.state = State::ReadSkey { s };
                        }
                        None if avail.len() >= window => return Err(MseError::SyncOverrun),
                        None => {
                            self.state = State::ScanReq1 { s, marker };
                            return Ok(Progress::NeedMore);
                        }
                    }
                }
                State::ReadSkey { s } => {
                    let Some(raw) = self.input.take(20) else {
                        self.state = State::ReadSkey { s };
                        return Ok(Progress::NeedMore);
                    };
                    let req2 = xor20(&raw.try_into().unwrap(), &req3_hash(&s));
                    let skey = self.resolver.resolve(&req2).ok_or(MseError::UnknownSkey)?;
                    self.state = State::ReadVcProvide {
                        keys: Keys {
                            skey,
                            encryptor: cipher_b(&s, &skey),
                            decryptor: cipher_a(&s, &skey),
                        },
                    };
                }
                State::ReadVcProvide { mut keys } => {
                    let Some(raw) = self.input.take(14) else {
                        self.state = State::ReadVcProvide { keys };
                        return Ok(Progress::NeedMore);
                    };
                    let mut b: [u8; 14] = raw.try_into().unwrap();
                    keys.decryptor.apply(&mut b);
                    if b[..8] != VC {
                        return Err(MseError::BadVc);
                    }
                    let provide = CryptoMethods(u32::from_be_bytes(b[8..12].try_into().unwrap()));
                    let len = u16::from_be_bytes([b[12], b[13]]) as usize;
                    if len > MAX_PAD_LEN {
                        return Err(MseError::PadTooLong);
                    }
                    self.state = State::ReadPadC { keys, provide, len };
                }
                State::ReadPadC {
                    mut keys,
                    provide,
                    len,
                } => {
                    // PadC plus the 2-byte IA length.
                    let Some(raw) = self.input.take(len + 2) else {
                        self.state = State::ReadPadC { keys, provide, len };
                        return Ok(Progress::NeedMore);
                    };
                    let mut b = raw.to_vec();
                    keys.decryptor.apply(&mut b);
                    let ia_len = u16::from_be_bytes([b[len], b[len + 1]]) as usize;
                    self.state = State::ReadIa {
                        keys,
                        provide,
                        len: ia_len,
                    };
                }
                State::ReadIa {
                    mut keys,
                    provide,
                    len,
                } => {
                    let Some(raw) = self.input.take(len) else {
                        self.state = State::ReadIa { keys, provide, len };
                        return Ok(Progress::NeedMore);
                    };
                    let mut initial_payload = raw.to_vec();
                    keys.decryptor.apply(&mut initial_payload);

                    let method = select(provide, self.allowed)?;
                    let start = self.output.len();
                    self.output.extend_from_slice(&VC);
                    self.output
                        .extend_from_slice(&method.bits().0.to_be_bytes());
                    self.output
                        .extend_from_slice(&(self.pad_d.len() as u16).to_be_bytes());
                    self.output.extend_from_slice(&self.pad_d);
                    keys.encryptor.apply(&mut self.output[start..]);

                    let leftover = std::mem::take(&mut self.input).into_rest();
                    return Ok(Progress::Done(Box::new(Established {
                        method,
                        encryptor: keys.encryptor,
                        decryptor: keys.decryptor,
                        skey: keys.skey,
                        initial_payload,
                        leftover,
                    })));
                }
                State::Finished => return Err(MseError::Finished),
            }
        }
    }

    /// Call when the peer closed the stream before the handshake finished.
    pub fn on_eof(&mut self) -> MseError {
        self.state = State::Finished;
        MseError::Truncated
    }
}

/// RC4 when both sides allow it, else plaintext when both allow that.
pub(crate) fn select(
    provide: CryptoMethods,
    allowed: CryptoMethods,
) -> Result<CryptoMethod, MseError> {
    let common = provide.intersect(allowed);
    if common.contains(CryptoMethods::RC4) {
        Ok(CryptoMethod::Rc4)
    } else if common.contains(CryptoMethods::PLAINTEXT) {
        Ok(CryptoMethod::Plaintext)
    } else {
        Err(MseError::NoCommonMethod)
    }
}
