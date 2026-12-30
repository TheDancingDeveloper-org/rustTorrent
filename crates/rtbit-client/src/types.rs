use serde::{Deserialize, Serialize};

/// What a caller may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    ReadOnly,
}

/// The token pair `POST /auth/login` and `POST /auth/refresh` return.
/// Debug masks both tokens; the role and expiry stay visible.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub expires_in: u64,
    pub role: Role,
}

impl std::fmt::Debug for TokenPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenPair")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("role", &self.role)
            .finish()
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct LoginBody<'a> {
    pub username: &'a str,
    pub password: &'a str,
}

impl std::fmt::Debug for LoginBody<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginBody")
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct RefreshBody<'a> {
    pub refresh_token: &'a str,
}

impl std::fmt::Debug for RefreshBody<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshBody")
            .field("refresh_token", &"[redacted]")
            .finish()
    }
}

/// `POST /auth/setup`. The setup token and password are secrets.
#[derive(Clone, Serialize)]
pub(crate) struct SetupBody<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub setup_token: &'a str,
}

impl std::fmt::Debug for SetupBody<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupBody")
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .field("setup_token", &"[redacted]")
            .finish()
    }
}

/// `GET /auth/status`.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthStatus {
    #[serde(default)]
    pub auth_enabled: bool,
    #[serde(default)]
    pub setup_required: bool,
}

/// `GET /auth/read_only_user`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ReadOnlyUser {
    pub username: Option<String>,
}

/// One entry of `GET /auth/api_keys`. The daemon keeps only a hash of the key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApiKey {
    pub id: String,
    pub name: String,
    pub role: Role,
    /// Unix seconds.
    pub created_at: u64,
}

/// The `POST /auth/api_keys` reply, the only one with the key. Debug masks the key.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct CreatedApiKey {
    #[serde(flatten)]
    pub info: ApiKey,
    pub key: String,
}

impl std::fmt::Debug for CreatedApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiKey")
            .field("info", &self.info)
            .field("key", &"[redacted]")
            .finish()
    }
}

/// A torrent made by `POST /torrents/create`, already seeding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTorrent {
    pub id: u64,
    pub info_hash: String,
    pub magnet: String,
}

#[cfg(test)]
mod secret_debug {
    use super::{LoginBody, RefreshBody, Role, SetupBody, TokenPair};

    #[test]
    fn debug_masks_login_and_refresh_secrets() {
        let login = LoginBody {
            username: "ada",
            password: "s3cret-pass",
        };
        let refresh = RefreshBody {
            refresh_token: "refresh-secret",
        };
        let setup = SetupBody {
            username: "ada",
            password: "s3cret-pass",
            setup_token: "setup-secret",
        };
        let shown = format!("{login:?} {refresh:?} {setup:?}");
        assert!(shown.contains("ada"));
        assert!(shown.contains("[redacted]"));
        assert!(!shown.contains("s3cret-pass"));
        assert!(!shown.contains("refresh-secret"));
        assert!(!shown.contains("setup-secret"));
    }

    #[test]
    fn debug_masks_token_pair_secrets() {
        let pair = TokenPair {
            access_token: "access-secret".into(),
            refresh_token: "refresh-secret".into(),
            token_type: "Bearer".into(),
            expires_in: 3600,
            role: Role::Admin,
        };
        let shown = format!("{pair:?}");
        assert!(shown.contains("[redacted]"));
        assert!(shown.contains("Bearer"));
        assert!(shown.contains("3600"));
        assert!(shown.contains("Admin"));
        assert!(!shown.contains("access-secret"));
        assert!(!shown.contains("refresh-secret"));
    }

    #[test]
    fn debug_masks_a_proxy_password() {
        let proxy = super::ProxyConfig {
            proxy_url: Some("socks5://ada:s3cret-pass@127.0.0.1:1080".into()),
        };
        let shown = format!("{proxy:?}");
        assert!(shown.contains("socks5://ada:***@127.0.0.1:1080"));
        assert!(!shown.contains("s3cret-pass"));
        let plain = super::ProxyConfig {
            proxy_url: Some("http://127.0.0.1:8080".into()),
        };
        assert!(format!("{plain:?}").contains("http://127.0.0.1:8080"));
    }
}

/// Wire value of a torrent's `stats.state`. These strings are what the daemon
/// sends; the client does not rename them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TorrentState {
    Initializing,
    Live,
    Paused,
    Error,
    /// A state string this client does not know yet.
    #[serde(other)]
    Other,
}

impl TorrentState {
    /// The label the main screen shows. Known values stay the daemon's words.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Initializing => "initializing",
            Self::Live => "live",
            Self::Paused => "paused",
            Self::Error => "error",
            Self::Other => "other",
        }
    }
}

/// Per-torrent speeds inside `stats.live`. Mbps, as the daemon reports them.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct LiveSpeeds {
    #[serde(default)]
    pub download_speed: Speed,
    #[serde(default)]
    pub upload_speed: Speed,
    /// Counters for the live session, when the daemon sends them.
    #[serde(default)]
    pub snapshot: Option<LiveSnapshot>,
    /// Estimated time to completion, when the daemon can estimate one.
    #[serde(default)]
    pub time_remaining: Option<TimeRemaining>,
}

/// The `stats.live.snapshot` counters the client reads. Extra fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct LiveSnapshot {
    #[serde(default)]
    pub connected_seeders: u32,
    #[serde(default)]
    pub connected_leechers: u32,
}

