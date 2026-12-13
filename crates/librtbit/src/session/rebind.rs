//! Runtime interface/IP binding and the network kill switch (WI-5566).
//!
//! The peer listener, DHT, UDP tracker client, LSD, UPnP/NAT-PMP forwarders
//! and the HTTP client used for trackers are all bound to one interface (and
//! optionally one local address). These services form a *generation*: each
//! runs under a cancellation token that belongs to that generation. A rebind
//! cancels the generation and starts the services again with the new device.
//! The outgoing connector reads its device on every connect, so it follows at
//! once.
//!
//! The kill switch watches the bound interface (netlink on Linux, plus a
//! periodic check everywhere). When the interface disappears, goes down or
//! loses its address, every outgoing peer connection is refused, the
//! generation is torn down (no listener, DHT, UDP tracker or LSD socket is
//! left open) and running torrents are paused, so nothing can fall back to the
//! default route. When the interface comes back the services restart on it and
//! the paused torrents resume.

use std::{
    net::IpAddr,
    sync::{Arc, Weak},
    time::Duration,
};

use anyhow::Context;
use dht::{DhtBuilder, DhtConfig, PersistentDht, PersistentDhtConfig};
use librqbit_utp::BindDevice;
use librtbit_core::spawn_utils::spawn_with_cancel;
use librtbit_lsd::{LocalServiceDiscovery, LocalServiceDiscoveryOptions};
use network_interface::{NetworkInterface, NetworkInterfaceConfig};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::{debug, debug_span, info, warn};
use tracker_comms::UdpTrackerClient;

use super::{Session, TorrentId};
use crate::{ListenerOptions, listen::ListenResult};

/// How long the periodic link check waits between looks. Netlink events wake
/// it sooner on Linux.
const LINK_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How to start the DHT again on a rebind.
#[derive(Clone)]
pub(crate) enum DhtSpec {
    Plain {
        bootstrap_addrs: Option<Vec<String>>,
    },
    Persistent(PersistentDhtConfig),
}

/// What the session started with, so a rebind can start the same services
/// again. Fixed for the life of the process.
#[derive(Clone, Default)]
pub(crate) struct NetSpec {
    pub dht: Option<DhtSpec>,
    pub lsd: bool,
    pub udp_trackers: bool,
    /// The listener options that started, with the port actually bound, so a
    /// restart keeps the announced port.
    pub listen: Option<ListenerOptions>,
}

/// State of the bound interface as the kill switch sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindLinkState {
    /// Nothing is bound: sockets use any interface and the kill switch is off.
    Unbound,
    /// The bound interface is up and has its address.
    Up,
    /// The bound interface is gone, down or without its address. Peer,
    /// tracker and DHT traffic is stopped until it comes back.
    Down,
}

/// The binding as reported to the APIs and the desktop status bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BindStatus {
    /// Interface name, or null for any.
    pub device: Option<String>,
    /// Local address the listener binds to, or null for any.
    pub address: Option<IpAddr>,
    pub state: BindLinkState,
    /// True while the kill switch holds traffic back.
    pub kill_switch_engaged: bool,
}

struct Generation {
    services: CancellationToken,
    listener: CancellationToken,
}

pub(crate) struct NetBinding {
    pub(super) spec: NetSpec,
    device: parking_lot::RwLock<Option<String>>,
    address: parking_lot::RwLock<Option<IpAddr>>,
    state: parking_lot::RwLock<BindLinkState>,
    generation: parking_lot::Mutex<Generation>,
    /// Torrents the kill switch paused, resumed when the link comes back.
    held: parking_lot::Mutex<Vec<TorrentId>>,
    /// Serialises rebinds and kill-switch transitions.
    lock: tokio::sync::Mutex<()>,
    /// Set once a binding was chosen at runtime or restored from a save.
    explicit: std::sync::atomic::AtomicBool,
    /// Wakes the watcher after a rebind, so it looks at the new device.
    changed: Arc<tokio::sync::Notify>,
}

impl NetBinding {
    pub(super) fn new(
        spec: NetSpec,
        device: Option<String>,
        address: Option<IpAddr>,
        services: CancellationToken,
        listener: CancellationToken,
    ) -> Self {
        let state = if device.is_some() || address.is_some() {
            BindLinkState::Up
        } else {
            BindLinkState::Unbound
        };
        Self {
            spec,
            device: parking_lot::RwLock::new(device),
            address: parking_lot::RwLock::new(address),
            state: parking_lot::RwLock::new(state),
            generation: parking_lot::Mutex::new(Generation { services, listener }),
            held: Default::default(),
            explicit: Default::default(),
            lock: Default::default(),
            changed: Default::default(),
        }
    }

