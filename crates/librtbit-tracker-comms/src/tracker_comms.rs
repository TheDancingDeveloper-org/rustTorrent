use std::collections::HashSet;
use std::net::SocketAddr;
use std::net::SocketAddrV4;
use std::net::SocketAddrV6;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use backon::ExponentialBuilder;
use backon::Retryable;
use futures::FutureExt;
use futures::StreamExt;
use futures::future::Either;
use futures::stream::BoxStream;
use futures::stream::FuturesUnordered;
use tokio::sync::watch;
use tracing::Instrument;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use tracing::trace_span;
use url::Url;

use crate::tracker_comms_http;
use crate::tracker_comms_udp;
use crate::tracker_comms_udp::UdpTrackerClient;
use crate::tracker_status::TrackerStatusRegistry;
use librtbit_core::AnnouncePort;
use librtbit_core::hash_id::Id20;

pub struct TrackerComms {
    info_hash: Id20,
    peer_id: Id20,
    stats: Box<dyn TorrentStatsProvider>,
    force_tracker_interval: Option<Duration>,
    tx: Sender,
    // This MUST be set as trackers don't work with 0 port.
    announce_port: AnnouncePort,
    reqwest_client: reqwest::Client,
    key: u32,
    status: Option<Arc<TrackerStatusRegistry>>,
    policy: watch::Receiver<TrackerPolicy>,
}

/// Session-wide tracker settings. Announce loops watch them, so a change
/// applies to running torrents at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackerPolicy {
    /// No tracker is contacted. Loops stay parked and announce when this is
    /// switched back.
    pub disabled: bool,
    /// Announce this often instead of at the interval the tracker asks for.
    pub interval: Option<Duration>,
}

/// Why a loop sleeps. A forced interval replaces only the first kind.
#[derive(Clone, Copy, Debug)]
enum Pause {
    Interval(Duration),
    Retry(Duration),
}

/// Wait for the next change. Never returns once the sender is gone.
async fn changed<T>(rx: &mut watch::Receiver<T>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn kicked(kick: &mut Option<watch::Receiver<u64>>) {
    match kick {
        Some(kick) => changed(kick).await,
        None => std::future::pending().await,
    }
}

async fn until_disabled(policy: &mut watch::Receiver<TrackerPolicy>) {
    while !policy.borrow_and_update().disabled {
        changed(policy).await;
    }
}

#[derive(Default)]
pub enum TrackerCommsStatsState {
    #[default]
    None,
    Initializing,
    Paused,
    Live,
}

#[derive(Default)]
pub struct TrackerCommsStats {
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub torrent_state: TrackerCommsStatsState,
}

impl TrackerCommsStats {
    pub fn get_left_to_download_bytes(&self) -> u64 {
        let total = self.total_bytes;
        let down = self.downloaded_bytes;
        if total >= down {
            return total - down;
        }
        0
    }

    pub fn is_completed(&self) -> bool {
        self.downloaded_bytes >= self.total_bytes
    }
}

pub trait TorrentStatsProvider: Send + Sync {
    fn get(&self) -> TrackerCommsStats;

    /// Encryption to advertise in HTTP announces. Read on every announce, so a
    /// runtime mode change shows up in the next one. UDP trackers have no such
    /// field and ignore it.
    fn crypto(&self) -> tracker_comms_http::TrackerCrypto {
        tracker_comms_http::TrackerCrypto::None
    }
}

impl TorrentStatsProvider for () {
    fn get(&self) -> TrackerCommsStats {
        Default::default()
    }
}

type Sender = tokio::sync::mpsc::Sender<SocketAddr>;

const TRACKER_RETRY_BASE: Duration = Duration::from_secs(10);
const TRACKER_RETRY_CAP: Duration = Duration::from_mins(60);

fn tracker_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(31);
    let seconds = TRACKER_RETRY_BASE
        .as_secs()
        .saturating_mul(1u64 << exponent)
        .min(TRACKER_RETRY_CAP.as_secs());
    Duration::from_secs(seconds)
}

enum SupportedTracker {
    Udp(Url),
    Http(Url),
}