/// The `stats.live.time_remaining` object.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct TimeRemaining {
    #[serde(default)]
    pub human_readable: String,
}

/// The `stats` object on a torrent row. Absent when the list was fetched
/// without `with_stats`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct TorrentStats {
    #[serde(default)]
    pub state: Option<TorrentState>,
    #[serde(default)]
    pub progress_bytes: u64,
    #[serde(default)]
    pub total_bytes: u64,
    /// Bytes uploaded over the torrent's lifetime.
    #[serde(default)]
    pub uploaded_bytes: u64,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub live: Option<LiveSpeeds>,
    /// The daemon's error flag on the torrent, if any.
    #[serde(default)]
    pub error: Option<String>,
    /// While initializing: true when waiting for a check slot rather than
    /// hashing. Absent otherwise.
    #[serde(default)]
    pub queued_for_init: Option<bool>,
    /// Set while the torrent's storage is being moved.
    #[serde(default)]
    pub moving: Option<MoveProgress>,
}

/// Progress of a storage move.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct MoveProgress {
    #[serde(default)]
    pub destination: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub moved_bytes: u64,
}

/// One row of `GET /torrents`. Extra daemon fields are ignored.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Torrent {
    pub id: Option<u64>,
    pub info_hash: String,
    pub name: Option<String>,
    pub output_folder: String,
    #[serde(default)]
    pub total_pieces: u32,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Announce URLs. Used only to build the tracker filter.
    #[serde(default)]
    pub trackers: Option<Vec<String>>,
    #[serde(default)]
    pub stats: Option<TorrentStats>,
    /// Unix seconds when the torrent was added.
    #[serde(default)]
    pub added_on: Option<u64>,
    /// Present on `GET /torrents/{id}`. Absent on the list.
    #[serde(default)]
    pub files: Option<Vec<TorrentFile>>,
    /// Per-torrent toggles. Present on the list; absent from older daemons.
    #[serde(default)]
    pub flags: Option<TorrentFlags>,
}

/// Per-torrent toggles from the torrent list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct TorrentFlags {
    #[serde(default)]
    pub sequential: bool,
    #[serde(default)]
    pub first_last_piece: bool,
    #[serde(default)]
    pub force_start: bool,
    #[serde(default)]
    pub super_seeding: bool,
    #[serde(default)]
    pub queue_position: i64,
}

/// A per-torrent toggle with its own native endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TorrentToggle {
    Sequential,
    FirstLastPiece,
    ForceStart,
    SuperSeeding,
}

impl TorrentToggle {
    /// The route segment after `torrents/{id}/`.
    #[must_use]
    pub fn route(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::FirstLastPiece => "first_last_piece",
            Self::ForceStart => "force_start",
            Self::SuperSeeding => "super_seeding",
        }
    }

    /// Whether the toggle is on in `flags`.
    #[must_use]
    pub fn is_on(self, flags: &TorrentFlags) -> bool {
        match self {
            Self::Sequential => flags.sequential,
            Self::FirstLastPiece => flags.first_last_piece,
            Self::ForceStart => flags.force_start,
            Self::SuperSeeding => flags.super_seeding,
        }
    }
}

/// A move in the download queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueMove {
    Top,
    Up,
    Down,
    Bottom,
}

impl QueueMove {
    #[must_use]
    pub fn route(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Up => "up",
            Self::Down => "down",
            Self::Bottom => "bottom",
        }
    }
}

/// `GET`/`POST /torrents/{id}/limits`, in bytes per second. `None` is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct TorrentRateLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_bps: Option<u32>,
}

/// `GET`/`POST /torrents/{id}/seed_limits`. `None` disables a limit; on a write an
/// omitted inactive time keeps the torrent's current one.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize, Serialize)]
pub struct TorrentShareLimits {
    pub ratio_limit: Option<f64>,
    pub time_limit_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_time_limit_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BulkEditFailure {
    pub id: u64,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct BulkEditResponse {
    #[serde(default)]
    pub failures: Vec<BulkEditFailure>,
}

/// One file inside `GET /torrents/{id}`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TorrentFile {
    pub name: String,
    #[serde(default)]
    pub components: Vec<String>,
    pub length: u64,
    /// Whether the file is in the download selection.
    pub included: bool,
    /// qbit-compatible file priority: 0 skip, 1 normal, 6 high, 7 max.
    #[serde(default = "default_file_priority")]
    pub priority: u8,
}

const fn default_file_priority() -> u8 {
    1
}

/// Announce state of one tracker. The strings are what the daemon sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerState {
    NotContacted,
    Updating,
    Working,
    Error,
    Disabled,
    #[serde(other)]
    Other,
}

impl TrackerState {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NotContacted => "not contacted",
            Self::Updating => "updating",
            Self::Working => "working",
            Self::Error => "error",
            Self::Disabled => "disabled",
            Self::Other => "other",
        }
    }
}

/// One row of `GET /torrents/{id}/trackers`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TrackerStatus {
    pub url: String,
    pub state: TrackerState,
    #[serde(default)]
    pub seeders: Option<u32>,
    #[serde(default)]
    pub leechers: Option<u32>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// `GET /torrents/{id}/trackers`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TrackerList {
    pub trackers: Vec<TrackerStatus>,
}