    pub(crate) fn device(&self) -> Option<String> {
        self.device.read().clone()
    }

    pub(crate) fn address(&self) -> Option<IpAddr> {
        *self.address.read()
    }

    pub(crate) fn is_explicit(&self) -> bool {
        self.explicit.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_explicit(&self, explicit: bool) {
        self.explicit
            .store(explicit, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Build the HTTP(S) client trackers and URL fetches use. With a proxy the
/// proxy decides the route; otherwise it binds to the device (not Windows) and
/// to the local address, so it cannot leave through another interface.
pub(crate) fn build_http_client(
    proxy_url: Option<&str>,
    device: Option<&str>,
    address: Option<IpAddr>,
) -> anyhow::Result<reqwest::Client> {
    let builder = if let Some(proxy_url) = proxy_url {
        let proxy = reqwest::Proxy::all(proxy_url).context("error creating proxy for HTTP")?;
        reqwest::Client::builder().proxy(proxy)
    } else {
        let mut b = reqwest::Client::builder();
        #[cfg(not(windows))]
        if let Some(bd) = device {
            b = b.interface(bd);
        }
        #[cfg(windows)]
        let _ = device;
        if let Some(addr) = address.filter(|a| !a.is_unspecified()) {
            b = b.local_address(addr);
        }
        b
    };
    builder.build().context("error building HTTP(S) client")
}

pub(crate) fn make_bind_device(name: Option<&str>) -> anyhow::Result<Option<BindDevice>> {
    match name {
        Some(name) => Ok(Some(
            BindDevice::new_from_name(name)
                .with_context(|| format!("error creating bind device {name}"))?,
        )),
        None => Ok(None),
    }
}

pub(crate) async fn start_dht(
    spec: &DhtSpec,
    token: &CancellationToken,
    bind_device: Option<&BindDevice>,
) -> anyhow::Result<dht::Dht> {
    match spec {
        DhtSpec::Plain { bootstrap_addrs } => DhtBuilder::with_config(DhtConfig {
            bootstrap_addrs: bootstrap_addrs.clone(),
            cancellation_token: Some(token.child_token()),
            bind_device,
            ..Default::default()
        })
        .await
        .context("error initializing DHT"),
        DhtSpec::Persistent(cfg) => {
            PersistentDht::create(Some(cfg.clone()), Some(token.clone()), bind_device)
                .await
                .context("error initializing persistent DHT")
        }
    }
}

pub(crate) async fn start_lsd(
    token: &CancellationToken,
    bind_device: Option<&BindDevice>,
) -> Option<LocalServiceDiscovery> {
    LocalServiceDiscovery::new(LocalServiceDiscoveryOptions {
        cancel_token: token.clone(),
        bind_device,
        ..Default::default()
    })
    .await
    .inspect_err(|e| warn!("error starting local service discovery: {e:#}"))
    .ok()
}

/// Whether the interface `device` (if any) is present, not down and carries an
/// address (the given `address`, when one is bound). With only an address,
/// any interface carrying it will do. `Unbound` when neither is set.
pub(crate) fn probe_link(device: Option<&str>, address: Option<IpAddr>) -> BindLinkState {
    let address = address.filter(|a| !a.is_unspecified());
    if device.is_none() && address.is_none() {
        return BindLinkState::Unbound;
    }
    let Ok(interfaces) = NetworkInterface::show() else {
        // Can't tell. Keep traffic flowing rather than flap on a read error.
        return BindLinkState::Up;
    };
    let has_addr = |iface: &NetworkInterface| match address {
        Some(want) => iface.addr.iter().any(|a| a.ip() == want),
        None => !iface.addr.is_empty(),
    };
    let up = match device {
        Some(dev) => {
            let matching: Vec<_> = interfaces.iter().filter(|i| i.name == dev).collect();
            !matching.is_empty() && matching.iter().any(|i| has_addr(i)) && !operstate_down(dev)
        }
        None => interfaces.iter().any(has_addr),
    };
    if up {
        BindLinkState::Up
    } else {
        BindLinkState::Down
    }
}

/// True when the kernel reports the link down. `unknown` (tun, wireguard,
/// dummy) and anything unreadable count as up: address presence decides.
fn operstate_down(device: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        // Interface names never hold '/', but don't trust that for a path.
        if device.contains('/') || device.contains("..") {
            return false;
        }
        std::fs::read_to_string(format!("/sys/class/net/{device}/operstate"))
            .map(|s| s.trim() == "down")
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = device;
        false
    }
}

/// Network interfaces the OS reports, for the interface dropdowns.
#[derive(Clone, Debug, Serialize)]
pub struct InterfaceInfo {
    pub name: String,
    pub addresses: Vec<IpAddr>,
}

pub fn list_interfaces() -> Vec<InterfaceInfo> {
    let mut out: Vec<InterfaceInfo> = Vec::new();
    for iface in NetworkInterface::show().unwrap_or_default() {
        let addrs = iface.addr.iter().map(|a| a.ip());
        match out.iter_mut().find(|i| i.name == iface.name) {
            Some(existing) => existing.addresses.extend(addrs),
            None => out.push(InterfaceInfo {
                name: iface.name.clone(),
                addresses: addrs.collect(),
            }),
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

impl Session {
    /// The interface and address the session is bound to, and whether the
    /// kill switch is holding traffic back.
    pub fn bind_status(&self) -> BindStatus {
        let state = *self.net.state.read();
        BindStatus {
            device: self.net.device(),
            address: self.net.address(),
            state,
            kill_switch_engaged: self.connector.is_halted(),
        }
    }

    /// Bind peer, tracker and DHT traffic to `device` and the listener to
    /// `address` (either `None` for any), restarting the listener, DHT, UDP
    /// tracker client and LSD on it. Running torrents are restarted so their
    /// trackers and DHT lookups use the new sockets. When the new interface is
    /// down the kill switch engages at once. Saved for the next start.
    pub async fn rebind(
        self: &Arc<Self>,
        device: Option<String>,
        address: Option<IpAddr>,
    ) -> anyhow::Result<BindStatus> {
        let device = device
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty());
        let address = address.filter(|a| !a.is_unspecified());
        // Fail before touching anything when the device can't be opened.
        make_bind_device(device.as_deref())?;
        {
            let _g = self.net.lock.lock().await;
            info!(?device, ?address, "rebinding network interface");
            *self.net.device.write() = device.clone();
            *self.net.address.write() = address;
            self.net.set_explicit(true);
            match probe_link(device.as_deref(), address) {
                BindLinkState::Down => {
                    self.engage_kill_switch().await;
                }
                state => {
                    self.restart_network().await?;
                    *self.net.state.write() = state;
                    self.connector.set_halted(false);
                    self.resume_held().await;
                    self.restart_live_torrents().await;
                }
            }
        }
        self.net.changed.notify_waiters();
        if let Err(e) = self.persist_session_settings().await {
            warn!("error saving the network binding: {e:#}");
        }
        Ok(self.bind_status())
    }

    /// Cancel the current generation of network services and start a new one
    /// on the current device and address.
    async fn restart_network(self: &Arc<Self>) -> anyhow::Result<()> {
        let device = self.net.device();
        let address = self.net.address();
        let bind_device = make_bind_device(device.as_deref())?;
        let g = self.new_generation();

        // The listener first: its port should stay what peers were told.
        let mut listen_result = None;
        if let Some(mut lo) = self.net.spec.listen.clone() {
            // No address means the one the session started with.
            if let Some(ip) = address {
                lo.listen_addr.set_ip(ip);
            }
            // The old sockets close as their tasks see the cancel; retry the
            // bind briefly instead of failing on EADDRINUSE.
            let mut last_err = None;
            for _ in 0..20 {
                match lo
                    .clone()
                    .start(self.rs(), g.listener.clone(), bind_device.as_ref())
                    .await
                {
                    Ok(r) => {
                        listen_result = Some(r);
                        break;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
            match listen_result.as_ref() {
                Some(r) => *self.listen_addr.write() = Some(r.addr),
                None => {
                    if let Some(e) = last_err {
                        warn!("could not restart the peer listener after a rebind: {e:#}");
                    }
                }
            }
        }
        self.connector
            .set_utp_socket(listen_result.as_ref().and_then(|l| l.utp_socket.clone()));
        self.connector.set_bind_device(bind_device.clone());

        let dht = match self.net.spec.dht.as_ref() {
            Some(spec) => start_dht(spec, &g.services, bind_device.as_ref())
                .await
                .inspect_err(|e| warn!("error restarting DHT: {e:#}"))
                .ok(),
            None => None,
        };
        self.dht.store(dht);

        let udp = if self.net.spec.udp_trackers {
            UdpTrackerClient::new(g.services.clone(), bind_device.as_ref())
                .await
                .inspect_err(|e| warn!("error restarting UDP tracker client: {e:#}"))
                .ok()
        } else {
            None
        };
        *self.udp_tracker_client.write() = udp;

        let lsd = if self.net.spec.lsd {
            start_lsd(&g.services, bind_device.as_ref()).await
        } else {
            None
        };
        *self.lsd.write() = lsd;

        let proxy = self.proxy_url.read().clone();
        match build_http_client(proxy.as_deref(), device.as_deref(), address) {
            Ok(c) => *self.reqwest_client.write() = c,
            Err(e) => warn!("error rebuilding the HTTP client: {e:#}"),
        }

        if let Some(listen) = listen_result {
            self.spawn_listen_tasks(listen, bind_device, &g.listener, &g.services);
        }
        Ok(())
    }

    /// Start a fresh generation and cancel the old one. Returns the new tokens.
    fn new_generation(&self) -> Generation {
        let services = self.cancellation_token.child_token();
        let listener = self.listener_cancellation_token.child_token();
        let old = std::mem::replace(
            &mut *self.net.generation.lock(),
            Generation {
                services: services.clone(),
                listener: listener.clone(),
            },
        );
        old.services.cancel();
        old.listener.cancel();
        Generation { services, listener }
    }

    /// Spawn the accept loops and port forwarders of one generation.
    pub(super) fn spawn_listen_tasks(
        self: &Arc<Self>,
        mut listen: ListenResult,
        bind_device: Option<BindDevice>,
        listener_token: &CancellationToken,
        services_token: &CancellationToken,
    ) {
        if let Some(tcp) = listen.tcp_socket.take() {
            let this = self.clone();
            spawn_with_cancel(
                debug_span!(parent: self.rs(), "tcp_listen", addr = ?listen.addr),
                "tcp_listen",
                listener_token.clone(),
                async move { this.task_listener(tcp).await },
            );
        }
        if let Some(utp) = listen.utp_socket.take() {
            let this = self.clone();
            spawn_with_cancel(
                debug_span!(parent: self.rs(), "utp_listen", addr = ?listen.addr),
                "utp_listen",
                listener_token.clone(),
                async move { this.task_listener(utp).await },
            );
        }
        if listen.enable_upnp_port_forwarding
            && let Some(announce_port) = listen.announce_port
        {
            info!(port = announce_port, "starting UPnP port forwarder");
            spawn_with_cancel(
                debug_span!(parent: self.rs(), "upnp_forward", port = announce_port),
                "upnp_forward",
                services_token.clone(),
                Self::task_upnp_port_forwarder(announce_port, bind_device),
            );
            info!(port = announce_port, "starting NAT-PMP port forwarder");
            spawn_with_cancel(
                debug_span!(parent: self.rs(), "natpmp_forward", port = announce_port),
                "natpmp_forward",
                services_token.clone(),
                Self::task_natpmp_port_forwarder(announce_port),
            );
        }
    }

    /// Kill switch on: refuse connections, close every network socket of the
    /// generation and pause running torrents. Caller holds `net.lock`.
    async fn engage_kill_switch(self: &Arc<Self>) {
        warn!(
            device = ?self.net.device(),
            address = ?self.net.address(),
            "bound interface is down: kill switch engaged, peer, tracker and DHT traffic stopped"
        );
        self.connector.set_halted(true);
        *self.net.state.write() = BindLinkState::Down;
        let _ = self.new_generation();
        self.dht.store(None);
        *self.udp_tracker_client.write() = None;
        *self.lsd.write() = None;
        *self.listen_addr.write() = None;
        self.connector.set_utp_socket(None);

        let live = self.live_torrents();
        for (id, handle) in &live {
            if let Err(e) = self.pause(handle).await {
                debug!(id, "kill switch: error pausing torrent: {e:#}");
                continue;
            }
            self.net.held.lock().push(*id);
        }
    }

    /// Kill switch off: services back on the interface, held torrents resume.
    /// Caller holds `net.lock`.
    async fn release_kill_switch(self: &Arc<Self>) -> anyhow::Result<()> {
        info!(device = ?self.net.device(), "bound interface is back: resuming traffic");
        self.restart_network().await?;
        *self.net.state.write() = BindLinkState::Up;
        self.connector.set_halted(false);
        self.resume_held().await;
        Ok(())
    }

    async fn resume_held(self: &Arc<Self>) {
        let held = std::mem::take(&mut *self.net.held.lock());
        for id in held {
            let handle = self.db.read().torrents.get(&id).cloned();
            if let Some(handle) = handle
                && let Err(e) = self.unpause(&handle).await
            {
                warn!(id, "error resuming torrent after the kill switch: {e:#}");
            }
        }
    }

    fn live_torrents(&self) -> Vec<(TorrentId, crate::torrent_state::ManagedTorrentHandle)> {
        self.db
            .read()
            .torrents
            .iter()
            .filter(|(_, t)| t.live().is_some())
            .map(|(id, t)| (*id, t.clone()))
            .collect()
    }

    /// Pause and resume running torrents so they pick up the new DHT, tracker
    /// client and HTTP client.
    async fn restart_live_torrents(self: &Arc<Self>) {
        for (id, handle) in self.live_torrents() {
            if let Err(e) = self.pause(&handle).await {
                debug!(id, "rebind: error pausing torrent: {e:#}");
                continue;
            }
            if let Err(e) = self.unpause(&handle).await {
                warn!(id, "rebind: error restarting torrent: {e:#}");
            }
        }
    }

    /// One look at the link, acting on a change.
    async fn check_link(self: &Arc<Self>) {
        let _g = self.net.lock.lock().await;
        let device = self.net.device();
        let address = self.net.address();
        let now = probe_link(device.as_deref(), address);
        let was = *self.net.state.read();
        match (was, now) {
            (BindLinkState::Up, BindLinkState::Down) => self.engage_kill_switch().await,
            (BindLinkState::Down, BindLinkState::Up) => {
                if let Err(e) = self.release_kill_switch().await {
                    warn!("error resuming after the kill switch: {e:#}");
                }
            }
            _ => {}
        }
    }

    /// Watch the bound interface for as long as the session lives.
    pub(super) fn start_bind_watch(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.spawn(
            debug_span!(parent: self.rs(), "bind_watch"),
            "bind_watch",
            task_bind_watch(weak),
        );
    }
}

async fn task_bind_watch(session: Weak<Session>) -> anyhow::Result<()> {
    let changed = match session.upgrade() {
        Some(s) => s.net.changed.clone(),
        None => return Ok(()),
    };
    let mut events = super::netwatch::LinkEvents::open()
        .inspect_err(|e| debug!("netlink link events unavailable, polling only: {e:#}"))
        .ok();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(LINK_POLL_INTERVAL) => {},
            _ = changed.notified() => {},
            _ = async {
                match events.as_mut() {
                    Some(ev) => ev.next().await,
                    None => std::future::pending().await,
                }
            } => {
                // Let a burst of events settle (address removal often
                // follows a link change).
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let Some(s) = session.upgrade() else {
            return Ok(());
        };
        s.check_link().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_probe_is_unbound() {
        assert_eq!(probe_link(None, None), BindLinkState::Unbound);
        assert_eq!(
            probe_link(None, Some("0.0.0.0".parse().unwrap())),
            BindLinkState::Unbound
        );
    }

    #[test]
    fn missing_device_is_down() {
        assert_eq!(
            probe_link(Some("rtbit-no-such-if0"), None),
            BindLinkState::Down
        );
    }

    #[test]
    fn loopback_address_is_up_and_foreign_address_down() {
        assert_eq!(
            probe_link(None, Some("127.0.0.1".parse().unwrap())),
            BindLinkState::Up
        );
        // TEST-NET-3, never assigned to a local interface here.
        assert_eq!(
            probe_link(None, Some("203.0.113.77".parse().unwrap())),
            BindLinkState::Down
        );
    }

    #[test]
    fn interface_list_has_loopback() {
        let list = list_interfaces();
        assert!(
            list.iter()
                .any(|i| i.addresses.iter().any(|a| a.is_loopback())),
            "{list:?}"
        );
    }

    #[test]
    fn http_client_builds_bound_to_address() {
        build_http_client(None, None, Some("127.0.0.1".parse().unwrap())).unwrap();
    }
}
