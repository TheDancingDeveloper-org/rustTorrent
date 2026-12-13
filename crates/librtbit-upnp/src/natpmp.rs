//! NAT-PMP (RFC 6886) port mapping client.
//!
//! Routers that implement PCP (RFC 6887) answer version-0 NAT-PMP requests too
//! (RFC 6887 §9), so this client covers both kinds of gateway.
//!
//! The client finds the default IPv4 gateway, maps a port over TCP and UDP,
//! renews each mapping halfway through its lifetime, and deletes the mappings
//! (lifetime 0) when the forwarder is dropped.

use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};

use anyhow::{Context, bail};
use tokio::net::UdpSocket;
use tracing::{debug, info, trace, warn};

pub const NATPMP_PORT: u16 = 5351;

const OP_EXTERNAL_ADDRESS: u8 = 0;
const OP_MAP_UDP: u8 = 1;
const OP_MAP_TCP: u8 = 2;

const REQUESTED_LIFETIME_SECS: u32 = 7200;
/// RFC 6886 §3.1: start at 250ms and double, up to 9 attempts. We stop
/// earlier (about 8s total) so an unsupported gateway costs little.
const INITIAL_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_ATTEMPTS: u32 = 6;
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Udp,
    Tcp,
}

impl Protocol {
    fn opcode(self) -> u8 {
        match self {
            Protocol::Udp => OP_MAP_UDP,
            Protocol::Tcp => OP_MAP_TCP,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub protocol: Protocol,
    pub internal_port: u16,
    pub external_port: u16,
    pub lifetime_secs: u32,
}

pub fn encode_map_request(
    protocol: Protocol,
    internal_port: u16,
    external_port: u16,
    lifetime: u32,
) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = 0; // version
    b[1] = protocol.opcode();
    // b[2..4] reserved
    b[4..6].copy_from_slice(&internal_port.to_be_bytes());
    b[6..8].copy_from_slice(&external_port.to_be_bytes());
    b[8..12].copy_from_slice(&lifetime.to_be_bytes());
    b
}

fn result_code_str(code: u16) -> &'static str {
    match code {
        1 => "unsupported version",
        2 => "not authorized / refused",
        3 => "network failure",
        4 => "out of resources",
        5 => "unsupported opcode",
        _ => "unknown error",
    }
}

fn check_header(buf: &[u8], expected_op: u8, min_len: usize) -> anyhow::Result<()> {
    if buf.len() < min_len {
        bail!("short NAT-PMP response ({} bytes)", buf.len());
    }
    if buf[0] != 0 {
        bail!("unexpected NAT-PMP version {}", buf[0]);
    }
    if buf[1] != 128 + expected_op {
        bail!("unexpected NAT-PMP opcode {}", buf[1]);
    }
    let code = u16::from_be_bytes([buf[2], buf[3]]);
    if code != 0 {
        bail!("NAT-PMP error {code}: {}", result_code_str(code));
    }
    Ok(())
}

pub fn decode_map_response(protocol: Protocol, buf: &[u8]) -> anyhow::Result<Mapping> {
    check_header(buf, protocol.opcode(), 16)?;
    Ok(Mapping {
        protocol,
        internal_port: u16::from_be_bytes([buf[8], buf[9]]),
        external_port: u16::from_be_bytes([buf[10], buf[11]]),
        lifetime_secs: u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]),
    })
}

pub fn decode_external_address_response(buf: &[u8]) -> anyhow::Result<Ipv4Addr> {
    check_header(buf, OP_EXTERNAL_ADDRESS, 12)?;
    Ok(Ipv4Addr::new(buf[8], buf[9], buf[10], buf[11]))
}

/// Parse the default IPv4 gateway out of Linux `/proc/net/route` contents.
pub fn parse_proc_net_route(contents: &str) -> Option<Ipv4Addr> {
    for line in contents.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        let (dest, gw, flags) = (fields[1], fields[2], fields[3]);
        let flags = u32::from_str_radix(flags, 16).ok()?;
        // RTF_UP (0x1) | RTF_GATEWAY (0x2)
        if dest != "00000000" || flags & 0x3 != 0x3 {
            continue;
        }
        let gw = u32::from_str_radix(gw, 16).ok()?;
        // The kernel prints the address in host (little-endian) byte order.
        return Some(Ipv4Addr::from(gw.to_le_bytes()));
    }
    None
}

