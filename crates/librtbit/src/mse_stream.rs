//! Async glue for MSE/PE (protocol encryption).
//!
//! The handshake itself is the sans-IO state machine in
//! `peer_binary_protocol::mse`. This module drives it over a connection,
//! wraps the resulting stream in RC4 reader/writer adapters when the RC4
//! method was selected, and holds the session-wide policy: the configured
//! [`EncryptionMode`], the memory of peers that failed MSE (so `Prefer` goes
//! straight to plaintext for an hour), and the MSE counters.

use std::{
    collections::HashMap,
    net::SocketAddr,
    pin::Pin,
    sync::atomic::{AtomicU8, Ordering},
    task::{Context, Poll},
    time::{Duration, Instant},
};

use peer_binary_protocol::mse::{
    CryptoMethod, CryptoMethods, Established, Hash20, Initiator, InitiatorParams, MAX_PAD_LEN,
    PrivateKey, Progress, Rc4, Receiver, ReceiverParams, SkeyResolver,
};
use rand::RngExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::{
    session::EncryptionMode,
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectoredIntoCompat,
};

/// How long a peer that failed the MSE handshake is connected to in
/// plaintext directly (Prefer mode only).
pub(crate) const MSE_UNSUPPORTED_TTL: Duration = Duration::from_hours(1);

/// Hard cap on the "MSE unsupported" memory. At the cap, expired entries are
/// pruned; if it is still full, the soonest-to-expire eighth is evicted, so a
/// full scan happens at most once per `UNSUPPORTED_MAX / 8` inserts.
const UNSUPPORTED_MAX: usize = 4096;

/// The first bytes of a plaintext BitTorrent handshake.
pub(crate) const PLAINTEXT_HANDSHAKE_PREFIX: &[u8; 20] = b"\x13BitTorrent protocol";

/// Length of a plaintext BitTorrent handshake: pstrlen, pstr, reserved,
/// info hash, peer id.
pub(crate) const PLAINTEXT_HANDSHAKE_LEN: usize = 1 + 19 + 8 + 20 + 20;

gen_stats!(MseCountersAtomic MseCountersSnapshot, [
    mse_out_ok u64,
    mse_out_fallback u64,
    mse_in_ok u64,
    mse_in_rejected_plain u64,
    mse_fail u64
], []);

impl EncryptionMode {
    fn to_u8(self) -> u8 {
        match self {
            EncryptionMode::Disabled => 0,
            EncryptionMode::Prefer => 1,
            EncryptionMode::Required => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => EncryptionMode::Disabled,
            2 => EncryptionMode::Required,
            _ => EncryptionMode::Prefer,
        }
    }

    /// Methods offered as initiator (`crypto_provide`) or accepted as
    /// receiver. `None` for Disabled: no MSE at all.
    pub(crate) fn methods(self) -> Option<CryptoMethods> {
        match self {
            EncryptionMode::Disabled => None,
            EncryptionMode::Prefer => Some(CryptoMethods::BOTH),
            EncryptionMode::Required => Some(CryptoMethods::RC4),
        }
    }
}

/// Session-wide MSE policy and state. Lives on the stream connector so the
/// outgoing path (which only sees the connector) and the incoming path (the
/// session) share it.
#[derive(Debug, Default)]
pub(crate) struct MseContext {
    mode: AtomicU8Mode,
    unsupported: parking_lot::Mutex<HashMap<SocketAddr, Instant>>,
    pub counters: MseCountersAtomic,
}

#[derive(Debug)]
struct AtomicU8Mode(AtomicU8);

impl Default for AtomicU8Mode {
    fn default() -> Self {
        Self(AtomicU8::new(EncryptionMode::default().to_u8()))
    }
}

/// How the next outgoing connection to a peer should start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutgoingPlan {
    /// Plain BitTorrent handshake.
    Plaintext,
    /// MSE handshake offering these methods; fall back to plaintext once on
    /// failure when `fallback` is set.
    Mse {
        provide: CryptoMethods,
        fallback: bool,
    },
}

