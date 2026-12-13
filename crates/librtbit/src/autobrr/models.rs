use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_irc_port() -> u16 {
    6697
}

fn default_rate_limit_ms() -> u64 {
    // Two messages a second keeps us under every common network's flood limit.
    500
}

/// One IRC channel to join, with its key when it has one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrcChannel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// A tracker IRC network the listener stays connected to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrcNetwork {
    /// Stable identifier, chosen by the user (e.g. `"mytracker"`).
    pub id: String,
    /// Display name.
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub server: String,
    #[serde(default = "default_irc_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub tls: bool,
    /// Accept an invalid or self-signed certificate. Off by default.
    #[serde(default)]
    pub tls_skip_verify: bool,
    pub nick: String,
    /// Username sent with USER. Defaults to the nick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realname: Option<String>,
    /// Server password (PASS), when the network wants one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_password: Option<String>,
    /// NickServ password. With `sasl` set it is sent as SASL PLAIN instead
    /// of an IDENTIFY message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickserv_password: Option<String>,
    #[serde(default)]
    pub sasl: bool,
    /// Raw IRC lines sent after registration, before joining, e.g. an invite
    /// request: `PRIVMSG Announcer :!invite <irckey>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_commands: Vec<String>,
    #[serde(default)]
    pub channels: Vec<IrcChannel>,
    /// Minimum gap between two lines we send.
    #[serde(default = "default_rate_limit_ms")]
    pub rate_limit_ms: u64,
}

impl IrcNetwork {
    /// A copy with every password and channel key replaced, for API listings.
    pub fn redacted(&self) -> Self {
        let mut n = self.clone();
        let mask = |v: &mut Option<String>| {
            if v.is_some() {
                *v = Some(REDACTED.to_string());
            }
        };
        mask(&mut n.server_password);
        mask(&mut n.nickserv_password);
        for c in &mut n.channels {
            mask(&mut c.key);
        }
        n
    }

    /// Fill redacted secrets in `self` from `previous`, so a client that
    /// round-trips a listing does not overwrite stored passwords with the mask.
    pub fn keep_secrets_from(&mut self, previous: &IrcNetwork) {
        let keep = |new: &mut Option<String>, old: &Option<String>| {
            if new.as_deref() == Some(REDACTED) {
                *new = old.clone();
            }
        };
        keep(&mut self.server_password, &previous.server_password);
        keep(&mut self.nickserv_password, &previous.nickserv_password);
        for c in &mut self.channels {
            if let Some(old) = previous.channels.iter().find(|o| o.name == c.name) {
                keep(&mut c.key, &old.key);
            }
        }
    }
}

/// The text that replaces a secret in API listings.
pub const REDACTED: &str = "<redacted>";

/// How a tracker's announce lines are read and its torrents fetched.
///
/// Modeled on autobrr's indexer definitions: one or more regular expressions
/// with named capture groups, tried in order, and a download URL template.
///
/// Recognised group names: `torrentName` (required), `torrentId`,
/// `category`, `size`, `uploader`, `tags`, `freeleech`, `url`, `year`,
/// `group`, `resolution`, `source`, `codec`. Other groups are kept as
/// variables for the URL template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexerDef {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// The [`IrcNetwork::id`] the announces arrive on.
    pub network_id: String,
    /// Channels announces are read from. Empty means every joined channel.
    #[serde(default)]
    pub channels: Vec<String>,
    /// Nicks allowed to announce. Empty means anyone in the channel.
    #[serde(default)]
    pub announcers: Vec<String>,
    /// Announce regexes, tried in order; the first that matches wins.
    pub patterns: Vec<String>,
    /// Download URL template. `{name}` is replaced by a captured group or a
    /// setting, URL-encoded. When empty, the `url` capture is used as is.
    #[serde(default)]
    pub download_url_template: String,
    /// Per-tracker secrets and options: `passkey`, `rsskey`, `api_key`,
    /// `cookie`, ... Available to the URL template and to headers.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Extra headers sent when fetching the torrent, templated like the URL.
    /// A `cookie` setting is sent as `Cookie` automatically.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl IndexerDef {
    pub fn redacted(&self) -> Self {
        let mut d = self.clone();
        for v in d.settings.values_mut() {
            *v = REDACTED.to_string();
        }
        for v in d.headers.values_mut() {
            if v.contains('{') {
                continue; // a template names a setting; it holds no secret itself
            }
            *v = REDACTED.to_string();
        }
        d
    }

    pub fn keep_secrets_from(&mut self, previous: &IndexerDef) {
        for (k, v) in self.settings.iter_mut() {
            if v == REDACTED
                && let Some(old) = previous.settings.get(k)
            {
                *v = old.clone();
            }
        }
        for (k, v) in self.headers.iter_mut() {
            if v == REDACTED
                && let Some(old) = previous.headers.get(k)
            {
                *v = old.clone();
            }
        }
    }
}

/// The window [`Filter::max_downloads`] counts grabs over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadWindow {
    Hour,
    #[default]
    Day,
    Week,
    Month,
    Ever,
}

impl DownloadWindow {
    /// Length of the window in seconds; `None` for [`DownloadWindow::Ever`].
    pub fn seconds(self) -> Option<i64> {
        match self {
            Self::Hour => Some(3_600),
            Self::Day => Some(86_400),
            Self::Week => Some(7 * 86_400),
            Self::Month => Some(30 * 86_400),
            Self::Ever => None,
        }
    }
}

