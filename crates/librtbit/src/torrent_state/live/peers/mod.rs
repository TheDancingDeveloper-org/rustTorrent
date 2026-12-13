use std::{collections::HashSet, net::SocketAddr, sync::Arc, time::Duration};

use dashmap::DashMap;
use librtbit_core::lengths::ValidPieceIndex;
use parking_lot::RwLock;
use peer_binary_protocol::{Message, Request};

use tracing::debug;

use crate::{
    Error,
    peer_connection::WriterRequest,
    torrent_state::utils::{TimedExistence, atomic_inc},
    type_aliases::{BF, PeerHandle},
};

use self::stats::{AggregatePeerStats, AggregatePeerStatsAtomic};

use super::peer::{LivePeerState, Peer, PeerRx, PeerState, PeerTx};

pub mod stats;

pub(crate) struct PeerStates {
    pub session_stats: Arc<AggregatePeerStatsAtomic>,

    // This keeps track of live addresses we connected to, for PEX.
    pub live_outgoing_peers: RwLock<HashSet<PeerHandle>>,
    pub stats: AggregatePeerStatsAtomic,
    pub states: DashMap<PeerHandle, Peer>,
}

impl Drop for PeerStates {
    fn drop(&mut self) {
        for (_, p) in std::mem::take(&mut self.states).into_iter() {
            p.destroy(self);
        }
    }
}

impl PeerStates {
    pub fn stats(&self) -> AggregatePeerStats {
        self.stats.snapshot()
    }

    pub fn seed_leecher_counts(&self, total_pieces: usize) -> (u32, u32) {
        self.states
            .iter()
            .fold((0, 0), |(seeders, leechers), entry| {
                match entry.get_live() {
                    Some(live) if live.has_full_torrent(total_pieces) => (seeders + 1, leechers),
                    Some(_) => (seeders, leechers + 1),
                    None => (seeders, leechers),
                }
            })
    }

    /// Number of live peers that have each piece, from their advertised bitfields.
    pub fn piece_availability(&self, total_pieces: usize) -> Vec<u32> {
        let mut counts = vec![0u32; total_pieces];
        for entry in self.states.iter() {
            let Some(live) = entry.get_live() else {
                continue;
            };
            for (count, has) in counts.iter_mut().zip(live.bitfield.iter()) {
                if *has {
                    *count += 1;
                }
            }
        }
        counts
    }

    pub fn add_if_not_seen(
        &self,
        addr: SocketAddr,
        source: super::peer::PeerSource,
    ) -> Option<PeerHandle> {
        use dashmap::mapref::entry::Entry;
        match self.states.entry(addr) {
            Entry::Occupied(_) => None,
            Entry::Vacant(vac) => {
                vac.insert(Peer::new_with_outgoing_address(addr, source));
                atomic_inc(&self.stats.queued);
                atomic_inc(&self.session_stats.queued);

                atomic_inc(&self.stats.seen);
                atomic_inc(&self.session_stats.seen);
                Some(addr)
            }
        }
    }
    pub fn with_peer<R>(&self, addr: PeerHandle, f: impl FnOnce(&Peer) -> R) -> Option<R> {
        self.states.get(&addr).map(|e| f(e.value()))
    }

    pub fn with_peer_mut<R>(
        &self,
        addr: PeerHandle,
        reason: &'static str,
        f: impl FnOnce(&mut Peer) -> R,
    ) -> Option<R> {
        use crate::torrent_state::utils::timeit;
        timeit(reason, || self.states.get_mut(&addr))
            .map(|e| f(TimedExistence::new(e, reason).value_mut()))
    }

    pub fn with_live<R>(&self, addr: PeerHandle, f: impl FnOnce(&LivePeerState) -> R) -> Option<R> {
        self.with_peer(addr, |peer| peer.get_live().map(f))
            .flatten()
    }

    pub fn with_live_mut<R>(
        &self,
        addr: PeerHandle,
        reason: &'static str,
        f: impl FnOnce(&mut LivePeerState) -> R,
    ) -> Option<R> {
        self.with_peer_mut(addr, reason, |peer| peer.get_live_mut().map(f))
            .flatten()
    }

