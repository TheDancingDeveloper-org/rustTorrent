pub mod json;
pub mod missing_report;
#[cfg(feature = "postgres")]
pub mod postgres;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
};

use anyhow::Context;
use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use librtbit_core::Id20;
use librtbit_core::magnet::Magnet;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    AddTorrent, AddTorrentOptions,
    bitv_factory::BitVFactory,
    category::TorrentCategory,
    session::OnCompleteHook,
    session::PolicyFlags,
    session::ShareLimits,
    session::TorrentId,
    torrent_state::{ManagedTorrentHandle, ManagedTorrentShared},
};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SessionSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_folder: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_folder: Option<PathBuf>,
    /// Queue limits. Absent means unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_downloads: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_seeds: Option<usize>,
    /// Free-space threshold of the low-disk guard, in bytes. `0` means the
    /// guard is off; absent means the built-in default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_free_disk_space: Option<u64>,
    /// Write new torrents' incomplete files under `.part` names. Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_files: Option<bool>,
    /// Global seed limits applied to torrents that have none of their own.
    /// Absent means no global limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_limits: Option<crate::session::ShareLimits>,
    /// Outgoing proxy URL, including credentials. Absent means a direct connection.
    /// The file that holds this is owner-only. Reads that leave the process mask
    /// the password; this field itself is the value that has to survive a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    /// Peer listener and discovery settings saved from the web UI. They are
    /// applied at the next start and override the command-line values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkSettings>,
    /// Advanced-tab knobs saved from the web UI or the native client. The live
    /// ones apply at start and the restart ones are read only at start. Absent
    /// means every knob is at its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advanced: Option<AdvancedSettings>,
    /// On-complete hook: auto-extract, command and webhook. Absent means disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_complete: Option<OnCompleteHook>,
    /// Session-wide incomplete-download folder ("keep incomplete torrents
    /// in"). Absent means torrents download straight to their save path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_folder: Option<PathBuf>,
    /// Automatic torrent management default for new torrents. Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_tmm_default: Option<bool>,
    /// Manually banned peer IPs (WebUI `transfer/banPeers`, desktop ban action).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub banned_peers: Vec<std::net::IpAddr>,
    /// Excluded file names, auto trackers, add-to-top and watch folders.
    /// Absent means none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<crate::session::DownloadsSettings>,
    /// Interface and address the peer, tracker and DHT sockets bind to, as
    /// last set at runtime. Overrides `--bind-device` at the next start.
    /// Absent means the startup flags apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<BindSettings>,
    /// Let's Encrypt short-lived IP address certificate (ACME `shortlived`
    /// profile) configuration. Absent means disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acme_ip_cert: Option<AcmeIpCertSettings>,
}

/// Default Let's Encrypt ACME directory URL.
pub const DEFAULT_ACME_DIRECTORY_URL: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Required ACME profile for Let's Encrypt IP address certificates (~6 days / 160 hours).
pub const ACME_SHORTLIVED_PROFILE: &str = "shortlived";
/// Default ACME challenge type for IP address certificates.
pub const DEFAULT_ACME_IP_CHALLENGE: &str = "http-01";

fn default_acme_profile() -> String {
    ACME_SHORTLIVED_PROFILE.to_owned()
}

fn default_acme_challenge() -> String {
    DEFAULT_ACME_IP_CHALLENGE.to_owned()
}

/// Settings for Let's Encrypt IP address certificates using the `shortlived`
/// ACME profile (https://letsencrypt.org/2025/07/01/issuing-our-first-ip-address-certificate).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AcmeIpCertSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Public IPv4 or IPv6 address to include as the IP SAN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    /// Optional ACME account contact email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// ACME directory URL. Defaults to Let's Encrypt production when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_url: Option<String>,
    /// ACME profile name (`draft-ietf-acme-profiles`). Must be `"shortlived"`
    /// for Let's Encrypt IP address certificates.
    #[serde(default = "default_acme_profile")]
    pub profile: String,
    /// Validation challenge type. Only `"http-01"` or `"tls-alpn-01"` are
    /// allowed for IP identifiers (`dns-01` is not permitted).
    #[serde(default = "default_acme_challenge")]
    pub challenge_type: String,
}

