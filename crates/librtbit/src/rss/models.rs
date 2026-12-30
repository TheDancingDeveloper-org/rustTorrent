use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// A discovered item from an RSS feed, persisted in the database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RssItem {
    /// Feed entry ID (from the RSS feed)
    pub id: String,
    /// Name of the feed this came from
    pub feed_name: String,
    /// Title of the entry
    pub title: String,
    /// Torrent download URL (torrent file or magnet link)
    pub url: Option<String>,
    /// When the entry was published (from feed)
    #[serde(default, with = "crate::timestamp::serde_z_opt")]
    pub published_at: Option<Timestamp>,
    /// When we first saw this item
    #[serde(with = "crate::timestamp::serde_z")]
    pub first_seen_at: Timestamp,
    /// Whether this item has been downloaded
    pub downloaded: bool,
    /// When it was downloaded (if applicable)
    #[serde(default, with = "crate::timestamp::serde_z_opt")]
    pub downloaded_at: Option<Timestamp>,
    /// Category used when downloaded
    pub category: Option<String>,
    /// Size in bytes (if available from feed)
    pub size_bytes: u64,
}

/// A download rule that automatically enqueues matching RSS feed items.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RssRule {
    /// Unique rule identifier
    pub id: String,
    /// Human-readable name for the rule
    pub name: String,
    /// Which feed(s) this rule applies to (one or more feed names)
    pub feed_names: Vec<String>,
    /// Category to assign to downloaded torrents
    pub category: Option<String>,
    /// Download priority (0=low, 1=normal, 2=high, 3=force)
    pub priority: i32,
    /// Regex to match against feed item titles
    pub match_regex: String,
    /// Whether this rule is active
    pub enabled: bool,
    /// Skip an episode already downloaded for the series (smart episode
    /// filter). Rules stored before the setting existed keep this on.
    #[serde(default = "default_true")]
    pub track_episodes: bool,
}

fn default_true() -> bool {
    true
}

/// One episode a rule matched and downloaded, newest first in listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RssRuleEpisode {
    /// Series key the episode was recorded under.
    pub show: String,
    pub season: u32,
    pub episode: u32,
    /// Feed item title that matched.
    pub title: String,
    #[serde(with = "crate::timestamp::serde_z")]
    pub matched_at: Timestamp,
    /// Torrent the item was added as, when the session reported one.
    pub torrent_id: Option<usize>,
}

/// A tracked series entry (similar to FlexGet's series plugin) that matches
/// feed items by show name, optional quality, and optional release group,
/// while keeping track of downloaded episodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RssSeries {
    /// Unique series identifier
    pub id: String,
    /// Show name to match against feed item titles (e.g. "Severance")
    pub name: String,
    /// Optional quality filter (e.g. "1080p", "2160p", "720p", "WEB-DL")
    #[serde(default)]
    pub quality: Option<String>,
    /// Optional release group filter (e.g. "FLUX", "NTb", "SubsPlease")
    #[serde(default)]
    pub release_group: Option<String>,
    /// Feed names this series applies to; empty means all feeds.
    #[serde(default)]
    pub feed_names: Vec<String>,
    /// Category to assign to downloaded torrents
    #[serde(default)]
    pub category: Option<String>,
    /// Optional destination folder for downloaded torrents of this series.
    /// Supports `{show}`, `{season}`, and `{season_padded}` (or `{season:02}`) placeholders.
    #[serde(default)]
    pub destination_path: Option<String>,
    /// Whether this series is actively tracked
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Highest season recorded for this series, if any
    #[serde(default)]
    pub latest_season: Option<u32>,
    /// Highest episode recorded in `latest_season`, if any
    #[serde(default)]
    pub latest_episode: Option<u32>,
    /// Total number of recorded episodes for this series
    #[serde(default)]
    pub episode_count: usize,
}

/// An RSS item that matches a tracked series, annotated with episode info.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RssSeriesMatch {
    /// The matching RSS feed item
    pub item: RssItem,
    /// Parsed season number
    pub season: u32,
    /// Parsed episode number
    pub episode: u32,
    /// Whether this episode is already recorded in `rss_episodes`
    pub already_tracked: bool,
}

/// Summary returned after catching up on pending episodes for a tracked series.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RssSeriesCatchUpResult {
    /// Number of pending episodes queued for download
    pub downloaded: usize,
    /// Number of matching items skipped (already downloaded, tracked or managed,
    /// being downloaded, duplicate episode, or no URL)
    pub skipped: usize,
    /// Titles that failed to enqueue, with error messages, and a note when time ran out
    pub errors: Vec<String>,
}