    pub fn drop_peer(&self, handle: PeerHandle) -> Option<Peer> {
        let p = self.states.remove(&handle).map(|r| r.1)?;
        let s = p.get_state();
        self.stats.dec(s);
        self.session_stats.dec(s);

        Some(p)
    }

    pub fn is_peer_not_interested_and_has_full_torrent(
        &self,
        handle: PeerHandle,
        total_pieces: usize,
    ) -> bool {
        self.with_live(handle, |live| {
            !live.peer_interested && live.has_full_torrent(total_pieces)
        })
        .unwrap_or(false)
    }

    pub fn mark_peer_interested(&self, handle: PeerHandle, is_interested: bool) -> Option<bool> {
        self.with_live_mut(handle, "mark_peer_interested", |live| {
            let prev = live.peer_interested;
            live.peer_interested = is_interested;
            prev
        })
    }

    /// BEP 16: announce the next piece to `handle` if it may have one (see
    /// [`super::super_seed::may_offer_next`]). Returns the piece announced.
    pub fn super_seed_offer(&self, handle: PeerHandle, total_pieces: usize) -> Option<u32> {
        use super::super_seed::{SuperSeedOffer, may_offer_next, pick_rarest};
        let mut availability = vec![0u32; total_pieces];
        let mut offered = vec![0u32; total_pieces];
        let mut others = 0usize;
        for entry in self.states.iter() {
            if *entry.key() == handle {
                continue;
            }
            let Some(live) = entry.get_live() else {
                continue;
            };
            others += 1;
            for (count, has) in availability.iter_mut().zip(live.bitfield.iter()) {
                if *has {
                    *count += 1;
                }
            }
            if let Some(o) = live
                .super_seed
                .piece
                .and_then(|p| offered.get_mut(p as usize))
            {
                *o += 1;
            }
        }
        self.with_live_mut(handle, "super_seed_offer", |live| {
            let seen_elsewhere = live
                .super_seed
                .piece
                .and_then(|p| availability.get(p as usize))
                .is_some_and(|a| *a > 0);
            if !may_offer_next(&live.super_seed, seen_elsewhere, others) {
                return None;
            }
            let bf = &live.bitfield;
            let piece = pick_rarest(&availability, &offered, |i| {
                bf.get(i).map(|b| *b).unwrap_or(false)
            })?;
            live.super_seed = SuperSeedOffer {
                piece: Some(piece),
                peer_has_it: false,
            };
            let _ = live.tx.send(WriterRequest::Message(Message::Have(piece)));
            Some(piece)
        })
        .flatten()
    }

    /// BEP 16: `from` reported `piece`. Mark its own offer done, then give the
    /// next piece to every peer whose offered piece that was.
    pub fn super_seed_on_have(&self, from: PeerHandle, piece: u32, total_pieces: usize) {
        self.with_live_mut(from, "super_seed_on_have", |live| {
            if live.super_seed.piece == Some(piece) {
                live.super_seed.peer_has_it = true;
            }
        });
        let waiting: Vec<PeerHandle> = self
            .states
            .iter()
            .filter(|e| {
                e.get_live()
                    .is_some_and(|l| l.super_seed.piece == Some(piece) && l.super_seed.peer_has_it)
            })
            .map(|e| *e.key())
            .collect();
        for handle in waiting {
            self.super_seed_offer(handle, total_pieces);
        }
    }

    /// Whether `piece` is the one offered to `handle` while super-seeding.
    pub fn super_seed_offered(&self, handle: PeerHandle, piece: u32) -> bool {
        self.with_live(handle, |l| l.super_seed.piece == Some(piece))
            .unwrap_or(false)
    }

    pub fn update_bitfield(&self, handle: PeerHandle, bitfield: BF) -> Option<()> {
        self.with_live_mut(handle, "update_bitfield", |live| {
            live.bitfield = bitfield;
        })
    }

    pub fn mark_peer_connecting(&self, h: PeerHandle) -> crate::Result<(PeerRx, PeerTx)> {
        let rx = self
            .with_peer_mut(h, "mark_peer_connecting", |peer| {
                peer.idle_to_connecting(self)
                    .ok_or(Error::BugInvalidPeerState)
            })
            .ok_or(Error::BugPeerNotFound)??;
        Ok(rx)
    }