impl SupportedTracker {
    fn url(&self) -> &Url {
        match self {
            SupportedTracker::Udp(u) | SupportedTracker::Http(u) => u,
        }
    }
}

impl std::fmt::Debug for SupportedTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupportedTracker::Udp(u) => std::fmt::Display::fmt(u, f),
            SupportedTracker::Http(u) => std::fmt::Display::fmt(u, f),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum UdpTrackerResolveResult {
    One(SocketAddr),
    Two(SocketAddrV4, SocketAddrV6),
}

async fn udp_tracker_to_socket_addrs(
    host: url::Host<&str>,
    port: u16,
) -> anyhow::Result<UdpTrackerResolveResult> {
    let res = match host {
        url::Host::Domain(name) => {
            // Use the first IPv4 and the first IPv6 addresses only.

            let mut v4: Option<SocketAddrV4> = None;
            let mut v6: Option<SocketAddrV6> = None;
            for addr in tokio::net::lookup_host((name, port))
                .await
                .with_context(|| format!("error looking up hostname {name}"))?
            {
                match (v4, v6, addr) {
                    (None, _, SocketAddr::V4(addr)) => v4 = Some(addr),
                    (_, None, SocketAddr::V6(addr)) => v6 = Some(addr),
                    _ => continue,
                }
            }
            let res = match (v4, v6) {
                (Some(v4), Some(v6)) => UdpTrackerResolveResult::Two(v4, v6),
                (Some(v4), None) => UdpTrackerResolveResult::One(v4.into()),
                (None, Some(v6)) => UdpTrackerResolveResult::One(v6.into()),
                _ => anyhow::bail!("zero addresses returned looking up {name}"),
            };
            trace!(?res, "resolved");
            res
        }
        url::Host::Ipv4(addr) => UdpTrackerResolveResult::One((addr, port).into()),
        url::Host::Ipv6(addr) => UdpTrackerResolveResult::One((addr, port).into()),
    };
    Ok(res)
}