/// Events a webhook can be sent for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A filter matched (sent before the grab).
    Match,
    /// The torrent was added to the session.
    Grab,
    /// Every filter rejected the release.
    Reject,
    /// A matched release could not be grabbed.
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Webhook {
    pub url: String,
    /// Events that trigger it. Empty means grab only.
    #[serde(default)]
    pub on: Vec<EventKind>,
}

impl Webhook {
    pub fn fires_on(&self, kind: EventKind) -> bool {
        if self.on.is_empty() {
            kind == EventKind::Grab
        } else {
            self.on.contains(&kind)
        }
    }
}

/// What happens to a release a filter matched.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterActions {
    pub save_path: Option<String>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub paused: bool,
    /// Add without hashing: trust the data already on disk (cross-seeding).
    pub skip_check: bool,
    pub upload_limit_kib: Option<u32>,
    pub download_limit_kib: Option<u32>,
    pub ratio_limit: Option<f64>,
    pub seeding_time_limit_mins: Option<u64>,
    /// Reannounce while the tracker reports the torrent unregistered (common
    /// right after an announce). 0 turns the retry off.
    pub reannounce_retries: u32,
    /// Seconds between two retries. Defaults to 7.
    pub reannounce_interval_secs: Option<u64>,
}

/// A release filter. Every set criterion must pass for a match.
///
/// List criteria are case-insensitive. Release name patterns are globs
/// (`*`, `?`) unless `use_regex` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Higher priority filters are tried first; the first match grabs.
    #[serde(default)]
    pub priority: i32,
    /// Indexer ids this filter applies to. Empty means all.
    #[serde(default)]
    pub indexers: Vec<String>,
    #[serde(default)]
    pub match_releases: Vec<String>,
    #[serde(default)]
    pub except_releases: Vec<String>,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub match_categories: Vec<String>,
    #[serde(default)]
    pub except_categories: Vec<String>,
    /// The release must carry at least one of these tags.
    #[serde(default)]
    pub match_tags: Vec<String>,
    #[serde(default)]
    pub except_tags: Vec<String>,
    #[serde(default)]
    pub freeleech_only: bool,
    /// Human size such as `"500MB"` or `"1.5 GiB"`.
    #[serde(default)]
    pub min_size: Option<String>,
    #[serde(default)]
    pub max_size: Option<String>,
    #[serde(default)]
    pub resolutions: Vec<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub codecs: Vec<String>,
    #[serde(default)]
    pub hdr: Vec<String>,
    #[serde(default)]
    pub match_groups: Vec<String>,
    #[serde(default)]
    pub except_groups: Vec<String>,
    #[serde(default)]
    pub match_uploaders: Vec<String>,
    #[serde(default)]
    pub except_uploaders: Vec<String>,
    /// Years or ranges: `"2019,2021-2026"`.
    #[serde(default)]
    pub years: Option<String>,
    #[serde(default)]
    pub max_downloads: Option<u32>,
    #[serde(default)]
    pub max_downloads_window: DownloadWindow,
    /// Skip a release whose normalised name was already grabbed.
    #[serde(default = "default_true")]
    pub dedupe: bool,
    #[serde(default)]
    pub actions: FilterActions,
    #[serde(default)]
    pub webhooks: Vec<Webhook>,
}

/// A parsed announce.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub indexer_id: String,
    pub indexer_name: String,
    pub network_id: String,
    pub channel: String,
    pub announcer: String,
    /// The announce line as received, IRC formatting removed.
    pub raw: String,
    pub name: String,
    pub torrent_id: Option<String>,
    pub category: Option<String>,
    pub size: Option<u64>,
    pub uploader: Option<String>,
    pub tags: Vec<String>,
    pub freeleech: bool,
    pub download_url: Option<String>,
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub codec: Option<String>,
    pub hdr: Vec<String>,
    pub group: Option<String>,
    pub year: Option<u16>,
    /// Lower-cased name with separators collapsed; the dedupe key.
    pub normalized: String,
}

/// What happened to a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseStatus {
    /// Added to the session.
    Grabbed,
    /// At least one filter applied, none matched.
    Rejected,
    /// A filter matched but the fetch or add failed.
    Error,
    /// Matched in a dry run; nothing was added.
    DryRun,
}

impl ReleaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grabbed => "grabbed",
            Self::Rejected => "rejected",
            Self::Error => "error",
            Self::DryRun => "dry_run",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "grabbed" => Self::Grabbed,
            "rejected" => Self::Rejected,
            "error" => Self::Error,
            "dry_run" => Self::DryRun,
            _ => return None,
        })
    }
}

/// Why one filter did or did not take a release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterVerdict {
    pub filter_id: String,
    pub filter_name: String,
    pub matched: bool,
    /// Every failed criterion, e.g. `"size 300 MB below min 1 GB"`.
    pub reasons: Vec<String>,
}

/// One entry in the release history and on the live feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseEvent {
    pub id: i64,
    /// Unix seconds.
    pub at: i64,
    pub status: ReleaseStatus,
    pub release: Release,
    /// The filter that grabbed (or would have grabbed) it.
    pub filter_id: Option<String>,
    pub filter_name: Option<String>,
    /// Per-filter verdicts, so the UI can show why each filter passed.
    pub verdicts: Vec<FilterVerdict>,
    pub error: Option<String>,
    pub torrent_id: Option<usize>,
}

/// Connection state of one network, for the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkStatus {
    pub network_id: String,
    pub connected: bool,
    pub joined: Vec<String>,
    pub last_error: Option<String>,
    /// Unix seconds of the last line received.
    pub last_line_at: Option<i64>,
}