/// One peer inside `GET /torrents/{id}/peer_stats`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PeerView {
    pub addr: String,
    pub state: String,
    #[serde(default)]
    pub fetched_bytes: u64,
    #[serde(default)]
    pub uploaded_bytes: u64,
    /// Client name (extended handshake `v`, else decoded from the peer id).
    #[serde(default)]
    pub client: String,
    /// Share of the torrent the peer has, 0.0..=1.0.
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub download_speed: u64,
    #[serde(default)]
    pub upload_speed: u64,
    /// Short flag letters, e.g. `D U I P X`.
    #[serde(default)]
    pub flags: String,
}

/// Flag letters for a peer's `flags` object and `source` in `peer_stats`.
fn peer_flag_letters(peer: &serde_json::Value) -> String {
    let flag = |name: &str| {
        peer.pointer(&format!("/flags/{name}"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let mut out = Vec::new();
    if flag("i_am_interested") {
        out.push(if flag("i_am_choked") { "d" } else { "D" });
    }
    if flag("peer_interested") {
        out.push("U");
    }
    if flag("incoming") {
        out.push("I");
    }
    if flag("utp") {
        out.push("P");
    }
    match peer.get("source").and_then(serde_json::Value::as_str) {
        Some("pex") => out.push("X"),
        Some("holepunch") => out.push("H"),
        _ => {}
    }
    out.join(" ")
}

/// `GET /torrents/{id}/peer_stats`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct PeerList {
    #[serde(default)]
    pub peers: Vec<PeerView>,
}

impl PeerList {
    /// The daemon returns a map of address to counters. Flatten it.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let Some(map) = value.get("peers").and_then(|p| p.as_object()) else {
            return Self::default();
        };
        let mut peers = Vec::with_capacity(map.len());
        for (addr, peer) in map {
            peers.push(PeerView {
                addr: addr.clone(),
                state: peer
                    .get("state")
                    .and_then(|s| s.as_str())
                    .unwrap_or("other")
                    .to_owned(),
                fetched_bytes: peer
                    .pointer("/counters/fetched_bytes")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0),
                uploaded_bytes: peer
                    .pointer("/counters/uploaded_bytes")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0),
                client: peer
                    .get("client")
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                progress: peer
                    .get("progress")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0),
                download_speed: peer
                    .get("download_speed")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                upload_speed: peer
                    .get("upload_speed")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                flags: peer_flag_letters(peer),
            });
        }
        peers.sort_by(|a, b| a.addr.cmp(&b.addr));
        Self { peers }
    }
}

/// Pieces the daemon has. `have` is true when the piece is complete.
#[derive(Debug, Clone, PartialEq)]
pub struct PieceProgress {
    pub have: Vec<bool>,
}

impl PieceProgress {
    /// Decode the binary bitfield from `GET /torrents/{id}/haves`.
    /// `len` is the `x-bitfield-len` header. Bits past `len` are ignored.
    #[must_use]
    pub fn from_bytes(bytes: &[u8], len: u32) -> Self {
        let mut have = Vec::with_capacity(len as usize);
        for index in 0..len {
            let byte = bytes.get((index / 8) as usize).copied().unwrap_or(0);
            let bit = 7 - (index % 8);
            have.push((byte >> bit) & 1 == 1);
        }
        Self { have }
    }

    #[must_use]
    pub fn have_count(&self) -> u32 {
        self.have.iter().filter(|bit| **bit).count() as u32
    }
}

/// `GET /torrents`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TorrentList {
    pub torrents: Vec<Torrent>,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Speed {
    pub mbps: f64,
    #[serde(default)]
    pub human_readable: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionCounters {
    pub fetched_bytes: u64,
    pub uploaded_bytes: u64,
    #[serde(default)]
    pub blocked_incoming: u64,
    #[serde(default)]
    pub blocked_outgoing: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PeerCounts {
    #[serde(default)]
    pub queued: u32,
    #[serde(default)]
    pub connecting: u32,
    #[serde(default)]
    pub live: u32,
    #[serde(default)]
    pub seen: u32,
    #[serde(default)]
    pub dead: u32,
    #[serde(default)]
    pub not_needed: u32,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ConnectionFamily {
    #[serde(default)]
    pub attempts: u64,
    #[serde(default)]
    pub successes: u64,
    #[serde(default)]
    pub errors: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ConnectionKindStats {
    #[serde(default)]
    pub v4: ConnectionFamily,
    #[serde(default)]
    pub v6: ConnectionFamily,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Connections {
    #[serde(default)]
    pub tcp: ConnectionKindStats,
    #[serde(default)]
    pub utp: ConnectionKindStats,
    #[serde(default)]
    pub socks: ConnectionKindStats,
}

/// `GET /stats`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SessionStats {
    pub counters: SessionCounters,
    pub peers: PeerCounts,
    #[serde(default)]
    pub connections: Connections,
    pub download_speed: Speed,
    pub upload_speed: Speed,
    pub uptime_seconds: u64,
    /// True while the daemon's kill switch holds traffic back (bound
    /// interface down). An older daemon omits it.
    #[serde(default)]
    pub kill_switch_engaged: bool,
}

/// `GET /session/downloads`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct DownloadsConfig {
    pub incomplete_file_suffix: bool,
    /// Glob patterns for file or folder names left unselected at add time.
    #[serde(default)]
    pub excluded_file_names: Vec<String>,
    /// Trackers added to every new public torrent.
    #[serde(default)]
    pub auto_trackers: Vec<String>,
    /// Put new torrents at the front of the queue.
    #[serde(default)]
    pub add_to_top_of_queue: bool,
}

/// `GET`/`POST /session/queue`. For the two limits, `None` means unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct QueueConfig {
    #[serde(default)]
    pub max_active_downloads: Option<usize>,
    #[serde(default)]
    pub max_active_seeds: Option<usize>,
    /// Free-space threshold in bytes below which downloads are held. Read:
    /// `None` means the guard is off, or the daemon is too old to report it.
    /// Write: `None` is left out of the body, so the daemon keeps its value;
    /// `Some(0)` turns the guard off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_free_disk_space: Option<u64>,
}

/// What a watch folder does with a file once it has been added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WatchFileAction {
    #[default]
    Keep,
    Delete,
    Rename,
}

/// One entry of `GET /session/watch_folders`. `id` is 0 for one not yet created.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct WatchFolder {
    #[serde(default)]
    pub id: u32,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_path: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub start_paused: bool,
    #[serde(default)]
    pub after_add: WatchFileAction,
}

