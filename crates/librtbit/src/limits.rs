use arc_swap::ArcSwapOption;
use governor::DefaultDirectRateLimiter as RateLimiter;
use governor::Quota;
use serde::Deserialize;
use serde::Serialize;
use std::num::NonZeroU32;
use std::sync::Arc;

#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct LimitsConfig {
    #[cfg_attr(feature = "swagger", schema(value_type = Option<u32>))]
    pub upload_bps: Option<NonZeroU32>,
    #[cfg_attr(feature = "swagger", schema(value_type = Option<u32>))]
    pub download_bps: Option<NonZeroU32>,
    pub peer_limit: Option<usize>,
    pub concurrent_init_limit: Option<usize>,
}

struct Limit {
    limiter: ArcSwapOption<RateLimiter>,
    current_bps: std::sync::atomic::AtomicU32,
}

impl Limit {
    fn new_inner(bps: Option<NonZeroU32>) -> Option<Arc<RateLimiter>> {
        let bps = bps?;
        Some(Arc::new(RateLimiter::direct(Quota::per_second(bps))))
    }

    fn new(bps: Option<NonZeroU32>) -> Self {
        use std::sync::atomic::AtomicU32;
        Self {
            limiter: ArcSwapOption::new(Self::new_inner(bps)),
            current_bps: AtomicU32::new(bps.map(|v| v.get()).unwrap_or(0)),
        }
    }

    async fn acquire(&self, size: NonZeroU32) -> crate::Result<()> {
        let lim = self.limiter.load().clone();
        if let Some(rl) = lim.as_ref() {
            rl.until_n_ready(size).await?;
        }
        Ok(())
    }

    fn set(&self, limit: Option<NonZeroU32>) {
        use std::sync::atomic::Ordering;
        let new = Self::new_inner(limit);
        self.limiter.swap(new);
        self.current_bps
            .store(limit.map(|v| v.get()).unwrap_or(0), Ordering::Relaxed);
    }

    fn get(&self) -> Option<NonZeroU32> {
        use std::sync::atomic::Ordering;
        NonZeroU32::new(self.current_bps.load(Ordering::Relaxed))
    }
}

pub struct Limits {
    down: Limit,
    up: Limit,
}

impl Limits {
    pub fn new(config: LimitsConfig) -> Self {
        Self {
            down: Limit::new(config.download_bps),
            up: Limit::new(config.upload_bps),
        }
    }

    pub async fn prepare_for_upload(&self, len: NonZeroU32) -> crate::Result<()> {
        self.up.acquire(len).await
    }

    pub async fn prepare_for_download(&self, len: NonZeroU32) -> crate::Result<()> {
        self.down.acquire(len).await
    }

    pub fn set_upload_bps(&self, bps: Option<NonZeroU32>) {
        self.up.set(bps);
    }

    pub fn set_download_bps(&self, bps: Option<NonZeroU32>) {
        self.down.set(bps);
    }

    pub fn get_upload_bps(&self) -> Option<NonZeroU32> {
        self.up.get()
    }

    pub fn get_download_bps(&self) -> Option<NonZeroU32> {
        self.down.get()
    }

    pub fn get_config(&self) -> LimitsConfig {
        LimitsConfig {
            upload_bps: self.get_upload_bps(),
            download_bps: self.get_download_bps(),
            peer_limit: None,
            concurrent_init_limit: None,
        }
    }
}

/// How TCP and uTP peers share the session rate limits.
///
/// `prefer_tcp` applies the session limits to every peer alike (the default).
/// `peer_proportional` additionally holds TCP peers to their share of each
/// session limit (live TCP peers / all live TCP and uTP peers) whenever uTP
/// peers are connected, so TCP traffic does not starve uTP's LEDBAT
/// congestion control.
#[derive(Default, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub enum MixedModeAlgorithm {
    #[default]
    PreferTcp,
    PeerProportional,
}

impl MixedModeAlgorithm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreferTcp => "prefer_tcp",
            Self::PeerProportional => "peer_proportional",
        }
    }

    /// The WebUI API v2 `utp_tcp_mixed_mode` number (0 or 1).
    pub fn as_compat_number(self) -> u8 {
        match self {
            Self::PreferTcp => 0,
            Self::PeerProportional => 1,
        }
    }

    pub fn from_compat_number(n: i64) -> Option<Self> {
        match n {
            0 => Some(Self::PreferTcp),
            1 => Some(Self::PeerProportional),
            _ => None,
        }
    }
}

impl std::fmt::Display for MixedModeAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MixedModeAlgorithm {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "prefer_tcp" | "0" => Ok(Self::PreferTcp),
            "peer_proportional" | "1" => Ok(Self::PeerProportional),
            _ => Err("mixed_mode must be one of: prefer_tcp, peer_proportional"),
        }
    }
}

