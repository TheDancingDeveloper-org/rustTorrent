//! Settings screen: six tabs (General, Connection, Speed, Folders, Seeding,
//! Advanced, plus the app-side Web UI and Desktop) behind a horizontal tab
//! strip, grouped into section cards, bound to a [`SettingsDraft`] that mirrors
//! the daemon's `SettingsSnapshot`.
//!
//! Load and save run on the bridge's tokio runtime; the UI thread only sets a
//! flag and awaits the reply in a gpui task. [`SettingsDraft::changes`] builds
//! the [`SettingsChanges`] that carries only the sections the user edited.
//! Listen address, port and the DHT/LSD/UPnP switches are saved for the next
//! start and never change the running process; the screen says so after a save.
//! The encryption mode is the exception: it applies to new connections at once
//! and is saved too.
//! The proxy section, read-only peer exchange and "Use startup flags" reset
//! follow the settings behaviour of the previous client.

use std::collections::BTreeMap;
use std::str::FromStr;

use fluent_core::{ColorScheme as Colors, ThemeProvider as _};
use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{
    Button, ButtonAppearance, Field, FieldValidationState, Label, LabelSize, Switch, TextInput,
};
use gpui::{
    App, AsyncApp, ClickEvent, Context, Div, Entity, IntoElement, Render, SharedString, Task,
    WeakEntity, Window, div, prelude::*, px,
};
use rtbit_client::{
    AdvancedConfig, AltSpeedConfig, AltSpeedSchedule, BindLinkState, BindStatus,
    CONCURRENT_INIT_LIMIT_MAX, CONCURRENT_INIT_LIMIT_MIN, CONCURRENT_RECHECK_LIMIT_MAX,
    CONCURRENT_RECHECK_LIMIT_MIN, CONNECT_TIMEOUT_SECS_MAX, CONNECT_TIMEOUT_SECS_MIN, Client,
    DownloadsConfig, EncryptionMode, Error, FASTRESUME_VALIDATION_DENOM_MAX,
    FASTRESUME_VALIDATION_DENOM_MIN, FoldersConfig, HookActionConfig, IpFilterConfig,
    KEEP_ALIVE_SECS_MAX, KEEP_ALIVE_SECS_MIN, MAGNET_RESOLUTION_TIMEOUT_SECS_MAX,
    MAGNET_RESOLUTION_TIMEOUT_SECS_MIN, MAX_CONCURRENT_HANDSHAKES_MAX,
    MAX_CONCURRENT_HANDSHAKES_MIN, MixedMode, NetworkConfig, NetworkInterface, NetworkSettings,
    OnCompleteConfig, PEER_LIMIT_MAX, PEER_LIMIT_MIN, PeerTransport, ProxyConfig, QueueConfig,
    READ_WRITE_TIMEOUT_SECS_MAX, READ_WRITE_TIMEOUT_SECS_MIN, RECHECK_READ_MIBPS_MAX,
    RECHECK_READ_MIBPS_MIN, RateLimits, SeedLimits, SettingsSnapshot, ShareLimitAction,
    UPLOAD_SLOTS_MAX, UPLOAD_SLOTS_MIN, WatchFileAction, WatchFolder,
};
use rtbit_ui_core::{SettingsChanges, format, map_error};

use crate::widgets::sidebar::muted;

use crate::bridge::{Bridge, SharedClient};

/// Which tab is open. Ids are the nav item ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Connection,
    Speed,
    Folders,
    /// Excluded names, auto trackers, add to top of queue (WI-5548).
    Downloads,
    /// Active download and seed limits (WI-5548).
    Queueing,
    /// Watched folders and their add options (WI-5548).
    WatchFolders,
    Seeding,
    Advanced,
    /// The managed daemon's Web UI / remote access (WI-5412). App-side, not a daemon setting.
    WebUi,
    /// Tray and start at login (WI-5412). App-side.
    Desktop,
}

impl SettingsTab {
    const ALL: [(Self, &'static str, &'static str); 11] = [
        (Self::General, "general", "General"),
        (Self::Connection, "connection", "Connection"),
        (Self::Speed, "speed", "Speed"),
        (Self::Folders, "folders", "Folders"),
        (Self::Downloads, "downloads", "Downloads"),
        (Self::Queueing, "queueing", "Queueing"),
        (Self::WatchFolders, "watch-folders", "Watch folders"),
        (Self::Seeding, "seeding", "Seeding"),
        (Self::Advanced, "advanced", "Advanced"),
        (Self::WebUi, "web-ui", "Web UI / remote access"),
        (Self::Desktop, "desktop", "Desktop"),
    ];

    /// App-side tabs save on their own; the daemon form's Save button is hidden there.
    #[must_use]
    pub fn is_app_side(self) -> bool {
        matches!(self, Self::WebUi | Self::Desktop)
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(_, nav, _)| *nav == id)
            .map(|(tab, _, _)| *tab)
    }
}

const PORT_ERROR: &str = "Enter a port from 1 to 65535.";
const FOLDER_ERROR: &str = "Download folder is required.";
const RESTART_NOTICE: &str = "Saved. Restart to apply.";
const UNSAVED_NOTICE: &str = "Unsaved changes";
const SAVED_STATE: &str = "All changes saved.";
const REVERTED_NOTICE: &str = "Changes reverted.";

/// The caption under an Advanced field: its caps, and what blank means.
fn range_caption(min: u64, max: u64) -> String {
    format!("Allowed {min}-{max}, blank = default")
}

/// Editable copy of the settings. Strings so a half-typed number is not lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsDraft {
    pub incomplete_suffix: bool,
    pub connect_timeout: String,
    pub read_write_timeout: String,
    pub keep_alive: String,
    pub upload_slots: String,
    pub magnet_timeout: String,
    pub max_handshakes: String,
    pub fastresume_denom: String,
    pub listen_ip: String,
    pub listen_port: String,
    pub dht: bool,
    pub lsd: bool,
    pub upnp: bool,
    /// Peer protocol encryption. A change applies to new connections only.
    pub encryption: EncryptionMode,
    /// TCP, uTP or both. Applies at the next start.
    pub peer_transport: PeerTransport,
    /// How TCP and uTP peers share the rate limits. Applies at once.
    pub mixed_mode: MixedMode,
    /// Anonymous mode. Like `encryption` it applies at once.
    pub anonymous_mode: bool,
    /// Interface peer, tracker and DHT traffic is bound to. Blank = any.
    /// Applies at once (the daemon restarts its listener and DHT on it).
    pub bind_device: String,
    /// Listener address to bind to. Blank = any. Applies at once.
    pub bind_address: String,
    /// Read-only: peer exchange is always on in the daemon.
    pub pex: bool,
    /// The saved proxy URL, shown read-only. The daemon has already masked the password.
    pub proxy_shown: String,
    /// A new proxy URL. Empty means "leave the saved proxy alone".
    pub proxy_edit: String,
    pub clear_proxy: bool,
    pub ip_filter: String,
    pub download_folder: String,
    pub completed_folder: String,
    pub incomplete_folder: String,
    pub download_bps: String,
    pub upload_bps: String,
    pub peer_limit: String,
    pub init_limit: String,
    pub alt_enabled: bool,
    pub alt_down: String,
    pub alt_up: String,
    pub concurrent_recheck_limit: String,
    pub recheck_read_mibps: String,
    pub schedule_enabled: bool,
    pub schedule_start: String,
    pub schedule_end: String,
    pub schedule_days: u8,
    pub ratio_limit: String,
    pub seed_minutes: String,
    /// What happens when a seed limit is reached.
    pub share_action: ShareLimitAction,
    pub auto_extract: bool,
    pub extract_to_subfolder: bool,
    pub on_complete_command: String,
    pub on_complete_webhook: String,
    pub on_added_command: String,
    pub on_added_webhook: String,
    pub on_removed_command: String,
    pub on_removed_webhook: String,
    /// Comma-separated glob patterns.
    pub excluded_names: String,
    /// Tracker URLs separated by spaces, commas or new lines.
    pub auto_trackers: String,
    pub add_to_top: bool,
    /// Blank = unlimited.
    pub max_active_downloads: String,
    pub max_active_seeds: String,
    /// The edited watch folder list; new entries have id 0.
    pub watch_folders: Vec<WatchFolder>,
}

impl SettingsDraft {
    /// Fill the fields from a daemon read. A blank number means "engine default" or "off".
    pub fn from_snapshot(snap: &SettingsSnapshot) -> Self {
        let net = NetworkStart::of(&snap.network);
        Self {
            incomplete_suffix: snap.downloads.incomplete_file_suffix,
            connect_timeout: opt_num(snap.advanced.connect_timeout_secs),
            read_write_timeout: opt_num(snap.advanced.read_write_timeout_secs),
            keep_alive: opt_num(snap.advanced.keep_alive_secs),
            upload_slots: opt_num(snap.advanced.upload_slots),
            magnet_timeout: opt_num(snap.advanced.magnet_resolution_timeout_secs),
            max_handshakes: opt_num(snap.advanced.max_concurrent_handshakes),
            fastresume_denom: opt_num(snap.advanced.fastresume_validation_denom),
            listen_ip: net.listen_ip,
            listen_port: net.listen_port,
            dht: net.dht,
            lsd: net.lsd,
            upnp: net.upnp,
            encryption: net.encryption,
            peer_transport: net.peer_transport,
            mixed_mode: net.mixed_mode,
            anonymous_mode: net.anonymous_mode,
            bind_device: snap.network.bind_device.clone().unwrap_or_default(),
            bind_address: snap.network.bind_address.clone().unwrap_or_default(),
            pex: snap.network.pex_enabled,
            proxy_shown: snap.proxy.proxy_url.clone().unwrap_or_default(),
            proxy_edit: String::new(),
            clear_proxy: false,
            ip_filter: snap.ip_filter.filter.clone(),
            download_folder: snap.folders.download_folder.clone(),
            completed_folder: snap.folders.completed_folder.clone().unwrap_or_default(),
            incomplete_folder: snap.folders.incomplete_folder.clone().unwrap_or_default(),
            download_bps: opt_num(snap.limits.download_bps),
            upload_bps: opt_num(snap.limits.upload_bps),
            peer_limit: opt_num(snap.limits.peer_limit),
            init_limit: opt_num(snap.limits.concurrent_init_limit),
            concurrent_recheck_limit: opt_num(snap.advanced.concurrent_recheck_limit),
            recheck_read_mibps: opt_num(snap.advanced.recheck_read_mibps),
            alt_enabled: snap.alt.enabled,
            alt_down: opt_num(snap.alt.config.download_rate),
            alt_up: opt_num(snap.alt.config.upload_rate),
            schedule_enabled: snap.schedule.enabled,
            schedule_start: format::minutes_to_hhmm(snap.schedule.start_minutes),
            schedule_end: format::minutes_to_hhmm(snap.schedule.end_minutes),
            schedule_days: snap.schedule.days,
            ratio_limit: snap
                .seed_limits
                .ratio_limit
                .map(|n| n.to_string())
                .unwrap_or_default(),
            seed_minutes: snap
                .seed_limits
                .time_limit_secs
                .map(|secs| (secs / 60).to_string())
                .unwrap_or_default(),
            share_action: snap.seed_limits.action.unwrap_or_default(),
            auto_extract: snap.on_complete.auto_extract,
            extract_to_subfolder: snap.on_complete.extract_to_subfolder,
            on_complete_command: snap.on_complete.command.clone().unwrap_or_default(),
            on_complete_webhook: snap.on_complete.webhook_url.clone().unwrap_or_default(),
            on_added_command: snap
                .on_complete
                .on_added
                .command
                .clone()
                .unwrap_or_default(),
            on_added_webhook: snap
                .on_complete
                .on_added
                .webhook_url
                .clone()
                .unwrap_or_default(),
            on_removed_command: snap
                .on_complete
                .on_removed
                .command
                .clone()
                .unwrap_or_default(),
            on_removed_webhook: snap
                .on_complete
                .on_removed
                .webhook_url
                .clone()
                .unwrap_or_default(),
            excluded_names: snap.downloads.excluded_file_names.join(", "),
            auto_trackers: snap.downloads.auto_trackers.join("\n"),
            add_to_top: snap.downloads.add_to_top_of_queue,
            max_active_downloads: opt_num(snap.queue.max_active_downloads),
            max_active_seeds: opt_num(snap.queue.max_active_seeds),
            watch_folders: snap.watch_folders.clone(),
        }
    }

