use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Weak, atomic::Ordering},
    time::Duration,
};

use anyhow::{Context, bail};
use futures::{StreamExt, TryFutureExt, stream::FuturesUnordered};
use librqbit_utp::BindDevice;
use tokio::sync::Semaphore;
use tracing::{Instrument, debug, debug_span, trace, warn};

use tokio::io::AsyncReadExt;

use crate::{
    listen::Accept,
    mse_stream::{self, PLAINTEXT_HANDSHAKE_LEN, PLAINTEXT_HANDSHAKE_PREFIX, PrefixedRead},
    read_buf::ReadBuf,
    session::EncryptionMode,
    stream_connect::{ConnectionKind, StreamConnector},
    torrent_state::TorrentStateLive,
    type_aliases::{BoxAsyncReadVectored, BoxAsyncWrite},
    vectored_traits::AsyncReadVectoredIntoCompat,
};

use super::Session;
use super::types::CheckedIncomingConnection;

impl Session {
    /// Ban peers by IP. New connections to or from a banned IP are refused
    /// and live connections to it are dropped at once. Returns how many were
    /// newly added. Call [`Session::persist_session_settings`] afterwards to
    /// make the ban survive a restart.
    pub fn ban_peers(&self, ips: impl IntoIterator<Item = IpAddr>) -> usize {
        let mut newly = Vec::new();
        {
            let mut banned = self.banned_peers.write();
            for ip in ips {
                let ip = ip.to_canonical();
                if banned.insert(ip) {
                    newly.push(ip);
                    crate::log_ring::global().push_peer(ip, true, "manually banned");
                }
            }
        }
        if !newly.is_empty() {
            let lives =
                self.with_torrents(|it| it.filter_map(|(_, h)| h.live()).collect::<Vec<_>>());
            for live in lives {
                live.disconnect_peers_with_ips(&newly);
            }
        }
        newly.len()
    }

    /// Lift bans. Returns how many were removed.
    pub fn unban_peers(&self, ips: impl IntoIterator<Item = IpAddr>) -> usize {
        let mut banned = self.banned_peers.write();
        ips.into_iter()
            .filter(|ip| banned.remove(&ip.to_canonical()))
            .count()
    }

    pub fn is_peer_banned(&self, ip: IpAddr) -> bool {
        self.banned_peers.read().contains(&ip.to_canonical())
    }

    pub fn banned_peers(&self) -> Vec<IpAddr> {
        let mut ips: Vec<IpAddr> = self.banned_peers.read().iter().copied().collect();
        ips.sort();
        ips
    }

    /// The protocol encryption (MSE/PE) mode. See [`EncryptionMode`].
    pub fn encryption_mode(&self) -> EncryptionMode {
        self.connector.mse().mode()
    }

    /// The peer transport this session runs with: which of TCP and uTP it
    /// uses for outgoing connections. A proxy carries TCP only, so uTP is off
    /// while one is set. Changing it takes a restart.
    pub fn peer_transport(&self) -> crate::PeerTransport {
        if self.connector.has_proxy() {
            return crate::PeerTransport::Tcp;
        }
        self.connector
            .peer_transport()
            .unwrap_or(crate::PeerTransport::Tcp)
    }

    /// How TCP and uTP peers share the session rate limits.
    pub fn mixed_mode(&self) -> crate::MixedModeAlgorithm {
        self.mixed_mode.mode()
    }

    /// Change the mixed-mode algorithm. Applies at once.
    pub fn set_mixed_mode(&self, mode: crate::MixedModeAlgorithm) {
        self.mixed_mode.set_mode(mode);
    }

    /// Whether uploading is switched off.
    pub fn upload_disabled(&self) -> bool {
        self.upload_disabled.load(Ordering::Relaxed)
    }