    pub fn reset_peer_backoff(&self, handle: PeerHandle) {
        self.with_peer_mut(handle, "reset_peer_backoff", |p| {
            p.stats.reset_backoff();
        });
    }

    pub fn mark_peer_not_needed(&self, handle: PeerHandle) -> Option<PeerState> {
        let prev = self.with_peer_mut(handle, "mark_peer_not_needed", |peer| {
            peer.set_not_needed(self)
        })?;
        Some(prev)
    }

    #[cfg(test)]
    fn new_for_test() -> Self {
        Self {
            session_stats: Arc::new(AggregatePeerStatsAtomic::default()),
            live_outgoing_peers: Default::default(),
            stats: Default::default(),
            states: Default::default(),
        }
    }

    pub(crate) fn on_steal(
        &self,
        from_peer: SocketAddr,
        to_peer: SocketAddr,
        stolen_idx: ValidPieceIndex,
    ) {
        self.with_peer(to_peer, |p| {
            atomic_inc(&p.stats.counters.times_i_stole);
        });
        self.with_peer(from_peer, |p| {
            atomic_inc(&p.stats.counters.times_stolen_from_me);
        });
        self.stats.inc_steals();
        self.session_stats.inc_steals();

        self.with_live_mut(from_peer, "send_cancellations", |live| {
            let tx = &live.tx;
            live.inflight_requests.retain(|req| {
                if req.piece_index == stolen_idx {
                    let _ = tx.send(WriterRequest::Message(Message::Cancel(Request {
                        index: stolen_idx.get(),
                        begin: req.offset,
                        length: req.size,
                    })));
                    false
                } else {
                    true
                }
            });
        });
    }

    /// Remove peers that have been in Dead or NotNeeded state for longer than
    /// `retention`. Returns the number of peers pruned.
    pub fn prune_dead_peers(&self, retention: Duration) -> usize {
        let now = std::time::Instant::now();
        let mut pruned = 0usize;
        self.states.retain(|_addr, peer| {
            let dominated = matches!(peer.get_state(), PeerState::Dead | PeerState::NotNeeded);
            if dominated && now.duration_since(peer.last_state_change) > retention {
                // Decrement counters before removing.
                for counter in [&self.session_stats, &self.stats] {
                    counter.dec(peer.get_state());
                }
                pruned += 1;
                false
            } else {
                true
            }
        });
        if pruned > 0 {
            debug!(
                pruned,
                remaining = self.states.len(),
                "pruned dead/not-needed peers"
            );
        }
        pruned
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    fn make_peer_states() -> PeerStates {
        PeerStates {
            session_stats: Arc::new(AggregatePeerStatsAtomic::default()),
            stats: AggregatePeerStatsAtomic::default(),
            states: DashMap::new(),
            live_outgoing_peers: RwLock::new(HashSet::new()),
        }
    }

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::new(Ipv4Addr::new(127, 0, 0, 1).into(), port)
    }

    #[test]
    fn test_piece_availability_counts_peer_bitfields() {
        let ps = make_peer_states();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (port, bits) in [(1u16, 0b1010_0000u8), (2, 0b1100_0000)] {
            let peer = Peer::new_live_for_incoming_connection(
                addr(port),
                Default::default(),
                tx.clone(),
                &ps,
                crate::stream_connect::ConnectionKind::Tcp,
            );
            ps.states.insert(addr(port), peer);
            ps.update_bitfield(
                addr(port),
                BF::from_boxed_slice(vec![bits].into_boxed_slice()),
            );
        }
        // A queued peer without a live connection contributes nothing.
        ps.add_if_not_seen(addr(3), crate::torrent_state::peer::PeerSource::Discovery);
        assert_eq!(ps.piece_availability(4), vec![2, 1, 1, 0]);
        assert_eq!(PeerStates::piece_availability(&ps, 0), Vec::<u32>::new());
    }