/// Caps for `AdvancedConfig` and `RateLimits`, mirrored from the daemon so the UI validates
/// with the same limits. The daemon refuses values outside these with 400.
pub const CONNECT_TIMEOUT_SECS_MIN: u64 = 1;
pub const CONNECT_TIMEOUT_SECS_MAX: u64 = 300;
pub const READ_WRITE_TIMEOUT_SECS_MIN: u64 = 1;
pub const READ_WRITE_TIMEOUT_SECS_MAX: u64 = 600;
pub const KEEP_ALIVE_SECS_MIN: u64 = 1;
pub const KEEP_ALIVE_SECS_MAX: u64 = 600;
pub const PEER_LIMIT_MIN: u64 = 1;
pub const PEER_LIMIT_MAX: u64 = 5000;
pub const CONCURRENT_INIT_LIMIT_MIN: u64 = 1;
pub const CONCURRENT_INIT_LIMIT_MAX: u64 = 32;
pub const UPLOAD_SLOTS_MIN: u64 = 1;
pub const UPLOAD_SLOTS_MAX: u64 = 64;
pub const MAGNET_RESOLUTION_TIMEOUT_SECS_MIN: u64 = 10;
pub const MAGNET_RESOLUTION_TIMEOUT_SECS_MAX: u64 = 900;
pub const MAX_CONCURRENT_HANDSHAKES_MIN: u64 = 8;
pub const MAX_CONCURRENT_HANDSHAKES_MAX: u64 = 512;
/// 0 means skip fastresume validation.
pub const FASTRESUME_VALIDATION_DENOM_MIN: u64 = 0;
pub const FASTRESUME_VALIDATION_DENOM_MAX: u64 = 1000;
pub const CONCURRENT_RECHECK_LIMIT_MIN: u64 = 1;
pub const CONCURRENT_RECHECK_LIMIT_MAX: u64 = 32;
pub const RECHECK_READ_MIBPS_MIN: u64 = 1;
pub const RECHECK_READ_MIBPS_MAX: u64 = 100_000;

/// `GET /session/advanced`. Seconds; null is the engine default.
///
/// The peer limit and the concurrent-init limit are not Advanced knobs: they
/// belong to `RateLimits` (`GET`/`POST /torrents/limits`, `Client::set_limits`).
/// The field set here must match the daemon's `AdvancedConfig`; the shared
/// fixture `advanced.json` pins the two together.
///
/// The knobs after `keep_alive_secs` are additive: an older daemon omits them
/// and they decode as `None`. A `None` is left out of a POST body, so an old
/// daemon sees the same three-field body it always did.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct AdvancedConfig {
    pub connect_timeout_secs: Option<u64>,
    pub read_write_timeout_secs: Option<u64>,
    pub keep_alive_secs: Option<u64>,
    /// Upload slots per torrent, for torrents started after the save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_slots: Option<u64>,
    /// Session default for magnet resolution. A per-add value still wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet_resolution_timeout_secs: Option<u64>,
    /// Restart knob: the daemon reads this at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_handshakes: Option<u64>,
    /// Restart knob: 0 skips fastresume validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fastresume_validation_denom: Option<u64>,
    /// Torrents that may hash at once; the rest wait queued. Default 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrent_recheck_limit: Option<u64>,
    /// Combined check read cap in MiB/s. Null is unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_read_mibps: Option<u64>,
}

/// Reply to `POST /session/advanced`. `restart_required` is true when a saved
/// value only applies after the daemon restarts. An older daemon sends an
/// empty object, which reads as `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct AdvancedSaved {
    #[serde(default)]
    pub restart_required: bool,
}

/// Peer protocol encryption (MSE/PE) mode, as the daemon spells it in
/// `GET`/`POST /session/network`. A change applies to new connections only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EncryptionMode {
    /// Plaintext only. Incoming encrypted handshakes are closed.
    Disabled,
    /// Try encryption first, fall back to plaintext.
    #[default]
    Prefer,
    /// Encrypted connections only.
    Required,
}

impl EncryptionMode {
    pub const ALL: [EncryptionMode; 3] = [Self::Disabled, Self::Prefer, Self::Required];

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Prefer => "prefer",
            Self::Required => "required",
        }
    }

    /// Parse the wire name. `None` for anything the daemon does not send.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == raw.trim())
    }
}