    /// Switch uploading off or back on. Applies at once to every torrent:
    /// while off, no piece availability is sent and a peer that requests a
    /// piece is dropped. Switching it back on tells connected peers what we have.
    pub fn set_upload_disabled(&self, disabled: bool) {
        let was_disabled = self.upload_disabled.swap(disabled, Ordering::Relaxed);
        if was_disabled && !disabled {
            let lives =
                self.with_torrents(|it| it.filter_map(|(_, h)| h.live()).collect::<Vec<_>>());
            for live in lives {
                live.announce_have_pieces();
            }
        }
    }

    /// Whether trackers are switched off.
    pub fn trackers_disabled(&self) -> bool {
        self.tracker_policy.borrow().disabled
    }

    /// Switch trackers off or back on. Applies at once: running torrents stop
    /// announcing, or announce again.
    pub fn set_trackers_disabled(&self, disabled: bool) {
        self.tracker_policy
            .send_if_modified(|p| std::mem::replace(&mut p.disabled, disabled) != disabled);
    }

    /// The forced tracker refresh interval, or `None` when trackers decide.
    pub fn tracker_interval(&self) -> Option<Duration> {
        self.tracker_policy.borrow().interval
    }

    /// Force a tracker refresh interval, or let trackers decide with `None`.
    /// Applies at once, also to the wait for the next announce. An interval
    /// set on a torrent wins.
    pub fn set_tracker_interval(&self, interval: Option<Duration>) {
        self.tracker_policy
            .send_if_modified(|p| std::mem::replace(&mut p.interval, interval) != interval);
    }

    /// Change the protocol encryption mode. Applies to new connections only.
    pub fn set_encryption_mode(&self, mode: EncryptionMode) {
        self.connector.mse().set_mode(mode);
    }

    /// The network interface peer, tracker and DHT sockets are bound to.
    /// Changes with [`Self::rebind`].
    pub fn bind_device_name(&self) -> Option<String> {
        self.net.device()
    }

    /// True when anonymous mode is on (see [`crate::anonymous`]).
    pub fn anonymous_mode(&self) -> bool {
        self.connector.anonymous().enabled()
    }

    /// Turn anonymous mode on or off. Applies to new peer connections at once
    /// and to tracker announces of torrents started afterwards. Returns false
    /// when it was turned on with no proxy set, so every outgoing peer
    /// connection will be refused until one is.
    pub fn set_anonymous_mode(&self, enabled: bool) -> bool {
        self.connector.anonymous().set_enabled(enabled);
        if enabled && !self.connector.has_proxy() {
            tracing::warn!(
                "anonymous mode turned on with no proxy set: outgoing peer connections will be refused"
            );
            return false;
        }
        true
    }