impl Default for AcmeIpCertSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            ip_address: None,
            email: None,
            directory_url: None,
            profile: default_acme_profile(),
            challenge_type: default_acme_challenge(),
        }
    }
}

impl AcmeIpCertSettings {
    /// Validate the configuration against Let's Encrypt IP address certificate requirements.
    pub fn validate(&self) -> Result<(), String> {
        let challenge = self.challenge_type.trim();
        if challenge != "http-01" && challenge != "tls-alpn-01" {
            return Err(format!(
                "challenge_type must be \"http-01\" or \"tls-alpn-01\" for IP address certificates (got \"{challenge}\")"
            ));
        }
        let profile = self.profile.trim();
        if profile != ACME_SHORTLIVED_PROFILE {
            return Err(format!(
                "profile must be \"{ACME_SHORTLIVED_PROFILE}\" for Let's Encrypt IP address certificates (got \"{profile}\")"
            ));
        }
        if let Some(dir) = self.directory_url.as_deref() {
            let dir = dir.trim();
            if !dir.is_empty() && !dir.starts_with("https://") && !dir.starts_with("http://") {
                return Err("directory_url must use https:// or http://".to_owned());
            }
        }
        if self.enabled {
            let ip = self
                .ip_address
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ip_address is required when enabled".to_owned())?;
            ip.parse::<std::net::IpAddr>()
                .map_err(|_| format!("invalid ip_address \"{ip}\": must be a valid IPv4 or IPv6 address"))?;
        } else if let Some(ip) = self
            .ip_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ip.parse::<std::net::IpAddr>()
                .map_err(|_| format!("invalid ip_address \"{ip}\": must be a valid IPv4 or IPv6 address"))?;
        }
        Ok(())
    }

    /// Build the RFC 8555 + `draft-ietf-acme-profiles` NewOrder JSON payload.
    pub fn build_new_order_payload(&self) -> Result<serde_json::Value, String> {
        self.validate()?;
        let ip = self
            .ip_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "ip_address is required to build an ACME order".to_owned())?;
        let parsed: std::net::IpAddr = ip
            .parse()
            .map_err(|_| format!("invalid ip_address \"{ip}\""))?;
        Ok(serde_json::json!({
            "identifiers": [
                {
                    "type": "ip",
                    "value": parsed.to_string(),
                }
            ],
            "profile": self.profile.trim(),
        }))
    }

    /// Build an HTTP/1.1-only client for Let's Encrypt ACME requests.
    pub fn build_http_client() -> Result<reqwest::Client, reqwest::Error> {
        reqwest::Client::builder().http1_only().build()
    }
}

/// Runtime interface binding (WI-5566). Set from the native API, the compat
/// preferences or the desktop, applied at once and saved.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BindSettings {
    /// Network interface name, or `None` for any interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Local address the peer listener binds to, or `None` for any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<std::net::IpAddr>,
}

// Bounds and defaults for the Advanced knobs. The HTTP handlers re-export the
// caps (`http_api::handlers::configure::MAX_*`); they live here so loading a
// hand-edited settings file can apply the same limits without the `http-api`
// feature.
pub(crate) const MIN_CONNECT_TIMEOUT_SECS: u64 = 1;
pub(crate) const MAX_CONNECT_TIMEOUT_SECS: u64 = 300;
pub(crate) const MIN_READ_WRITE_TIMEOUT_SECS: u64 = 1;
pub(crate) const MAX_READ_WRITE_TIMEOUT_SECS: u64 = 600;
pub(crate) const MIN_KEEP_ALIVE_SECS: u64 = 1;
pub(crate) const MAX_KEEP_ALIVE_SECS: u64 = 600;
pub(crate) const MIN_UPLOAD_SLOTS: u64 = 1;
pub(crate) const MAX_UPLOAD_SLOTS: u64 = 64;
pub(crate) const DEFAULT_UPLOAD_SLOTS: usize = 4;
pub(crate) const MIN_MAGNET_RESOLUTION_TIMEOUT_SECS: u64 = 10;
pub(crate) const MAX_MAGNET_RESOLUTION_TIMEOUT_SECS: u64 = 900;
pub(crate) const DEFAULT_MAGNET_RESOLUTION_TIMEOUT_SECS: u64 = 120;
pub(crate) const MIN_MAX_CONCURRENT_HANDSHAKES: u64 = 8;
pub(crate) const MAX_MAX_CONCURRENT_HANDSHAKES: u64 = 512;
pub(crate) const DEFAULT_MAX_CONCURRENT_HANDSHAKES: usize = 64;
pub(crate) const MIN_FASTRESUME_VALIDATION_DENOM: u64 = 0;
pub(crate) const MAX_FASTRESUME_VALIDATION_DENOM: u64 = 1000;
pub(crate) const MIN_CONCURRENT_RECHECK_LIMIT: u64 = 1;
pub(crate) const MAX_CONCURRENT_RECHECK_LIMIT: u64 = 32;
pub(crate) const DEFAULT_CONCURRENT_RECHECK_LIMIT: usize = 2;
pub(crate) const MIN_RECHECK_READ_MIBPS: u64 = 1;
pub(crate) const MAX_RECHECK_READ_MIBPS: u64 = 100_000;