/// Find the default IPv4 gateway.
pub fn default_gateway() -> anyhow::Result<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        let contents =
            std::fs::read_to_string("/proc/net/route").context("reading /proc/net/route")?;
        parse_proc_net_route(&contents).context("no default IPv4 route")
    }
    #[cfg(not(target_os = "linux"))]
    {
        guess_gateway_from_interfaces()
    }
}

/// Fallback for platforms without `/proc/net/route`: assume the gateway is
/// the `.1` address of the first private IPv4 interface.
#[cfg(not(target_os = "linux"))]
fn guess_gateway_from_interfaces() -> anyhow::Result<Ipv4Addr> {
    use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig};
    for nic in NetworkInterface::show().context("listing network interfaces")? {
        for addr in nic.addr {
            if let Addr::V4(v4) = addr
                && v4.ip.is_private()
            {
                let o = v4.ip.octets();
                return Ok(Ipv4Addr::new(o[0], o[1], o[2], 1));
            }
        }
    }
    bail!("could not guess the default gateway")
}

async fn request(sock: &UdpSocket, req: &[u8], resp: &mut [u8]) -> anyhow::Result<usize> {
    let mut timeout = INITIAL_TIMEOUT;
    for attempt in 0..MAX_ATTEMPTS {
        sock.send(req).await.context("sending NAT-PMP request")?;
        match tokio::time::timeout(timeout, sock.recv(resp)).await {
            Ok(Ok(n)) => return Ok(n),
            Ok(Err(e)) => return Err(e).context("receiving NAT-PMP response"),
            Err(_) => trace!(attempt, ?timeout, "NAT-PMP request timed out"),
        }
        timeout *= 2;
    }
    bail!("gateway did not answer NAT-PMP")
}

async fn connect(gateway: Ipv4Addr) -> anyhow::Result<UdpSocket> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .context("binding NAT-PMP socket")?;
    sock.connect(SocketAddrV4::new(gateway, NATPMP_PORT))
        .await
        .context("connecting NAT-PMP socket")?;
    Ok(sock)
}

pub async fn external_address(gateway: Ipv4Addr) -> anyhow::Result<Ipv4Addr> {
    let sock = connect(gateway).await?;
    let mut buf = [0u8; 16];
    let n = request(&sock, &[0, OP_EXTERNAL_ADDRESS], &mut buf).await?;
    decode_external_address_response(&buf[..n])
}

pub async fn map_port(
    gateway: Ipv4Addr,
    protocol: Protocol,
    internal_port: u16,
    external_port: u16,
    lifetime: u32,
) -> anyhow::Result<Mapping> {
    let sock = connect(gateway).await?;
    let req = encode_map_request(protocol, internal_port, external_port, lifetime);
    let mut buf = [0u8; 16];
    let n = request(&sock, &req, &mut buf).await?;
    decode_map_response(protocol, &buf[..n])
}

/// Deletes the mappings when dropped (the forwarder task is cancelled on
/// session shutdown). Best effort: one datagram per mapping, no wait.
struct DeleteOnDrop {
    gateway: Ipv4Addr,
    port: u16,
    protocols: Vec<Protocol>,
}

impl Drop for DeleteOnDrop {
    fn drop(&mut self) {
        if self.protocols.is_empty() {
            return;
        }
        let Ok(sock) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
            return;
        };
        for p in &self.protocols {
            let req = encode_map_request(*p, self.port, 0, 0);
            let _ = sock.send_to(&req, SocketAddrV4::new(self.gateway, NATPMP_PORT));
        }
        debug!(port = self.port, "sent NAT-PMP mapping deletions");
    }
}

/// Maps `port` (TCP and UDP) on the default gateway and keeps the mappings
/// alive until dropped.
pub struct NatPmpPortForwarder {
    port: u16,
    gateway: Option<Ipv4Addr>,
}