/// Peer transport, as the daemon spells it in `GET`/`POST /session/network`.
/// A change applies at the next start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PeerTransport {
    /// TCP only.
    #[default]
    Tcp,
    /// uTP (BEP 29) only.
    Utp,
    /// TCP and uTP.
    Both,
}

impl PeerTransport {
    pub const ALL: [PeerTransport; 3] = [Self::Tcp, Self::Utp, Self::Both];

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Utp => "utp",
            Self::Both => "both",
        }
    }

    /// A short label for settings screens.
    pub fn label(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Utp => "uTP",
            Self::Both => "TCP + uTP",
        }
    }

    /// Parse the wire name. `None` for anything the daemon does not send.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == raw.trim())
    }
}

/// Mixed-mode rate limiting, as the daemon spells it in
/// `GET`/`POST /session/network`. A change applies at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MixedMode {
    /// Session limits apply to every peer alike.
    #[default]
    PreferTcp,
    /// TCP peers are held to their share of each limit while uTP peers are connected.
    PeerProportional,
}

impl MixedMode {
    pub const ALL: [MixedMode; 2] = [Self::PreferTcp, Self::PeerProportional];

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreferTcp => "prefer_tcp",
            Self::PeerProportional => "peer_proportional",
        }
    }

    /// A short label for settings screens.
    pub fn label(self) -> &'static str {
        match self {
            Self::PreferTcp => "Prefer TCP",
            Self::PeerProportional => "Peer proportional",
        }
    }

    /// Parse the wire name. `None` for anything the daemon does not send.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == raw.trim())
    }
}

/// `GET /session/network`. A POST saves values for the next start, except
/// `encryption`, which also applies to new connections at once.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct NetworkConfig {
    pub listen_ip: Option<String>,
    pub listen_port: Option<u16>,
    /// The port advertised to trackers, DHT and LSD. An older daemon omits it.
    #[serde(default)]
    pub announce_port: Option<u16>,
    pub dht_enabled: bool,
    pub pex_enabled: bool,
    pub lsd_enabled: bool,
    pub upnp_port_forward: bool,
    /// `disabled`, `prefer` or `required`; see [`EncryptionMode`]. Null from a
    /// daemon that has no encryption switch.
    pub encryption: Option<String>,
    /// `tcp`, `utp` or `both`; see [`PeerTransport`]. What this process runs
    /// with. Absent from a daemon without the switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_transport: Option<String>,
    /// `prefer_tcp` or `peer_proportional`: how TCP and uTP peers share the
    /// rate limits. Absent from a daemon without the switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_mode: Option<String>,
    /// Anonymous mode. An older daemon omits it (off).
    #[serde(default)]
    pub anonymous_mode: bool,
    /// Nothing is shared with peers. An older daemon omits this and the four
    /// fields below.
    #[serde(default)]
    pub disable_upload: bool,
    /// No tracker is contacted.
    #[serde(default)]
    pub disable_trackers: bool,
    /// Forced tracker refresh interval. `None`: trackers decide.
    #[serde(default)]
    pub tracker_interval_secs: Option<u64>,
    /// Whether the UPnP media server is running.
    #[serde(default)]
    pub upnp_server_enabled: bool,
    /// The media server name. `None` when the daemon has no media server.
    #[serde(default)]
    pub upnp_server_friendly_name: Option<String>,
    /// The interface peer, tracker and DHT sockets are bound to, or `None`
    /// for any. Changeable at runtime.
    #[serde(default)]
    pub bind_device: Option<String>,
    /// The local address the listener is bound to, or `None` for any.
    #[serde(default)]
    pub bind_address: Option<String>,
    /// Link state and kill switch. An older daemon omits it.
    #[serde(default)]
    pub bind_status: Option<BindStatus>,
    #[serde(default)]
    pub http_api_listen: String,
    /// Values saved for the next start. `None` when nothing is saved.
    #[serde(default)]
    pub pending: Option<NetworkSettings>,
    /// What this start did with the saved values. `None` when nothing was saved.
    #[serde(default)]
    pub pending_status: Option<SavedNetworkStatus>,
    /// False when the daemon runs without session persistence, so nothing can be saved.
    /// An older daemon omits it; treat that as savable, as the web UI does.
    #[serde(default = "default_true")]
    pub can_save: bool,
}

fn default_true() -> bool {
    true
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            listen_ip: None,
            listen_port: None,
            announce_port: None,
            dht_enabled: false,
            pex_enabled: false,
            lsd_enabled: false,
            upnp_port_forward: false,
            encryption: None,
            peer_transport: None,
            mixed_mode: None,
            anonymous_mode: false,
            disable_upload: false,
            disable_trackers: false,
            tracker_interval_secs: None,
            upnp_server_enabled: false,
            upnp_server_friendly_name: None,
            bind_device: None,
            bind_address: None,
            bind_status: None,
            http_api_listen: String::new(),
            pending: None,
            pending_status: None,
            can_save: true,
        }
    }
}