/// Advanced-tab knobs. Each absent field is at its default (the engine
/// default, or the startup option where there is one).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdvancedSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_write_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_slots: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet_resolution_timeout_secs: Option<u64>,
    /// Read only at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_handshakes: Option<u64>,
    /// Read only at start. `Some(0)` skips probabilistic fastresume validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fastresume_validation_denom: Option<u64>,
    /// How many torrents may hash (initial check or recheck) at once. Live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_recheck_limit: Option<u64>,
    /// Cap on the combined disk read rate of all checks, in MiB/s. Absent is
    /// unlimited. Live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_read_mibps: Option<u64>,
}

impl AdvancedSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Drop any value outside its bounds, so a hand-edited file can never
    /// start the session with a stalled semaphore or a zero timeout.
    pub fn sanitized(mut self) -> Self {
        fn keep(name: &str, value: &mut Option<u64>, min: u64, max: u64) {
            if let Some(v) = *value
                && !(min..=max).contains(&v)
            {
                tracing::warn!(
                    "ignoring saved advanced setting {name}={v}: allowed {min} to {max}"
                );
                *value = None;
            }
        }
        keep(
            "connect_timeout_secs",
            &mut self.connect_timeout_secs,
            MIN_CONNECT_TIMEOUT_SECS,
            MAX_CONNECT_TIMEOUT_SECS,
        );
        keep(
            "read_write_timeout_secs",
            &mut self.read_write_timeout_secs,
            MIN_READ_WRITE_TIMEOUT_SECS,
            MAX_READ_WRITE_TIMEOUT_SECS,
        );
        keep(
            "keep_alive_secs",
            &mut self.keep_alive_secs,
            MIN_KEEP_ALIVE_SECS,
            MAX_KEEP_ALIVE_SECS,
        );
        keep(
            "upload_slots",
            &mut self.upload_slots,
            MIN_UPLOAD_SLOTS,
            MAX_UPLOAD_SLOTS,
        );
        keep(
            "magnet_resolution_timeout_secs",
            &mut self.magnet_resolution_timeout_secs,
            MIN_MAGNET_RESOLUTION_TIMEOUT_SECS,
            MAX_MAGNET_RESOLUTION_TIMEOUT_SECS,
        );
        keep(
            "max_concurrent_handshakes",
            &mut self.max_concurrent_handshakes,
            MIN_MAX_CONCURRENT_HANDSHAKES,
            MAX_MAX_CONCURRENT_HANDSHAKES,
        );
        keep(
            "fastresume_validation_denom",
            &mut self.fastresume_validation_denom,
            MIN_FASTRESUME_VALIDATION_DENOM,
            MAX_FASTRESUME_VALIDATION_DENOM,
        );
        keep(
            "concurrent_recheck_limit",
            &mut self.concurrent_recheck_limit,
            MIN_CONCURRENT_RECHECK_LIMIT,
            MAX_CONCURRENT_RECHECK_LIMIT,
        );
        keep(
            "recheck_read_mibps",
            &mut self.recheck_read_mibps,
            MIN_RECHECK_READ_MIBPS,
            MAX_RECHECK_READ_MIBPS,
        );
        self
    }
}