impl MseContext {
    pub fn mode(&self) -> EncryptionMode {
        EncryptionMode::from_u8(self.mode.0.load(Ordering::Relaxed))
    }

    /// Applies to new connections only.
    pub fn set_mode(&self, mode: EncryptionMode) {
        self.mode.0.store(mode.to_u8(), Ordering::Relaxed);
    }

    /// Undo [`Self::mark_unsupported`] for a mark that proved unfounded.
    pub fn forget_unsupported(&self, addr: SocketAddr) {
        self.unsupported.lock().remove(&addr);
    }

    pub fn outgoing_plan(&self, addr: SocketAddr) -> OutgoingPlan {
        self.outgoing_plan_at(addr, Instant::now())
    }

    fn outgoing_plan_at(&self, addr: SocketAddr, now: Instant) -> OutgoingPlan {
        match self.mode() {
            EncryptionMode::Disabled => OutgoingPlan::Plaintext,
            EncryptionMode::Required => OutgoingPlan::Mse {
                provide: CryptoMethods::RC4,
                fallback: false,
            },
            EncryptionMode::Prefer => {
                if self.is_unsupported_at(addr, now) {
                    OutgoingPlan::Plaintext
                } else {
                    OutgoingPlan::Mse {
                        provide: CryptoMethods::BOTH,
                        fallback: true,
                    }
                }
            }
        }
    }

    fn is_unsupported_at(&self, addr: SocketAddr, now: Instant) -> bool {
        let mut g = self.unsupported.lock();
        match g.get(&addr) {
            Some(until) if *until > now => true,
            Some(_) => {
                g.remove(&addr);
                false
            }
            None => false,
        }
    }

    /// Remember that `addr` failed MSE; Prefer goes plaintext to it for
    /// [`MSE_UNSUPPORTED_TTL`].
    pub fn mark_unsupported(&self, addr: SocketAddr) {
        self.mark_unsupported_at(addr, Instant::now())
    }

    fn mark_unsupported_at(&self, addr: SocketAddr, now: Instant) {
        let mut g = self.unsupported.lock();
        if g.len() >= UNSUPPORTED_MAX && !g.contains_key(&addr) {
            g.retain(|_, until| *until > now);
            if g.len() >= UNSUPPORTED_MAX {
                // Evict the soonest-to-expire batch to amortise the scan.
                let evict = UNSUPPORTED_MAX / 8;
                let mut untils: Vec<Instant> = g.values().copied().collect();
                let (_, cutoff, _) = untils.select_nth_unstable(evict - 1);
                let cutoff = *cutoff;
                let mut removed = 0;
                g.retain(|_, until| {
                    if *until <= cutoff && removed < evict {
                        removed += 1;
                        false
                    } else {
                        true
                    }
                });
            }
        }
        g.insert(addr, now + MSE_UNSUPPORTED_TTL);
    }
}

fn random_private_key() -> PrivateKey {
    let mut x = [0u8; 32];
    rand::fill(&mut x[..]);
    PrivateKey::from_be_bytes(&x)
}

fn random_pad() -> Vec<u8> {
    let len = rand::rng().random_range(0..=MAX_PAD_LEN);
    let mut pad = vec![0u8; len];
    rand::fill(&mut pad[..]);
    pad
}

fn io_err(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
}

/// Run the initiator side of the handshake. The initial payload (IA) is left
/// empty; the BitTorrent handshake follows over the wrapped stream.
pub(crate) async fn initiate<R, W>(
    read: &mut R,
    write: &mut W,
    skey: Hash20,
    provide: CryptoMethods,
) -> std::io::Result<Established>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut hs = Initiator::new(InitiatorParams {
        private_key: random_private_key(),
        skey,
        provide,
        pad_a: random_pad(),
        pad_c: Vec::new(),
        initial_payload: Vec::new(),
    })
    .map_err(io_err)?;
    write.write_all(&hs.take_output()).await?;
    let mut buf = vec![0u8; 4096];
    loop {
        let n = read.read(&mut buf).await?;
        if n == 0 {
            return Err(io_err(hs.on_eof()));
        }
        let progress = hs.feed(&buf[..n]).map_err(io_err)?;
        let out = hs.take_output();
        if !out.is_empty() {
            write.write_all(&out).await?;
        }
        if let Progress::Done(est) = progress {
            return Ok(*est);
        }
    }
}