/// `POST /session/network` body, and the `pending` part of the GET.
/// Each absent field keeps the startup flag. Saved values apply at the next start.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct NetworkSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dht_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsd_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_port_forward: Option<bool>,
    /// Peer protocol encryption: `disabled`, `prefer` or `required`. Applies to
    /// new connections now and is saved for the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption: Option<String>,
    /// Peer transport: `tcp`, `utp` or `both`. Saved for the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_transport: Option<String>,
    /// Mixed-mode rate limiting: `prefer_tcp` or `peer_proportional`.
    /// Applies at once and is saved for the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_mode: Option<String>,
    /// Anonymous mode. Applies at once and is saved for the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anonymous_mode: Option<bool>,
    /// Share nothing with peers. Applies at once and is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_upload: Option<bool>,
    /// Contact no tracker. Applies at once and is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_trackers: Option<bool>,
    /// Forced tracker refresh interval, 30 to 86400; 0 lets trackers decide.
    /// Applies at once and is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker_interval_secs: Option<u64>,
    /// Run the UPnP media server. Applies at once and is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_server_enabled: Option<bool>,
    /// The media server name; `""` is the default. Applies at once and is saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upnp_server_friendly_name: Option<String>,
    /// Interface to bind to; `""` means any. Applies at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_device: Option<String>,
    /// Listener address to bind to; `""` means any. Applies at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_address: Option<String>,
    /// Port to advertise to trackers, DHT and LSD (1-65535). Applies at once
    /// and is saved for the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce_port: Option<u16>,
    /// Forget every saved value first. Other fields in the same body are saved on top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<bool>,
}

/// Link state of the bound interface (`GET /session/network`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BindLinkState {
    /// Nothing bound; the kill switch is off.
    #[default]
    Unbound,
    Up,
    /// The interface is gone, down or without its address.
    Down,
}

/// The interface binding and kill switch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct BindStatus {
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub state: BindLinkState,
    /// True while peer, tracker and DHT traffic is held back.
    #[serde(default)]
    pub kill_switch_engaged: bool,
}

/// One OS network interface (`GET /session/network/interfaces`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct NetworkInterface {
    pub name: String,
    #[serde(default)]
    pub addresses: Vec<String>,
}

/// What a start did with the saved network settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedNetworkStatus {
    /// The saved values are running.
    Applied,
    /// Started with `--ignore-saved-network`.
    Ignored,
    /// The saved listener could not start, so the startup flags are running.
    FellBack,
    /// A status this client does not know.
    #[serde(other)]
    Unknown,
}

/// `GET /session/proxy`. The password, if any, is already masked by the daemon.
/// Debug masks it again: a caller may have built this from a typed URL.
#[derive(Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct ProxyConfig {
    pub proxy_url: Option<String>,
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("proxy_url", &self.proxy_url.as_deref().map(mask_proxy_url))
            .finish()
    }
}

/// Hide the userinfo password. `scheme://user:secret@host` shows as `scheme://user:***@host`.
fn mask_proxy_url(url: &str) -> String {
    let Some(scheme) = url.find("://") else {
        return url.to_owned();
    };
    let after = scheme + 3;
    let Some(at) = url[after..].find('@') else {
        return url.to_owned();
    };
    let userinfo = &url[after..after + at];
    let Some(colon) = userinfo.find(':') else {
        return url.to_owned();
    };
    if userinfo[colon + 1..].is_empty() {
        return url.to_owned();
    }
    format!(
        "{}{}:***{}",
        &url[..after],
        &userinfo[..colon],
        &url[after + at..]
    )
}

/// `GET /session/ip-filter`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct IpFilterConfig {
    pub filter: String,
}

/// `GET /session/folders`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct FoldersConfig {
    pub download_folder: String,
    pub completed_folder: Option<String>,
    /// Keep incomplete torrents here; they move to their save path when done.
    #[serde(default)]
    pub incomplete_folder: Option<String>,
    /// Automatic torrent management default for new torrents. Absent on a
    /// write leaves it unchanged.
    #[serde(default)]
    pub auto_tmm_default: Option<bool>,
}

/// `GET /torrents/limits`. `None` is unlimited.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct RateLimits {
    pub upload_bps: Option<u32>,
    pub download_bps: Option<u32>,
    pub peer_limit: Option<u64>,
    pub concurrent_init_limit: Option<u64>,
}

/// `GET /speed/alt`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct AltSpeedStatus {
    pub enabled: bool,
    pub config: AltSpeedConfig,
    #[serde(default)]
    pub schedule: Option<AltSpeedSchedule>,
}

/// Alternative rates in bytes per second. `None` is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, Default)]
pub struct AltSpeedConfig {
    pub download_rate: Option<u64>,
    pub upload_rate: Option<u64>,
}

/// `GET /speed/schedule`. Minutes from local midnight; days is a bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, Default)]
pub struct AltSpeedSchedule {
    pub enabled: bool,
    #[serde(default)]
    pub start_minutes: u32,
    #[serde(default)]
    pub end_minutes: u32,
    #[serde(default)]
    pub days: u8,
}

/// `GET /torrents/seed_limits`. `None` disables that limit.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, Default)]
pub struct SeedLimits {
    pub ratio_limit: Option<f64>,
    pub time_limit_secs: Option<u64>,
    /// What to do at the limit. `None` means stop (globally) or "inherit".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ShareLimitAction>,
}

/// What happens to a seed that reaches its share limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShareLimitAction {
    #[default]
    Stop,
    Remove,
    RemoveWithFiles,
    SuperSeed,
}

impl ShareLimitAction {
    pub const ALL: [Self; 4] = [
        Self::Stop,
        Self::Remove,
        Self::RemoveWithFiles,
        Self::SuperSeed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stop => "Stop torrent",
            Self::Remove => "Remove torrent",
            Self::RemoveWithFiles => "Remove torrent and its files",
            Self::SuperSeed => "Enable super seeding",
        }
    }
}