/// Saved network settings. Each absent field keeps the value the process was
/// started with.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_ip: Option<std::net::IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dht_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsd_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_port_forward: Option<bool>,
    /// Peer protocol encryption mode. Unlike the other fields this one also
    /// applies to the running session; it is saved so it survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<crate::EncryptionMode>,
    /// Peer transport: TCP, uTP or both. Applied at the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_transport: Option<crate::PeerTransport>,
    /// How TCP and uTP peers share the rate limits. Applies at once and is
    /// saved so it survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_mode: Option<crate::MixedModeAlgorithm>,
    /// Anonymous mode. Like `encryption` it applies to the running session
    /// at once and is saved so it survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anonymous_mode: Option<bool>,
    /// Port advertised to trackers, DHT and LSD. Applies to the running
    /// session at once and is saved so it survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce_port: Option<u16>,
    /// The fields below apply to the running session at once too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_upload: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_trackers: Option<bool>,
    /// Forced tracker refresh interval. 0 lets trackers decide, also when a
    /// startup flag forces one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker_interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_server_enabled: Option<bool>,
    /// An empty string is the default name, also when a startup flag sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_server_friendly_name: Option<String>,
}

pub(crate) const MIN_TRACKER_INTERVAL_SECS: u64 = 30;
pub(crate) const MAX_TRACKER_INTERVAL_SECS: u64 = 86_400;

impl NetworkSettings {
    /// The saved tracker interval: `None` when nothing (or nothing valid) is
    /// saved, `Some(None)` when trackers decide.
    pub(crate) fn tracker_interval(&self) -> Option<Option<std::time::Duration>> {
        match self.tracker_interval_secs? {
            0 => Some(None),
            secs @ MIN_TRACKER_INTERVAL_SECS..=MAX_TRACKER_INTERVAL_SECS => {
                Some(Some(std::time::Duration::from_secs(secs)))
            }
            secs => {
                tracing::warn!("ignoring saved tracker_interval_secs={secs}: out of range");
                None
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SerializedTorrent {
    #[serde(
        serialize_with = "serialize_info_hash",
        deserialize_with = "deserialize_info_hash"
    )]
    info_hash: Id20,
    #[serde(skip)]
    torrent_bytes: Bytes,
    trackers: HashSet<String>,
    /// BEP 19 web seed URLs, including runtime qbit API changes. `None` means
    /// no runtime override was saved; `Some(empty)` means all seeds were
    /// explicitly removed. The option also keeps older state files compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web_seed_urls: Option<Vec<String>>,
    output_folder: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_folder_root: Option<PathBuf>,
    only_files: Option<Vec<usize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_priority_levels: Option<Vec<u8>>,
    is_paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    /// Tags on the torrent. Absent in older state, which reads as no tags.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    tags: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    added_on: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completion_on: Option<u64>,
    /// Policy state from the queue, disk guard and share limits. Absent in
    /// state written before these flags were persisted, so it reads as false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    queued: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held_for_disk: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    share_paused: bool,
    /// Queue position. Absent in older state, which falls back to the torrent id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_position: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    force_start: bool,
    /// Piece-picker modes. Absent in older state, which reads as off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sequential_download: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    first_last_piece_priority: bool,
    /// Share limits as set on the torrent. Absent in older state, which means no limits.
    #[serde(default, skip_serializing_if = "ShareLimits::is_unset")]
    share_limits: ShareLimits,
    /// Bytes uploaded across earlier runs. Absent in older state, which reads as zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    uploaded_bytes: u64,
    /// Whether incomplete files were stored under `.part` names. Absent in older
    /// state, which falls back to the session setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    part_files: Option<bool>,
    /// Per-torrent speed limits. Absent in older state, which means unlimited.
    #[serde(default, skip_serializing_if = "TorrentRateLimits::is_unlimited")]
    rate_limits: TorrentRateLimits,
    /// Files renamed while managed, by file id. Absent in older state, which
    /// means the paths from the info dict.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    file_renames: BTreeMap<usize, PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    comment: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    auto_management: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    super_seeding: bool,
    /// Incomplete-download directory set on the torrent. Absent in older state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download_path: Option<PathBuf>,
    /// Save path the data moves to on completion while it sits in the
    /// download path. Absent when the torrent is already at its save path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_save_path: Option<PathBuf>,
}

/// The per-torrent speed limits kept in session state. `None` is unlimited.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct TorrentRateLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "swagger", schema(value_type = Option<u32>))]
    pub download_bps: Option<std::num::NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "swagger", schema(value_type = Option<u32>))]
    pub upload_bps: Option<std::num::NonZeroU32>,
}

