use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{Error, Result, session::CheckedIncomingConnection, stream_connect::ConnectionKind};
use buffers::{ByteBuf, ByteBufOwned};
use futures::TryFutureExt;
use librtbit_core::{
    hash_id::Id20,
    lengths::{ChunkInfo, ValidPieceIndex},
    peer_id::try_decode_peer_id,
};
use parking_lot::RwLock;
use peer_binary_protocol::{
    Handshake, MAX_MSG_LEN, Message,
    extended::{
        ExtendedMessage, PeerExtendedMessageIds, handshake::ExtendedHandshake,
        ut_metadata::UtMetadata, ut_pex::UtPex,
    },
    serialize_piece_preamble,
};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::time::timeout;
use tracing::{Instrument, debug, trace, trace_span};

use crate::{
    mse_stream::{self, OutgoingPlan},
    read_buf::ReadBuf,
    session::EncryptionMode,
    spawn_utils::BlockingSpawner,
    stream_connect::StreamConnector,
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
};

pub trait PeerConnectionHandler {
    fn on_connected(&self, _connection_time: Duration) {}
    fn should_send_bitfield(&self) -> bool;
    fn serialize_bitfield_message_to_buf(&self, buf: &mut [u8]) -> anyhow::Result<usize>;
    fn on_handshake(&self, handshake: Handshake, ckind: ConnectionKind) -> anyhow::Result<()>;
    fn on_extended_handshake(
        &self,
        extended_handshake: &ExtendedHandshake<ByteBuf>,
    ) -> anyhow::Result<()>;
    async fn on_received_message(&self, msg: Message<'_>) -> anyhow::Result<()>;
    fn should_transmit_have(&self, id: ValidPieceIndex) -> bool;
    fn on_uploaded_bytes(&self, bytes: u32);
    fn read_chunk(&self, chunk: &ChunkInfo, buf: &mut [u8]) -> anyhow::Result<()>;
    fn upload_slot_semaphore(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        None
    }
    fn dht_port(&self) -> Option<u16> {
        None
    }
    fn update_my_extended_handshake(
        &self,
        _handshake: &mut ExtendedHandshake<ByteBuf>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}

#[derive(Debug)]
pub enum WriterRequest {
    Message(Message<'static>),
    UtMetadata(UtMetadata<ByteBufOwned>),
    UtPex(UtPex<ByteBufOwned>),
    UtHolepunch(peer_binary_protocol::extended::ut_holepunch::HolepunchMessage),
    ReadChunkRequest(ChunkInfo),
    Disconnect(anyhow::Result<()>),
}

#[serde_as]
#[derive(Default, Debug, Copy, Clone, Serialize, Deserialize, Eq, PartialEq)]
pub struct PeerConnectionOptions {
    #[serde_as(as = "Option<serde_with::DurationSeconds>")]
    pub connect_timeout: Option<Duration>,

    #[serde_as(as = "Option<serde_with::DurationSeconds>")]
    pub read_write_timeout: Option<Duration>,

    #[serde_as(as = "Option<serde_with::DurationSeconds>")]
    pub keep_alive_interval: Option<Duration>,
}

pub(crate) struct PeerConnection<H> {
    handler: H,
    addr: SocketAddr,
    info_hash: Id20,
    peer_id: Id20,
    options: PeerConnectionOptions,
    spawner: BlockingSpawner,
    connector: Arc<StreamConnector>,
}

#[cfg(not(feature = "miri"))]
pub(crate) async fn with_timeout<T>(
    name: &'static str,
    timeout_value: Duration,
    fut: impl std::future::Future<Output = Result<T>>,
) -> crate::Result<T> {
    match timeout(timeout_value, fut).await {
        Ok(v) => v,
        Err(_) => Err(Error::Timeout(name)),
    }
}

#[cfg(feature = "miri")]
pub(crate) async fn with_timeout<T>(
    _name: &'static str,
    _timeout_value: Duration,
    fut: impl std::future::Future<Output = Result<T>>,
) -> crate::Result<T> {
    fut.await
}

/// An outgoing connection that has exchanged BitTorrent handshakes.
struct Established {
    ckind: ConnectionKind,
    read: BoxAsyncReadVectored,
    write: BoxAsyncWrite,
    read_buf: ReadBuf,
    write_buf: Box<[u8; MAX_MSG_LEN]>,
    handshake: Handshake,
}

/// Connect to a peer and exchange handshakes.
///
/// Some networks (split-TCP VPN exits, for one) complete a TCP connection to an
/// address where nothing is listening. TCP then always wins the connect race
/// and uTP is never tried, so a TCP connection that yields no handshake is
/// retried once without TCP.
async fn establish_outgoing(
    connector: &StreamConnector,
    addr: SocketAddr,
    info_hash: Id20,
    peer_id: Id20,
    connect_timeout: Duration,
    rwtimeout: Duration,
) -> Result<Established> {
    // Read once, so a failed TCP attempt that marks the peer as not speaking
    // MSE doesn't also downgrade the retry.
    let plan = connector.mse().outgoing_plan(addr);
    let attempt = async |without_tcp: bool, kind: &mut Option<ConnectionKind>| {
        use tokio::io::AsyncWriteExt;

        let (ckind, mut read, mut write) = connect_maybe_encrypted(
            connector,
            addr,
            info_hash,
            plan,
            without_tcp,
            kind,
            connect_timeout,
            rwtimeout,
        )
        .await?;

        let mut write_buf = Box::new([0u8; MAX_MSG_LEN]);
        let hsz = Handshake::new(info_hash, peer_id).serialize_unchecked_len(&mut *write_buf);
        with_timeout(
            "writing",
            rwtimeout,
            write
                .write_all(&write_buf[..hsz])
                .map_err(Error::WriteHandshake),
        )
        .await?;

        let mut read_buf = ReadBuf::new();
        let handshake = read_buf.read_handshake(&mut read, rwtimeout).await?;
        if handshake.info_hash != info_hash {
            return Err(Error::WrongInfoHash);
        }
        if handshake.peer_id == peer_id {
            return Err(Error::ConnectingToOurselves);
        }
        Ok(Established {
            ckind,
            read,
            write,
            read_buf,
            write_buf,
            handshake,
        })
    };

    let mut first_kind = None;
    let err = match attempt(false, &mut first_kind).await {
        Ok(est) => return Ok(est),
        Err(e) => e,
    };
    let retry = matches!(first_kind, Some(ConnectionKind::Tcp))
        && matches!(connector.peer_transport(), Some(crate::PeerTransport::Both))
        && !matches!(err, Error::WrongInfoHash | Error::ConnectingToOurselves);
    if !retry {
        return Err(err);
    }
    debug!("no handshake over TCP, retrying over uTP: {err:#}");
    // Silence over TCP said nothing about the peer's MSE support.
    connector.mse().forget_unsupported(addr);
    // The TCP error stays the reported one if uTP gets nowhere either.
    attempt(true, &mut None).await.map_err(|_| err)
}

/// Connect, then run the MSE handshake when `plan` asks for it. In Prefer mode
/// a failed handshake is retried once in plaintext on a fresh connection and
/// the peer is remembered (see [`crate::mse_stream::MSE_UNSUPPORTED_TTL`]).
/// Every failure here is an ordinary connect error, never a ban. `kind` is set
/// as soon as a connection is up, even if the handshake then fails.
#[allow(clippy::too_many_arguments)]
async fn connect_maybe_encrypted(
    connector: &StreamConnector,
    addr: SocketAddr,
    info_hash: Id20,
    plan: OutgoingPlan,
    without_tcp: bool,
    kind: &mut Option<ConnectionKind>,
    connect_timeout: Duration,
    rwtimeout: Duration,
) -> Result<(ConnectionKind, BoxAsyncReadVectored, BoxAsyncWrite)> {
    let mse = connector.mse();
    let connect = async || {
        with_timeout("connecting", connect_timeout, async {
            if without_tcp {
                connector.connect_without_tcp(addr).await
            } else {
                connector.connect(addr).await
            }
        })
        .await
    };
    let (provide, fallback) = match plan {
        OutgoingPlan::Plaintext => {
            let conn = connect().await?;
            *kind = Some(conn.0);
            return Ok(conn);
        }
        OutgoingPlan::Mse { provide, fallback } => (provide, fallback),
    };

    let (ckind, mut read, mut write) = connect().await?;
    *kind = Some(ckind);
    let res = with_timeout(
        "MSE handshake",
        rwtimeout,
        mse_stream::initiate(&mut read, &mut write, info_hash.0, provide)
            .map_err(|e| Error::Anyhow(anyhow::Error::new(e).context("MSE handshake"))),
    )
    .await;
    match res {
        Ok(est) => {
            mse.counters.mse_out_ok(1);
            trace!(method = ?est.method, "outgoing MSE handshake done");
            let (read, write) = mse_stream::wrap(read, write, est);
            Ok((ckind, read, write))
        }
        Err(e) if fallback => {
            debug!("MSE handshake failed, retrying in plaintext: {e:#}");
            mse.counters.mse_out_fallback(1);
            mse.mark_unsupported(addr);
            drop((read, write));
            let conn = connect().await?;
            *kind = Some(conn.0);
            Ok(conn)
        }
        Err(e) => {
            mse.counters.mse_fail(1);
            Err(e)
        }
    }
}

struct ManagePeerArgs {
    handshake_supports_extended: bool,
    handshake_supports_dht: bool,
    read_buf: ReadBuf,
    write_buf: Box<[u8; MAX_MSG_LEN]>,
    read: BoxAsyncReadVectored,
    write: BoxAsyncWrite,
    outgoing_chan: tokio::sync::mpsc::UnboundedReceiver<WriterRequest>,
    have_broadcast: tokio::sync::broadcast::Receiver<ValidPieceIndex>,
}

impl<H: PeerConnectionHandler> PeerConnection<H> {
    pub fn new(
        addr: SocketAddr,
        info_hash: Id20,
        peer_id: Id20,
        handler: H,
        options: Option<PeerConnectionOptions>,
        spawner: BlockingSpawner,
        connector: Arc<StreamConnector>,
    ) -> Self {
        PeerConnection {
            handler,
            addr,
            info_hash,
            // In anonymous mode peers see a random id with no client prefix.
            peer_id: connector.anonymous().peer_id(peer_id),
            spawner,
            options: options.unwrap_or_default(),
            connector,
        }
    }

    // By the time this is called:
    // read_buf should start with valuable data. The handshake should be removed from it.
    pub async fn manage_peer_incoming(
        &self,
        outgoing_chan: tokio::sync::mpsc::UnboundedReceiver<WriterRequest>,
        mut incoming: CheckedIncomingConnection,
        have_broadcast: tokio::sync::broadcast::Receiver<ValidPieceIndex>,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;

        let rwtimeout = self
            .options
            .read_write_timeout
            .unwrap_or_else(|| Duration::from_secs(10));

        if incoming.handshake.info_hash != self.info_hash {
            return Err(Error::WrongInfoHash);
        }

        if incoming.handshake.peer_id == self.peer_id {
            return Err(Error::ConnectingToOurselves);
        }

        trace!(
            "incoming connection: id={:?}",
            try_decode_peer_id(incoming.handshake.peer_id)
        );

        let mut write_buf = Box::new([0u8; MAX_MSG_LEN]);
        let handshake = Handshake::new(self.info_hash, self.peer_id);
        let hlen = handshake.serialize_unchecked_len(&mut *write_buf);
        with_timeout(
            "writing handshake",
            rwtimeout,
            incoming
                .writer
                .write_all(&write_buf[..hlen])
                .map_err(Error::WriteHandshake),
        )
        .await?;

        let handshake_supports_extended = incoming.handshake.supports_extended();
        let handshake_supports_dht = incoming.handshake.supports_dht();

        self.handler
            .on_handshake(incoming.handshake, incoming.kind)
            .map_err(Error::Anyhow)?;

        self.manage_peer(ManagePeerArgs {
            handshake_supports_extended,
            handshake_supports_dht,
            read_buf: incoming.read_buf,
            write_buf,
            read: incoming.reader,
            write: incoming.writer,
            outgoing_chan,
            have_broadcast,
        })
        .await
    }

    pub async fn manage_peer_outgoing(
        &self,
        outgoing_chan: tokio::sync::mpsc::UnboundedReceiver<WriterRequest>,
        have_broadcast: tokio::sync::broadcast::Receiver<ValidPieceIndex>,
    ) -> Result<()> {
        let rwtimeout = self
            .options
            .read_write_timeout
            .unwrap_or_else(|| Duration::from_secs(10));

        let connect_timeout = self
            .options
            .connect_timeout
            .unwrap_or_else(|| Duration::from_secs(10));

        let now = Instant::now();
        let Established {
            ckind,
            read,
            write,
            read_buf,
            write_buf,
            handshake: h,
        } = establish_outgoing(
            &self.connector,
            self.addr,
            self.info_hash,
            self.peer_id,
            connect_timeout,
            rwtimeout,
        )
        .await?;

        async move {
            self.handler.on_connected(now.elapsed());

            let handshake_supports_extended = h.supports_extended();
            let handshake_supports_dht = h.supports_dht();
            trace!(
                peer_id=?h.peer_id,
                decoded_id=?try_decode_peer_id(h.peer_id),
                "connected",
            );

            self.handler.on_handshake(h, ckind).map_err(Error::Anyhow)?;

            self.manage_peer(ManagePeerArgs {
                handshake_supports_extended,
                handshake_supports_dht,
                read_buf,
                write_buf,
                read,
                write,
                outgoing_chan,
                have_broadcast,
            })
            .await
        }
        .instrument(trace_span!("", kind=%ckind))
        .await
    }

    async fn manage_peer(&self, args: ManagePeerArgs) -> Result<()> {
        let ManagePeerArgs {
            handshake_supports_extended,
            handshake_supports_dht,
            mut read_buf,
            mut write_buf,
            mut read,
            mut write,
            mut outgoing_chan,
            mut have_broadcast,
        } = args;

        use tokio::io::AsyncWriteExt;

        let rwtimeout = self
            .options
            .read_write_timeout
            .unwrap_or_else(|| Duration::from_secs(10));

        let extended_handshake: RwLock<Option<PeerExtendedMessageIds>> = RwLock::new(None);
        let extended_handshake_ref = &extended_handshake;
        let supports_extended = handshake_supports_extended;

        if supports_extended {
            let mut my_extended = ExtendedHandshake::new();
            // Anonymous mode leaves out the client name (BEP 10 `v`).
            if !self.connector.anonymous().enabled() {
                my_extended.v = Some(ByteBuf(crate::client_name_and_version().as_bytes()));
            }
            my_extended.yourip = Some(self.addr.ip().into());
            // BEP 10 `e`: we accept (and prefer or require) encrypted connections.
            if self.connector.mse().mode() != EncryptionMode::Disabled {
                my_extended.e = Some(1);
            }
            self.handler
                .update_my_extended_handshake(&mut my_extended)
                .map_err(Error::Anyhow)?;
            let my_extended = Message::Extended(ExtendedMessage::Handshake(my_extended));
            trace!("sending extended handshake: {:?}", &my_extended);
            let esz = my_extended.serialize(&mut *write_buf, &Default::default)?;
            with_timeout(
                "writing extended handshake",
                rwtimeout,
                write.write_all(&write_buf[..esz]).map_err(Error::Write),
            )
            .await?;
        }

        if handshake_supports_dht && let Some(port) = self.handler.dht_port() {
            let len = Message::Port(port).serialize(&mut *write_buf, &Default::default)?;
            with_timeout(
                "writing DHT port",
                rwtimeout,
                write.write_all(&write_buf[..len]).map_err(Error::Write),
            )
            .await?;
        }

        let writer = async move {
            let keep_alive_interval = self
                .options
                .keep_alive_interval
                .unwrap_or_else(|| Duration::from_secs(120));

            if self.handler.should_send_bitfield() {
                let len = self
                    .handler
                    .serialize_bitfield_message_to_buf(&mut *write_buf)
                    .map_err(Error::Anyhow)?;
                with_timeout(
                    "writing bitfield",
                    rwtimeout,
                    write.write_all(&write_buf[..len]).map_err(Error::Write),
                )
                .await?;
                trace!("sent bitfield");
            }

            let len = Message::Choke.serialize(&mut *write_buf, &Default::default)?;
            with_timeout(
                "writing",
                rwtimeout,
                write.write_all(&write_buf[..len]).map_err(Error::Write),
            )
            .await?;
            trace!("sent choke while waiting for an upload slot");

            let _upload_slot = match self.handler.upload_slot_semaphore() {
                Some(semaphore) => Some(
                    semaphore
                        .acquire_owned()
                        .await
                        .map_err(|_| Error::TorrentIsNotLive)?,
                ),
                None => None,
            };
            let len = Message::Unchoke.serialize(&mut *write_buf, &Default::default)?;
            with_timeout(
                "writing",
                rwtimeout,
                write.write_all(&write_buf[..len]).map_err(Error::Write),
            )
            .await?;
            trace!("sent unchoke after acquiring an upload slot");

            let mut broadcast_closed = false;

            loop {
                let req = loop {
                    break tokio::select! {
                        r = have_broadcast.recv(), if !broadcast_closed => match r {
                            Ok(id) => {
                                if self.handler.should_transmit_have(id) {
                                     WriterRequest::Message(Message::Have(id.get()))
                                } else {
                                    continue
                                }
                            },
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                broadcast_closed = true;
                                debug!("broadcast channel closed, will not poll it anymore");
                                continue
                            },
                            _ => continue
                        },
                        r = timeout(keep_alive_interval, outgoing_chan.recv()) => match r {
                            Ok(Some(msg)) => msg,
                            Ok(None) => {
                                return Err(Error::TorrentIsNotLive);
                            }
                            Err(_) => WriterRequest::Message(Message::KeepAlive),
                        }
                    };
                };

                tokio::task::yield_now().await;

                let mut uploaded_add = None;

                trace!("about to send: {:?}", &req);
                let ext_msg_ids = &|| {
                    extended_handshake_ref
                        .read()
                        .as_ref()
                        .map(|e| *e)
                        .unwrap_or_default()
                };

                let len = match req {
                    WriterRequest::Message(msg) => msg.serialize(&mut *write_buf, ext_msg_ids)?,
                    WriterRequest::UtMetadata(utm) => {
                        Message::Extended(ExtendedMessage::UtMetadata(utm.as_borrowed()))
                            .serialize(&mut *write_buf, ext_msg_ids)?
                    }
                    WriterRequest::UtPex(ut_pex) => {
                        Message::Extended(ExtendedMessage::UtPex(ut_pex.as_borrowed()))
                            .serialize(&mut *write_buf, ext_msg_ids)?
                    }
                    WriterRequest::UtHolepunch(hp) => {
                        Message::Extended(ExtendedMessage::UtHolepunch(hp))
                            .serialize(&mut *write_buf, ext_msg_ids)?
                    }
                    WriterRequest::ReadChunkRequest(chunk) => {
                        // `allow`, not `expect`: `mut` is only needed by the `cfg(test)` block below,
                        // so `unused_mut` fires in non-test builds only.
                        #[allow(unused_mut)]
                        let mut skip_reading_for_e2e_tests = false;

                        #[cfg(test)]
                        {
                            use tracing::warn;
                            // This is poor-mans fault injection for running e2e tests.
                            use crate::tests::test_util::TestPeerMetadata;
                            let tpm = TestPeerMetadata::from_peer_id(self.peer_id);
                            use rand::RngExt;
                            if rand::rng().random_bool(tpm.disconnect_probability()) {
                                return Err(Error::TestDisconnect);
                            }

                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "test-only fault injection: the sleep is a few ms at most, far below u64::MAX"
                            )]
                            let sleep_ms = (rand::rng().random::<f64>()
                                * (tpm.max_random_sleep_ms as f64))
                                as u64;
                            if sleep_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                            }

                            if rand::rng().random_bool(tpm.bad_data_probability()) {
                                warn!(
                                    "will NOT actually read the data to simulate a malicious peer that sends garbage"
                                );
                                write_buf.fill(0);
                                skip_reading_for_e2e_tests = true;
                            }
                        }

                        // this whole section is an optimization
                        let preamble_len = serialize_piece_preamble(&chunk, &mut *write_buf);
                        let full_len = preamble_len + chunk.size as usize;
                        if !skip_reading_for_e2e_tests {
                            self.spawner
                                .block_in_place_with_semaphore(|| {
                                    self.handler
                                        .read_chunk(&chunk, &mut write_buf[preamble_len..])
                                })
                                .await
                                .map_err(Error::ReadChunk)?;
                        }

                        uploaded_add = Some(chunk.size);
                        full_len
                    }
                    WriterRequest::Disconnect(res) => {
                        trace!("disconnect requested, closing writer");
                        match res {
                            Ok(()) => return Err(Error::Disconnect),
                            Err(e) => return Err(Error::DisconnectWithSource(e)),
                        }
                    }
                };

                with_timeout(
                    "writing",
                    rwtimeout,
                    write.write_all(&write_buf[..len]).map_err(Error::Write),
                )
                .await?;

                if let Some(uploaded_add) = uploaded_add {
                    self.handler.on_uploaded_bytes(uploaded_add)
                }
            }

            // For type inference.
            #[expect(
                unreachable_code,
                reason = "the async block loops forever; the trailing `Ok` only pins the error type"
            )]
            Ok::<_, Error>(())
        };

        let reader = async move {
            loop {
                let message = read_buf.read_message(&mut read, rwtimeout).await?;
                trace!("received: {:?}", &message);

                tokio::task::yield_now().await;

                if let Message::Extended(ExtendedMessage::Handshake(h)) = &message {
                    *extended_handshake_ref.write() = Some(h.peer_extended_messages());
                    self.handler
                        .on_extended_handshake(h)
                        .map_err(Error::Anyhow)?;
                } else {
                    self.handler
                        .on_received_message(message)
                        .await
                        .map_err(Error::Anyhow)?;
                }
            }

            // For type inference.
            #[expect(
                unreachable_code,
                reason = "the async block loops forever; the trailing `Ok` only pins the error type"
            )]
            Ok::<_, Error>(())
        };

        tokio::select! {
            r = reader => {
                if let Err(e) = r.as_ref() {
                    trace!("reader finished with error: {e:#}");
                } else {
                    trace!("reader finished without error");
                }
                r
            }
            r = writer => {
                if let Err(e) = r.as_ref() {
                    trace!("writer finished with error: {e:#}");
                } else {
                    trace!("writer finished without error");
                }
                r
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librtbit_core::hash_id::Id20;
    use peer_binary_protocol::{Handshake, MAX_MSG_LEN, Message, MessageDeserializeError};

    #[test]
    fn test_peer_connection_handshake_encoding() {
        let info_hash = Id20::new([0xAA; 20]);
        let peer_id = Id20::new([0xBB; 20]);
        let handshake = Handshake::new(info_hash, peer_id);

        let mut buf = [0u8; MAX_MSG_LEN];
        let len = handshake.serialize_unchecked_len(&mut buf);

        // BitTorrent handshake is 68 bytes:
        // 1 (pstr_len) + 19 (pstr) + 8 (reserved) + 20 (info_hash) + 20 (peer_id)
        assert_eq!(len, 68);

        // First byte should be 19 (pstr length).
        assert_eq!(buf[0], 19);

        // Bytes 1..20 should be "BitTorrent protocol".
        assert_eq!(&buf[1..20], b"BitTorrent protocol");

        // Info hash at bytes 28..48.
        assert_eq!(&buf[28..48], &[0xAA; 20]);

        // Peer ID at bytes 48..68.
        assert_eq!(&buf[48..68], &[0xBB; 20]);
    }

    #[test]
    fn test_peer_connection_handshake_roundtrip() {
        let info_hash = Id20::new([0x11; 20]);
        let peer_id = Id20::new([0x22; 20]);
        let original = Handshake::new(info_hash, peer_id);

        let mut buf = [0u8; MAX_MSG_LEN];
        let len = original.serialize_unchecked_len(&mut buf);

        let (deserialized, consumed) = Handshake::deserialize(&buf[..len]).unwrap();
        assert_eq!(consumed, 68);
        assert_eq!(deserialized.info_hash, info_hash);
        assert_eq!(deserialized.peer_id, peer_id);
        assert!(deserialized.supports_extended());
    }

    #[test]
    fn test_peer_connection_handshake_supports_extended() {
        let info_hash = Id20::new([0; 20]);
        let peer_id = Id20::new([0; 20]);
        let handshake = Handshake::new(info_hash, peer_id);

        // Handshake::new sets the extended messaging bit.
        assert!(handshake.supports_extended());
    }

    #[test]
    fn test_peer_connection_handshake_deserialize_too_short() {
        let short_buf = [0u8; 10]; // Way too short for a handshake.
        let result = Handshake::deserialize(&short_buf);
        assert!(result.is_err());
        match result {
            Err(MessageDeserializeError::NotEnoughData(_, _)) => {}
            Err(e) => panic!("Expected NotEnoughData error, got {e:?}"),
            Ok(_) => panic!("Expected error"),
        }
    }

    #[test]
    fn test_peer_connection_message_framing() {
        // Test that a KeepAlive message serializes to 4 zero bytes (length=0).
        let msg = Message::KeepAlive;
        let mut buf = [0u8; MAX_MSG_LEN];
        let len = msg.serialize(&mut buf, &Default::default).unwrap();
        // KeepAlive: 4-byte length prefix of 0.
        assert_eq!(len, 4);
        assert_eq!(&buf[..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn test_peer_connection_unchoke_message() {
        let msg = Message::Unchoke;
        let mut buf = [0u8; MAX_MSG_LEN];
        let len = msg.serialize(&mut buf, &Default::default).unwrap();
        // Unchoke: 4-byte length (=1) + 1-byte msg_id (=1) = 5 bytes total.
        assert_eq!(len, 5);
        // Length prefix = 1
        assert_eq!(&buf[..4], &[0, 0, 0, 1]);
        // Message ID for Unchoke = 1
        assert_eq!(buf[4], 1);
    }

    #[test]
    fn test_peer_connection_interested_message() {
        let msg = Message::Interested;
        let mut buf = [0u8; MAX_MSG_LEN];
        let len = msg.serialize(&mut buf, &Default::default).unwrap();
        // Interested: 4-byte length (=1) + 1-byte msg_id (=2) = 5 bytes total.
        assert_eq!(len, 5);
        assert_eq!(&buf[..4], &[0, 0, 0, 1]);
        assert_eq!(buf[4], 2);
    }

    #[test]
    fn test_peer_connection_options_default() {
        let opts = PeerConnectionOptions::default();
        assert!(opts.connect_timeout.is_none());
        assert!(opts.read_write_timeout.is_none());
        assert!(opts.keep_alive_interval.is_none());
    }

    #[test]
    fn test_peer_connection_options_serialization() {
        let opts = PeerConnectionOptions {
            connect_timeout: Some(Duration::from_secs(5)),
            read_write_timeout: Some(Duration::from_secs(10)),
            keep_alive_interval: Some(Duration::from_secs(120)),
        };

        let json = serde_json::to_string(&opts).unwrap();
        let deserialized: PeerConnectionOptions = serde_json::from_str(&json).unwrap();
        assert_eq!(opts, deserialized);
    }

    /// A peer whose TCP port accepts and then says nothing is still reached
    /// over uTP.
    #[tokio::test]
    async fn silent_tcp_connection_is_retried_over_utp() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let _silent = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                held.push(tcp.accept().await.unwrap().0);
            }
        });

        let info_hash = Id20::new([1; 20]);
        let peer = librqbit_utp::UtpSocketUdp::new_udp(addr).await.unwrap();
        let _utp_peer = tokio::spawn(async move {
            let (mut read, mut write) = peer.accept().await.unwrap().split();
            let mut theirs = [0u8; 68];
            read.read_exact(&mut theirs).await.unwrap();
            let mut ours = [0u8; MAX_MSG_LEN];
            let len = Handshake::new(info_hash, Id20::new([3; 20]))
                .serialize_unchecked_len(&mut ours);
            write.write_all(&ours[..len]).await.unwrap();
            std::future::pending::<()>().await;
        });

        let local = "127.0.0.1:0".parse().unwrap();
        let connector = StreamConnector::new(crate::stream_connect::StreamConnectorArgs {
            enable_tcp: true,
            utp_socket: Some(librqbit_utp::UtpSocketUdp::new_udp(local).await.unwrap()),
            ..Default::default()
        })
        .await
        .unwrap();
        connector.mse().set_mode(EncryptionMode::Disabled);

        let est = establish_outgoing(
            &connector,
            addr,
            info_hash,
            Id20::new([2; 20]),
            Duration::from_secs(5),
            Duration::from_millis(500),
        )
        .await
        .unwrap();
        assert!(matches!(est.ckind, ConnectionKind::Utp));
    }
}