    /// Peek the first 20 bytes of an incoming connection: a plaintext
    /// BitTorrent handshake starts with `\x13BitTorrent protocol`, anything
    /// else is taken as an MSE handshake. Applies the encryption mode and
    /// returns a stream positioned at the start of the BitTorrent handshake.
    /// Failures are ordinary connection errors, never bans.
    ///
    /// Holds only a weak session reference across the reads (see
    /// [`Self::check_incoming_connection`]).
    async fn detect_incoming_encryption(
        session: &Weak<Self>,
        connector: &StreamConnector,
        addr: SocketAddr,
        mut reader: BoxAsyncReadVectored,
        mut writer: BoxAsyncWrite,
        rwtimeout: Duration,
    ) -> anyhow::Result<(BoxAsyncReadVectored, BoxAsyncWrite)> {
        let mse = connector.mse();
        let mode = mse.mode();
        let mut first = [0u8; 20];
        tokio::time::timeout(rwtimeout, reader.read_exact(&mut first))
            .await
            .context("timeout reading first bytes")?
            .context("error reading first bytes")?;

        if &first == PLAINTEXT_HANDSHAKE_PREFIX {
            if mode == EncryptionMode::Required {
                mse.counters.mse_in_rejected_plain(1);
                bail!("rejecting plaintext handshake from {addr}: encryption is required");
            }
            // Hand over the whole fixed-size plaintext handshake in one piece.
            let mut handshake = [0u8; PLAINTEXT_HANDSHAKE_LEN];
            handshake[..first.len()].copy_from_slice(&first);
            tokio::time::timeout(rwtimeout, reader.read_exact(&mut handshake[first.len()..]))
                .await
                .context("timeout reading handshake")?
                .context("error reading handshake")?;
            let reader = PrefixedRead::new(handshake.to_vec(), reader).into_vectored_compat();
            return Ok((Box::new(reader), writer));
        }

        let Some(allowed) = mode.methods() else {
            bail!("closing MSE handshake from {addr}: encryption is disabled");
        };
        let resolver = |req2: &[u8; 20]| -> Option<[u8; 20]> {
            let session = session.upgrade()?;
            let ih = session.db.read().info_hash_for_mse_req2(req2);
            ih.map(|ih| ih.0)
        };
        let est = match tokio::time::timeout(
            rwtimeout,
            mse_stream::receive(&first, &mut reader, &mut writer, allowed, resolver),
        )
        .await
        {
            Ok(Ok(est)) => est,
            Ok(Err(e)) => {
                mse.counters.mse_fail(1);
                return Err(e).context("MSE handshake failed");
            }
            Err(_) => {
                mse.counters.mse_fail(1);
                bail!("timeout in MSE handshake");
            }
        };
        mse.counters.mse_in_ok(1);
        trace!(?addr, method = ?est.method, "incoming MSE handshake done");
        Ok(mse_stream::wrap(reader, writer, est))
    }

    /// Check an incoming connection and find the live torrent it is for.
    ///
    /// Takes a weak session reference and only upgrades it for the synchronous
    /// checks, never across a network read. A strong reference held across the
    /// handshake reads (up to `read_write_timeout` each) would keep a dropped
    /// session, and with it every task its drop guard cancels, alive until a
    /// silent peer timed out. That happens on uTP, where a peer whose session
    /// went away never closes the stream (WI-5295).
    pub(super) async fn check_incoming_connection(
        session: Weak<Self>,
        addr: SocketAddr,
        kind: ConnectionKind,
        reader: BoxAsyncReadVectored,
        writer: BoxAsyncWrite,
    ) -> anyhow::Result<(Arc<TorrentStateLive>, CheckedIncomingConnection)> {
        let this = session.upgrade().context("session is dead")?;
        let rwtimeout = this
            .peer_opts
            .read_write_timeout
            .unwrap_or_else(|| Duration::from_secs(10));

        let incoming_ip = addr.ip();
        if this.blocklist.read().has(incoming_ip) {
            this.stats
                .counters
                .blocked_incoming
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::log_ring::global().push_peer(incoming_ip, true, "IP blocklist (incoming)");
            bail!("Incoming ip {incoming_ip} is in blocklist");
        }
        if this.allowlist.as_ref().is_some_and(|l| !l.has(incoming_ip)) {
            this.stats
                .counters
                .blocked_incoming
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bail!("Incoming ip {incoming_ip} is not in allowlist");
        }
        if this.is_peer_banned(incoming_ip) {
            this.stats
                .counters
                .blocked_incoming
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::log_ring::global().push_peer(incoming_ip, true, "banned peer (incoming)");
            bail!("Incoming ip {incoming_ip} is banned");
        }

        let connector = this.connector.clone();
        let peer_id = this.peer_id;
        let anon_peer_id = connector.anonymous().peer_id(peer_id);
        drop(this);

        // A proxy set at runtime only carries TCP. Taking uTP peers directly
        // would show them the address the proxy is meant to hide.
        if matches!(kind, ConnectionKind::Utp) && connector.has_proxy() {
            bail!("refusing incoming uTP from {addr}: a proxy is set and uTP cannot go through it");
        }

        let (mut reader, writer) =
            Self::detect_incoming_encryption(&session, &connector, addr, reader, writer, rwtimeout)
                .await?;

        let mut read_buf = ReadBuf::new();
        let h = read_buf
            .read_handshake(&mut reader, rwtimeout)
            .await
            .context("error reading handshake")?;
        trace!("received handshake from {addr}: {:?}", h);

        if h.peer_id == peer_id || h.peer_id == anon_peer_id {
            bail!("seems like we are connecting to ourselves, ignoring");
        }

        let this = session.upgrade().context("session is dead")?;
        let (id, torrent) = this
            .db
            .read()
            .get_by_info_hash(h.info_hash)
            .map(|(id, t)| (id, t.clone()))
            .with_context(|| format!("didn't find a matching torrent {:?}", h.info_hash))?;
        drop(this);

        let live = torrent
            .live_wait_initializing(Duration::from_secs(5))
            .await
            .with_context(|| format!("torrent {id} is not live, ignoring connection"))?;

        Ok((
            live,
            CheckedIncomingConnection {
                addr,
                reader,
                writer,
                kind,
                handshake: h,
                read_buf,
            },
        ))
    }