impl TorrentRateLimits {
    pub fn is_unlimited(&self) -> bool {
        self.download_bps.is_none() && self.upload_bps.is_none()
    }

    pub(crate) fn of(torrent: &ManagedTorrentHandle) -> Self {
        let config = torrent.rate_limits();
        Self {
            download_bps: config.download_bps,
            upload_bps: config.upload_bps,
        }
    }
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

impl SerializedTorrent {
    pub fn info_hash(&self) -> &Id20 {
        &self.info_hash
    }

    /// The per-torrent state to reapply once the torrent is added back.
    pub(crate) fn restored_state(&self) -> RestoredState {
        RestoredState {
            policy: PolicyFlags {
                queued: self.queued,
                held_for_disk: self.held_for_disk,
                share_paused: self.share_paused,
            },
            share_limits: self.share_limits,
            uploaded_bytes: self.uploaded_bytes,
            queue_position: self.queue_position,
            force_start: self.force_start,
            sequential_download: self.sequential_download,
            first_last_piece_priority: self.first_last_piece_priority,
            comment: self.comment.clone(),
            auto_management: self.auto_management,
            super_seeding: self.super_seeding,
            web_seed_urls: self.web_seed_urls.clone(),
            download_path: self.download_path.clone(),
            pending_save_path: self.pending_save_path.clone(),
        }
    }

    #[expect(dead_code, reason = "category accessor not used by any caller yet")]
    pub fn category(&self) -> Option<&str> {
        self.category.as_deref()
    }

    #[expect(dead_code, reason = "category setter not used by any caller yet")]
    pub fn set_category(&mut self, category: Option<String>) {
        self.category = category;
    }

