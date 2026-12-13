//! Anonymous mode: hide what client this is from peers, and refuse direct
//! peer connections so traffic goes through the configured proxy.
//!
//! While it is on:
//! - peers see a random peer id with no client prefix instead of the
//!   Azureus-style one (`-rQ…-`);
//! - the BEP 10 extended handshake leaves out the `v` (client name) field;
//! - outgoing peer connections are refused unless a proxy is set, so nothing
//!   reaches a peer directly.
//!
//! It is a runtime toggle. The peer-wire changes apply to new connections at
//! once. Tracker announces read the peer id when a torrent starts, so a torrent
//! already running keeps announcing its old id until it is paused and resumed.
//! HTTP tracker requests send no `User-Agent` in either mode.

use std::sync::atomic::{AtomicBool, Ordering};

use librtbit_core::hash_id::Id20;

#[derive(Debug)]
pub struct AnonymousMode {
    enabled: AtomicBool,
    peer_id: Id20,
}

impl AnonymousMode {
    pub fn new(enabled: bool) -> Self {
        let bytes: [u8; 20] = rand::random();
        Self {
            enabled: AtomicBool::new(enabled),
            peer_id: Id20::new(bytes),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// The peer id to show others: `real` normally, a random id with no
    /// client prefix in anonymous mode.
    pub fn peer_id(&self, real: Id20) -> Id20 {
        if self.enabled() { self.peer_id } else { real }
    }
}

impl Default for AnonymousMode {
    fn default() -> Self {
        Self::new(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librtbit_core::peer_id::generate_azereus_style;

    #[test]
    fn peer_id_is_hidden_only_when_enabled() {
        let real = generate_azereus_style(*b"rQ", (1, 2, 3, 4));
        let anon = AnonymousMode::new(false);
        assert_eq!(anon.peer_id(real), real);

        anon.set_enabled(true);
        let hidden = anon.peer_id(real);
        assert_ne!(hidden, real);
        // Stable for the session, so peers and trackers see one id.
        assert_eq!(anon.peer_id(real), hidden);

        anon.set_enabled(false);
        assert_eq!(anon.peer_id(real), real);
    }
}