/// Query options for `POST /torrents` beyond the source itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddParams {
    /// `output_folder`. Blank is omitted.
    pub save_path: Option<String>,
    /// `paused=true`.
    pub paused: bool,
    /// `only_files`: the file indices to download. `None` downloads every file.
    pub only_files: Option<Vec<usize>>,
    /// `list_only=true`: read the metadata and file list without adding.
    pub list_only: bool,
    /// `category`. Blank is omitted.
    pub category: Option<String>,
    /// `sequential_download=true`: download pieces in order.
    pub sequential_download: bool,
    /// `first_last_piece_priority=true`: each file's first and last piece first.
    pub first_last_piece_priority: bool,
    /// `content_layout`. `None` keeps the daemon's default (`Original`).
    pub content_layout: Option<ContentLayout>,
}

/// Where an added torrent's payload goes under the save path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContentLayout {
    /// Multi-file torrents get their own folder; single files do not.
    #[default]
    Original,
    /// Every torrent gets its own folder.
    Subfolder,
    /// No torrent folder: files go straight into the save path.
    NoSubfolder,
}

impl ContentLayout {
    /// The wire value of `content_layout`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Subfolder => "Subfolder",
            Self::NoSubfolder => "NoSubfolder",
        }
    }
}

/// Reply of `POST /torrents`. `id` is absent for a `list_only` preview.
/// An empty reply reads as the default.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct AddedTorrent {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub details: Option<Torrent>,
}

/// Everything the settings tabs read, in one round trip.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SettingsSnapshot {
    pub downloads: DownloadsConfig,
    pub advanced: AdvancedConfig,
    pub network: NetworkConfig,
    pub proxy: ProxyConfig,
    pub ip_filter: IpFilterConfig,
    pub folders: FoldersConfig,
    pub limits: RateLimits,
    pub alt: AltSpeedStatus,
    pub schedule: AltSpeedSchedule,
    pub seed_limits: SeedLimits,
    pub on_complete: OnCompleteConfig,
    pub queue: QueueConfig,
    pub watch_folders: Vec<WatchFolder>,
}

/// `GET /rss/feeds`. Unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct RssFeed {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub enabled: bool,
}

/// `GET /rss/items`. A missing download URL cannot be fetched.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct RssItem {
    pub id: String,
    #[serde(default)]
    pub feed_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub downloaded: bool,
}

/// `GET /rss/rules`. An auto-download rule; it applies to the named feeds.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct RssRule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub feed_names: Vec<String>,
    #[serde(default)]
    pub category: Option<String>,
    /// 0 low, 1 normal, 2 high, 3 force.
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub match_regex: String,
    #[serde(default)]
    pub enabled: bool,
    /// Skip episodes already downloaded. A daemon that predates the setting
    /// always does, so a missing field reads as on.
    #[serde(default = "rule_tracks_episodes")]
    pub track_episodes: bool,
}

fn rule_tracks_episodes() -> bool {
    true
}

/// `GET /rss/rules/{id}/episodes`. One episode a rule matched, newest first.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct RssRuleEpisode {
    #[serde(default)]
    pub show: String,
    #[serde(default)]
    pub season: u32,
    #[serde(default)]
    pub episode: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub matched_at: String,
    #[serde(default)]
    pub torrent_id: Option<u64>,
}

/// Body of `POST /rss/rules` and `PUT /rss/rules/{id}`. The daemon compiles
/// `match_regex` and answers 400 with the reason when it does not.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct RssRuleBody {
    pub name: String,
    pub feed_names: Vec<String>,
    pub category: Option<String>,
    pub priority: i32,
    pub match_regex: String,
    pub enabled: bool,
    pub track_episodes: bool,
}

/// `GET` and `POST /rss/settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct RssSettings {
    /// Feed items the daemon keeps, 100 to 100000.
    pub rss_history_limit: usize,
    /// Combine RSS items from different feeds when their torrent or magnet hash matches.
    #[serde(default)]
    pub combine_duplicate_items: bool,
}

/// `GET /indexarr/config`. The daemon never returns the API key itself.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
pub struct IndexarrConfig {
    pub enabled: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub api_key_set: bool,
}

/// `POST /indexarr/config`. `None` keeps the current value and `""` clears it.
/// Holds the API key, so it has no `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Default)]
pub struct IndexarrConfigUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

/// `GET /rust_log`.
#[derive(Deserialize)]
pub(crate) struct LogFilter {
    pub filter: String,
}

/// Feeds, items and rules the RSS screen shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RssSnapshot {
    pub feeds: Vec<RssFeed>,
    pub items: Vec<RssItem>,
    pub rules: Vec<RssRule>,
}

/// One entry of `GET /torrents/categories`. A `None` limit means "use the global limit".
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
pub struct Category {
    pub name: String,
    #[serde(default)]
    pub save_path: Option<String>,
    /// Incomplete-download directory for the category's torrents.
    #[serde(default)]
    pub download_path: Option<String>,
    #[serde(default)]
    pub ratio_limit: Option<f64>,
    #[serde(default, deserialize_with = "secs_or_duration")]
    pub seeding_time_limit: Option<u64>,
    #[serde(default, deserialize_with = "secs_or_duration")]
    pub inactive_seeding_time_limit: Option<u64>,
    #[serde(default)]
    pub share_limit_action: Option<ShareLimitAction>,
}