/// The TCP share of a session limit in `peer_proportional` mode, or `None`
/// when TCP peers are not throttled beyond the session limit.
pub(crate) fn tcp_share(
    mode: MixedModeAlgorithm,
    limit: Option<NonZeroU32>,
    live_tcp: u32,
    live_utp: u32,
) -> Option<NonZeroU32> {
    let limit = limit?;
    if mode != MixedModeAlgorithm::PeerProportional || live_utp == 0 || live_tcp == 0 {
        return None;
    }
    let total = u64::from(live_tcp) + u64::from(live_utp);
    let share = u64::from(limit.get()) * u64::from(live_tcp) / total;
    // Never zero: a share that rounds down still lets TCP move.
    NonZeroU32::new(u32::try_from(share).unwrap_or(u32::MAX)).or(NonZeroU32::new(1))
}

/// Extra limiters for TCP peers in mixed mode. Each limiter is rebuilt only
/// when the share moves by more than an eighth, so the token bucket is not
/// reset on every chunk.
pub(crate) struct MixedModeLimits {
    mode: std::sync::atomic::AtomicU8,
    tcp: Limits,
}

impl Default for MixedModeLimits {
    fn default() -> Self {
        Self::new(MixedModeAlgorithm::default())
    }
}

impl MixedModeLimits {
    pub(crate) fn new(mode: MixedModeAlgorithm) -> Self {
        Self {
            mode: std::sync::atomic::AtomicU8::new(mode.as_compat_number()),
            tcp: Limits::new(LimitsConfig::default()),
        }
    }

    pub(crate) fn mode(&self) -> MixedModeAlgorithm {
        match self.mode.load(std::sync::atomic::Ordering::Relaxed) {
            1 => MixedModeAlgorithm::PeerProportional,
            _ => MixedModeAlgorithm::PreferTcp,
        }
    }

    pub(crate) fn set_mode(&self, mode: MixedModeAlgorithm) {
        self.mode.store(
            mode.as_compat_number(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    fn retune(lim: &Limit, want: Option<NonZeroU32>) {
        let have = lim.get();
        let close = match (have, want) {
            (None, None) => true,
            (Some(h), Some(w)) => h.get().abs_diff(w.get()) <= w.get() / 8,
            _ => false,
        };
        if !close {
            lim.set(want);
        }
    }

    /// Wait for a TCP peer's upload of `len` bytes, given the session upload
    /// limit and the live peer counts.
    pub(crate) async fn prepare_tcp_upload(
        &self,
        session_limit: Option<NonZeroU32>,
        live_tcp: u32,
        live_utp: u32,
        len: NonZeroU32,
    ) -> crate::Result<()> {
        let want = tcp_share(self.mode(), session_limit, live_tcp, live_utp);
        Self::retune(&self.tcp.up, want);
        if want.is_some() {
            self.tcp.up.acquire(len).await?;
        }
        Ok(())
    }

    /// The download counterpart of [`Self::prepare_tcp_upload`].
    pub(crate) async fn prepare_tcp_download(
        &self,
        session_limit: Option<NonZeroU32>,
        live_tcp: u32,
        live_utp: u32,
        len: NonZeroU32,
    ) -> crate::Result<()> {
        let want = tcp_share(self.mode(), session_limit, live_tcp, live_utp);
        Self::retune(&self.tcp.down, want);
        if want.is_some() {
            self.tcp.down.acquire(len).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod mixed_mode_tests {
    use super::*;

    fn nz(v: u32) -> Option<NonZeroU32> {
        NonZeroU32::new(v)
    }

    #[test]
    fn prefer_tcp_never_throttles() {
        assert_eq!(
            tcp_share(MixedModeAlgorithm::PreferTcp, nz(1000), 3, 1),
            None
        );
    }

    #[test]
    fn proportional_needs_both_kinds_and_a_limit() {
        let p = MixedModeAlgorithm::PeerProportional;
        assert_eq!(tcp_share(p, None, 3, 1), None);
        assert_eq!(tcp_share(p, nz(1000), 3, 0), None);
        assert_eq!(tcp_share(p, nz(1000), 0, 3), None);
        assert_eq!(tcp_share(p, nz(1000), 3, 1), nz(750));
        assert_eq!(tcp_share(p, nz(1), 1, 9), nz(1));
    }

    #[test]
    fn names_round_trip() {
        for m in [
            MixedModeAlgorithm::PreferTcp,
            MixedModeAlgorithm::PeerProportional,
        ] {
            assert_eq!(m.as_str().parse::<MixedModeAlgorithm>(), Ok(m));
            assert_eq!(
                MixedModeAlgorithm::from_compat_number(m.as_compat_number().into()),
                Some(m)
            );
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(json, format!("\"{}\"", m.as_str()));
        }
        assert!("quic".parse::<MixedModeAlgorithm>().is_err());
    }
}