    /// BEP 16 swarm: four leechers fetch from a super-seed and swap pieces
    /// among themselves. The seed hands out distinct pieces, waits for each to
    /// spread, and uploads each piece about once rather than once per peer.
    #[test]
    fn test_super_seed_swarm_spreads_distinct_pieces() {
        const PIECES: usize = 8;
        const PEERS: u16 = 4;
        let ps = make_peer_states();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for port in 1..=PEERS {
            let peer = Peer::new_live_for_incoming_connection(
                addr(port),
                Default::default(),
                tx.clone(),
                &ps,
                crate::stream_connect::ConnectionKind::Tcp,
            );
            ps.states.insert(addr(port), peer);
            ps.update_bitfield(
                addr(port),
                BF::from_boxed_slice(vec![0u8].into_boxed_slice()),
            );
        }
        let has = |p: u16, piece: usize| {
            ps.with_live(addr(p), |l| {
                l.bitfield.get(piece).map(|b| *b).unwrap_or(false)
            })
            .unwrap()
        };
        let report_have = |p: u16, piece: usize| {
            ps.with_live_mut(addr(p), "test", |l| l.bitfield.set(piece, true));
            ps.super_seed_on_have(addr(p), u32::try_from(piece).unwrap(), PIECES);
            ps.super_seed_offer(addr(p), PIECES);
        };

        let first: Vec<u32> = (1..=PEERS)
            .map(|p| ps.super_seed_offer(addr(p), PIECES).unwrap())
            .collect();
        let mut distinct = first.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), PEERS as usize, "first offers {first:?}");
        // Each peer was told about exactly one piece with a HAVE.
        let mut haves = 0;
        while let Ok(WriterRequest::Message(Message::Have(_))) = rx.try_recv() {
            haves += 1;
        }
        assert_eq!(haves, PEERS as usize);

        // No new piece until the offered one has been seen elsewhere.
        report_have(1, first[0] as usize);
        assert_eq!(
            ps.with_live(addr(1), |l| l.super_seed.piece).unwrap(),
            Some(first[0])
        );

        let mut seed_uploads = 1;
        for _round in 0..100 {
            // Each peer downloads its offered piece from the seed.
            for p in 1..=PEERS {
                let offer = ps.with_live(addr(p), |l| l.super_seed.piece).unwrap();
                if let Some(piece) = offer
                    && !has(p, piece as usize)
                {
                    seed_uploads += 1;
                    report_have(p, piece as usize);
                }
            }
            // Peers swap one piece each.
            for p in 1..=PEERS {
                let wanted =
                    (0..PIECES).find(|&i| !has(p, i) && (1..=PEERS).any(|q| q != p && has(q, i)));
                if let Some(i) = wanted {
                    report_have(p, i);
                }
            }
            if (1..=PEERS).all(|p| (0..PIECES).all(|i| has(p, i))) {
                break;
            }
        }
        assert!(
            (1..=PEERS).all(|p| (0..PIECES).all(|i| has(p, i))),
            "every peer completes"
        );
        // A plain seed could upload PIECES * PEERS = 32 pieces.
        assert!(
            seed_uploads <= PIECES + PEERS as usize,
            "seed uploaded {seed_uploads} pieces"
        );
    }

    #[test]
    fn test_dead_peer_pruning_removes_stale_dead_peers() {
        let ps = make_peer_states();

        // Add 5 peers, mark them Dead
        for port in 1..=5 {
            let a = addr(port);
            ps.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);
            ps.with_peer_mut(a, "set_dead", |peer| {
                peer.set_state(PeerState::Dead, &ps);
            });
        }
        assert_eq!(ps.states.len(), 5);

        // With a retention of 0, all dead peers should be pruned immediately
        let pruned = ps.prune_dead_peers(Duration::ZERO);
        assert_eq!(pruned, 5);
        assert_eq!(ps.states.len(), 0);
    }

    #[test]
    fn test_dead_peer_pruning_removes_stale_not_needed_peers() {
        let ps = make_peer_states();

        for port in 1..=3 {
            let a = addr(port);
            ps.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);
            ps.with_peer_mut(a, "set_not_needed", |peer| {
                peer.set_not_needed(&ps);
            });
        }
        assert_eq!(ps.states.len(), 3);

        let pruned = ps.prune_dead_peers(Duration::ZERO);
        assert_eq!(pruned, 3);
        assert_eq!(ps.states.len(), 0);
    }

    #[test]
    fn test_dead_peer_pruning_preserves_recent_peers() {
        let ps = make_peer_states();

        // Add peers and mark dead
        for port in 1..=5 {
            let a = addr(port);
            ps.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);
            ps.with_peer_mut(a, "set_dead", |peer| {
                peer.set_state(PeerState::Dead, &ps);
            });
        }

        // With 1 hour retention, nothing should be pruned (peers just became dead)
        let pruned = ps.prune_dead_peers(Duration::from_hours(1));
        assert_eq!(pruned, 0);
        assert_eq!(ps.states.len(), 5);
    }

    #[test]
    fn test_dead_peer_pruning_preserves_queued_and_connecting() {
        let ps = make_peer_states();

        // Queued peer (default state from add_if_not_seen)
        let queued_addr = addr(1);
        ps.add_if_not_seen(
            queued_addr,
            crate::torrent_state::peer::PeerSource::Discovery,
        );

        // Dead peer
        let dead_addr = addr(2);
        ps.add_if_not_seen(dead_addr, crate::torrent_state::peer::PeerSource::Discovery);
        ps.with_peer_mut(dead_addr, "set_dead", |peer| {
            peer.set_state(PeerState::Dead, &ps);
        });

        assert_eq!(ps.states.len(), 2);

        // Zero retention should only prune the dead peer, not the queued one
        let pruned = ps.prune_dead_peers(Duration::ZERO);
        assert_eq!(pruned, 1);
        assert_eq!(ps.states.len(), 1);
        assert!(ps.states.contains_key(&queued_addr));
        assert!(!ps.states.contains_key(&dead_addr));
    }

    #[test]
    fn test_dead_peer_pruning_counters_are_decremented() {
        let ps = make_peer_states();

        // Add 3 peers, mark them dead
        for port in 1..=3 {
            let a = addr(port);
            ps.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);
            ps.with_peer_mut(a, "set_dead", |peer| {
                peer.set_state(PeerState::Dead, &ps);
            });
        }

        let stats_before = ps.stats.snapshot();
        assert_eq!(stats_before.dead, 3);

        ps.prune_dead_peers(Duration::ZERO);

        let stats_after = ps.stats.snapshot();
        assert_eq!(stats_after.dead, 0);
    }

    #[test]
    fn test_semaphore_permit_returned_on_drop() {
        // Verify that OwnedSemaphorePermit releases on drop (RAII behavior).
        // This confirms our _permit_guard pattern works correctly.
        let sem = Arc::new(tokio::sync::Semaphore::new(2));

        // Acquire 2 permits
        let p1 = sem.clone().try_acquire_owned().unwrap();
        let p2 = sem.clone().try_acquire_owned().unwrap();
        assert!(sem.clone().try_acquire_owned().is_err());

        // Drop one - should free a slot
        drop(p1);
        assert!(sem.clone().try_acquire_owned().is_ok());

        // Rename to _guard (simulating our pattern) and let it drop naturally
        let _guard = p2;
        // p2 is moved into _guard, will be dropped at end of scope

        drop(_guard);
        assert_eq!(sem.available_permits(), 2);
    }

    /// Test that aggregate stats correctly track peer state transitions.
    #[test]
    fn test_peer_stats_tracking() {
        let peers = PeerStates::new_for_test();

        // Add 3 peers (all start in Queued state).
        for port in 1..=3 {
            peers.add_if_not_seen(
                addr(port),
                crate::torrent_state::peer::PeerSource::Discovery,
            );
        }
        let stats = peers.stats();
        assert_eq!(stats.queued, 3);
        assert_eq!(stats.live, 0);
        assert_eq!(stats.dead, 0);
    }

    /// Test that peers in Dead state can be transitioned to Queued.
    #[test]
    fn test_dead_peer_requeue() {
        let peers = PeerStates::new_for_test();
        let a = addr(1);
        peers.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);

        // Transition to Dead.
        peers.with_peer_mut(a, "set_dead", |p| {
            p.set_state(PeerState::Dead, &peers);
        });

        let stats = peers.stats();
        assert_eq!(stats.dead, 1);
        assert_eq!(stats.queued, 0);

        // Re-queue the dead peer (simulating what requeue_dead_peers does).
        peers.with_peer_mut(a, "requeue", |p| {
            if matches!(p.get_state(), PeerState::Dead) {
                p.stats.reset_backoff();
                p.set_state(PeerState::Queued, &peers);
            }
        });

        let stats = peers.stats();
        assert_eq!(stats.dead, 0);
        assert_eq!(stats.queued, 1);
    }

    /// Test that peers in Dead state are retained in the states table
    /// and can be recovered via backoff reset (simulating what happens
    /// when backoff exhaustion triggers our "frozen peer" reset logic).
    #[test]
    fn test_peers_not_permanently_dropped() {
        let peers = PeerStates::new_for_test();
        let a = addr(1);
        peers.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);

        // Transition to Dead (as on_peer_died would do).
        peers.with_peer_mut(a, "set_dead", |p| {
            p.set_state(PeerState::Dead, &peers);
        });

        // The peer should exist in the states table in Dead state.
        assert!(
            peers.states.contains_key(&a),
            "peer should still exist in Dead state"
        );

        let stats = peers.stats();
        assert_eq!(stats.dead, 1);

        // Simulate what our code does on backoff exhaustion: reset backoff
        // and schedule a long retry rather than dropping.
        peers.with_peer_mut(a, "reset_after_exhaust", |p| {
            p.stats.reset_backoff();
            assert!(
                p.stats.backoff.next().is_some(),
                "backoff should produce delays after reset"
            );
        });

        // Peer should still be in the table.
        assert!(
            peers.states.contains_key(&a),
            "peer should still exist after backoff reset"
        );
    }

    /// Test that after setting peers to Dead and calling reset_backoff,
    /// they can be re-queued (simulating the rediscovery trigger behavior).
    #[test]
    fn test_backoff_reset_on_rediscovery() {
        let peers = PeerStates::new_for_test();

        // Add several peers and set them all to Dead with advanced backoffs.
        for port in 1..=5 {
            let a = addr(port);
            peers.add_if_not_seen(a, crate::torrent_state::peer::PeerSource::Discovery);
            peers.with_peer_mut(a, "set_dead", |p| {
                p.set_state(PeerState::Dead, &peers);
                // Advance backoff significantly.
                for _ in 0..20 {
                    p.stats.backoff.next();
                }
            });
        }

        let stats = peers.stats();
        assert_eq!(stats.dead, 5);
        assert_eq!(stats.queued, 0);

        // Simulate rediscovery: reset backoffs and re-queue all dead peers.
        let mut requeued = 0u32;
        for mut entry in peers.states.iter_mut() {
            let peer = entry.value_mut();
            if matches!(peer.get_state(), PeerState::Dead) {
                peer.stats.reset_backoff();
                peer.set_state(PeerState::Queued, &peers);
                requeued += 1;
            }
        }

        assert_eq!(requeued, 5);
        let stats = peers.stats();
        assert_eq!(stats.dead, 0);
        assert_eq!(stats.queued, 5);

        // Verify all peers have functional backoffs.
        for mut entry in peers.states.iter_mut() {
            let peer = entry.value_mut();
            assert!(
                peer.stats.backoff.next().is_some(),
                "peer should have functional backoff after reset"
            );
        }
    }

    /// Test that the active peer count (live + connecting) is correctly computed.
    #[test]
    fn test_active_peer_count() {
        let peers = PeerStates::new_for_test();

        // Initially: no peers.
        let stats = peers.stats();
        assert_eq!(stats.live + stats.connecting, 0);

        // Add 3 peers (Queued state).
        for port in 1..=3 {
            peers.add_if_not_seen(
                addr(port),
                crate::torrent_state::peer::PeerSource::Discovery,
            );
        }

        // All in Queued, none are "active".
        let stats = peers.stats();
        assert_eq!(stats.live + stats.connecting, 0);
        assert_eq!(stats.queued, 3);

        // Transition peer 1 to Connecting.
        let a1 = addr(1);
        peers.mark_peer_connecting(a1).unwrap();
        let stats = peers.stats();
        assert_eq!(stats.connecting, 1);
        assert_eq!(stats.live + stats.connecting, 1);
    }
}