impl NatPmpPortForwarder {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            gateway: None,
        }
    }

    /// Use this gateway instead of discovering the default route.
    pub fn with_gateway(mut self, gateway: Ipv4Addr) -> Self {
        self.gateway = Some(gateway);
        self
    }

    pub async fn run_forever(self) -> anyhow::Result<()> {
        let gateway = match self.gateway {
            Some(g) => g,
            None => default_gateway()?,
        };
        let port = self.port;
        let mut guard = DeleteOnDrop {
            gateway,
            port,
            protocols: Vec::new(),
        };
        let mut logged = false;
        loop {
            let mut next = RETRY_AFTER_FAILURE;
            let mut mapped = Vec::new();
            for protocol in [Protocol::Tcp, Protocol::Udp] {
                match map_port(gateway, protocol, port, port, REQUESTED_LIFETIME_SECS).await {
                    Ok(m) => {
                        if !logged {
                            info!(%gateway, ?protocol, internal = m.internal_port, external = m.external_port, lifetime = m.lifetime_secs, "NAT-PMP port mapped");
                        } else {
                            debug!(%gateway, ?protocol, external = m.external_port, lifetime = m.lifetime_secs, "NAT-PMP mapping renewed");
                        }
                        // RFC 6886 §3.3: renew halfway through the lifetime.
                        let half = Duration::from_secs(u64::from(m.lifetime_secs.max(2) / 2));
                        next = next.min(half);
                        mapped.push(protocol);
                    }
                    Err(e) => debug!(%gateway, ?protocol, "NAT-PMP mapping failed: {e:#}"),
                }
            }
            if mapped.is_empty() && !logged {
                warn!(%gateway, port, "NAT-PMP not available on the gateway; retrying in {RETRY_AFTER_FAILURE:?}");
            }
            logged |= !mapped.is_empty();
            for p in mapped {
                if !guard.protocols.contains(&p) {
                    guard.protocols.push(p);
                }
            }
            tokio::time::sleep(next).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_map() {
        let b = encode_map_request(Protocol::Tcp, 6881, 6882, 7200);
        assert_eq!(b, [0, 2, 0, 0, 0x1a, 0xe1, 0x1a, 0xe2, 0, 0, 0x1c, 0x20]);
        let d = encode_map_request(Protocol::Udp, 6881, 0, 0);
        assert_eq!(d[1], 1);
        assert_eq!(&d[6..], &[0; 6]);
    }

    #[test]
    fn decode_map_ok_and_error() {
        let mut r = [0u8; 16];
        r[1] = 130;
        r[8..10].copy_from_slice(&6881u16.to_be_bytes());
        r[10..12].copy_from_slice(&40000u16.to_be_bytes());
        r[12..16].copy_from_slice(&3600u32.to_be_bytes());
        let m = decode_map_response(Protocol::Tcp, &r).unwrap();
        assert_eq!(m.external_port, 40000);
        assert_eq!(m.lifetime_secs, 3600);
        assert!(decode_map_response(Protocol::Udp, &r).is_err());
        r[3] = 2;
        assert!(decode_map_response(Protocol::Tcp, &r).is_err());
        assert!(decode_map_response(Protocol::Tcp, &r[..10]).is_err());
    }

    #[test]
    fn decode_external() {
        let r = [0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 7];
        assert_eq!(
            decode_external_address_response(&r).unwrap(),
            Ipv4Addr::new(203, 0, 113, 7)
        );
    }

    #[test]
    fn proc_route() {
        let s = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
                 eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
                 eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n";
        assert_eq!(parse_proc_net_route(s), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(parse_proc_net_route("header\n"), None);
    }

    /// Fake gateway on loopback: map, renew-free, then check the reply path.
    #[tokio::test]
    async fn map_against_fake_gateway() {
        let srv = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let srv_port = srv.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0u8; 12];
            let (_, from) = srv.recv_from(&mut buf).await.unwrap();
            let mut r = [0u8; 16];
            r[1] = 128 + buf[1];
            r[8..10].copy_from_slice(&buf[4..6]);
            r[10..12].copy_from_slice(&buf[4..6]);
            r[12..16].copy_from_slice(&buf[8..12]);
            srv.send_to(&r, from).await.unwrap();
        });
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        sock.connect((Ipv4Addr::LOCALHOST, srv_port)).await.unwrap();
        let req = encode_map_request(Protocol::Udp, 6881, 6881, 7200);
        let mut buf = [0u8; 16];
        let n = request(&sock, &req, &mut buf).await.unwrap();
        let m = decode_map_response(Protocol::Udp, &buf[..n]).unwrap();
        assert_eq!(m.external_port, 6881);
        assert_eq!(m.lifetime_secs, 7200);
    }
}