    pub fn into_add_torrent(mut self) -> anyhow::Result<(AddTorrent<'static>, AddTorrentOptions)> {
        let category = self.category.clone();
        let tags = self.tags.iter().cloned().collect();
        let part_files = self.part_files;
        let file_renames = std::mem::take(&mut self.file_renames).into_iter().collect();
        let trackers = self.trackers.into_iter().collect::<Vec<_>>();
        let add_torrent = if !self.torrent_bytes.is_empty() {
            AddTorrent::TorrentFileBytes(self.torrent_bytes)
        } else {
            let magnet =
                Magnet::from_id20(self.info_hash, trackers.clone(), self.only_files.clone())
                    .to_string();
            AddTorrent::from_url(magnet)
        };

        let output_folder_root = self
            .output_folder_root
            .as_ref()
            .map(|path| path.to_str().context("broken root path"))
            .transpose()?
            .map(str::to_owned);
        let output_folder = if output_folder_root.is_some() {
            None
        } else {
            Some(
                self.output_folder
                    .to_str()
                    .context("broken path")?
                    .to_owned(),
            )
        };
        let opts = AddTorrentOptions {
            paused: self.is_paused,
            part_files,
            file_renames,
            output_folder,
            output_folder_root,
            only_files: self.only_files,
            file_priority_levels: self.file_priority_levels,
            overwrite: true,
            category,
            tags,
            added_on: self.added_on,
            completion_on: self.completion_on,
            trackers: Some(trackers),
            ratelimits: crate::limits::LimitsConfig {
                download_bps: self.rate_limits.download_bps,
                upload_bps: self.rate_limits.upload_bps,
                ..Default::default()
            },
            ..Default::default()
        };

        Ok((add_torrent, opts))
    }
}

/// Per-torrent state that the session reapplies after adding a torrent back.
pub(crate) struct RestoredState {
    policy: PolicyFlags,
    share_limits: ShareLimits,
    uploaded_bytes: u64,
    queue_position: Option<i64>,
    force_start: bool,
    sequential_download: bool,
    first_last_piece_priority: bool,
    comment: Option<String>,
    auto_management: bool,
    super_seeding: bool,
    web_seed_urls: Option<Vec<String>>,
    download_path: Option<PathBuf>,
    pending_save_path: Option<PathBuf>,
}

impl RestoredState {
    pub(crate) fn apply(self, shared: &ManagedTorrentShared) {
        if let Some(web_seed_urls) = self.web_seed_urls {
            *shared.web_seed_urls.write() = web_seed_urls;
        }
        self.policy.store(shared);
        *shared.share_limits.write() = self.share_limits;
        shared
            .uploaded_bytes_base
            .store(self.uploaded_bytes, std::sync::atomic::Ordering::Relaxed);
        shared
            .uploaded_bytes_at_load
            .store(self.uploaded_bytes, std::sync::atomic::Ordering::Relaxed);
        if let Some(position) = self.queue_position {
            shared
                .queue_position
                .store(position, std::sync::atomic::Ordering::Relaxed);
        }
        shared
            .force_start
            .store(self.force_start, std::sync::atomic::Ordering::Relaxed);
        shared.sequential_download.store(
            self.sequential_download,
            std::sync::atomic::Ordering::Relaxed,
        );
        shared.first_last_piece_priority.store(
            self.first_last_piece_priority,
            std::sync::atomic::Ordering::Relaxed,
        );
        *shared.comment_override.write() = self.comment;
        shared
            .auto_management
            .store(self.auto_management, std::sync::atomic::Ordering::Relaxed);
        shared
            .super_seeding
            .store(self.super_seeding, std::sync::atomic::Ordering::Relaxed);
        *shared.download_path.write() = self.download_path;
        *shared.pending_save_path.write() = self.pending_save_path;
    }
}

/// Where a torrent's files live now, as `(output_folder, output_folder_root)`.
pub(crate) fn location_fields(torrent: &ManagedTorrentHandle) -> (PathBuf, Option<PathBuf>) {
    (torrent.output_folder(), torrent.output_folder_root())
}

/// The persisted fields that come from the shared state of a live handle.
pub(crate) fn runtime_fields(
    torrent: &ManagedTorrentHandle,
) -> (PolicyFlags, ShareLimits, u64, Option<bool>) {
    (
        PolicyFlags::read(torrent.shared()),
        *torrent.shared().share_limits.read(),
        torrent.uploaded_bytes(),
        Some(torrent.shared().options.part_files),
    )
}

// TODO: make this info_hash first, ID-second.
#[async_trait]
pub trait SessionPersistenceStore: core::fmt::Debug + Send + Sync + BitVFactory {
    async fn next_id(&self) -> anyhow::Result<TorrentId>;
    async fn store(&self, id: TorrentId, torrent: &ManagedTorrentHandle) -> anyhow::Result<()>;
    async fn delete(&self, id: TorrentId) -> anyhow::Result<()>;
    async fn get(&self, id: TorrentId) -> anyhow::Result<SerializedTorrent>;
    async fn update_metadata(
        &self,
        id: TorrentId,
        torrent: &ManagedTorrentHandle,
    ) -> anyhow::Result<()>;
    async fn stream_all(
        &self,
    ) -> anyhow::Result<BoxStream<'_, anyhow::Result<(TorrentId, SerializedTorrent)>>>;

    async fn load_categories(&self) -> anyhow::Result<HashMap<String, TorrentCategory>> {
        Ok(HashMap::new())
    }

    async fn store_categories(
        &self,
        _categories: &HashMap<String, TorrentCategory>,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    async fn load_tags(&self) -> anyhow::Result<BTreeSet<String>> {
        Ok(BTreeSet::new())
    }

    async fn store_tags(&self, _tags: &BTreeSet<String>) -> anyhow::Result<()> {
        Ok(())
    }

    async fn load_session_settings(&self) -> anyhow::Result<SessionSettings> {
        Ok(SessionSettings::default())
    }

    async fn store_session_settings(&self, _settings: &SessionSettings) -> anyhow::Result<()> {
        Ok(())
    }
}

fn serialize_info_hash<S>(id: &Id20, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    id.as_string().serialize(serializer)
}

fn deserialize_info_hash<'de, D>(deserializer: D) -> Result<Id20, D::Error>
where
    D: Deserializer<'de>,
{
    Id20::deserialize(deserializer)
}
