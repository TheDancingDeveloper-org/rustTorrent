use std::{collections::HashMap, sync::atomic::Ordering};

use serde::{Deserialize, Serialize};

use crate::{
    stream_connect::ConnectionKind,
    torrent_state::live::peer::{Peer, PeerSource, PeerState},
};

#[derive(Serialize, Deserialize)]
pub struct PeerCounters {
    pub incoming_connections: u32,
    pub fetched_bytes: u64,
    pub uploaded_bytes: u64,
    pub total_time_connecting_ms: u64,
    pub connection_attempts: u32,
    pub connections: u32,
    pub errors: u32,
    pub fetched_chunks: u32,
    pub downloaded_and_checked_pieces: u32,
    pub total_piece_download_ms: u64,
    pub times_stolen_from_me: u32,
    pub times_i_stole: u32,
}

#[derive(Serialize)]
pub struct PeerStats {
    pub counters: PeerCounters,
    pub state: &'static str,
    pub conn_kind: Option<ConnectionKind>,
    /// Client name: the BEP 10 `v` field, else decoded from the peer id.
    pub client: String,
    /// Printable client prefix of the peer id (e.g. `-qB4630-`).
    pub peer_id_client: String,
    /// Share of the torrent the peer has, 0.0..=1.0, from its bitfield.
    pub progress: f64,
    /// Bytes/s we receive from this peer.
    pub download_speed: u64,
    /// Bytes/s we send to this peer.
    pub upload_speed: u64,
    /// Where the peer came from.
    pub source: PeerSource,
    pub flags: PeerFlags,
}

/// Connection flags of a live peer.
#[derive(Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerFlags {
    pub incoming: bool,
    pub utp: bool,
    /// We are interested in the peer and it is not choking us.
    pub i_am_interested: bool,
    pub i_am_choked: bool,
    /// The peer is interested in our pieces.
    pub peer_interested: bool,
}

impl PeerStats {
    /// WebUI API v2 style flag letters and their descriptions.
    pub fn flag_letters(&self) -> (String, String) {
        let f = &self.flags;
        let mut letters = Vec::new();
        let mut desc = Vec::new();
        let mut push = |l: &'static str, d: &'static str| {
            letters.push(l);
            desc.push(format!("{l} = {d}"));
        };
        if f.i_am_interested {
            if f.i_am_choked {
                push("d", "Interested (local) and choked (peer)");
            } else {
                push("D", "Interested (local) and unchoked (peer)");
            }
        }
        if f.peer_interested {
            push("U", "Interested (peer)");
        }
        if f.incoming {
            push("I", "Incoming connection");
        }
        if f.utp {
            push("P", "μTP");
        }
        match self.source {
            PeerSource::Pex => push("X", "Peer from PEX"),
            PeerSource::Holepunch => push("H", "Peer from holepunch"),
            _ => {}
        }
        (letters.join(" "), desc.join("\n"))
    }
}

impl From<&super::atomic::PeerCountersAtomic> for PeerCounters {
    fn from(counters: &super::atomic::PeerCountersAtomic) -> Self {
        Self {
            incoming_connections: counters.incoming_connections.load(Ordering::Relaxed),
            fetched_bytes: counters.fetched_bytes.load(Ordering::Relaxed),
            uploaded_bytes: counters.uploaded_bytes.load(Ordering::Relaxed),
            total_time_connecting_ms: counters.total_time_connecting_ms.load(Ordering::Relaxed),
            connection_attempts: counters
                .outgoing_connection_attempts
                .load(Ordering::Relaxed),
            connections: counters.outgoing_connections.load(Ordering::Relaxed),
            errors: counters.errors.load(Ordering::Relaxed),
            fetched_chunks: counters.fetched_chunks.load(Ordering::Relaxed),
            downloaded_and_checked_pieces: counters
                .downloaded_and_checked_pieces
                .load(Ordering::Relaxed),
            total_piece_download_ms: counters.total_piece_download_ms.load(Ordering::Relaxed),
            times_i_stole: counters.times_i_stole.load(Ordering::Relaxed),
            times_stolen_from_me: counters.times_stolen_from_me.load(Ordering::Relaxed),
        }
    }
}

impl PeerStats {
    pub(crate) fn from_peer(peer: &Peer, total_pieces: u32) -> Self {
        let state = peer.get_state();
        let c = &peer.stats.counters;
        let live = match state {
            PeerState::Live(l) => Some(l),
            _ => None,
        };
        let (download_speed, upload_speed) = if live.is_some() { c.speeds() } else { (0, 0) };
        let progress = live
            .and_then(|l| {
                let total = total_pieces as usize;
                let have = l.bitfield.get(0..total)?.count_ones();
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "piece counts are far below 2^52"
                )]
                Some(if total == 0 {
                    0.0
                } else {
                    have as f64 / total as f64
                })
            })
            .unwrap_or(0.0);
        Self {
            counters: c.as_ref().into(),
            state: state.name(),
            conn_kind: live.map(|l| l.connection_kind),
            client: live
                .map(|l| {
                    crate::peer_client::client_name(l.client_version.as_deref(), Some(&l.peer_id.0))
                })
                .unwrap_or_default(),
            peer_id_client: live
                .map(|l| crate::peer_client::peer_id_prefix(&l.peer_id.0))
                .unwrap_or_default(),
            progress,
            download_speed,
            upload_speed,
            source: peer.source,
            flags: live
                .map(|l| PeerFlags {
                    incoming: l.incoming,
                    utp: matches!(l.connection_kind, ConnectionKind::Utp),
                    i_am_interested: c.i_am_interested.load(Ordering::Relaxed),
                    i_am_choked: c.i_am_choked.load(Ordering::Relaxed),
                    peer_interested: l.peer_interested,
                })
                .unwrap_or_default(),
        }
    }
}

#[derive(Serialize)]
pub struct PeerStatsSnapshot {
    pub peers: HashMap<String, PeerStats>,
}

#[derive(Clone, Copy, Default, Deserialize)]
pub enum PeerStatsFilterState {
    #[serde(rename = "all")]
    All,
    #[default]
    #[serde(rename = "live")]
    Live,
}

impl PeerStatsFilterState {
    pub(crate) fn matches(&self, s: &PeerState) -> bool {
        matches!((self, s), (Self::All, _) | (Self::Live, PeerState::Live(_)))
    }
}

#[derive(Default, Deserialize)]
pub struct PeerStatsFilter {
    #[serde(default)]
    pub state: PeerStatsFilterState,
}