/// The daemon serialises a `Duration` as `{secs, nanos}`; accept a bare number of seconds too.
fn secs_or_duration<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Secs(u64),
        Duration { secs: u64 },
    }
    Ok(Option::<Wire>::deserialize(d)?.map(|w| match w {
        Wire::Secs(secs) | Wire::Duration { secs } => secs,
    }))
}

/// Body of `POST /torrents/categories`, which creates or edits a category. `None` limits are
/// left out of the body, so the category follows the global limit.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct CategoryBody {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seeding_time_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_seeding_time_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_limit_action: Option<ShareLimitAction>,
}

/// Validated category share limits; every field blank means "use global".
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CategoryLimits {
    pub ratio: Option<f64>,
    pub seeding_minutes: Option<u64>,
    pub inactive_minutes: Option<u64>,
    /// `None` follows the global action.
    pub action: Option<ShareLimitAction>,
}

impl CategoryLimits {
    /// Parse the three text fields. Blank means unset; otherwise ratio must be a finite
    /// number >= 0 and the times whole minutes.
    pub fn parse(ratio: &str, seeding: &str, inactive: &str) -> Result<Self, String> {
        let ratio = ratio.trim();
        let ratio = if ratio.is_empty() {
            None
        } else {
            let v: f64 = ratio
                .parse()
                .map_err(|_| "Ratio limit must be a number.".to_owned())?;
            if !v.is_finite() || v < 0.0 {
                return Err("Ratio limit must be 0 or more.".to_owned());
            }
            Some(v)
        };
        let minutes = |text: &str, what: &str| -> Result<Option<u64>, String> {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            text.parse::<u64>()
                .ok()
                .filter(|m| m.checked_mul(60).is_some())
                .map(Some)
                .ok_or_else(|| format!("{what} must be a whole number of minutes."))
        };
        Ok(Self {
            ratio,
            seeding_minutes: minutes(seeding, "Seeding time limit")?,
            inactive_minutes: minutes(inactive, "Inactive seeding time limit")?,
            action: None,
        })
    }

    pub fn into_body(self, name: &str, save_path: Option<String>) -> CategoryBody {
        CategoryBody {
            name: name.to_owned(),
            save_path,
            download_path: None,
            ratio_limit: self.ratio,
            seeding_time_limit: self.seeding_minutes.map(|m| m * 60),
            inactive_seeding_time_limit: self.inactive_minutes.map(|m| m * 60),
            share_limit_action: self.action,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OnCompleteConfig {
    #[serde(default)]
    pub auto_extract: bool,
    #[serde(default)]
    pub extract_to_subfolder: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Program run directly (no shell) on completion, with `args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Run when a torrent is added.
    #[serde(default, skip_serializing_if = "HookActionConfig::is_empty")]
    pub on_added: HookActionConfig,
    /// Run when a torrent is removed.
    #[serde(default, skip_serializing_if = "HookActionConfig::is_empty")]
    pub on_removed: HookActionConfig,
}

/// One event's program and/or webhook inside [`OnCompleteConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HookActionConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
}

impl HookActionConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Connection state of one autobrr IRC network (`GET /autobrr/networks/status`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
pub struct AutobrrNetworkStatus {
    pub network_id: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub joined: Vec<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_line_at: Option<i64>,
}

/// A parsed announce, as the daemon reports it.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct AutobrrRelease {
    pub indexer_id: String,
    pub indexer_name: String,
    pub channel: String,
    pub name: String,
    pub category: Option<String>,
    pub size: Option<u64>,
    pub uploader: Option<String>,
    pub tags: Vec<String>,
    pub freeleech: bool,
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub codec: Option<String>,
    pub hdr: Vec<String>,
    pub group: Option<String>,
    pub year: Option<u16>,
}

/// Why one filter did or did not take a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct AutobrrVerdict {
    pub filter_id: String,
    pub filter_name: String,
    pub matched: bool,
    pub reasons: Vec<String>,
}

/// One entry of the release history / live feed (`GET /autobrr/releases`).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct AutobrrEvent {
    pub id: i64,
    /// Unix seconds.
    pub at: i64,
    /// `grabbed`, `rejected`, `error` or `dry_run`.
    pub status: String,
    pub release: AutobrrRelease,
    pub filter_id: Option<String>,
    pub filter_name: Option<String>,
    pub verdicts: Vec<AutobrrVerdict>,
    pub error: Option<String>,
    pub torrent_id: Option<u64>,
}

impl AutobrrEvent {
    /// One line on why the release was grabbed or rejected.
    #[must_use]
    pub fn reason(&self) -> String {
        match self.status.as_str() {
            "grabbed" | "dry_run" => format!(
                "matched {}",
                self.filter_name.as_deref().unwrap_or("a filter")
            ),
            "error" => self.error.clone().unwrap_or_else(|| "grab failed".into()),
            _ if self.verdicts.is_empty() => "no filters".into(),
            _ => self
                .verdicts
                .iter()
                .map(|v| format!("{}: {}", v.filter_name, v.reasons.join(", ")))
                .collect::<Vec<_>>()
                .join("; "),
        }
    }
}

/// The daemon's reply to `POST /autobrr/filters/test`.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct AutobrrFilterTest {
    pub release: AutobrrRelease,
    pub verdict: AutobrrVerdict,
}