    /// Per-field validation messages, keyed by field name. Empty when the draft is valid.
    pub fn errors(&self) -> BTreeMap<&'static str, String> {
        let checks: [(&'static str, Option<String>); 27] = [
            (
                "max_active_downloads",
                range_error(
                    &self.max_active_downloads,
                    "Active downloads",
                    1,
                    QUEUE_LIMIT_MAX,
                ),
            ),
            (
                "max_active_seeds",
                range_error(&self.max_active_seeds, "Active seeds", 1, QUEUE_LIMIT_MAX),
            ),
            (
                "auto_trackers",
                split_trackers(&self.auto_trackers)
                    .iter()
                    .find(|t| !is_tracker_url(t))
                    .map(|t| format!("Not a tracker URL: {t}")),
            ),
            (
                "connect_timeout",
                range_error(
                    &self.connect_timeout,
                    "Connect timeout",
                    CONNECT_TIMEOUT_SECS_MIN,
                    CONNECT_TIMEOUT_SECS_MAX,
                ),
            ),
            (
                "read_write_timeout",
                range_error(
                    &self.read_write_timeout,
                    "Read/write timeout",
                    READ_WRITE_TIMEOUT_SECS_MIN,
                    READ_WRITE_TIMEOUT_SECS_MAX,
                ),
            ),
            (
                "keep_alive",
                range_error(
                    &self.keep_alive,
                    "Keep-alive",
                    KEEP_ALIVE_SECS_MIN,
                    KEEP_ALIVE_SECS_MAX,
                ),
            ),
            (
                "upload_slots",
                range_error(
                    &self.upload_slots,
                    "Upload slots",
                    UPLOAD_SLOTS_MIN,
                    UPLOAD_SLOTS_MAX,
                ),
            ),
            (
                "magnet_timeout",
                range_error(
                    &self.magnet_timeout,
                    "Magnet resolution timeout",
                    MAGNET_RESOLUTION_TIMEOUT_SECS_MIN,
                    MAGNET_RESOLUTION_TIMEOUT_SECS_MAX,
                ),
            ),
            (
                "max_handshakes",
                range_error(
                    &self.max_handshakes,
                    "Concurrent handshakes",
                    MAX_CONCURRENT_HANDSHAKES_MIN,
                    MAX_CONCURRENT_HANDSHAKES_MAX,
                ),
            ),
            (
                "fastresume_denom",
                range_error(
                    &self.fastresume_denom,
                    "Fastresume validation",
                    FASTRESUME_VALIDATION_DENOM_MIN,
                    FASTRESUME_VALIDATION_DENOM_MAX,
                ),
            ),
            (
                "listen_ip",
                listen_ip_error(&self.listen_ip).map(str::to_owned),
            ),
            (
                "bind_address",
                listen_ip_error(&self.bind_address).map(str::to_owned),
            ),
            (
                "listen_port",
                parse_port(&self.listen_port)
                    .is_none()
                    .then(|| PORT_ERROR.to_owned()),
            ),
            (
                "download_folder",
                self.download_folder
                    .trim()
                    .is_empty()
                    .then(|| FOLDER_ERROR.to_owned()),
            ),
            (
                "download_bps",
                parse_error::<u32>(&self.download_bps, "Download limit"),
            ),
            (
                "upload_bps",
                parse_error::<u32>(&self.upload_bps, "Upload limit"),
            ),
            (
                "peer_limit",
                range_error(
                    &self.peer_limit,
                    "Peer limit",
                    PEER_LIMIT_MIN,
                    PEER_LIMIT_MAX,
                ),
            ),
            (
                "init_limit",
                range_error(
                    &self.init_limit,
                    "Connection limit",
                    CONCURRENT_INIT_LIMIT_MIN,
                    CONCURRENT_INIT_LIMIT_MAX,
                ),
            ),
            (
                "alt_down",
                parse_error::<u64>(&self.alt_down, "Alternative download"),
            ),
            (
                "alt_up",
                parse_error::<u64>(&self.alt_up, "Alternative upload"),
            ),
            (
                "concurrent_recheck_limit",
                range_error(
                    &self.concurrent_recheck_limit,
                    "Recheck concurrency",
                    CONCURRENT_RECHECK_LIMIT_MIN,
                    CONCURRENT_RECHECK_LIMIT_MAX,
                ),
            ),
            (
                "recheck_read_mibps",
                range_error(
                    &self.recheck_read_mibps,
                    "Recheck read cap",
                    RECHECK_READ_MIBPS_MIN,
                    RECHECK_READ_MIBPS_MAX,
                ),
            ),
            (
                "schedule_start",
                hhmm_error(&self.schedule_start, "Schedule start"),
            ),
            (
                "schedule_end",
                hhmm_error(&self.schedule_end, "Schedule end"),
            ),
            ("ratio_limit", parse_opt_f64(&self.ratio_limit).err()),
            (
                "seed_minutes",
                parse_error::<u64>(&self.seed_minutes, "Seed time"),
            ),
            ("schedule_enabled", None),
        ];
        checks
            .into_iter()
            .filter_map(|(key, err)| err.map(|msg| (key, msg)))
            .collect()
    }

    /// The sections that differ from `base`, ready to post. Empty when nothing changed.
    pub fn changes(&self, base: &SettingsSnapshot) -> Result<SettingsChanges, String> {
        if let Some((_, msg)) = self.errors().into_iter().next() {
            return Err(msg);
        }
        let mut out = SettingsChanges::default();

        let downloads = DownloadsConfig {
            incomplete_file_suffix: self.incomplete_suffix,
            excluded_file_names: split_names(&self.excluded_names),
            auto_trackers: split_trackers(&self.auto_trackers),
            add_to_top_of_queue: self.add_to_top,
        };
        if downloads != base.downloads {
            out.downloads = Some(downloads);
        }

        let queue = QueueConfig {
            max_active_downloads: parse_opt(&self.max_active_downloads, "Active downloads")?,
            max_active_seeds: parse_opt(&self.max_active_seeds, "Active seeds")?,
            ..base.queue
        };
        if queue != base.queue {
            out.queue = Some(queue);
        }

        if self.watch_folders != base.watch_folders {
            out.watch_folders = Some((base.watch_folders.clone(), self.watch_folders.clone()));
        }

        // Peer limit and connection limit are edited on this tab but belong to the
        // limits route (POST /torrents/limits), so this body never sets them: both
        // sides are built from the fields this screen owns plus the default.
        let advanced = AdvancedConfig {
            connect_timeout_secs: parse_opt(&self.connect_timeout, "Connect timeout")?,
            read_write_timeout_secs: parse_opt(&self.read_write_timeout, "Read/write timeout")?,
            keep_alive_secs: parse_opt(&self.keep_alive, "Keep-alive")?,
            upload_slots: parse_opt(&self.upload_slots, "Upload slots")?,
            magnet_resolution_timeout_secs: parse_opt(
                &self.magnet_timeout,
                "Magnet resolution timeout",
            )?,
            max_concurrent_handshakes: parse_opt(&self.max_handshakes, "Concurrent handshakes")?,
            fastresume_validation_denom: parse_opt(
                &self.fastresume_denom,
                "Fastresume validation",
            )?,
            concurrent_recheck_limit: parse_opt(
                &self.concurrent_recheck_limit,
                "Recheck concurrency",
            )?,
            recheck_read_mibps: parse_opt(&self.recheck_read_mibps, "Recheck read cap")?,
        };
        let shown = AdvancedConfig {
            connect_timeout_secs: base.advanced.connect_timeout_secs,
            read_write_timeout_secs: base.advanced.read_write_timeout_secs,
            keep_alive_secs: base.advanced.keep_alive_secs,
            upload_slots: base.advanced.upload_slots,
            magnet_resolution_timeout_secs: base.advanced.magnet_resolution_timeout_secs,
            max_concurrent_handshakes: base.advanced.max_concurrent_handshakes,
            fastresume_validation_denom: base.advanced.fastresume_validation_denom,
            concurrent_recheck_limit: base.advanced.concurrent_recheck_limit,
            recheck_read_mibps: base.advanced.recheck_read_mibps,
        };
        if advanced != shown {
            out.advanced = Some(advanced);
        }

        if base.network.can_save {
            let shown = NetworkStart::of(&base.network);
            let edited = NetworkStart {
                listen_ip: self.listen_ip.clone(),
                listen_port: self.listen_port.clone(),
                upnp: self.upnp,
                dht: self.dht,
                lsd: self.lsd,
                encryption: shown.encryption,
                peer_transport: self.peer_transport,
                mixed_mode: shown.mixed_mode,
                anonymous_mode: shown.anonymous_mode,
            };
            let encryption =
                (self.encryption != shown.encryption).then(|| self.encryption.as_str().to_owned());
            let mixed_mode =
                (self.mixed_mode != shown.mixed_mode).then(|| self.mixed_mode.as_str().to_owned());
            let anonymous_mode =
                (self.anonymous_mode != shown.anonymous_mode).then_some(self.anonymous_mode);
            if edited != shown {
                let mut body = network_body(&edited, &base.network)?;
                body.encryption = encryption;
                body.mixed_mode = mixed_mode;
                body.anonymous_mode = anonymous_mode;
                out.network = Some(body);
            } else if encryption.is_some() || mixed_mode.is_some() || anonymous_mode.is_some() {
                // Only settings that apply at once changed: send them alone,
                // so nothing else is saved and no restart is asked for.
                out.network = Some(NetworkSettings {
                    encryption,
                    mixed_mode,
                    anonymous_mode,
                    ..NetworkSettings::default()
                });
            }
        }

        // The interface binding applies at once and does not need the
        // daemon to save anything, so it is sent even without persistence.
        let bind_device = self.bind_device.trim();
        let bind_address = self.bind_address.trim();
        let device_changed = bind_device != base.network.bind_device.as_deref().unwrap_or("");
        let address_changed = bind_address != base.network.bind_address.as_deref().unwrap_or("");
        if device_changed || address_changed {
            let body = out.network.get_or_insert_with(NetworkSettings::default);
            body.bind_device = device_changed.then(|| bind_device.to_owned());
            body.bind_address = address_changed.then(|| bind_address.to_owned());
        }

        if self.clear_proxy {
            out.proxy = Some(ProxyConfig { proxy_url: None });
        } else if !self.proxy_edit.trim().is_empty() {
            out.proxy = Some(ProxyConfig {
                proxy_url: Some(self.proxy_edit.trim().to_owned()),
            });
        }

        let filter = IpFilterConfig {
            filter: self.ip_filter.clone(),
        };
        if filter != base.ip_filter {
            out.ip_filter = Some(filter);
        }

        let folders = FoldersConfig {
            download_folder: self.download_folder.trim().to_owned(),
            completed_folder: non_empty(&self.completed_folder),
            incomplete_folder: non_empty(&self.incomplete_folder),
            auto_tmm_default: base.folders.auto_tmm_default,
        };
        if folders != base.folders {
            out.folders = Some(folders);
        }

        let limits = RateLimits {
            download_bps: parse_opt(&self.download_bps, "Download limit")?,
            upload_bps: parse_opt(&self.upload_bps, "Upload limit")?,
            peer_limit: parse_opt(&self.peer_limit, "Peer limit")?,
            concurrent_init_limit: parse_opt(&self.init_limit, "Connection limit")?,
        };
        if limits != base.limits {
            out.limits = Some(limits);
        }

        if self.alt_enabled != base.alt.enabled {
            out.alt_enabled = Some(self.alt_enabled);
        }
        let alt = AltSpeedConfig {
            download_rate: parse_opt(&self.alt_down, "Alternative download")?,
            upload_rate: parse_opt(&self.alt_up, "Alternative upload")?,
        };
        if alt != base.alt.config {
            out.alt_config = Some(alt);
        }
        let schedule = AltSpeedSchedule {
            enabled: self.schedule_enabled,
            start_minutes: format::hhmm_to_minutes(&self.schedule_start)
                .ok_or_else(|| "Schedule start must be HH:MM.".to_owned())?,
            end_minutes: format::hhmm_to_minutes(&self.schedule_end)
                .ok_or_else(|| "Schedule end must be HH:MM.".to_owned())?,
            days: self.schedule_days,
        };
        if schedule != base.schedule {
            out.schedule = Some(schedule);
        }

        let seed = SeedLimits {
            ratio_limit: parse_opt_f64(&self.ratio_limit)?,
            time_limit_secs: parse_opt::<u64>(&self.seed_minutes, "Seed time")?.map(|m| m * 60),
            // Stop is the default; send it as unset so an unchanged form diffs clean.
            action: match (self.share_action, base.seed_limits.action) {
                (ShareLimitAction::Stop, None) => None,
                (action, _) => Some(action),
            },
        };
        if seed != base.seed_limits {
            out.seed_limits = Some(seed);
        }

        // Program/args forms are set through the API or config file; keep them.
        let on_complete = OnCompleteConfig {
            auto_extract: self.auto_extract,
            extract_to_subfolder: self.extract_to_subfolder,
            command: non_empty(&self.on_complete_command),
            webhook_url: non_empty(&self.on_complete_webhook),
            on_added: HookActionConfig {
                command: non_empty(&self.on_added_command),
                webhook_url: non_empty(&self.on_added_webhook),
                ..base.on_complete.on_added.clone()
            },
            on_removed: HookActionConfig {
                command: non_empty(&self.on_removed_command),
                webhook_url: non_empty(&self.on_removed_webhook),
                ..base.on_complete.on_removed.clone()
            },
            ..base.on_complete.clone()
        };
        if on_complete != base.on_complete {
            out.on_complete = Some(on_complete);
        }
        Ok(out)
    }
}

/// Largest queue limit the daemon accepts.
const QUEUE_LIMIT_MAX: u64 = 10_000;