/// Run the receiver side. `prefix` holds bytes already read off the
/// connection (the 20 bytes used to tell MSE from plaintext).
pub(crate) async fn receive<R, W, S>(
    prefix: &[u8],
    read: &mut R,
    write: &mut W,
    allowed: CryptoMethods,
    resolver: S,
) -> std::io::Result<Established>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
    S: SkeyResolver,
{
    let mut hs = Receiver::new(
        ReceiverParams {
            private_key: random_private_key(),
            allowed,
            pad_b: random_pad(),
            pad_d: Vec::new(),
        },
        resolver,
    )
    .map_err(io_err)?;
    let mut progress = hs.feed(prefix).map_err(io_err)?;
    let mut buf = vec![0u8; 4096];
    loop {
        let out = hs.take_output();
        if !out.is_empty() {
            write.write_all(&out).await?;
        }
        if let Progress::Done(est) = progress {
            return Ok(*est);
        }
        let n = read.read(&mut buf).await?;
        if n == 0 {
            return Err(io_err(hs.on_eof()));
        }
        progress = hs.feed(&buf[..n]).map_err(io_err)?;
    }
}

/// Wrap a connection after a completed handshake: RC4 both ways when that
/// method was selected, and in all cases replay the initial payload and any
/// bytes that arrived after the handshake.
pub(crate) fn wrap(
    read: BoxAsyncReadVectored,
    write: BoxAsyncWrite,
    est: Established,
) -> (BoxAsyncReadVectored, BoxAsyncWrite) {
    let Established {
        method,
        encryptor,
        decryptor,
        initial_payload,
        leftover,
        ..
    } = est;
    match method {
        CryptoMethod::Rc4 => {
            let inner = Rc4Read::new(PrefixedRead::new(leftover, read), decryptor);
            let r = PrefixedRead::new(initial_payload, inner).into_vectored_compat();
            (Box::new(r), Box::new(Rc4Write::new(write, encryptor)))
        }
        CryptoMethod::Plaintext => {
            let mut prefix = initial_payload;
            prefix.extend_from_slice(&leftover);
            let r = PrefixedRead::new(prefix, read).into_vectored_compat();
            (Box::new(r), write)
        }
    }
}

/// Replays `prefix` before reading from `inner`.
pub(crate) struct PrefixedRead<R> {
    prefix: Vec<u8>,
    pos: usize,
    inner: R,
    /// An inner read error that arrived while topping up after the prefix.
    /// The prefix bytes are returned first; the error surfaces on the next read.
    deferred_err: Option<std::io::Error>,
}

