//! Choosing the managed daemon's HTTP port.

use std::net::{IpAddr, TcpListener};

/// The daemon's default HTTP API port (WI-5406 decision 10d).
pub const DEFAULT_PORT: u16 = 3030;

/// How many ports after the preferred one are tried before giving up.
const SEARCH_SPAN: u16 = 100;

/// Whether `ip:port` can be bound right now.
pub fn port_is_free(ip: IpAddr, port: u16) -> bool {
    TcpListener::bind((ip, port)).is_ok()
}

/// The first port from `preferred` on that `is_free` accepts, trying at most 100 ports and never
/// port 0. `None` when every one of them is taken.
pub fn pick_port(preferred: u16, mut is_free: impl FnMut(u16) -> bool) -> Option<u16> {
    (preferred.max(1)..=u16::MAX)
        .take(usize::from(SEARCH_SPAN))
        .find(|&port| is_free(port))
}

#[cfg(test)]
mod tests {
    use super::{pick_port, port_is_free};
    use std::net::{IpAddr, Ipv4Addr, TcpListener};

    #[test]
    fn keeps_a_free_preferred_port() {
        assert_eq!(pick_port(3030, |_| true), Some(3030));
    }

    #[test]
    fn skips_taken_ports() {
        assert_eq!(pick_port(3030, |p| p > 3032), Some(3033));
    }

    #[test]
    fn gives_up_after_the_span_and_at_the_top_of_the_range() {
        assert_eq!(pick_port(3030, |_| false), None);
        assert_eq!(pick_port(3030, |p| p == 3130), None, "beyond 100 ports");
        assert_eq!(pick_port(u16::MAX, |_| false), None);
        assert_eq!(pick_port(0, |_| true), Some(1), "never port 0");
    }

    #[test]
    fn a_bound_port_is_not_free() {
        let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let held = TcpListener::bind((localhost, 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(!port_is_free(localhost, port));
        assert_eq!(
            pick_port(port, |p| port_is_free(localhost, p)).map(|p| p != port),
            Some(true)
        );
    }
}