/// Comma-separated patterns, trimmed, blanks dropped.
fn split_names(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Tracker URLs separated by whitespace or commas.
fn split_trackers(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_tracker_url(text: &str) -> bool {
    ["http://", "https://", "udp://"]
        .iter()
        .any(|p| text.len() > p.len() && text.to_ascii_lowercase().starts_with(p))
}

/// The network form's fields as they start: a saved value, else what is running.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NetworkStart {
    listen_ip: String,
    listen_port: String,
    upnp: bool,
    dht: bool,
    lsd: bool,
    /// Compared apart from the rest: it applies at once, the others at the next start.
    encryption: EncryptionMode,
    /// Applies at the next start, like the address and port.
    peer_transport: PeerTransport,
    /// Compared apart from the rest, like `encryption`.
    mixed_mode: MixedMode,
    /// Compared apart, like `encryption`.
    anonymous_mode: bool,
}

impl NetworkStart {
    fn of(net: &NetworkConfig) -> Self {
        let pending = net.pending.clone().unwrap_or_default();
        Self {
            listen_ip: pending
                .listen_ip
                .or_else(|| net.listen_ip.clone())
                .unwrap_or_default(),
            listen_port: pending
                .listen_port
                .or(net.listen_port)
                .map(|p| p.to_string())
                .unwrap_or_default(),
            upnp: pending.upnp_port_forward.unwrap_or(net.upnp_port_forward),
            dht: pending.dht_enabled.unwrap_or(net.dht_enabled),
            lsd: pending.lsd_enabled.unwrap_or(net.lsd_enabled),
            encryption: pending
                .encryption
                .as_deref()
                .or(net.encryption.as_deref())
                .and_then(EncryptionMode::parse)
                .unwrap_or_default(),
            peer_transport: pending
                .peer_transport
                .as_deref()
                .or(net.peer_transport.as_deref())
                .and_then(PeerTransport::parse)
                .unwrap_or_default(),
            mixed_mode: pending
                .mixed_mode
                .as_deref()
                .or(net.mixed_mode.as_deref())
                .and_then(MixedMode::parse)
                .unwrap_or_default(),
            anonymous_mode: pending.anonymous_mode.unwrap_or(net.anonymous_mode),
        }
    }
}

/// The POST body for an edited network form. An empty IP clears a saved one,
/// so the startup flag applies again; the other fields are sent with it.
fn network_body(edited: &NetworkStart, net: &NetworkConfig) -> Result<NetworkSettings, String> {
    if let Some(err) = listen_ip_error(&edited.listen_ip) {
        return Err(err.to_owned());
    }
    let port = parse_port(&edited.listen_port).ok_or_else(|| PORT_ERROR.to_owned())?;
    let ip = edited.listen_ip.trim();
    let saved_ip = net.pending.as_ref().and_then(|p| p.listen_ip.as_ref());
    Ok(NetworkSettings {
        listen_ip: (!ip.is_empty()).then(|| ip.to_owned()),
        listen_port: Some(port),
        dht_enabled: Some(edited.dht),
        lsd_enabled: Some(edited.lsd),
        upnp_port_forward: Some(edited.upnp),
        encryption: None,
        peer_transport: Some(edited.peer_transport.as_str().to_owned()),
        mixed_mode: None,
        anonymous_mode: None,
        disable_upload: None,
        disable_trackers: None,
        tracker_interval_secs: None,
        upnp_server_enabled: None,
        upnp_server_friendly_name: None,
        bind_device: None,
        bind_address: None,
        announce_port: None,
        reset: (ip.is_empty() && saved_ip.is_some()).then_some(true),
    })
}

fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|p| *p >= 1)
}

/// A blocking problem with the typed listen IP. Empty keeps the startup flag.
pub fn listen_ip_error(ip: &str) -> Option<&'static str> {
    let value = ip.trim();
    if value.is_empty() {
        return None;
    }
    if value.contains('%') {
        return Some(
            "IPv6 zones (%interface) are not supported. Leave the zone off, or pick the interface with --bind-device.",
        );
    }
    let bare = value.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<std::net::IpAddr>() {
        Ok(_) => None,
        Err(_) => Some("Enter a valid IPv4 or IPv6 address."),
    }
}

fn opt_num<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_error<T: FromStr>(text: &str, label: &str) -> Option<String> {
    parse_opt::<T>(text, label).err()
}

/// A whole number inside `min..=max`, or blank. Blocks save with a field message otherwise.
fn range_error(text: &str, label: &str, min: u64, max: u64) -> Option<String> {
    match parse_opt::<u64>(text, label) {
        Err(message) => Some(message),
        Ok(Some(n)) if !(min..=max).contains(&n) => {
            Some(format!("{label} must be from {min} to {max}."))
        }
        Ok(_) => None,
    }
}

fn hhmm_error(text: &str, label: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    format::hhmm_to_minutes(text)
        .is_none()
        .then(|| format!("{label} must be HH:MM (00:00–23:59)."))
}

fn parse_opt<T: FromStr>(text: &str, label: &str) -> Result<Option<T>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse()
        .map(Some)
        .map_err(|_| format!("{label} must be a whole number."))
}

fn parse_opt_f64(text: &str) -> Result<Option<f64>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse()
        .map(Some)
        .map_err(|_| "Ratio limit must be a number.".to_owned())
}

/// The text inputs, one entity per draft string field.
struct Form {
    connect_timeout: Entity<TextInput>,
    read_write_timeout: Entity<TextInput>,
    keep_alive: Entity<TextInput>,
    upload_slots: Entity<TextInput>,
    magnet_timeout: Entity<TextInput>,
    max_handshakes: Entity<TextInput>,
    fastresume_denom: Entity<TextInput>,
    concurrent_recheck_limit: Entity<TextInput>,
    recheck_read_mibps: Entity<TextInput>,
    listen_ip: Entity<TextInput>,
    listen_port: Entity<TextInput>,
    bind_address: Entity<TextInput>,
    ip_filter: Entity<TextInput>,
    proxy_edit: Entity<TextInput>,
    download_folder: Entity<TextInput>,
    completed_folder: Entity<TextInput>,
    incomplete_folder: Entity<TextInput>,
    download_bps: Entity<TextInput>,
    upload_bps: Entity<TextInput>,
    peer_limit: Entity<TextInput>,
    init_limit: Entity<TextInput>,
    alt_down: Entity<TextInput>,
    alt_up: Entity<TextInput>,
    schedule_start: Entity<TextInput>,
    schedule_end: Entity<TextInput>,
    ratio_limit: Entity<TextInput>,
    seed_minutes: Entity<TextInput>,
    on_complete_command: Entity<TextInput>,
    on_complete_webhook: Entity<TextInput>,
    on_added_command: Entity<TextInput>,
    on_added_webhook: Entity<TextInput>,
    on_removed_command: Entity<TextInput>,
    on_removed_webhook: Entity<TextInput>,
    excluded_names: Entity<TextInput>,
    auto_trackers: Entity<TextInput>,
    max_active_downloads: Entity<TextInput>,
    max_active_seeds: Entity<TextInput>,
    /// The "add a watch folder" inputs. Not part of the draft until Add.
    new_watch_path: Entity<TextInput>,
    new_watch_category: Entity<TextInput>,
    new_watch_save_path: Entity<TextInput>,
    new_watch_tags: Entity<TextInput>,
}

impl Form {
    fn new(cx: &mut Context<SettingsScreen>) -> Self {
        let mut input = || cx.new(|_| TextInput::new());
        let connect_timeout = input();
        let read_write_timeout = input();
        let keep_alive = input();
        let upload_slots = input();
        let magnet_timeout = input();
        let max_handshakes = input();
        let fastresume_denom = input();
        let concurrent_recheck_limit = input();
        let recheck_read_mibps = input();
        let listen_ip = input();
        let listen_port = input();
        let bind_address = input();
        let ip_filter = input();
        let proxy_edit = input();
        let download_folder = input();
        let completed_folder = input();
        let incomplete_folder = input();
        let download_bps = input();
        let upload_bps = input();
        let peer_limit = input();
        let init_limit = input();
        let alt_down = input();
        let alt_up = input();
        let ratio_limit = input();
        let seed_minutes = input();
        let on_complete_command = input();
        let on_complete_webhook = input();
        let on_added_command = input();
        let on_added_webhook = input();
        let on_removed_command = input();
        let on_removed_webhook = input();
        let excluded_names = input();
        let auto_trackers = input();
        let max_active_downloads = input();
        let max_active_seeds = input();
        let new_watch_path = input();
        let new_watch_category = input();
        let new_watch_save_path = input();
        let new_watch_tags = input();
        drop(input);
        Self {
            connect_timeout,
            read_write_timeout,
            keep_alive,
            upload_slots,
            magnet_timeout,
            max_handshakes,
            fastresume_denom,
            concurrent_recheck_limit,
            recheck_read_mibps,
            listen_ip,
            listen_port,
            bind_address,
            ip_filter,
            proxy_edit,
            download_folder,
            completed_folder,
            incomplete_folder,
            download_bps,
            upload_bps,
            peer_limit,
            init_limit,
            alt_down,
            alt_up,
            schedule_start: cx.new(|_| TextInput::new().placeholder("HH:MM")),
            schedule_end: cx.new(|_| TextInput::new().placeholder("HH:MM")),
            ratio_limit,
            seed_minutes,
            on_complete_command,
            on_complete_webhook,
            on_added_command,
            on_added_webhook,
            on_removed_command,
            on_removed_webhook,
            excluded_names,
            auto_trackers,
            max_active_downloads,
            max_active_seeds,
            new_watch_path,
            new_watch_category,
            new_watch_save_path,
            new_watch_tags,
        }
    }

    /// Copy a draft into the inputs (a load).
    fn write(&self, draft: &SettingsDraft, cx: &mut Context<SettingsScreen>) {
        let pairs: [(&Entity<TextInput>, &str); 37] = [
            (&self.excluded_names, &draft.excluded_names),
            (&self.auto_trackers, &draft.auto_trackers),
            (&self.max_active_downloads, &draft.max_active_downloads),
            (&self.max_active_seeds, &draft.max_active_seeds),
            (&self.connect_timeout, &draft.connect_timeout),
            (&self.read_write_timeout, &draft.read_write_timeout),
            (&self.keep_alive, &draft.keep_alive),
            (&self.upload_slots, &draft.upload_slots),
            (&self.magnet_timeout, &draft.magnet_timeout),
            (&self.max_handshakes, &draft.max_handshakes),
            (&self.fastresume_denom, &draft.fastresume_denom),
            (
                &self.concurrent_recheck_limit,
                &draft.concurrent_recheck_limit,
            ),
            (&self.recheck_read_mibps, &draft.recheck_read_mibps),
            (&self.listen_ip, &draft.listen_ip),
            (&self.listen_port, &draft.listen_port),
            (&self.bind_address, &draft.bind_address),
            (&self.ip_filter, &draft.ip_filter),
            (&self.download_folder, &draft.download_folder),
            (&self.completed_folder, &draft.completed_folder),
            (&self.incomplete_folder, &draft.incomplete_folder),
            (&self.download_bps, &draft.download_bps),
            (&self.upload_bps, &draft.upload_bps),
            (&self.peer_limit, &draft.peer_limit),
            (&self.init_limit, &draft.init_limit),
            (&self.alt_down, &draft.alt_down),
            (&self.alt_up, &draft.alt_up),
            (&self.schedule_start, &draft.schedule_start),
            (&self.schedule_end, &draft.schedule_end),
            (&self.ratio_limit, &draft.ratio_limit),
            (&self.seed_minutes, &draft.seed_minutes),
            (&self.proxy_edit, &draft.proxy_edit),
            (&self.on_complete_command, &draft.on_complete_command),
            (&self.on_complete_webhook, &draft.on_complete_webhook),
            (&self.on_added_command, &draft.on_added_command),
            (&self.on_added_webhook, &draft.on_added_webhook),
            (&self.on_removed_command, &draft.on_removed_command),
            (&self.on_removed_webhook, &draft.on_removed_webhook),
        ];
        for (entity, value) in pairs {
            entity.update(cx, |field, cx| field.set_value(value, cx));
        }
    }
}

/// What the shell must act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsEvent {
    /// Settings > Advanced "Connect to a remote daemon…".
    UseRemoteDaemon,
    /// Back to the rustTorrent engine on this computer.
    UseLocalDaemon,
}

impl gpui::EventEmitter<SettingsEvent> for SettingsScreen {}

/// Screen state. Text lives in the inputs; switches and the nav live here.
pub struct SettingsScreen {
    tab: SettingsTab,
    /// The Web UI and Desktop tabs.
    pub(crate) desktop: super::desktop_settings::DesktopForm,
    form: Form,
    incomplete_suffix: bool,
    dht: bool,
    lsd: bool,
    upnp: bool,
    encryption: EncryptionMode,
    peer_transport: PeerTransport,
    mixed_mode: MixedMode,
    share_action: ShareLimitAction,
    anonymous_mode: bool,
    /// Interface picked in the Privacy card; blank = any.
    bind_device: String,
    /// OS interfaces from the last load, for the picker.
    interfaces: Vec<NetworkInterface>,
    /// Link state and kill switch from the last load.
    bind_status: Option<BindStatus>,
    alt_enabled: bool,
    schedule_enabled: bool,
    /// Saved proxy, shown read-only. Set by the last load.
    proxy_shown: String,
    clear_proxy: bool,
    /// Peer exchange is shown read-only; the daemon decides whether it is on.
    pex: bool,
    schedule_days: u8,
    auto_extract: bool,
    extract_to_subfolder: bool,
    add_to_top: bool,
    watch_folders: Vec<WatchFolder>,
    /// Options for the next watch folder added.
    new_watch_paused: bool,
    new_watch_action: WatchFileAction,
    /// The last daemon read. A save diffs against it.
    baseline: Option<SettingsSnapshot>,
    loading: bool,
    pending: bool,
    notice: Option<String>,
    error: Option<String>,
    _load: Option<Task<()>>,
    _save: Option<Task<()>>,
}