impl<R> PrefixedRead<R> {
    pub fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
            deferred_err: None,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for PrefixedRead<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if let Some(e) = this.deferred_err.take() {
            return Poll::Ready(Err(e));
        }
        if this.pos < this.prefix.len() {
            let n = (this.prefix.len() - this.pos).min(buf.remaining());
            buf.put_slice(&this.prefix[this.pos..this.pos + n]);
            this.pos += n;
            if this.pos < this.prefix.len() {
                return Poll::Ready(Ok(()));
            }
            this.prefix = Vec::new();
            this.pos = 0;
            // Callers such as `ReadBuf::read_handshake` expect a whole
            // message from one read, so top up with whatever the inner
            // stream already has, without waiting for more.
            if buf.remaining() > 0 {
                return match Pin::new(&mut this.inner).poll_read(cx, buf) {
                    Poll::Pending => Poll::Ready(Ok(())),
                    // The prefix is already in `buf`: hand it over and report
                    // the error on the next read instead of dropping the prefix.
                    Poll::Ready(Err(e)) => {
                        this.deferred_err = Some(e);
                        Poll::Ready(Ok(()))
                    }
                    ready => ready,
                };
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

/// Decrypts everything read from `inner` with RC4.
pub(crate) struct Rc4Read<R> {
    inner: R,
    cipher: Rc4,
}

impl<R> Rc4Read<R> {
    pub fn new(inner: R, cipher: Rc4) -> Self {
        Self { inner, cipher }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Rc4Read<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        std::task::ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        this.cipher.apply(&mut buf.filled_mut()[before..]);
        Poll::Ready(Ok(()))
    }
}

/// Largest chunk encrypted per `poll_write`.
const RC4_WRITE_CHUNK: usize = 16 * 1024;

/// Encrypts everything written with RC4.
///
/// RC4 is a stream cipher, so bytes are encrypted exactly once. A chunk
/// encrypted in one `poll_write` is held until the inner writer took all of
/// it, and only then reported as written. If the inner writer is not ready,
/// `poll_write` returns `Pending`; the caller retries with the same buffer
/// (as `write_all` does) and the held ciphertext is sent, not re-encrypted.
pub(crate) struct Rc4Write<W> {
    inner: W,
    cipher: Rc4,
    pending: Vec<u8>,
    pending_pos: usize,
    /// Plaintext length the pending ciphertext stands for.
    pending_accepted: usize,
}

impl<W> Rc4Write<W> {
    pub fn new(inner: W, cipher: Rc4) -> Self {
        Self {
            inner,
            cipher,
            pending: Vec::new(),
            pending_pos: 0,
            pending_accepted: 0,
        }
    }
}

impl<W: AsyncWrite + Unpin> Rc4Write<W> {
    fn poll_drain(&mut self, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        while self.pending_pos < self.pending.len() {
            let n = std::task::ready!(
                Pin::new(&mut self.inner).poll_write(cx, &self.pending[self.pending_pos..])
            )?;
            if n == 0 {
                return Poll::Ready(Err(std::io::ErrorKind::WriteZero.into()));
            }
            self.pending_pos += n;
        }
        self.pending.clear();
        self.pending_pos = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Rc4Write<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        if this.pending_accepted > buf.len() {
            // The held ciphertext stands for `pending_accepted` plaintext bytes;
            // a shorter retry buffer could not be acknowledged without
            // reporting more than it holds. Callers must retry with the same
            // buffer, so refuse instead of returning `n > buf.len()`.
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Rc4Write retried with a shorter buffer than the pending write",
            )));
        }
        if this.pending_accepted == 0 {
            if buf.is_empty() {
                return Poll::Ready(Ok(0));
            }
            let n = buf.len().min(RC4_WRITE_CHUNK);
            this.pending.clear();
            this.pending.extend_from_slice(&buf[..n]);
            this.cipher.apply(&mut this.pending);
            this.pending_pos = 0;
            this.pending_accepted = n;
        }
        std::task::ready!(this.poll_drain(cx))?;
        let n = std::mem::take(&mut this.pending_accepted);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_drain(cx))?;
        this.pending_accepted = 0;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_drain(cx))?;
        this.pending_accepted = 0;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use peer_binary_protocol::mse::{CryptoMethod, CryptoMethods, Hash20, req2_hash};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const SKEY: Hash20 = [7u8; 20];

    fn resolver(req2: &Hash20) -> Option<Hash20> {
        (*req2 == req2_hash(&SKEY)).then_some(SKEY)
    }

    /// Full handshake over an in-memory duplex with tiny buffers (forcing
    /// partial reads and writes), then data both ways through the wrappers.
    async fn roundtrip(provide: CryptoMethods, allowed: CryptoMethods, expect: CryptoMethod) {
        // Larger than any single handshake message (608 bytes), so neither side
        // blocks writing while the other also writes; still small enough to
        // split the 50 kB payload into many partial writes.
        let (a, b) = tokio::io::duplex(2048);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);

        let init = async {
            let est = initiate(&mut ar, &mut aw, SKEY, provide).await.unwrap();
            assert_eq!(est.method, expect);
            let (mut r, mut w) = wrap(Box::new(ar.into_vectored_compat()), Box::new(aw), est);
            let msg: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
            w.write_all(&msg).await.unwrap();
            w.flush().await.unwrap();
            let mut back = vec![0u8; 3];
            r.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"ack");
        };
        let recv = async {
            let mut first = [0u8; 20];
            br.read_exact(&mut first).await.unwrap();
            assert_ne!(&first, PLAINTEXT_HANDSHAKE_PREFIX);
            let est = receive(&first, &mut br, &mut bw, allowed, resolver)
                .await
                .unwrap();
            assert_eq!(est.method, expect);
            assert_eq!(est.skey, SKEY);
            let (mut r, mut w) = wrap(Box::new(br.into_vectored_compat()), Box::new(bw), est);
            let mut got = vec![0u8; 50_000];
            r.read_exact(&mut got).await.unwrap();
            let want: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
            assert_eq!(got, want);
            w.write_all(b"ack").await.unwrap();
        };
        tokio::join!(init, recv);
    }

    #[tokio::test]
    async fn rc4_roundtrip() {
        roundtrip(CryptoMethods::BOTH, CryptoMethods::BOTH, CryptoMethod::Rc4).await;
        roundtrip(CryptoMethods::RC4, CryptoMethods::BOTH, CryptoMethod::Rc4).await;
    }

    #[tokio::test]
    async fn plaintext_method_roundtrip() {
        roundtrip(
            CryptoMethods::BOTH,
            CryptoMethods::PLAINTEXT,
            CryptoMethod::Plaintext,
        )
        .await;
    }

    #[tokio::test]
    async fn rc4_stream_is_not_plaintext_on_the_wire() {
        // What the writer emits must not contain the plaintext it was given.
        let (a, mut b) = tokio::io::duplex(1 << 16);
        let mut w = Rc4Write::new(a, Rc4::new_discarded(b"k"));
        w.write_all(PLAINTEXT_HANDSHAKE_PREFIX).await.unwrap();
        w.flush().await.unwrap();
        let mut got = [0u8; 20];
        b.read_exact(&mut got).await.unwrap();
        assert_ne!(&got, PLAINTEXT_HANDSHAKE_PREFIX);
        let mut c = Rc4::new_discarded(b"k");
        c.apply(&mut got);
        assert_eq!(&got, PLAINTEXT_HANDSHAKE_PREFIX);
    }

    #[tokio::test]
    async fn prefixed_read_returns_prefix_and_ready_data_in_one_read() {
        // `ReadBuf::read_handshake` parses the handshake from a single read,
        // so the peeked bytes and the rest must come back together.
        let rest: &[u8] = &[1u8; 48];
        let mut r = PrefixedRead::new(PLAINTEXT_HANDSHAKE_PREFIX.to_vec(), rest);
        let mut buf = [0u8; 256];
        let n = r.read(&mut buf).await.unwrap();
        assert_eq!(n, PLAINTEXT_HANDSHAKE_LEN);
        assert_eq!(&buf[..20], PLAINTEXT_HANDSHAKE_PREFIX);
        assert_eq!(&buf[20..n], rest);
        assert_eq!(r.read(&mut buf).await.unwrap(), 0);
    }

    /// Inner writer that returns `Pending` on its first write, then accepts all.
    struct StallOnce {
        stalled: bool,
        written: Vec<u8>,
    }

    impl AsyncWrite for StallOnce {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if !self.stalled {
                self.stalled = true;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            self.written.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn rc4_write_never_acknowledges_more_than_the_buffer() {
        let mut w = Rc4Write::new(
            StallOnce {
                stalled: false,
                written: Vec::new(),
            },
            Rc4::new_discarded(b"k"),
        );
        let long = [1u8; 100];
        let short = [1u8; 10];
        // First poll stalls, leaving 100 bytes of ciphertext held.
        let first =
            std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut w).poll_write(cx, &long))).await;
        assert!(first.is_pending());
        // Abandoned; the retry carries a shorter buffer.
        let retry = std::future::poll_fn(|cx| Pin::new(&mut w).poll_write(cx, &short)).await;
        match retry {
            Ok(n) => assert!(n <= short.len(), "acknowledged {n} > {}", short.len()),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput),
        }
    }

    /// Read that fails on first poll.
    struct FailRead;

    impl AsyncRead for FailRead {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Ready(Err(std::io::Error::other("boom")))
        }
    }

    #[tokio::test]
    async fn prefixed_read_returns_prefix_before_inner_error() {
        let mut r = PrefixedRead::new(PLAINTEXT_HANDSHAKE_PREFIX.to_vec(), FailRead);
        let mut buf = [0u8; 256];
        let n = r.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], PLAINTEXT_HANDSHAKE_PREFIX);
        let err = r.read(&mut buf).await.unwrap_err();
        assert_eq!(err.to_string(), "boom");
    }

    #[test]
    fn plans_per_mode_and_fallback_memory() {
        let ctx = MseContext::default();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 6881));
        let now = Instant::now();
        assert_eq!(ctx.mode(), EncryptionMode::Prefer);
        assert_eq!(
            ctx.outgoing_plan_at(addr, now),
            OutgoingPlan::Mse {
                provide: CryptoMethods::BOTH,
                fallback: true
            }
        );
        ctx.mark_unsupported_at(addr, now);
        assert_eq!(ctx.outgoing_plan_at(addr, now), OutgoingPlan::Plaintext);
        // Still remembered just before the hour is up, forgotten after.
        let almost = now + MSE_UNSUPPORTED_TTL - Duration::from_secs(1);
        assert_eq!(ctx.outgoing_plan_at(addr, almost), OutgoingPlan::Plaintext);
        let later = now + MSE_UNSUPPORTED_TTL + Duration::from_secs(1);
        assert!(matches!(
            ctx.outgoing_plan_at(addr, later),
            OutgoingPlan::Mse { .. }
        ));

        // Required ignores the memory and never goes plaintext.
        ctx.mark_unsupported_at(addr, now);
        ctx.set_mode(EncryptionMode::Required);
        assert_eq!(
            ctx.outgoing_plan_at(addr, now),
            OutgoingPlan::Mse {
                provide: CryptoMethods::RC4,
                fallback: false
            }
        );
        ctx.set_mode(EncryptionMode::Disabled);
        assert_eq!(ctx.outgoing_plan_at(addr, now), OutgoingPlan::Plaintext);
    }

    #[test]
    fn unsupported_memory_is_hard_capped_and_keeps_newest() {
        let ctx = MseContext::default();
        let base = Instant::now();
        let total = UNSUPPORTED_MAX * 2 + 123;
        let addr_of = |i: usize| {
            let [_, b, c, d] = u32::try_from(i)
                .expect("test index fits in u32")
                .to_be_bytes();
            SocketAddr::from((Ipv4Addr::new(10, b, c, d), 6881))
        };
        for i in 0..total {
            // All unexpired: each insert is a millisecond after the last.
            ctx.mark_unsupported_at(addr_of(i), base + Duration::from_millis(i as u64));
            assert!(ctx.unsupported.lock().len() <= UNSUPPORTED_MAX);
        }
        let g = ctx.unsupported.lock();
        assert!(g.len() > UNSUPPORTED_MAX / 2);
        for i in (total - 100)..total {
            assert!(g.contains_key(&addr_of(i)), "newest entry {i} was evicted");
        }
        assert!(!g.contains_key(&addr_of(0)));
    }
}