    pub(super) async fn task_listener<A: Accept>(self: Arc<Self>, l: A) -> anyhow::Result<()> {
        let mut futs = FuturesUnordered::new();
        let session = Arc::downgrade(&self);
        // Maximum number of incoming connection handshakes that can run
        // concurrently. This prevents FD exhaustion during connection bursts.
        // Read once here: changing it needs a restart.
        let max_concurrent_handshakes = self.max_concurrent_handshakes();
        let handshake_sem = Arc::new(Semaphore::new(max_concurrent_handshakes));
        drop(self);

        loop {
            tokio::select! {
                r = l.accept() => {
                    match r {
                        Ok((addr, (read, write))) => {
                            let permit = match handshake_sem.clone().try_acquire_owned() {
                                Ok(p) => p,
                                Err(_) => {
                                    debug!("max concurrent handshakes ({max_concurrent_handshakes}) reached, dropping connection from {addr}");
                                    continue;
                                }
                            };
                            trace!("accepted connection from {addr}");
                            let span = {
                                let session = session.upgrade().context("session is dead")?;
                                debug_span!(parent: session.rs(), "incoming", addr=%addr)
                            };
                            // Weak: an in-flight handshake must not keep the session alive.
                            let session = session.clone();
                            futs.push(
                                async move {
                                    let result = Session::check_incoming_connection(session, addr, A::KIND, Box::new(read), Box::new(write))
                                        .map_err(|e| {
                                            debug!("error checking incoming connection: {e:#}");
                                            e
                                        })
                                        .await;
                                    drop(permit);
                                    result
                                }
                                .instrument(span)
                            );
                        }
                        Err(e) => {
                            warn!("error accepting: {e:#}");
                            // Whatever is the reason, ensure we are not stuck trying to
                            // accept indefinitely.
                            tokio::time::sleep(Duration::from_secs(10)).await;
                            continue
                        }
                    }
                },
                Some(Ok((live, checked))) = futs.next(), if !futs.is_empty() => {
                    let (addr, kind) = (checked.addr, checked.kind);
                    if let Err(e) = live.add_incoming_peer(checked) {
                        warn!(?addr, ?kind, "error handing over incoming connection: {e:#}");
                    }
                },
            }
        }
    }

    pub(super) async fn task_upnp_port_forwarder(
        port: u16,
        bind_device: Option<BindDevice>,
    ) -> anyhow::Result<()> {
        let pf = librtbit_upnp::UpnpPortForwarder::new(vec![port], None, bind_device)?;
        pf.run_forever().await
    }

    pub(super) async fn task_natpmp_port_forwarder(port: u16) -> anyhow::Result<()> {
        librtbit_upnp::natpmp::NatPmpPortForwarder::new(port)
            .run_forever()
            .await
    }
}