impl SettingsScreen {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            tab: SettingsTab::default(),
            desktop: super::desktop_settings::DesktopForm::new(cx),
            form: Form::new(cx),
            incomplete_suffix: false,
            dht: false,
            lsd: false,
            upnp: false,
            encryption: EncryptionMode::default(),
            peer_transport: PeerTransport::default(),
            mixed_mode: MixedMode::default(),
            share_action: ShareLimitAction::default(),
            anonymous_mode: false,
            bind_device: String::new(),
            interfaces: Vec::new(),
            bind_status: None,
            proxy_shown: String::new(),
            clear_proxy: false,
            pex: false,
            auto_extract: false,
            extract_to_subfolder: false,
            add_to_top: false,
            watch_folders: Vec::new(),
            new_watch_paused: false,
            new_watch_action: WatchFileAction::Keep,
            alt_enabled: false,
            schedule_enabled: false,
            schedule_days: 0,
            baseline: None,
            loading: false,
            pending: false,
            notice: None,
            error: None,
            _load: None,
            _save: None,
        }
    }

    /// The tab that is open.
    #[must_use]
    pub fn tab(&self) -> SettingsTab {
        self.tab
    }

    /// The message shown in the error bar, if the last load or save failed.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// `true` while a load or save is in flight.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.loading || self.pending
    }

    /// The draft as the user has left it on screen.
    pub fn draft(&self, cx: &App) -> SettingsDraft {
        let text = |entity: &Entity<TextInput>| entity.read(cx).text().to_owned();
        SettingsDraft {
            incomplete_suffix: self.incomplete_suffix,
            connect_timeout: text(&self.form.connect_timeout),
            read_write_timeout: text(&self.form.read_write_timeout),
            keep_alive: text(&self.form.keep_alive),
            upload_slots: text(&self.form.upload_slots),
            magnet_timeout: text(&self.form.magnet_timeout),
            max_handshakes: text(&self.form.max_handshakes),
            fastresume_denom: text(&self.form.fastresume_denom),
            listen_ip: text(&self.form.listen_ip),
            listen_port: text(&self.form.listen_port),
            dht: self.dht,
            lsd: self.lsd,
            upnp: self.upnp,
            encryption: self.encryption,
            peer_transport: self.peer_transport,
            mixed_mode: self.mixed_mode,
            anonymous_mode: self.anonymous_mode,
            bind_device: self.bind_device.clone(),
            bind_address: text(&self.form.bind_address),
            pex: self.pex,
            proxy_shown: self.proxy_shown.clone(),
            proxy_edit: text(&self.form.proxy_edit),
            clear_proxy: self.clear_proxy,
            ip_filter: text(&self.form.ip_filter),
            download_folder: text(&self.form.download_folder),
            completed_folder: text(&self.form.completed_folder),
            incomplete_folder: text(&self.form.incomplete_folder),
            download_bps: text(&self.form.download_bps),
            upload_bps: text(&self.form.upload_bps),
            peer_limit: text(&self.form.peer_limit),
            init_limit: text(&self.form.init_limit),
            concurrent_recheck_limit: text(&self.form.concurrent_recheck_limit),
            recheck_read_mibps: text(&self.form.recheck_read_mibps),
            alt_enabled: self.alt_enabled,
            alt_down: text(&self.form.alt_down),
            alt_up: text(&self.form.alt_up),
            schedule_enabled: self.schedule_enabled,
            schedule_start: text(&self.form.schedule_start),
            schedule_end: text(&self.form.schedule_end),
            schedule_days: self.schedule_days,
            ratio_limit: text(&self.form.ratio_limit),
            seed_minutes: text(&self.form.seed_minutes),
            share_action: self.share_action,
            auto_extract: self.auto_extract,
            extract_to_subfolder: self.extract_to_subfolder,
            on_complete_command: text(&self.form.on_complete_command),
            on_complete_webhook: text(&self.form.on_complete_webhook),
            on_added_command: text(&self.form.on_added_command),
            on_added_webhook: text(&self.form.on_added_webhook),
            on_removed_command: text(&self.form.on_removed_command),
            on_removed_webhook: text(&self.form.on_removed_webhook),
            excluded_names: text(&self.form.excluded_names),
            auto_trackers: text(&self.form.auto_trackers),
            add_to_top: self.add_to_top,
            max_active_downloads: text(&self.form.max_active_downloads),
            max_active_seeds: text(&self.form.max_active_seeds),
            watch_folders: self.watch_folders.clone(),
        }
    }

    /// Add the "new watch folder" inputs to the list (saved with the form).
    pub fn add_watch_folder(&mut self, cx: &mut Context<Self>) {
        let text = |e: &Entity<TextInput>, cx: &App| e.read(cx).text().trim().to_owned();
        let path = text(&self.form.new_watch_path, cx);
        if path.is_empty() {
            self.error = Some("Enter the folder to watch.".to_owned());
            cx.notify();
            return;
        }
        if self.watch_folders.iter().any(|w| w.path == path) {
            self.error = Some("That folder is already watched.".to_owned());
            cx.notify();
            return;
        }
        self.watch_folders.push(WatchFolder {
            id: 0,
            path,
            category: non_empty(&text(&self.form.new_watch_category, cx)),
            save_path: non_empty(&text(&self.form.new_watch_save_path, cx)),
            tags: split_names(&text(&self.form.new_watch_tags, cx)),
            start_paused: self.new_watch_paused,
            after_add: self.new_watch_action,
        });
        for e in [
            &self.form.new_watch_path,
            &self.form.new_watch_category,
            &self.form.new_watch_save_path,
            &self.form.new_watch_tags,
        ] {
            e.update(cx, |f, cx| f.set_value("", cx));
        }
        self.new_watch_paused = false;
        self.new_watch_action = WatchFileAction::Keep;
        self.error = None;
        cx.notify();
    }

    /// Drop the watch folder at `index` from the list (saved with the form).
    pub fn remove_watch_folder(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.watch_folders.len() {
            self.watch_folders.remove(index);
            cx.notify();
        }
    }

    fn draft_bps(&self, input: &Entity<TextInput>, cx: &App) -> Option<u32> {
        input.read(cx).text().trim().parse().ok()
    }

    /// Read the six settings tabs from the daemon.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        cx.notify();
        let rx = cx
            .global::<Bridge>()
            .call(|client: SharedClient| async move {
                let mut client = client.lock().await;
                let snap = client.settings().await?;
                // An older daemon has no interface list; the picker then
                // offers only "Any" and the current interface.
                let interfaces = client.network_interfaces().await.unwrap_or_default();
                Ok((snap, interfaces))
            });
        self._load = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(reply) => reply,
                    Err(_) => Err(Error::Unreachable("request cancelled".to_owned())),
                };
                let _ = this.update(cx, |this, cx| this.apply_loaded(reply, cx));
            }),
        );
    }

    fn apply_loaded(
        &mut self,
        reply: Result<(SettingsSnapshot, Vec<NetworkInterface>), Error>,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        match reply {
            Ok((snap, interfaces)) => {
                self.interfaces = interfaces;
                self.show_snapshot(&snap, cx);
                self.baseline = Some(snap);
                self.error = None;
            }
            Err(err) => self.error = Some(map_error(&err)),
        }
        cx.notify();
    }

    /// Put a snapshot's values into the switches and inputs.
    fn show_snapshot(&mut self, snap: &SettingsSnapshot, cx: &mut Context<Self>) {
        let draft = SettingsDraft::from_snapshot(snap);
        self.incomplete_suffix = draft.incomplete_suffix;
        self.dht = draft.dht;
        self.lsd = draft.lsd;
        self.upnp = draft.upnp;
        self.encryption = draft.encryption;
        self.peer_transport = draft.peer_transport;
        self.mixed_mode = draft.mixed_mode;
        self.share_action = draft.share_action;
        self.anonymous_mode = draft.anonymous_mode;
        self.bind_device = draft.bind_device.clone();
        self.bind_status = snap.network.bind_status.clone();
        self.pex = draft.pex;
        self.proxy_shown = draft.proxy_shown.clone();
        self.clear_proxy = false;
        self.auto_extract = draft.auto_extract;
        self.extract_to_subfolder = draft.extract_to_subfolder;
        self.add_to_top = draft.add_to_top;
        self.watch_folders = draft.watch_folders.clone();
        self.alt_enabled = draft.alt_enabled;
        self.schedule_enabled = draft.schedule_enabled;
        self.schedule_days = draft.schedule_days;
        self.form.write(&draft, cx);
    }

    /// `true` when the on-screen form differs from the last daemon read.
    #[must_use]
    pub fn is_dirty(&self, cx: &App) -> bool {
        self.draft_is_dirty(&self.draft(cx))
    }

    fn draft_is_dirty(&self, draft: &SettingsDraft) -> bool {
        self.baseline
            .as_ref()
            .is_some_and(|base| *draft != SettingsDraft::from_snapshot(base))
    }

    /// Throw away the edits and show the last daemon read again.
    pub fn revert(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(base) = self.baseline.clone() else {
            return;
        };
        self.show_snapshot(&base, cx);
        self.error = None;
        self.notice = Some(REVERTED_NOTICE.to_owned());
        cx.notify();
    }

    /// Post every section the user changed, then reload so the baseline is the saved state.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(base) = self.baseline.clone() else {
            self.error = Some("Settings have not loaded yet.".to_owned());
            cx.notify();
            return;
        };
        let draft = self.draft(cx);
        let changes = match draft.changes(&base) {
            Ok(changes) => changes,
            Err(message) => {
                self.error = Some(message);
                self.notice = None;
                cx.notify();
                return;
            }
        };
        if changes.is_empty() {
            self.error = None;
            self.notice = Some("Nothing to save.".to_owned());
            cx.notify();
            return;
        }
        self.pending = true;
        self.error = None;
        self.notice = None;
        // Network values and the two restart knobs only apply on the next start.
        // The encryption mode applies to new connections at once, so a body
        // that carries only it needs no restart.
        let restart = changes
            .network
            .as_ref()
            .is_some_and(|net| net.dht_enabled.is_some() || net.reset.is_some())
            || changes.advanced.as_ref().is_some_and(|adv| {
                adv.max_concurrent_handshakes != base.advanced.max_concurrent_handshakes
                    || adv.fastresume_validation_denom != base.advanced.fastresume_validation_denom
            });
        let rx = cx
            .global::<Bridge>()
            .call(move |client: SharedClient| async move {
                let mut client = client.lock().await;
                post_changes(&mut client, &changes).await
            });
        self._save = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(reply) => reply,
                    Err(_) => Err(Error::Unreachable("request cancelled".to_owned())),
                };
                let _ = this.update(cx, |this, cx| this.apply_saved(reply, restart, cx));
            }),
        );
        cx.notify();
    }

    /// "Use startup flags": forget the saved network values so the next start uses the flags.
    pub fn reset_startup_flags(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.pending = true;
        self.error = None;
        self.notice = None;
        let rx = cx
            .global::<Bridge>()
            .call(move |client: SharedClient| async move {
                let mut client = client.lock().await;
                client.reset_network().await.map(|()| false)
            });
        self._save = Some(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let reply = match rx.await {
                    Ok(reply) => reply,
                    Err(_) => Err(Error::Unreachable("request cancelled".to_owned())),
                };
                let _ = this.update(cx, |this, cx| this.apply_saved(reply, true, cx));
            }),
        );
        cx.notify();
    }

    /// `daemon_restart` is the restart flag the daemon returned for an advanced save.
    fn apply_saved(&mut self, reply: Result<bool, Error>, restart: bool, cx: &mut Context<Self>) {
        self.pending = false;
        match reply {
            Ok(daemon_restart) => {
                self.notice = Some(if restart || daemon_restart {
                    RESTART_NOTICE.to_owned()
                } else {
                    "Saved.".to_owned()
                });
                self.load(cx);
            }
            Err(err) => self.error = Some(map_error(&err)),
        }
        cx.notify();
    }

    pub fn select_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(tab) = SettingsTab::from_id(id) {
            self.tab = tab;
            if tab == SettingsTab::WebUi {
                self.reset_web_ui(cx);
            }
            cx.notify();
        }
    }
}

/// Post the edited sections in the daemon's order. `true` when the daemon says a
/// saved advanced value needs a restart.
async fn post_changes(client: &mut Client, changes: &SettingsChanges) -> Result<bool, Error> {
    let mut restart_required = false;
    if let Some(body) = &changes.network {
        client.set_network(body).await?;
    }
    if let Some(body) = &changes.downloads {
        client.set_downloads(body).await?;
    }
    if let Some(body) = &changes.advanced {
        restart_required = client.set_advanced(body).await?.restart_required;
    }
    if let Some(body) = &changes.proxy {
        client.set_proxy(body).await?;
    }
    if let Some(body) = &changes.ip_filter {
        client.set_ip_filter(body).await?;
    }
    if let Some(body) = &changes.folders {
        client.set_folders(body).await?;
    }
    if let Some(body) = &changes.limits {
        client.set_limits(body).await?;
    }
    if let Some(enabled) = changes.alt_enabled {
        client.set_alt_enabled(enabled).await?;
    }
    if let Some(body) = &changes.alt_config {
        client.set_alt_config(body).await?;
    }
    if let Some(body) = &changes.schedule {
        client.set_schedule(body).await?;
    }
    if let Some(body) = &changes.seed_limits {
        client.set_seed_limits(body).await?;
    }
    if let Some(body) = &changes.on_complete {
        client.set_on_complete(body).await?;
    }
    if let Some(body) = &changes.queue {
        client.set_queue(body).await?;
    }
    if let Some((current, desired)) = &changes.watch_folders {
        client.sync_watch_folders(current, desired).await?;
    }
    Ok(restart_required)
}

/// A text field with its validation message, if the draft has one for `key`.
fn text_field(
    label: &'static str,
    input: &Entity<TextInput>,
    errors: &BTreeMap<&'static str, String>,
    key: &'static str,
) -> Field {
    let field = Field::new(input.clone()).label(label);
    match errors.get(key) {
        Some(message) => field.validation(FieldValidationState::Error, message.clone()),
        None => field,
    }
}

/// A numeric field with its caps shown as a caption.
fn range_field(
    label: &'static str,
    input: &Entity<TextInput>,
    errors: &BTreeMap<&'static str, String>,
    key: &'static str,
    (min, max): (u64, u64),
) -> Field {
    text_field(label, input, errors, key).helper_text(range_caption(min, max))
}

/// "Use startup flags": drops the saved network values; the next start uses the flags.
fn reset_button(me: &Entity<SettingsScreen>, busy: bool) -> impl IntoElement {
    let me = me.clone();
    Button::new("settings-startup-flags")
        .label("Use startup flags")
        .disabled(busy)
        .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
            me.update(cx, |screen, cx| screen.reset_startup_flags(cx));
        })
}

