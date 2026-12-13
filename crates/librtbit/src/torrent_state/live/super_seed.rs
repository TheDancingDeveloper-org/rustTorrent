//! BEP 16 super-seeding.
//!
//! A super-seed hides its bitfield and offers each peer one piece at a time
//! with a `HAVE`, the rarest it can find. The peer gets its next piece only
//! once the piece it was given has been seen at another peer, so the seed's
//! upload goes into pieces the swarm then spreads among itself.
//!
//! Per-peer state lives in [`SuperSeedOffer`] on the live peer. The choice of
//! piece is a pure function, [`pick_rarest`], so it can be tested on its own.

/// What a super-seed has offered one peer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SuperSeedOffer {
    /// The piece announced to this peer with `HAVE`, if any.
    pub piece: Option<u32>,
    /// The peer has reported the offered piece with its own `HAVE`.
    pub peer_has_it: bool,
}

/// Pick the piece to offer a peer: the one fewest peers have, then the one
/// fewest other peers have been offered, then the lowest index. Pieces the
/// peer already has are skipped. `None` when the peer has every piece.
pub(crate) fn pick_rarest(
    availability: &[u32],
    offered: &[u32],
    peer_has: impl Fn(usize) -> bool,
) -> Option<u32> {
    availability
        .iter()
        .enumerate()
        .filter(|(i, _)| !peer_has(*i))
        .min_by_key(|(i, a)| (**a, offered.get(*i).copied().unwrap_or(0), *i))
        .and_then(|(i, _)| u32::try_from(i).ok())
}

/// Whether a peer may be given its next piece: it has the one it was offered,
/// and that piece has been seen at another peer (or there is no other peer to
/// see it at, so waiting would stall it for good).
pub(crate) fn may_offer_next(
    offer: &SuperSeedOffer,
    seen_elsewhere: bool,
    other_peers: usize,
) -> bool {
    match offer.piece {
        None => true,
        Some(_) => offer.peer_has_it && (seen_elsewhere || other_peers == 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_rarest_piece_the_peer_lacks() {
        let availability = [3, 1, 0, 0];
        let offered = [0, 0, 1, 0];
        // Piece 3 is as rare as piece 2 but offered to no one yet.
        assert_eq!(pick_rarest(&availability, &offered, |_| false), Some(3));
        // A peer that has piece 3 gets piece 2.
        assert_eq!(pick_rarest(&availability, &offered, |i| i == 3), Some(2));
        // A peer with everything gets nothing.
        assert_eq!(pick_rarest(&availability, &offered, |_| true), None);
    }

    #[test]
    fn next_piece_waits_until_seen_elsewhere() {
        let fresh = SuperSeedOffer::default();
        assert!(may_offer_next(&fresh, false, 3));

        let pending = SuperSeedOffer {
            piece: Some(1),
            peer_has_it: false,
        };
        assert!(!may_offer_next(&pending, true, 3));

        let done = SuperSeedOffer {
            piece: Some(1),
            peer_has_it: true,
        };
        assert!(!may_offer_next(&done, false, 3));
        assert!(may_offer_next(&done, true, 3));
        // Alone in the swarm: nobody else can see it, so don't stall.
        assert!(may_offer_next(&done, false, 0));
    }
}