impl TrackerComms {
    // TODO: fix too many args
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is an independent input; grouping them is a separate refactor"
    )]
    pub fn start(
        info_hash: Id20,
        peer_id: Id20,
        trackers: HashSet<Url>,
        stats: Box<dyn TorrentStatsProvider>,
        force_interval: Option<Duration>,
        announce_port: u16,
        reqwest_client: reqwest::Client,
        udp_client: Option<UdpTrackerClient>,
        status: Option<Arc<TrackerStatusRegistry>>,
    ) -> Option<BoxStream<'static, SocketAddr>> {
        Self::start_with_shared_announce_port(
            info_hash,
            peer_id,
            trackers,
            stats,
            force_interval,
            AnnouncePort::new(std::num::NonZeroU16::new(announce_port)),
            reqwest_client,
            udp_client,
            status,
            watch::channel(TrackerPolicy::default()).1,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is an independent input; grouping them is a separate refactor"
    )]
    pub fn start_with_shared_announce_port(
        info_hash: Id20,
        peer_id: Id20,
        trackers: HashSet<Url>,
        stats: Box<dyn TorrentStatsProvider>,
        force_interval: Option<Duration>,
        announce_port: AnnouncePort,
        reqwest_client: reqwest::Client,
        udp_client: Option<UdpTrackerClient>,
        status: Option<Arc<TrackerStatusRegistry>>,
        policy: watch::Receiver<TrackerPolicy>,
    ) -> Option<BoxStream<'static, SocketAddr>> {
        let trackers = trackers
            .into_iter()
            .filter_map(|t| match t.scheme() {
                "http" | "https" => Some(SupportedTracker::Http(t)),
                "udp" => match &udp_client {
                    Some(_) => Some(SupportedTracker::Udp(t)),
                    None => {
                        debug!("skipping UDP tracker {t}: proxy mode");
                        if let Some(s) = &status {
                            s.record_disabled(t.as_str(), "UDP trackers disabled (proxy mode)");
                        }
                        None
                    }
                },
                _ => {
                    debug!("unsupported tracker URL: {}", t);
                    if let Some(s) = &status {
                        s.record_disabled(t.as_str(), "unsupported tracker URL scheme");
                    }
                    None
                }
            })
            .collect::<Vec<_>>();
        if trackers.is_empty() {
            debug!(?info_hash, "trackers list is empty");
            return None;
        }

        // Capture each tracker's registry generation now, so a loop stops if
        // its tracker is removed (or removed and re-added) later.
        let trackers = trackers
            .into_iter()
            .map(|t| {
                let generation = status.as_ref().map(|s| s.ensure(t.url().as_str()));
                (t, generation)
            })
            .collect::<Vec<_>>();

        tracing::trace!(?trackers);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<SocketAddr>(16);

        let s = async_stream::stream! {
            use futures::StreamExt;
            let comms = Arc::new(Self {
                info_hash,
                peer_id,
                stats,
                force_tracker_interval: force_interval,
                tx,
                announce_port,
                reqwest_client,
                key: rand::random(),
                status,
                policy,
            });
            let mut futures = FuturesUnordered::new();
            for (tracker, generation) in trackers {
                futures.push(comms.add_tracker(tracker, generation, udp_client.as_ref()))
            }
            while !(futures.is_empty()) {
                tokio::select! {
                    addr = rx.recv() => {
                        if let Some(addr) = addr {
                            yield addr;
                        }
                    }
                    e = futures.next(), if !futures.is_empty() => {
                        if let Some(Err(e)) = e {
                            debug!("error: {e}");
                        }
                    }
                }
            }
        };

        Some(s.boxed())
    }

    fn add_tracker(
        &self,
        url: SupportedTracker,
        generation: Option<u64>,
        client: Option<&UdpTrackerClient>,
    ) -> Either<
        impl std::future::Future<Output = anyhow::Result<()>> + '_ + Send,
        impl std::future::Future<Output = anyhow::Result<()>> + '_ + Send,
    > {
        let info_hash = self.info_hash;
        match url {
            SupportedTracker::Udp(url) => {
                // Safe to unwrap: UDP trackers are filtered out when client is None
                let span = debug_span!(parent: None, "udp_tracker", tracker = %url, info_hash = ?info_hash);
                self.task_single_tracker_monitor_udp(url, generation, client.unwrap().clone())
                    .instrument(span)
                    .right_future()
            }
            SupportedTracker::Http(url) => {
                let span = debug_span!(
                    parent: None,
                    "http_tracker",
                    tracker = %url,
                    info_hash = ?info_hash
                );
                self.task_single_tracker_monitor_http(url, generation)
                    .instrument(span)
                    .left_future()
            }
        }
    }

    /// Whether the loop for `url` started at `generation` should keep going.
    /// Without a status registry there is no way to remove a tracker.
    fn is_active(&self, url: &Url, generation: Option<u64>) -> bool {
        match (&self.status, generation) {
            (Some(s), Some(generation)) => s.is_current(url.as_str(), generation),
            _ => true,
        }
    }

    /// The interval to use when the tracker asked for `interval`. A value set
    /// on the torrent wins over the session one.
    fn effective_interval(&self, interval: Duration, policy: TrackerPolicy) -> Duration {
        self.force_tracker_interval
            .or(policy.interval)
            .unwrap_or(interval)
    }

    /// Sleep for `pause`, waking early on a reannounce request, a removal or
    /// when trackers are switched off. A session interval changed meanwhile
    /// applies to the current sleep, counted from its start.
    async fn wait(
        &self,
        pause: Pause,
        kick: &mut Option<watch::Receiver<u64>>,
        policy: &mut watch::Receiver<TrackerPolicy>,
    ) {
        let started = tokio::time::Instant::now();
        loop {
            let current = *policy.borrow_and_update();
            if current.disabled {
                return;
            }
            let total = match pause {
                Pause::Interval(interval) => self.effective_interval(interval, current),
                Pause::Retry(delay) => delay,
            };
            tokio::select! {
                _ = tokio::time::sleep(total.saturating_sub(started.elapsed())) => return,
                _ = kicked(kick) => return,
                _ = changed(policy) => {}
            }
        }
    }

    /// Hold the loop while trackers are switched off for the session. Returns
    /// once they are on or the tracker is removed.
    async fn wait_until_enabled(
        &self,
        url: &Url,
        generation: Option<u64>,
        kick: &mut Option<watch::Receiver<u64>>,
        policy: &mut watch::Receiver<TrackerPolicy>,
    ) {
        while policy.borrow_and_update().disabled && self.is_active(url, generation) {
            if let Some(s) = &self.status {
                s.record_switched_off(url.as_str(), "trackers are disabled for the session");
            }
            tokio::select! {
                _ = kicked(kick) => {}
                _ = changed(policy) => {}
            }
        }
    }

    async fn task_single_tracker_monitor_http(
        &self,
        tracker_url: Url,
        generation: Option<u64>,
    ) -> anyhow::Result<()> {
        trace!(url=%tracker_url, "starting monitor");
        let mut first = true;
        let mut was_completed = false;
        let mut kick = self.status.as_ref().map(|s| s.subscribe());
        let mut policy = self.policy.clone();

        loop {
            self.wait_until_enabled(&tracker_url, generation, &mut kick, &mut policy)
                .await;
            if !self.is_active(&tracker_url, generation) {
                debug!("tracker removed, stopping announces");
                return Ok(());
            }
            let stats = self.stats.get();
            let is_completed = stats.is_completed();

            let event = if first {
                Some(tracker_comms_http::TrackerRequestEvent::Started)
            } else if matches!(stats.torrent_state, TrackerCommsStatsState::Paused) {
                Some(tracker_comms_http::TrackerRequestEvent::Stopped)
            } else if is_completed && !was_completed {
                Some(tracker_comms_http::TrackerRequestEvent::Completed)
            } else {
                None
            };

            if let Some(s) = &self.status {
                s.record_updating(tracker_url.as_str());
            }

            let announce = (|| async {
                if !self.is_active(&tracker_url, generation) {
                    bail!("tracker removed");
                }
                self.tracker_one_request_http(&tracker_url, event).await
            })
            .retry(
                ExponentialBuilder::new()
                    .without_max_times()
                    .with_jitter()
                    .with_factor(2.)
                    .with_min_delay(Duration::from_secs(10))
                    .with_max_delay(Duration::from_mins(60)),
            )
            .when(|_| self.is_active(&tracker_url, generation))
            .notify(|err, retry_in| {
                if let Some(s) = &self.status {
                    s.record_error(tracker_url.as_str(), &format!("{err:#}"));
                }
                debug!(?retry_in, "error calling tracker: {err:#}")
            });
            let mut policy_watch = policy.clone();
            let interval = tokio::select! {
                r = announce => r,
                _ = until_disabled(&mut policy_watch) => continue,
            };
            let interval = match interval {
                Ok(interval) => interval,
                Err(_) if !self.is_active(&tracker_url, generation) => {
                    debug!("tracker removed, stopping announces");
                    return Ok(());
                }
                Err(e) => return Err(e).context("this shouldn't fail"),
            };

            // Only now: an announce cut short by the switch is sent again in full.
            first = false;
            was_completed = is_completed;

            debug!("tracker asked for an interval of {interval:?}");
            self.wait(Pause::Interval(interval), &mut kick, &mut policy)
                .await;
        }
    }

    async fn tracker_one_request_http(
        &self,
        tracker_url: &Url,
        event: Option<tracker_comms_http::TrackerRequestEvent>,
    ) -> anyhow::Result<Duration> {
        let stats = self.stats.get();
        let request = tracker_comms_http::TrackerRequest {
            info_hash: &self.info_hash,
            peer_id: &self.peer_id,
            port: self
                .announce_port
                .get()
                .map(std::num::NonZeroU16::get)
                .unwrap_or(4240),
            uploaded: stats.uploaded_bytes,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            compact: true,
            no_peer_id: false,
            event,
            ip: None,
            numwant: None,
            key: Some(self.key),
            trackerid: None,
            crypto: self.stats.crypto(),
        };

        let mut url = tracker_url.clone();

        let mut queries = request.as_querystring();
        if let Some(url_query) = url.query() {
            queries.push_str(&format!("&{url_query}"));
        }
        url.set_query(Some(&queries));

        let response: reqwest::Response = self.reqwest_client.get(url).send().await?;
        if !response.status().is_success() {
            anyhow::bail!("tracker responded with {:?}", response.status());
        }
        let bytes = response.bytes().await?;
        if let Ok((error, _)) =
            bencode::from_bytes_with_rest::<tracker_comms_http::TrackerError>(&bytes)
        {
            anyhow::bail!(
                "tracker returned failure. Failure reason: {}",
                error.failure_reason
            )
        };
        let response = bencode::from_bytes_with_rest::<tracker_comms_http::TrackerResponse>(&bytes)
            .map_err(|e| {
                tracing::trace!("error deserializing TrackerResponse: {e:#}");
                e.into_kind()
            })?
            .0;

        let mut peers_returned: u32 = 0;
        for peer in response.iter_peers() {
            peers_returned += 1;
            self.tx.send(peer).await?;
        }
        let interval = response.min_interval.unwrap_or(response.interval);
        if let Some(s) = &self.status {
            s.record_success(
                tracker_url.as_str(),
                u32::try_from(response.complete).ok(),
                u32::try_from(response.incomplete).ok(),
                peers_returned,
                Some(response.complete),
                interval,
            );
        }
        Ok(Duration::from_secs(interval))
    }

    async fn task_single_tracker_monitor_udp(
        &self,
        url: Url,
        generation: Option<u64>,
        client: UdpTrackerClient,
    ) -> anyhow::Result<()> {
        if url.scheme() != "udp" {
            bail!("expected UDP scheme in {url}");
        }
        let (host, port) = (
            url.host().context("missing host")?,
            url.port().context("missing port")?,
        );

        let mut announce_failures = 0u32;
        let mut prev_addrs: Option<UdpTrackerResolveResult> = None;
        let mut kick = self.status.as_ref().map(|s| s.subscribe());
        let mut policy = self.policy.clone();
        loop {
            self.wait_until_enabled(&url, generation, &mut kick, &mut policy)
                .await;
            if !self.is_active(&url, generation) {
                debug!("tracker removed, stopping announces");
                return Ok(());
            }

            if let Some(s) = &self.status {
                s.record_updating(url.as_str());
            }

            let announce = async {
                // This should retry forever until the addrs are resolved.
                let addrs = (async || {
                    udp_tracker_to_socket_addrs(host.clone(), port)
                        .instrument(trace_span!("resolve", ?host))
                        .await
                        .or_else(|err| prev_addrs.ok_or(err))
                })
                .retry(
                    ExponentialBuilder::new()
                        .without_max_times()
                        .with_max_delay(Duration::from_secs(60))
                        .with_jitter(),
                )
                .notify(|err, retry| debug!(retry_in=?retry, "error resolving tracker: {err:#}"))
                .await
                .context("this shouldn't happen: failed resolving tracker addrs")?;

                let result = match addrs {
                    UdpTrackerResolveResult::One(addr) => {
                        self.tracker_one_request_udp(&url, addr, &client)
                            .instrument(trace_span!("udp request", ?addr))
                            .await
                    }
                    UdpTrackerResolveResult::Two(v4, v6) => {
                        let (r4, r6) = tokio::join!(
                            self.tracker_one_request_udp(&url, v4.into(), &client)
                                .instrument(trace_span!("udp request", addr=?v4)),
                            self.tracker_one_request_udp(&url, v6.into(), &client)
                                .instrument(trace_span!("udp request", addr=?v6))
                        );
                        r4.or(r6)
                    }
                };
                anyhow::Ok((addrs, result))
            };
            let mut policy_watch = policy.clone();
            let (addrs, result) = tokio::select! {
                r = announce => r?,
                _ = until_disabled(&mut policy_watch) => continue,
            };

            prev_addrs = Some(addrs);
            let pause = match result {
                Ok(interval) => {
                    announce_failures = 0;
                    Pause::Interval(interval)
                }
                Err(_) => {
                    announce_failures = announce_failures.saturating_add(1);
                    Pause::Retry(tracker_retry_delay(announce_failures))
                }
            };
            trace!(?pause, "sleeping");
            self.wait(pause, &mut kick, &mut policy).await;
        }
    }

    async fn tracker_one_request_udp(
        &self,
        url: &Url,
        addr: SocketAddr,
        client: &UdpTrackerClient,
    ) -> anyhow::Result<Duration> {
        use tracker_comms_udp::*;

        let stats = self.stats.get();
        let request = AnnounceFields {
            info_hash: self.info_hash,
            peer_id: self.peer_id,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            uploaded: stats.uploaded_bytes,
            event: match stats.torrent_state {
                TrackerCommsStatsState::None => EVENT_NONE,
                TrackerCommsStatsState::Initializing => EVENT_STARTED,
                TrackerCommsStatsState::Paused => EVENT_STOPPED,
                TrackerCommsStatsState::Live => {
                    if stats.is_completed() {
                        EVENT_COMPLETED
                    } else {
                        EVENT_STARTED
                    }
                }
            },
            key: self.key,
            port: self
                .announce_port
                .get()
                .map(std::num::NonZeroU16::get)
                .unwrap_or(4240),
        };

        match client.announce(addr, request).await {
            Ok(response) => {
                trace!(len = response.addrs.len(), "received announce response");
                let peers_returned = response.addrs.len() as u32;
                let num_downloaded = client
                    .scrape(addr, vec![self.info_hash])
                    .await
                    .ok()
                    .and_then(|stats| stats.into_iter().next())
                    .map(|stats| u64::from(stats.completed));
                for addr in response.addrs {
                    self.tx.send(addr).await.context("rx closed")?;
                }
                let sleep = response.interval.max(5) as u64;
                if let Some(s) = &self.status {
                    s.record_success(
                        url.as_str(),
                        Some(response.seeders),
                        Some(response.leechers),
                        peers_returned,
                        num_downloaded,
                        sleep,
                    );
                }
                Ok(Duration::from_secs(sleep))
            }
            Err(e) => {
                if let Some(s) = &self.status {
                    s.record_error(url.as_str(), &format!("{e:#}"));
                }
                debug!(?addr, "error reading announce response: {e:#}");
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::{TRACKER_RETRY_CAP, tracker_retry_delay};
    use std::time::Duration;

    #[test]
    fn udp_tracker_retry_backoff_is_exponential_and_capped() {
        assert_eq!(tracker_retry_delay(1), Duration::from_secs(10));
        assert_eq!(tracker_retry_delay(2), Duration::from_secs(20));
        assert_eq!(tracker_retry_delay(3), Duration::from_secs(40));
        assert_eq!(tracker_retry_delay(20), TRACKER_RETRY_CAP);
    }
}

#[cfg(test)]
mod crypto_announce_tests {
    use super::*;
    use crate::tracker_comms_http::TrackerCrypto;
    use std::sync::atomic::{AtomicU8, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Stats(Arc<AtomicU8>);

    impl TorrentStatsProvider for Stats {
        fn get(&self) -> TrackerCommsStats {
            Default::default()
        }
        fn crypto(&self) -> TrackerCrypto {
            match self.0.load(Ordering::Relaxed) {
                1 => TrackerCrypto::Support,
                2 => TrackerCrypto::Require,
                _ => TrackerCrypto::None,
            }
        }
    }

    /// Serve one canned tracker response per connection; return each request line.
    async fn announce_once(
        comms: &TrackerComms,
        url: &Url,
        lines: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> String {
        comms.tracker_one_request_http(url, None).await.unwrap();
        lines.recv().await.unwrap()
    }

    #[tokio::test]
    async fn http_announce_carries_crypto_param_and_follows_runtime_mode() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = line_tx.send(req.lines().next().unwrap_or("").to_string());
                let body = b"d8:intervali1800e5:peers0:e";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
            }
        });

        let mode = Arc::new(AtomicU8::new(0));
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let id = Id20::new([9u8; 20]);
        let comms = TrackerComms {
            info_hash: id,
            peer_id: id,
            stats: Box::new(Stats(mode.clone())),
            force_tracker_interval: None,
            tx,
            announce_port: AnnouncePort::new(std::num::NonZeroU16::new(6881)),
            reqwest_client: reqwest::Client::new(),
            key: 1,
            status: None,
            policy: watch::channel(TrackerPolicy::default()).1,
        };
        let url = Url::parse(&format!("http://{addr}/announce")).unwrap();

        // Disabled: neither parameter.
        let l = announce_once(&comms, &url, &mut line_rx).await;
        assert!(!l.contains("crypto"), "{l}");
        // Prefer.
        mode.store(1, Ordering::Relaxed);
        let l = announce_once(&comms, &url, &mut line_rx).await;
        assert!(
            l.contains("&supportcrypto=1") && !l.contains("requirecrypto"),
            "{l}"
        );
        // Required, changed at runtime: the very next announce reflects it.
        mode.store(2, Ordering::Relaxed);
        let l = announce_once(&comms, &url, &mut line_rx).await;
        assert!(
            l.contains("&requirecrypto=1") && !l.contains("supportcrypto"),
            "{l}"
        );
        // And back to disabled.
        mode.store(0, Ordering::Relaxed);
        let l = announce_once(&comms, &url, &mut line_rx).await;
        assert!(!l.contains("crypto"), "{l}");
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::TrackerAnnounceState;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// An HTTP tracker asking for a 30 minute interval; sends each request line.
    async fn tracker() -> (Url, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = "d8:intervali1800e5:peers0:e";
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(reply.as_bytes()).await.unwrap();
                let _ = tx.send(req.lines().next().unwrap_or("").to_string());
            }
        });
        (Url::parse(&format!("http://{addr}/announce")).unwrap(), rx)
    }

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("no announce")
            .unwrap()
    }

    async fn assert_quiet(rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) {
        let r = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await;
        assert!(r.is_err(), "unexpected announce: {r:?}");
    }

    fn start(
        url: &Url,
        policy: watch::Receiver<TrackerPolicy>,
        status: Arc<TrackerStatusRegistry>,
    ) -> tokio::task::JoinHandle<()> {
        let id = Id20::new([9u8; 20]);
        let mut stream = TrackerComms::start_with_shared_announce_port(
            id,
            id,
            HashSet::from([url.clone()]),
            Box::new(()),
            None,
            AnnouncePort::new(std::num::NonZeroU16::new(6881)),
            reqwest::Client::new(),
            None,
            Some(status),
            policy,
        )
        .unwrap();
        tokio::spawn(async move { while stream.next().await.is_some() {} })
    }

    #[tokio::test]
    async fn disabled_trackers_are_not_contacted_until_switched_on() {
        let (url, mut lines) = tracker().await;
        let status = Arc::new(TrackerStatusRegistry::default());
        let (policy, rx) = watch::channel(TrackerPolicy {
            disabled: true,
            interval: None,
        });
        let task = start(&url, rx, status.clone());
        assert_quiet(&mut lines).await;
        assert_eq!(status.snapshot()[0].state, TrackerAnnounceState::Disabled);

        // On: the parked loop announces at once, as a first announce.
        policy.send_replace(TrackerPolicy::default());
        assert!(next(&mut lines).await.contains("event=started"));

        // Off again: even an explicit reannounce stays quiet.
        policy.send_replace(TrackerPolicy {
            disabled: true,
            interval: None,
        });
        status.request_reannounce();
        assert_quiet(&mut lines).await;
        assert_eq!(status.snapshot()[0].state, TrackerAnnounceState::Disabled);

        // A tracker removed while parked ends its loop.
        status.remove(url.as_str());
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the loop did not stop")
            .unwrap();
        assert!(status.snapshot().is_empty());
    }

    #[tokio::test]
    async fn a_changed_interval_applies_to_the_current_sleep() {
        let (url, mut lines) = tracker().await;
        let (policy, rx) = watch::channel(TrackerPolicy::default());
        let task = start(&url, rx, Default::default());
        next(&mut lines).await;
        // The tracker asked for 30 minutes.
        assert_quiet(&mut lines).await;
        policy.send_replace(TrackerPolicy {
            disabled: false,
            interval: Some(Duration::from_millis(50)),
        });
        next(&mut lines).await;
        next(&mut lines).await;
        task.abort();
    }
}