/// One button per peer transport; the current one is accented.
fn transport_buttons(me: &Entity<SettingsScreen>, current: PeerTransport) -> impl IntoElement {
    let mut row = div().flex().gap_2();
    for transport in PeerTransport::ALL {
        let me = me.clone();
        row = row.child(
            Button::new(("peer-transport", transport as usize))
                .label(transport.label())
                .appearance(if transport == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.peer_transport = transport;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

/// One button per mixed-mode algorithm; the current one is accented.
fn mixed_mode_buttons(me: &Entity<SettingsScreen>, current: MixedMode) -> impl IntoElement {
    let mut row = div().flex().gap_2();
    for mode in MixedMode::ALL {
        let me = me.clone();
        row = row.child(
            Button::new(("mixed-mode", mode as usize))
                .label(mode.label())
                .appearance(if mode == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.mixed_mode = mode;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

/// One button per encryption mode; the current one is accented.
fn encryption_buttons(me: &Entity<SettingsScreen>, current: EncryptionMode) -> impl IntoElement {
    let mut row = div().flex().gap_2();
    for mode in EncryptionMode::ALL {
        let me = me.clone();
        row = row.child(
            Button::new(("encryption-mode", mode as usize))
                .label(mode.as_str())
                .appearance(if mode == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.encryption = mode;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

/// The interface picker: "Any" plus one button per OS interface, the
/// current one accented. A bound interface the OS no longer lists is still
/// shown, so it can be seen and changed.
fn interface_buttons(
    me: &Entity<SettingsScreen>,
    current: &str,
    interfaces: &[NetworkInterface],
) -> impl IntoElement {
    let mut names: Vec<String> = interfaces.iter().map(|i| i.name.clone()).collect();
    if !current.is_empty() && !names.iter().any(|n| n == current) {
        names.push(current.to_owned());
    }
    let mut row = div().flex().flex_wrap().gap_2();
    for (i, name) in std::iter::once(String::new()).chain(names).enumerate() {
        let me = me.clone();
        let label = if name.is_empty() {
            "Any interface".to_owned()
        } else {
            match interfaces
                .iter()
                .find(|iface| iface.name == name)
                .and_then(|iface| iface.addresses.first())
            {
                Some(addr) => format!("{name} ({addr})"),
                None => name.clone(),
            }
        };
        row = row.child(
            Button::new(("bind-interface", i))
                .label(label)
                .appearance(if name == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    let name = name.clone();
                    me.update(cx, |screen, cx| {
                        screen.bind_device = name;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

/// One line on the binding's state for the Privacy card.
pub fn bind_status_text(status: &BindStatus) -> String {
    match (status.state, status.device.as_deref()) {
        (BindLinkState::Unbound, _) => "Not bound: any interface is used.".to_owned(),
        (BindLinkState::Up, Some(dev)) => format!("Bound to {dev}; it is up."),
        (BindLinkState::Up, None) => "Bound to the address; it is present.".to_owned(),
        (BindLinkState::Down, Some(dev)) => format!(
            "Kill switch engaged: {dev} is down or has no address. Peer, tracker \
             and DHT traffic is stopped until it is back."
        ),
        (BindLinkState::Down, None) => "Kill switch engaged: the bound address is gone. \
             Peer, tracker and DHT traffic is stopped until it is back."
            .to_owned(),
    }
}

/// One button per share-limit action; the current one is accented.
fn share_action_buttons(
    me: &Entity<SettingsScreen>,
    current: ShareLimitAction,
) -> impl IntoElement {
    let mut row = div().flex().flex_wrap().gap_2();
    for (i, action) in ShareLimitAction::ALL.into_iter().enumerate() {
        let me = me.clone();
        row = row.child(
            Button::new(("share-action", i))
                .label(action.label())
                .appearance(if action == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.share_action = action;
                        cx.notify();
                    });
                }),
        );
    }
    row
}

fn switch_row(
    id: &'static str,
    label: &'static str,
    on: bool,
    me: &Entity<SettingsScreen>,
    set: fn(&mut SettingsScreen, bool),
) -> impl IntoElement {
    let me = me.clone();
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(Switch::new(id).on(on).on_click(move |next, _, _, cx| {
            me.update(cx, |screen, cx| {
                set(screen, next);
                cx.notify();
            });
        }))
        .child(Label::new(label))
}

fn action_label(action: WatchFileAction) -> &'static str {
    match action {
        WatchFileAction::Keep => "Keep file",
        WatchFileAction::Delete => "Delete file",
        WatchFileAction::Rename => "Rename to .added",
    }
}

/// What to do with a .torrent file once it was added.
fn watch_action_buttons(me: &Entity<SettingsScreen>, current: WatchFileAction) -> Div {
    let mut row = div().flex().gap_2();
    for (i, action) in [
        WatchFileAction::Keep,
        WatchFileAction::Delete,
        WatchFileAction::Rename,
    ]
    .into_iter()
    .enumerate()
    {
        let me = me.clone();
        row = row.child(
            Button::new(("watch-action", i))
                .label(action_label(action))
                .appearance(if action == current {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.new_watch_action = action;
                        cx.notify();
                    });
                }),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(Label::new("After adding").size(LabelSize::Caption))
        .child(row)
}

/// The watched folders, one row each with a Remove button.
fn watch_folder_list(me: &Entity<SettingsScreen>, folders: &[WatchFolder], colors: &Colors) -> Div {
    let mut list = card(
        "Watch folders",
        Some("Changes apply when you save; a restart keeps them."),
        colors,
    );
    if folders.is_empty() {
        return list.child(
            Label::new("No folders are watched.")
                .size(LabelSize::Caption)
                .color(muted(colors)),
        );
    }
    for (i, w) in folders.iter().enumerate() {
        let mut details = vec![action_label(w.after_add).to_owned()];
        if let Some(c) = &w.category {
            details.push(format!("category {c}"));
        }
        if let Some(p) = &w.save_path {
            details.push(format!("to {p}"));
        }
        if !w.tags.is_empty() {
            details.push(format!("tags {}", w.tags.join(", ")));
        }
        if w.start_paused {
            details.push("paused".to_owned());
        }
        let me = me.clone();
        list = list.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(Label::new(w.path.clone()))
                        .child(
                            Label::new(details.join(" · "))
                                .size(LabelSize::Caption)
                                .color(muted(colors)),
                        ),
                )
                .child(
                    Button::new(("watch-remove", i))
                        .label("Remove")
                        .appearance(ButtonAppearance::Subtle)
                        .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                            me.update(cx, |s, cx| s.remove_watch_folder(i, cx));
                        }),
                ),
        );
    }
    list
}

/// A Fluent section card: a subtle surface, a 1px hairline, rounded corners and
/// a header with an optional one-line caption.
fn card(title: &'static str, caption: Option<&'static str>, colors: &Colors) -> Div {
    let mut header = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(Label::new(title).size(LabelSize::Subtitle));
    if let Some(caption) = caption {
        header = header.child(
            Label::new(caption)
                .size(LabelSize::Caption)
                .color(muted(colors)),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_md()
        .border_1()
        .border_color(colors.stroke_neutral_subtle)
        .bg(colors.surface)
        .child(header)
}

/// Mon–Sun clickable day pills for the alt-speed schedule.
fn day_pills(me: &Entity<SettingsScreen>, days: u8, colors: &Colors) -> Div {
    let mut row = div().flex().flex_row().flex_wrap().gap_1();
    for (i, label) in format::DAY_LABELS.iter().enumerate() {
        let bit = 1u8 << i;
        let active = days & bit != 0;
        let me = me.clone();
        row = row.child(
            Button::new(("schedule-day", i))
                .label(*label)
                .appearance(if active {
                    ButtonAppearance::Accent
                } else {
                    ButtonAppearance::Neutral
                })
                .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                    me.update(cx, |screen, cx| {
                        screen.schedule_days ^= bit;
                        cx.notify();
                    });
                }),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            Label::new("Active days")
                .size(LabelSize::Caption)
                .color(muted(colors)),
        )
        .child(row)
}

/// A control with a short muted caption under it.
fn captioned(control: impl IntoElement, caption: &'static str, colors: &Colors) -> Div {
    div().flex().flex_col().gap_1().child(control).child(
        Label::new(caption)
            .size(LabelSize::Caption)
            .color(muted(colors)),
    )
}

/// The horizontal tab strip across the Settings header. The open tab is
/// underlined in the accent colour.
fn tab_strip(me: &Entity<SettingsScreen>, open: SettingsTab, colors: &Colors) -> Div {
    let mut strip = div()
        .id("settings-tabs")
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_1();
    for &(tab, id, title) in SettingsTab::ALL.iter() {
        let tab_me = me.clone();
        let active = tab == open;
        strip = strip.child(
            div()
                .flex()
                .flex_col()
                .pb(px(2.0))
                .border_b_2()
                .border_color(if active {
                    colors.accent
                } else {
                    gpui::transparent_black()
                })
                .child(
                    Button::new(SharedString::from(format!("settings-tab-{id}")))
                        .label(title)
                        .appearance(ButtonAppearance::Subtle)
                        .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                            tab_me.update(cx, |screen, cx| screen.select_tab(id, cx));
                        }),
                ),
        );
    }
    // `id()` makes this a stateful element; hand back a plain flex wrapper.
    div().child(strip)
}

impl SettingsScreen {
    /// The cards for one daemon tab.
    #[allow(clippy::too_many_lines)]
    fn tab_cards(
        &self,
        me: &Entity<Self>,
        errors: &BTreeMap<&'static str, String>,
        colors: &Colors,
        cx: &App,
    ) -> Div {
        let col = || div().flex().flex_col().gap_4();
        match self.tab {
            SettingsTab::General => col()
                .child(
                    card(
                        "Files",
                        Some("How unfinished downloads are written."),
                        colors,
                    )
                    .child(captioned(
                        switch_row(
                            "incomplete-suffix",
                            "Use .part suffix for unfinished files",
                            self.incomplete_suffix,
                            me,
                            |s, v| s.incomplete_suffix = v,
                        ),
                        "Renamed to the real name once the file completes.",
                        colors,
                    )),
                )
                .child(
                    card(
                        "On completion",
                        Some("Actions when a torrent finishes downloading."),
                        colors,
                    )
                    .child(captioned(
                        switch_row(
                            "auto-extract",
                            "Extract archives automatically",
                            self.auto_extract,
                            me,
                            |s, v| s.auto_extract = v,
                        ),
                        "Extracts .zip, .tar, .tar.gz and .tgz files after download.",
                        colors,
                    ))
                    .child(captioned(
                        switch_row(
                            "extract-subfolder",
                            "Extract to subfolder",
                            self.extract_to_subfolder,
                            me,
                            |s, v| s.extract_to_subfolder = v,
                        ),
                        "Places extracted files in a folder named after the archive.",
                        colors,
                    ))
                    .child(
                        text_field(
                            "Command",
                            &self.form.on_complete_command,
                            errors,
                            "on_complete_command",
                        )
                        .helper_text(
                            "Shell command run after each torrent completes. \
                             Expands %N, %F, %D, %L, %G, %I and the other WebUI \
                             placeholders, and receives RTBIT_* env vars.",
                        ),
                    )
                    .child(
                        text_field(
                            "Webhook URL",
                            &self.form.on_complete_webhook,
                            errors,
                            "on_complete_webhook",
                        )
                        .helper_text(
                            "URL that receives a JSON POST with the completed torrent's details.",
                        ),
                    )
                    .child(
                        text_field(
                            "Added command",
                            &self.form.on_added_command,
                            errors,
                            "on_added_command",
                        )
                        .helper_text(
                            "Shell command run when a torrent is added. Same placeholders.",
                        ),
                    )
                    .child(
                        text_field(
                            "Added webhook URL",
                            &self.form.on_added_webhook,
                            errors,
                            "on_added_webhook",
                        )
                        .helper_text("URL that receives a JSON POST when a torrent is added."),
                    )
                    .child(
                        text_field(
                            "Removed command",
                            &self.form.on_removed_command,
                            errors,
                            "on_removed_command",
                        )
                        .helper_text(
                            "Shell command run when a torrent is removed. Same placeholders.",
                        ),
                    )
                    .child(
                        text_field(
                            "Removed webhook URL",
                            &self.form.on_removed_webhook,
                            errors,
                            "on_removed_webhook",
                        )
                        .helper_text("URL that receives a JSON POST when a torrent is removed."),
                    ),
                )
                .child(
                    card("Privacy", Some("Peers you never want to talk to."), colors).child(
                        text_field("IP filter", &self.form.ip_filter, errors, "ip_filter")
                            .helper_text("URL or path of a blocklist; blank turns it off."),
                    ),
                ),
            SettingsTab::Connection => col()
                .child(
                    card(
                        "Listening",
                        Some("Address, port and discovery apply on the next start."),
                        colors,
                    )
                    .child(
                        text_field("Listen address", &self.form.listen_ip, errors, "listen_ip")
                            .helper_text("Blank listens on every interface."),
                    )
                    .child(
                        text_field("Listen port", &self.form.listen_port, errors, "listen_port")
                            .helper_text("1-65535. Forward it on your router for incoming peers."),
                    )
                    .child(captioned(
                        switch_row("upnp", "UPnP port forward", self.upnp, me, |s, v| {
                            s.upnp = v;
                        }),
                        "Ask the router to open the listen port.",
                        colors,
                    ))
                    .child(reset_button(me, self.is_busy())),
                )
                .child(
                    card("Peer discovery", None, colors)
                        .child(captioned(
                            switch_row("dht", "DHT", self.dht, me, |s, v| s.dht = v),
                            "Find peers without a tracker.",
                            colors,
                        ))
                        .child(captioned(
                            switch_row("lsd", "Local discovery", self.lsd, me, |s, v| {
                                s.lsd = v;
                            }),
                            "Find peers on the local network.",
                            colors,
                        ))
                        .child(
                            Label::new(format!(
                                "Peer exchange is always on (read-only{}).",
                                if self.pex { "" } else { ", off in the daemon" }
                            ))
                            .size(LabelSize::Caption)
                            .color(muted(colors)),
                        ),
                )
                .child(
                    card("Peer transport", Some("Applies on the next start."), colors).child(
                        captioned(
                            transport_buttons(me, self.peer_transport),
                            "uTP runs over UDP on the listen port and yields to other traffic \
                         on your link. With a proxy set, only TCP is used.",
                            colors,
                        ),
                    ),
                )
                .child(
                    card(
                        "Mixed mode",
                        Some("Applies to the rate limits at once."),
                        colors,
                    )
                    .child(captioned(
                        mixed_mode_buttons(me, self.mixed_mode),
                        "Prefer TCP applies the rate limits to every peer alike. Peer \
                         proportional holds TCP peers to their share of each limit while \
                         uTP peers are connected, so uTP is not starved.",
                        colors,
                    )),
                )
                .child(
                    card(
                        "Encryption",
                        Some("Applies to new connections at once."),
                        colors,
                    )
                    .child(captioned(
                        encryption_buttons(me, self.encryption),
                        "Disabled sends plaintext only, prefer tries encryption and falls \
                         back, required refuses plaintext.",
                        colors,
                    )),
                )
                .child(
                    card(
                        "Privacy",
                        Some("Applies to new connections at once."),
                        colors,
                    )
                    .child(captioned(
                        switch_row(
                            "anonymous",
                            "Anonymous mode",
                            self.anonymous_mode,
                            me,
                            |s, v| s.anonymous_mode = v,
                        ),
                        "Hide the client name and id from peers and refuse direct \
                             peer connections. Needs a proxy, or no peer can connect.",
                        colors,
                    ))
                    .child(captioned(
                        interface_buttons(me, &self.bind_device, &self.interfaces),
                        "Bind peer, tracker and DHT traffic to one interface (a VPN, \
                         say). If it goes down, traffic stops until it is back: \
                         nothing falls back to another route. Applies at once.",
                        colors,
                    ))
                    .child(text_field(
                        "Bind address",
                        &self.form.bind_address,
                        errors,
                        "bind_address",
                    ))
                    .when_some(self.bind_status.as_ref(), |card, status| {
                        card.child(
                            Label::new(bind_status_text(status))
                                .size(LabelSize::Caption)
                                .color(if status.kill_switch_engaged {
                                    colors.status_warning
                                } else {
                                    muted(colors)
                                }),
                        )
                    }),
                )
                .child(
                    card(
                        "Proxy",
                        Some(if self.proxy_shown.is_empty() {
                            "No proxy saved."
                        } else {
                            "A proxy is saved."
                        }),
                        colors,
                    )
                    .when(!self.proxy_shown.is_empty(), |card| {
                        card.child(Label::new(format!("Saved proxy {}", self.proxy_shown)))
                    })
                    .child(
                        text_field("Proxy URL", &self.form.proxy_edit, errors, "proxy_edit")
                            .helper_text("socks5://host:port; blank keeps the saved proxy."),
                    )
                    .child(captioned(
                        switch_row(
                            "clear-proxy",
                            "Clear proxy",
                            self.clear_proxy,
                            me,
                            |s, v| s.clear_proxy = v,
                        ),
                        "Remove the saved proxy on Save.",
                        colors,
                    )),
                ),
            SettingsTab::Speed => col()
                .child(
                    card("Global limits", Some("Blank means unlimited."), colors)
                        .child(
                            text_field(
                                "Download limit (B/s)",
                                &self.form.download_bps,
                                errors,
                                "download_bps",
                            )
                            .helper_text(format!(
                                "Bytes per second across every torrent. Current: {}",
                                format::rate_bps(self.draft_bps(&self.form.download_bps, cx))
                            )),
                        )
                        .child(
                            text_field(
                                "Upload limit (B/s)",
                                &self.form.upload_bps,
                                errors,
                                "upload_bps",
                            )
                            .helper_text(format!(
                                "Bytes per second across every torrent. Current: {}",
                                format::rate_bps(self.draft_bps(&self.form.upload_bps, cx))
                            )),
                        ),
                )
                .child(
                    card(
                        "Alternative limits",
                        Some("A second pair of limits you can switch to."),
                        colors,
                    )
                    .child(switch_row(
                        "alt-enabled",
                        "Alternative speed limits",
                        self.alt_enabled,
                        me,
                        |s, v| s.alt_enabled = v,
                    ))
                    .child(text_field(
                        "Alternative download (B/s)",
                        &self.form.alt_down,
                        errors,
                        "alt_down",
                    ))
                    .child(text_field(
                        "Alternative upload (B/s)",
                        &self.form.alt_up,
                        errors,
                        "alt_up",
                    )),
                )
                .child(
                    card(
                        "Schedule",
                        Some("Turn the alternative limits on at set times."),
                        colors,
                    )
                    .child(switch_row(
                        "schedule-enabled",
                        "Schedule alternative limits",
                        self.schedule_enabled,
                        me,
                        |s, v| s.schedule_enabled = v,
                    ))
                    .child(
                        text_field(
                            "Start time",
                            &self.form.schedule_start,
                            errors,
                            "schedule_start",
                        )
                        .helper_text("HH:MM in local time, e.g. 08:00."),
                    )
                    .child(
                        text_field("End time", &self.form.schedule_end, errors, "schedule_end")
                            .helper_text("HH:MM in local time, e.g. 17:00."),
                    )
                    .child(day_pills(me, self.schedule_days, colors)),
                ),
            SettingsTab::Folders => col().child(
                card("Locations", Some("Where torrents are saved."), colors)
                    .child(
                        text_field(
                            "Download folder",
                            &self.form.download_folder,
                            errors,
                            "download_folder",
                        )
                        .helper_text("Required. New torrents download here."),
                    )
                    .child(
                        text_field(
                            "Completed folder",
                            &self.form.completed_folder,
                            errors,
                            "completed_folder",
                        )
                        .helper_text("Optional. Finished torrents move here."),
                    )
                    .child(
                        text_field(
                            "Incomplete folder",
                            &self.form.incomplete_folder,
                            errors,
                            "incomplete_folder",
                        )
                        .helper_text(
                            "Optional. Torrents download here and move to their save path when done.",
                        ),
                    ),
            ),
            SettingsTab::Downloads => col().child(
                card(
                    "When adding torrents",
                    Some("Applies to torrents added after you save."),
                    colors,
                )
                .child(
                    text_field(
                        "Excluded file names",
                        &self.form.excluded_names,
                        errors,
                        "excluded_names",
                    )
                    .helper_text(
                        "Comma-separated patterns, e.g. *.nfo, sample*. Matching files \
                             and folders start unselected.",
                    ),
                )
                .child(
                    text_field(
                        "Add these trackers to new downloads",
                        &self.form.auto_trackers,
                        errors,
                        "auto_trackers",
                    )
                    .helper_text(
                        "http, https or udp URLs separated by spaces or commas. \
                             Not added to private torrents.",
                    ),
                )
                .child(captioned(
                    switch_row(
                        "add-to-top",
                        "Add to top of queue",
                        self.add_to_top,
                        me,
                        |s, v| s.add_to_top = v,
                    ),
                    "New torrents go ahead of the ones already waiting.",
                    colors,
                )),
            ),
            SettingsTab::Queueing => col().child(
                card(
                    "Torrent queueing",
                    Some("Torrents over a limit wait in queue order. Blank = unlimited."),
                    colors,
                )
                .child(
                    text_field(
                        "Maximum active downloads",
                        &self.form.max_active_downloads,
                        errors,
                        "max_active_downloads",
                    )
                    .helper_text("1-10000, blank = unlimited."),
                )
                .child(
                    text_field(
                        "Maximum active seeds",
                        &self.form.max_active_seeds,
                        errors,
                        "max_active_seeds",
                    )
                    .helper_text("1-10000, blank = unlimited."),
                ),
            ),
            SettingsTab::WatchFolders => col()
                .child(watch_folder_list(me, &self.watch_folders, colors))
                .child(
                    card(
                        "Add a watch folder",
                        Some(".torrent and .magnet files dropped here are added within seconds."),
                        colors,
                    )
                    .child(
                        text_field(
                            "Folder",
                            &self.form.new_watch_path,
                            errors,
                            "new_watch_path",
                        )
                        .helper_text("Absolute path on the daemon's computer."),
                    )
                    .child(
                        text_field(
                            "Category",
                            &self.form.new_watch_category,
                            errors,
                            "new_watch_category",
                        )
                        .helper_text("Optional."),
                    )
                    .child(
                        text_field(
                            "Save path",
                            &self.form.new_watch_save_path,
                            errors,
                            "new_watch_save_path",
                        )
                        .helper_text("Optional. Blank uses the category's or default folder."),
                    )
                    .child(
                        text_field("Tags", &self.form.new_watch_tags, errors, "new_watch_tags")
                            .helper_text("Optional, comma-separated."),
                    )
                    .child(switch_row(
                        "new-watch-paused",
                        "Start paused",
                        self.new_watch_paused,
                        me,
                        |s, v| s.new_watch_paused = v,
                    ))
                    .child(watch_action_buttons(me, self.new_watch_action))
                    .child({
                        let me = me.clone();
                        div().child(
                            Button::new("watch-folder-add")
                                .label("Add folder")
                                .on_click(move |_: &ClickEvent, _w: &mut Window, cx: &mut App| {
                                    me.update(cx, |s, cx| s.add_watch_folder(cx));
                                }),
                        )
                    }),
                ),
            SettingsTab::Seeding => col().child(
                card(
                    "Seed limits",
                    Some("Act when either limit is reached. Blank turns it off."),
                    colors,
                )
                .child(
                    text_field("Ratio limit", &self.form.ratio_limit, errors, "ratio_limit")
                        .helper_text("Uploaded ÷ downloaded, e.g. 2.0."),
                )
                .child(
                    text_field(
                        "Seed time (minutes)",
                        &self.form.seed_minutes,
                        errors,
                        "seed_minutes",
                    )
                    .helper_text("Minutes after the torrent completes."),
                )
                .child(captioned(
                    share_action_buttons(me, self.share_action),
                    "When a limit is reached. Categories and torrents can override it.",
                    colors,
                )),
            ),
            SettingsTab::Advanced => col()
                .child(
                    card("Timeouts", Some("Seconds; blank uses the default."), colors)
                        .child(range_field(
                            "Connect timeout (s)",
                            &self.form.connect_timeout,
                            errors,
                            "connect_timeout",
                            (CONNECT_TIMEOUT_SECS_MIN, CONNECT_TIMEOUT_SECS_MAX),
                        ))
                        .child(range_field(
                            "Read/write timeout (s)",
                            &self.form.read_write_timeout,
                            errors,
                            "read_write_timeout",
                            (READ_WRITE_TIMEOUT_SECS_MIN, READ_WRITE_TIMEOUT_SECS_MAX),
                        ))
                        .child(range_field(
                            "Keep-alive (s)",
                            &self.form.keep_alive,
                            errors,
                            "keep_alive",
                            (KEEP_ALIVE_SECS_MIN, KEEP_ALIVE_SECS_MAX),
                        ))
                        .child(range_field(
                            "Magnet resolution timeout (s)",
                            &self.form.magnet_timeout,
                            errors,
                            "magnet_timeout",
                            (
                                MAGNET_RESOLUTION_TIMEOUT_SECS_MIN,
                                MAGNET_RESOLUTION_TIMEOUT_SECS_MAX,
                            ),
                        )),
                )
                .child(
                    card("Limits", None, colors)
                        .child(range_field(
                            "Peer limit (per torrent)",
                            &self.form.peer_limit,
                            errors,
                            "peer_limit",
                            (PEER_LIMIT_MIN, PEER_LIMIT_MAX),
                        ))
                        .child(range_field(
                            "Connection limit (torrent starts at once)",
                            &self.form.init_limit,
                            errors,
                            "init_limit",
                            (CONCURRENT_INIT_LIMIT_MIN, CONCURRENT_INIT_LIMIT_MAX),
                        ))
                        .child(range_field(
                            "Upload slots (per torrent)",
                            &self.form.upload_slots,
                            errors,
                            "upload_slots",
                            (UPLOAD_SLOTS_MIN, UPLOAD_SLOTS_MAX),
                        )),
                )
                .child(
                    card(
                        "Rechecking",
                        Some("Limits on integrity checks (force recheck)."),
                        colors,
                    )
                    .child(range_field(
                        "Concurrent rechecks",
                        &self.form.concurrent_recheck_limit,
                        errors,
                        "concurrent_recheck_limit",
                        (CONCURRENT_RECHECK_LIMIT_MIN, CONCURRENT_RECHECK_LIMIT_MAX),
                    ))
                    .child(range_field(
                        "Read cap (MiB/s)",
                        &self.form.recheck_read_mibps,
                        errors,
                        "recheck_read_mibps",
                        (RECHECK_READ_MIBPS_MIN, RECHECK_READ_MIBPS_MAX),
                    )),
                )
                .child(
                    card(
                        "Needs restart",
                        Some("Handshake and fastresume values apply after a restart."),
                        colors,
                    )
                    .child(range_field(
                        "Concurrent handshakes",
                        &self.form.max_handshakes,
                        errors,
                        "max_handshakes",
                        (MAX_CONCURRENT_HANDSHAKES_MIN, MAX_CONCURRENT_HANDSHAKES_MAX),
                    ))
                    .child(range_field(
                        "Fastresume validation (0 = skip)",
                        &self.form.fastresume_denom,
                        errors,
                        "fastresume_denom",
                        (
                            FASTRESUME_VALIDATION_DENOM_MIN,
                            FASTRESUME_VALIDATION_DENOM_MAX,
                        ),
                    )),
                ),
            SettingsTab::WebUi | SettingsTab::Desktop => div(),
        }
    }

    /// The anchored bottom bar: dirty/saved state on the left, Revert and Save on the right.
    fn action_bar(&self, dirty: bool, colors: &Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let save = cx.listener(|this, _: &ClickEvent, _window, cx| this.save(cx));
        let revert = cx.listener(|this, _: &ClickEvent, _window, cx| this.revert(cx));
        let status: gpui::AnyElement = if let Some(message) = &self.error {
            MessageBar::new(message.clone())
                .intent(MessageIntent::Error)
                .into_any_element()
        } else if dirty {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().size(px(8.0)).rounded_full().bg(colors.accent))
                .child(Label::new(UNSAVED_NOTICE))
                .into_any_element()
        } else {
            let text = self
                .notice
                .clone()
                .unwrap_or_else(|| SAVED_STATE.to_owned());
            Label::new(text).color(muted(colors)).into_any_element()
        };
        div()
            .id("settings-actions")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_2()
            .px_6()
            .py_3()
            .bg(colors.surface_dim)
            .border_t_1()
            .border_color(if dirty {
                colors.accent
            } else {
                colors.stroke_neutral_subtle
            })
            .child(div().flex_1().min_w_0().child(status))
            .child(
                Button::new("settings-revert")
                    .label("Revert")
                    .appearance(ButtonAppearance::Neutral)
                    .disabled(self.is_busy() || !dirty)
                    .on_click(revert),
            )
            .child(
                Button::new("settings-save")
                    .label(if self.pending { "Saving…" } else { "Save" })
                    .appearance(ButtonAppearance::Accent)
                    .disabled(self.is_busy() || self.baseline.is_none() || !dirty)
                    .on_click(save),
            )
    }
}

impl Render for SettingsScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity();
        let draft = self.draft(cx);
        let errors = draft.errors();
        let dirty = self.draft_is_dirty(&draft);
        let colors = cx.theme().colors.clone();

        let body = match self.tab {
            SettingsTab::WebUi => self.web_ui_body(&me, cx),
            SettingsTab::Desktop => self.desktop_body(&me, cx),
            SettingsTab::Advanced => self.tab_cards(&me, &errors, &colors, cx).child(
                card(
                    "Daemon",
                    Some("Which rustTorrent engine this app talks to."),
                    &colors,
                )
                .child(self.remote_section(cx)),
            ),
            _ => self.tab_cards(&me, &errors, &colors, cx),
        };

        // Title and the tab strip share the header; no second nav column.
        let header = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_6()
            .pt_4()
            .pb_2()
            .border_b_1()
            .border_color(colors.stroke_neutral_subtle)
            .child(Label::new("Settings").size(LabelSize::Title))
            .child(tab_strip(&me, self.tab, &colors));

        // The form scrolls on its own; the action bar stays pinned under it.
        let form = div()
            .id("settings-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_6()
            .py_4()
            .child(div().flex().flex_col().gap_4().max_w(px(720.0)).child(body));
        #[cfg(test)]
        let form = form.debug_selector(|| "settings-form".into());

        let mut screen = div()
            .id("settings-screen")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(header)
            .child(form);
        if !self.tab.is_app_side() {
            screen = screen.child(self.action_bar(dirty, &colors, cx));
        }
        screen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> SettingsSnapshot {
        SettingsSnapshot {
            folders: FoldersConfig {
                download_folder: "/downloads".into(),
                completed_folder: None,
                ..FoldersConfig::default()
            },
            network: NetworkConfig {
                listen_port: Some(6881),
                ..NetworkConfig::default()
            },
            ..SettingsSnapshot::default()
        }
    }

    #[test]
    fn downloads_queue_and_watch_edits_post_their_sections() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.excluded_names = "*.nfo, sample* ,".into();
        draft.auto_trackers = "udp://t.example:80/announce\nhttp://b/announce".into();
        draft.max_active_downloads = "2".into();
        draft.watch_folders.push(WatchFolder {
            path: "/w".into(),
            ..WatchFolder::default()
        });
        let out = draft.changes(&snap).unwrap();
        let d = out.downloads.unwrap();
        assert_eq!(d.excluded_file_names, vec!["*.nfo", "sample*"]);
        assert_eq!(d.auto_trackers.len(), 2);
        assert_eq!(out.queue.unwrap().max_active_downloads, Some(2));
        let (current, desired) = out.watch_folders.unwrap();
        assert!(current.is_empty());
        assert_eq!(desired[0].path, "/w");
    }

    #[test]
    fn bad_tracker_and_zero_queue_limit_are_flagged() {
        let mut draft = SettingsDraft::from_snapshot(&snapshot());
        draft.auto_trackers = "ftp://nope".into();
        draft.max_active_seeds = "0".into();
        let errors = draft.errors();
        assert!(errors.contains_key("auto_trackers"));
        assert!(errors.contains_key("max_active_seeds"));
    }

    #[test]
    fn untouched_draft_posts_nothing() {
        let snap = snapshot();
        let draft = SettingsDraft::from_snapshot(&snap);
        assert!(draft.changes(&snap).unwrap().is_empty());
    }

    #[test]
    fn edited_folder_posts_only_folders() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.download_folder = "/data".into();
        let changes = draft.changes(&snap).unwrap();
        assert_eq!(
            changes.folders,
            Some(FoldersConfig {
                download_folder: "/data".into(),
                completed_folder: None,
                ..FoldersConfig::default()
            })
        );
        assert!(changes.limits.is_none());
        assert!(changes.network.is_none());
    }

    #[test]
    fn blank_download_folder_is_a_validation_error() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.download_folder = "   ".into();
        assert_eq!(
            draft.errors().get("download_folder").map(String::as_str),
            Some(FOLDER_ERROR)
        );
        assert_eq!(draft.changes(&snap), Err(FOLDER_ERROR.to_owned()));
    }

    #[test]
    fn a_half_typed_number_is_kept_and_flagged() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.upload_bps = "12x".into();
        assert_eq!(
            draft.errors().get("upload_bps").map(String::as_str),
            Some("Upload limit must be a whole number.")
        );
        assert!(draft.changes(&snap).is_err());
    }

    #[test]
    fn bad_listen_ip_and_port_are_flagged() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.listen_ip = "300.1.1.1".into();
        draft.listen_port = "0".into();
        let errors = draft.errors();
        assert!(errors.get("listen_ip").unwrap().contains("valid"));
        assert_eq!(
            errors.get("listen_port").map(String::as_str),
            Some(PORT_ERROR)
        );
    }

    #[test]
    fn over_cap_and_under_min_advanced_values_block_changes() {
        let snap = snapshot();
        type Setter = fn(&mut SettingsDraft, String);
        let cases: [(&str, Setter); 8] = [
            ("connect_timeout", |d, v| d.connect_timeout = v),
            ("read_write_timeout", |d, v| d.read_write_timeout = v),
            ("keep_alive", |d, v| d.keep_alive = v),
            ("upload_slots", |d, v| d.upload_slots = v),
            ("magnet_timeout", |d, v| d.magnet_timeout = v),
            ("max_handshakes", |d, v| d.max_handshakes = v),
            ("peer_limit", |d, v| d.peer_limit = v),
            ("init_limit", |d, v| d.init_limit = v),
        ];
        let bounds = [
            (CONNECT_TIMEOUT_SECS_MIN, CONNECT_TIMEOUT_SECS_MAX),
            (READ_WRITE_TIMEOUT_SECS_MIN, READ_WRITE_TIMEOUT_SECS_MAX),
            (KEEP_ALIVE_SECS_MIN, KEEP_ALIVE_SECS_MAX),
            (UPLOAD_SLOTS_MIN, UPLOAD_SLOTS_MAX),
            (
                MAGNET_RESOLUTION_TIMEOUT_SECS_MIN,
                MAGNET_RESOLUTION_TIMEOUT_SECS_MAX,
            ),
            (MAX_CONCURRENT_HANDSHAKES_MIN, MAX_CONCURRENT_HANDSHAKES_MAX),
            (PEER_LIMIT_MIN, PEER_LIMIT_MAX),
            (CONCURRENT_INIT_LIMIT_MIN, CONCURRENT_INIT_LIMIT_MAX),
        ];
        for ((key, set), (min, max)) in cases.into_iter().zip(bounds) {
            for ok in [min, max] {
                let mut draft = SettingsDraft::from_snapshot(&snap);
                set(&mut draft, ok.to_string());
                assert!(!draft.errors().contains_key(key), "{key}={ok} is allowed");
                assert!(draft.changes(&snap).is_ok(), "{key}={ok} saves");
            }
            for bad in [max + 1, min.wrapping_sub(1)] {
                if bad == u64::MAX {
                    continue; // a minimum of 0 has no under-min value
                }
                let mut draft = SettingsDraft::from_snapshot(&snap);
                set(&mut draft, bad.to_string());
                let message = draft.errors().get(key).cloned();
                assert!(message.is_some(), "{key}={bad} is refused");
                assert_eq!(draft.changes(&snap), Err(message.unwrap()));
            }
        }
    }

    #[test]
    fn fastresume_zero_is_allowed_and_one_over_is_not() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.fastresume_denom = "0".into();
        let body = draft.changes(&snap).unwrap().advanced.unwrap();
        assert_eq!(body.fastresume_validation_denom, Some(0));
        draft.fastresume_denom = (FASTRESUME_VALIDATION_DENOM_MAX + 1).to_string();
        assert!(draft.changes(&snap).is_err());
    }

    #[test]
    fn blank_advanced_fields_mean_default_and_post_nothing() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.upload_slots = String::new();
        assert!(draft.changes(&snap).unwrap().is_empty());
    }

    #[test]
    fn the_advanced_tab_is_listed() {
        assert_eq!(
            SettingsTab::from_id("advanced"),
            Some(SettingsTab::Advanced)
        );
        assert!(SettingsTab::ALL.contains(&(SettingsTab::Advanced, "advanced", "Advanced")));
    }

    #[test]
    fn clearing_the_suffix_switch_posts_downloads() {
        let mut snap = snapshot();
        snap.downloads.incomplete_file_suffix = true;
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.incomplete_suffix = false;
        let changes = draft.changes(&snap).unwrap();
        assert_eq!(
            changes.downloads,
            Some(DownloadsConfig {
                incomplete_file_suffix: false,
                ..DownloadsConfig::default()
            })
        );
    }

    #[test]
    fn seed_minutes_post_as_seconds() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.seed_minutes = "30".into();
        let changes = draft.changes(&snap).unwrap();
        assert_eq!(
            changes.seed_limits,
            Some(SeedLimits {
                ratio_limit: None,
                time_limit_secs: Some(1800),
                action: None,
            })
        );
    }

    #[test]
    fn listen_ip_blank_clears_a_saved_ip() {
        let mut snap = snapshot();
        snap.network.listen_ip = Some("10.0.0.1".into());
        snap.network.listen_port = Some(6881);
        snap.network.can_save = true;
        snap.network.pending = Some(NetworkSettings {
            listen_ip: Some("10.0.0.1".into()),
            ..NetworkSettings::default()
        });
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.listen_ip = String::new();
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(body.reset, Some(true));
        assert_eq!(body.listen_ip, None);
        assert_eq!(body.listen_port, Some(6881));
    }

    #[test]
    fn anonymous_mode_alone_posts_only_the_switch() {
        let mut snap = snapshot();
        snap.network.can_save = true;
        let mut draft = SettingsDraft::from_snapshot(&snap);
        assert!(!draft.anonymous_mode);
        draft.anonymous_mode = true;
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(
            body,
            NetworkSettings {
                anonymous_mode: Some(true),
                ..NetworkSettings::default()
            }
        );
        // A saved value wins over the running one.
        snap.network.pending = Some(NetworkSettings {
            anonymous_mode: Some(true),
            ..NetworkSettings::default()
        });
        assert!(SettingsDraft::from_snapshot(&snap).anonymous_mode);
    }

    #[test]
    fn binding_posts_only_the_changed_fields_even_without_persistence() {
        let mut snap = snapshot();
        snap.network.can_save = false;
        snap.network.bind_device = Some("wg0".into());
        let mut draft = SettingsDraft::from_snapshot(&snap);
        assert_eq!(draft.bind_device, "wg0");
        assert!(draft.changes(&snap).unwrap().network.is_none());

        draft.bind_device = String::new();
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(
            body,
            NetworkSettings {
                bind_device: Some(String::new()),
                ..NetworkSettings::default()
            }
        );

        draft.bind_device = "wg0".into();
        draft.bind_address = "10.8.0.2".into();
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(body.bind_device, None);
        assert_eq!(body.bind_address.as_deref(), Some("10.8.0.2"));

        draft.bind_address = "nope".into();
        assert!(draft.errors().contains_key("bind_address"));
        assert!(draft.changes(&snap).is_err());
    }

    #[test]
    fn bind_status_text_names_the_kill_switch() {
        let text = bind_status_text(&BindStatus {
            device: Some("wg0".into()),
            address: None,
            state: BindLinkState::Down,
            kill_switch_engaged: true,
        });
        assert!(
            text.contains("Kill switch") && text.contains("wg0"),
            "{text}"
        );
        assert!(bind_status_text(&BindStatus::default()).contains("Not bound"));
    }

    #[test]
    fn encryption_alone_posts_only_the_mode() {
        let mut snap = snapshot();
        snap.network.can_save = true;
        snap.network.encryption = Some("prefer".into());
        let mut draft = SettingsDraft::from_snapshot(&snap);
        assert_eq!(draft.encryption, EncryptionMode::Prefer);
        assert!(draft.changes(&snap).unwrap().is_empty());
        for mode in EncryptionMode::ALL
            .into_iter()
            .filter(|m| *m != EncryptionMode::Prefer)
        {
            draft.encryption = mode;
            let body = draft.changes(&snap).unwrap().network.unwrap();
            assert_eq!(
                body,
                NetworkSettings {
                    encryption: Some(mode.as_str().to_owned()),
                    ..NetworkSettings::default()
                }
            );
        }
    }

    #[test]
    fn mixed_mode_alone_posts_only_the_mode() {
        let mut snap = snapshot();
        snap.network.can_save = true;
        snap.network.mixed_mode = Some("prefer_tcp".into());
        let mut draft = SettingsDraft::from_snapshot(&snap);
        assert_eq!(draft.mixed_mode, MixedMode::PreferTcp);
        assert!(draft.changes(&snap).unwrap().is_empty());
        draft.mixed_mode = MixedMode::PeerProportional;
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(
            body,
            NetworkSettings {
                mixed_mode: Some("peer_proportional".to_owned()),
                ..NetworkSettings::default()
            }
        );
        draft.listen_port = "7000".into();
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(body.listen_port, Some(7000));
        assert_eq!(body.mixed_mode.as_deref(), Some("peer_proportional"));
    }

    #[test]
    fn encryption_rides_along_with_an_address_edit() {
        let mut snap = snapshot();
        snap.network.can_save = true;
        snap.network.encryption = Some("prefer".into());
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.listen_port = "7000".into();
        draft.encryption = EncryptionMode::Required;
        let body = draft.changes(&snap).unwrap().network.unwrap();
        assert_eq!(body.listen_port, Some(7000));
        assert_eq!(body.encryption.as_deref(), Some("required"));
    }

    #[test]
    fn a_saved_encryption_mode_wins_over_the_running_one() {
        let mut snap = snapshot();
        snap.network.can_save = true;
        snap.network.encryption = Some("prefer".into());
        snap.network.pending = Some(NetworkSettings {
            encryption: Some("disabled".into()),
            ..NetworkSettings::default()
        });
        assert_eq!(
            SettingsDraft::from_snapshot(&snap).encryption,
            EncryptionMode::Disabled
        );
    }

    /// Serve login and every settings GET from the client fixtures, plus a seed-limits POST.
    fn daemon(cx: &mut gpui::TestAppContext) -> (tokio::runtime::Runtime, wiremock::MockServer) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        const FIXTURES: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rtbit-client/tests/fixtures"
        );
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            let json = |name: &str| {
                let body = std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap();
                ResponseTemplate::new(200).set_body_raw(body, "application/json")
            };
            Mock::given(method("POST"))
                .and(path("/auth/login"))
                .respond_with(json("login.json"))
                .mount(&server)
                .await;
            for (route, file) in [
                ("/session/downloads", "downloads.json"),
                ("/session/advanced", "advanced.json"),
                ("/session/network", "network.json"),
                ("/session/proxy", "proxy.json"),
                ("/session/ip-filter", "ip-filter.json"),
                ("/session/folders", "folders.json"),
                ("/session/on_complete", "on_complete.json"),
                ("/torrents/limits", "limits.json"),
                ("/speed/alt", "alt.json"),
                ("/speed/schedule", "schedule.json"),
                ("/torrents/seed_limits", "seed.json"),
                ("/session/queue", "queue.json"),
                ("/session/watch_folders", "watch_folders.json"),
            ] {
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(json(file))
                    .mount(&server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path("/torrents/seed_limits"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/session/advanced"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(r#"{"restart_required":true}"#, "application/json"),
                )
                .mount(&server)
                .await;
            server
        });
        let bridge = Bridge::new(&server.uri()).unwrap();
        let login =
            bridge.call(|client| async move { client.lock().await.login("admin", "secret").await });
        bridge.runtime().block_on(login).unwrap().unwrap();
        cx.update(|cx| bridge.install(cx));
        (runtime, server)
    }

    fn drive(
        cx: &mut gpui::TestAppContext,
        mut done: impl FnMut(&mut gpui::TestAppContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("daemon reply never arrived");
    }

    #[gpui::test]
    fn a_save_posts_only_the_changed_ratio(cx: &mut gpui::TestAppContext) {
        let (runtime, server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.read_with(cx, |s, _| assert!(s.error().is_none(), "{:?}", s.error()));
        let ratio = screen.read_with(cx, |s, _| s.form.ratio_limit.clone());
        ratio.update(cx, |field, cx| field.set_value("3.5", cx));
        screen.update(cx, |screen, cx| screen.save(cx));
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| !s.is_busy() && s.notice.is_some())
        });
        screen.read_with(cx, |s, _| {
            assert!(s.error().is_none(), "{:?}", s.error());
            assert_eq!(s.notice.as_deref(), Some("Saved."));
        });
        let posts: Vec<_> = runtime
            .block_on(server.received_requests())
            .unwrap()
            .into_iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() != "/auth/login")
            .collect();
        assert_eq!(posts.len(), 1, "only the seed limits change is posted");
        assert_eq!(posts[0].url.path(), "/torrents/seed_limits");
        let body: serde_json::Value = serde_json::from_slice(&posts[0].body).unwrap();
        assert_eq!(body["ratio_limit"], 3.5);
    }

    #[gpui::test]
    fn an_advanced_save_posts_the_edited_knob_and_shows_the_restart_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        let (runtime, server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.read_with(cx, |s, cx| {
            assert!(s.error().is_none(), "{:?}", s.error());
            let draft = s.draft(cx);
            assert_eq!(draft.upload_slots, "4");
            assert_eq!(draft.max_handshakes, "64");
        });
        let slots = screen.read_with(cx, |s, _| s.form.upload_slots.clone());
        slots.update(cx, |field, cx| field.set_value("8", cx));
        screen.update(cx, |screen, cx| screen.save(cx));
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| !s.is_busy() && s.notice.is_some())
        });
        screen.read_with(cx, |s, _| {
            assert!(s.error().is_none(), "{:?}", s.error());
            assert_eq!(s.notice.as_deref(), Some(RESTART_NOTICE));
        });
        let posts: Vec<_> = runtime
            .block_on(server.received_requests())
            .unwrap()
            .into_iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() != "/auth/login")
            .collect();
        assert_eq!(posts.len(), 1, "only the advanced section is posted");
        assert_eq!(posts[0].url.path(), "/session/advanced");
        let body: serde_json::Value = serde_json::from_slice(&posts[0].body).unwrap();
        assert_eq!(body["upload_slots"], 8);
        assert_eq!(body["connect_timeout_secs"], 10);
        assert_eq!(body["max_concurrent_handshakes"], 64);
        assert!(body.get("peer_limit").is_none(), "limits post separately");
    }

    #[gpui::test]
    fn an_over_cap_advanced_field_blocks_the_save(cx: &mut gpui::TestAppContext) {
        let (runtime, server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        let slots = screen.read_with(cx, |s, _| s.form.upload_slots.clone());
        slots.update(cx, |field, cx| {
            field.set_value((UPLOAD_SLOTS_MAX + 1).to_string(), cx);
        });
        screen.update(cx, |screen, cx| screen.save(cx));
        screen.read_with(cx, |s, _| {
            assert!(s.error().unwrap().contains("Upload slots"));
            assert!(!s.is_busy());
        });
        let posts = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() != "/auth/login")
            .count();
        assert_eq!(posts, 0);
    }

    #[gpui::test]
    fn an_unchanged_form_saves_nothing(cx: &mut gpui::TestAppContext) {
        let (runtime, server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.update(cx, |screen, cx| screen.save(cx));
        screen.read_with(cx, |s, _| {
            assert_eq!(s.notice.as_deref(), Some("Nothing to save."));
        });
        let posts = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() != "/auth/login")
            .count();
        assert_eq!(posts, 0);
    }

    #[gpui::test]
    fn load_fills_the_form_from_the_daemon(cx: &mut gpui::TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.read_with(cx, |s, cx| {
            assert!(s.error().is_none(), "{:?}", s.error());
            let draft = s.draft(cx);
            assert_eq!(draft.download_folder, "/data/in");
            assert_eq!(draft.download_bps, "1000000");
            assert_eq!(draft.peer_limit, "50");
            assert_eq!(draft.listen_port, "6881");
            assert!(draft.dht);
            assert!(!draft.lsd);
            let baseline = s.baseline.as_ref().expect("baseline kept for save");
            assert!(draft.changes(baseline).unwrap().is_empty());
        });
    }

    #[gpui::test]
    fn refused_save_shows_the_error_bar(cx: &mut gpui::TestAppContext) {
        let (runtime, server) = daemon(cx);
        runtime.block_on(async {
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .and(wiremock::matchers::path("/torrents/seed_limits"))
                .respond_with(wiremock::ResponseTemplate::new(500))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&server)
                .await;
        });
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        let ratio = screen.read_with(cx, |s, _| s.form.ratio_limit.clone());
        ratio.update(cx, |field, cx| field.set_value("3.5", cx));
        screen.update(cx, |screen, cx| screen.save(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.read_with(cx, |s, _| {
            assert!(s.error().is_some(), "refused save must show the error bar");
            assert!(s.notice.is_none());
        });
    }

    #[gpui::test]
    fn edits_mark_the_form_dirty_and_revert_restores_the_snapshot(cx: &mut gpui::TestAppContext) {
        let (runtime, server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.read_with(cx, |s, cx| assert!(!s.is_dirty(cx), "nothing loaded"));
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        screen.read_with(cx, |s, cx| assert!(!s.is_dirty(cx), "fresh load is clean"));
        let ratio = screen.read_with(cx, |s, _| s.form.ratio_limit.clone());
        ratio.update(cx, |field, cx| field.set_value("9", cx));
        screen.update(cx, |screen, cx| {
            screen.dht = !screen.dht;
            cx.notify();
        });
        screen.read_with(cx, |s, cx| assert!(s.is_dirty(cx), "edits are dirty"));
        screen.update(cx, |screen, cx| screen.revert(cx));
        screen.read_with(cx, |s, cx| {
            assert!(!s.is_dirty(cx), "revert restores the loaded snapshot");
            assert_eq!(s.notice.as_deref(), Some(REVERTED_NOTICE));
            let draft = s.draft(cx);
            assert!(draft.dht);
            assert!(
                draft
                    .changes(s.baseline.as_ref().unwrap())
                    .unwrap()
                    .is_empty()
            );
        });
        let posts = runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == "POST" && req.url.path() != "/auth/login")
            .count();
        assert_eq!(posts, 0, "revert never posts");
    }

    #[gpui::test]
    fn a_save_leaves_the_form_clean(cx: &mut gpui::TestAppContext) {
        let (_runtime, _server) = daemon(cx);
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |screen, cx| screen.load(cx));
        drive(cx, |cx| screen.read_with(cx, |s, _| !s.is_busy()));
        let ratio = screen.read_with(cx, |s, _| s.form.ratio_limit.clone());
        ratio.update(cx, |field, cx| field.set_value("3.5", cx));
        screen.read_with(cx, |s, cx| assert!(s.is_dirty(cx)));
        screen.update(cx, |screen, cx| screen.save(cx));
        drive(cx, |cx| {
            screen.read_with(cx, |s, _| !s.is_busy() && s.notice.is_some())
        });
        // The fixture daemon still returns the old ratio, so the reload puts the
        // form back on the daemon's values: clean, not dirty.
        screen.read_with(cx, |s, cx| assert!(!s.is_dirty(cx)));
    }

    #[gpui::test]
    fn every_tab_is_selectable_and_unknown_ids_are_ignored(cx: &mut gpui::TestAppContext) {
        let screen = cx.new(SettingsScreen::new);
        for &(tab, id, _) in SettingsTab::ALL.iter() {
            if tab == SettingsTab::WebUi {
                continue; // resets the app-side form, covered in desktop_settings
            }
            screen.update(cx, |screen, cx| screen.select_tab(id, cx));
            screen.read_with(cx, |s, _| assert_eq!(s.tab(), tab));
        }
        screen.update(cx, |screen, cx| screen.select_tab("nope", cx));
        screen.read_with(cx, |s, _| assert_eq!(s.tab(), SettingsTab::Desktop));
    }

    #[test]
    fn schedule_days_bitmask_round_trips() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.schedule_days = 0b0011111; // Mon–Fri
        let changes = draft.changes(&snap).unwrap();
        let sched = changes.schedule.expect("schedule changed");
        assert_eq!(sched.days, 0b0011111);
    }

    #[test]
    fn hhmm_schedule_round_trips() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.schedule_start = "08:30".into();
        draft.schedule_end = "23:00".into();
        let changes = draft.changes(&snap).unwrap();
        let sched = changes.schedule.expect("schedule changed");
        assert_eq!(sched.start_minutes, 510);
        assert_eq!(sched.end_minutes, 1380);
    }

    #[test]
    fn bad_hhmm_produces_error() {
        assert!(hhmm_error("08:00", "Start").is_none());
        assert!(hhmm_error("25:00", "Start").is_some());
        assert!(hhmm_error("abc", "Start").is_some());
        assert!(hhmm_error("", "Start").is_none());
    }

    #[test]
    fn recheck_limits_round_trip() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.concurrent_recheck_limit = "4".into();
        draft.recheck_read_mibps = "50".into();
        let changes = draft.changes(&snap).unwrap();
        let adv = changes.advanced.expect("advanced changed");
        assert_eq!(adv.concurrent_recheck_limit, Some(4));
        assert_eq!(adv.recheck_read_mibps, Some(50));
    }

    #[test]
    fn recheck_limit_out_of_range_is_an_error() {
        let snap = snapshot();
        let mut draft = SettingsDraft::from_snapshot(&snap);
        draft.concurrent_recheck_limit = "0".into();
        let errs = draft.errors();
        assert!(errs.contains_key("concurrent_recheck_limit"));
    }

    /// The tab strip sits over the form: no second nav column beside the shell's.
    #[gpui::test]
    fn the_form_starts_at_the_left_edge_under_a_tab_strip(cx: &mut gpui::TestAppContext) {
        cx.update(fluent_core::Theme::init);
        let (_screen, mut vcx) = cx.add_window_view(|_, cx| SettingsScreen::new(cx));
        vcx.run_until_parked();
        let form = vcx
            .debug_bounds("settings-form")
            .expect("settings form is painted");
        assert!(
            form.origin.x < px(1.0),
            "the form must not sit behind a sub-nav column, got x = {:?}",
            form.origin.x
        );
        assert!(
            form.origin.y > px(40.0),
            "the header and tab strip sit above it"
        );
    }
}
