use serde::Serialize;

use crate::{
    mse_stream::MseCountersSnapshot,
    session::scheduler::DiskSpace,
    session_stats::SessionCountersSnapshot,
    stream_connect::ConnectStatsSnapshot,
    torrent_state::{peers::stats::AggregatePeerStats, stats::Speed},
};

use super::SessionStats;

#[derive(Debug, Serialize)]
pub struct SessionStatsSnapshot {
    pub counters: SessionCountersSnapshot,
    pub download_speed: Speed,
    pub upload_speed: Speed,
    pub peers: AggregatePeerStats,
    pub uptime_seconds: u64,
    pub connections: ConnectStatsSnapshot,
    /// Protocol encryption (MSE/PE) handshake counters.
    pub mse: MseCountersSnapshot,
    /// True while the network kill switch holds peer, tracker and DHT traffic
    /// back because the bound interface is down (WI-5566).
    pub kill_switch_engaged: bool,
    /// Disk space on the volume holding the default download folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_space: Option<DiskSpace>,
}

impl From<(&SessionStats, ConnectStatsSnapshot, MseCountersSnapshot)> for SessionStatsSnapshot {
    fn from((s, c, mse): (&SessionStats, ConnectStatsSnapshot, MseCountersSnapshot)) -> Self {
        Self {
            download_speed: s.down_speed_estimator.mbps().into(),
            upload_speed: s.up_speed_estimator.mbps().into(),
            counters: s.counters.snapshot(),
            peers: s.peers.snapshot(),
            uptime_seconds: s.startup_time.elapsed().as_secs(),
            connections: c,
            mse,
            kill_switch_engaged: false,
            disk_space: None,
        }
    }
}

impl SessionStatsSnapshot {
    pub fn as_prometheus(&self, mut out: &mut String) {
        use core::fmt::Write;

        out.push('\n');

        macro_rules! m {
            ($type:ident, $name:ident, $value:expr) => {{
                writeln!(
                    &mut out,
                    concat!("# TYPE ", stringify!($name), " ", stringify!($type))
                )
                .unwrap();
                writeln!(&mut out, concat!(stringify!($name), " {}"), $value).unwrap();
            }};
        }

        m!(counter, rtbit_fetched_bytes, self.counters.fetched_bytes);
        m!(counter, rtbit_uploaded_bytes, self.counters.uploaded_bytes);
        m!(
            counter,
            rtbit_blocked_incoming,
            self.counters.blocked_incoming
        );
        m!(
            counter,
            rtbit_blocked_outgoing,
            self.counters.blocked_outgoing
        );
        m!(
            gauge,
            rtbit_download_speed_bytes,
            self.download_speed.as_bytes()
        );
        m!(
            gauge,
            rtbit_upload_speed_bytes,
            self.upload_speed.as_bytes()
        );
        m!(gauge, rtbit_uptime_seconds, self.uptime_seconds);
        m!(gauge, rtbit_peers_connecting, self.peers.connecting);
        writeln!(&mut out, "# TYPE rtbit_peers_live gauge").unwrap();
        writeln!(
            &mut out,
            "rtbit_peers_live{{kind=\"tcp\"}} {}",
            self.peers.live_tcp
        )
        .unwrap();
        writeln!(
            &mut out,
            "rtbit_peers_live{{kind=\"utp\"}} {}",
            self.peers.live_utp
        )
        .unwrap();
        writeln!(
            &mut out,
            "rtbit_peers_live{{kind=\"socks\"}} {}",
            self.peers.live_socks
        )
        .unwrap();
        m!(gauge, rtbit_peers_dead, self.peers.dead);
        m!(gauge, rtbit_peers_not_needed, self.peers.not_needed);
        m!(gauge, rtbit_peers_queued, self.peers.queued);
        m!(gauge, rtbit_peers_seen, self.peers.seen);
        m!(gauge, rtbit_peers_steals, self.peers.steals);
        m!(counter, rtbit_mse_out_ok, self.mse.mse_out_ok);
        m!(counter, rtbit_mse_out_fallback, self.mse.mse_out_fallback);
        m!(counter, rtbit_mse_in_ok, self.mse.mse_in_ok);
        m!(
            counter,
            rtbit_mse_in_rejected_plain,
            self.mse.mse_in_rejected_plain
        );
        m!(counter, rtbit_mse_fail, self.mse.mse_fail);
    }
}
