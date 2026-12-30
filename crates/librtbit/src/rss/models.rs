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

/// Extract a canonical info-hash key from a magnet link or torrent URL.
///
/// Normalizes v1 hex and base32 magnet hashes to `btih:<40-char lowercase hex>`,
/// v2 magnet hashes to `btmh:<lowercase hex>`, and extracts standalone 40-char
/// hex SHA-1 hashes from `.torrent` URLs so matching magnet and torrent links
/// produce the same key.
pub fn extract_info_hash_key(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(magnet) = librtbit_core::magnet::Magnet::parse(trimmed) {
        if let Some(id20) = magnet.as_id20() {
            return Some(format!("btih:{}", id20.as_string()));
        }
        if let Some(id32) = magnet.as_id32() {
            return Some(format!("btmh:{}", id32.as_string()));
        }
    }
    extract_sha1_hex_token(trimmed).map(|hex| format!("btih:{hex}"))
}

fn extract_sha1_hex_token(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let token = &bytes[start..i];
            if token.len() == 40 && token.iter().all(|b| b.is_ascii_hexdigit()) {
                return Some(s[start..i].to_ascii_lowercase());
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Combine RSS items from different feeds when their torrent or magnet hash matches.
///
/// Preserves the position of the first item seen for each hash. Items from the same
/// feed are not collapsed into each other. Combined items list all unique feed names
/// sorted alphabetically and separated by `", "`, and merge metadata (`downloaded`,
/// `downloaded_at`, `published_at`, `size_bytes`, `category`, `url`).
pub fn combine_duplicate_items(items: Vec<RssItem>) -> Vec<RssItem> {
    use std::collections::{BTreeSet, HashMap};

    struct Group {
        item_index: usize,
        feeds: BTreeSet<String>,
    }

    let mut result: Vec<RssItem> = Vec::with_capacity(items.len());
    // Maps hash key -> list of groups (so items from the same feed stay separate).
    let mut by_hash: HashMap<String, Vec<Group>> = HashMap::new();

    for item in items {
        let Some(key) = item.url.as_deref().and_then(extract_info_hash_key) else {
            result.push(item);
            continue;
        };

        let groups = by_hash.entry(key).or_default();
        if let Some(group) = groups
            .iter_mut()
            .find(|g| !g.feeds.contains(&item.feed_name))
        {
            group.feeds.insert(item.feed_name);
            let existing = &mut result[group.item_index];
            existing.feed_name = group.feeds.iter().cloned().collect::<Vec<_>>().join(", ");
            if item.downloaded {
                existing.downloaded = true;
                if existing.downloaded_at.is_none() {
                    existing.downloaded_at = item.downloaded_at;
                }
            }
            if existing.published_at.is_none() {
                existing.published_at = item.published_at;
            }
            if existing.size_bytes == 0 && item.size_bytes > 0 {
                existing.size_bytes = item.size_bytes;
            }
            if existing.category.is_none() {
                existing.category = item.category;
            }
            if existing.url.is_none() {
                existing.url = item.url;
            }
        } else {
            let mut feeds = BTreeSet::new();
            feeds.insert(item.feed_name.clone());
            let item_index = result.len();
            result.push(item);
            groups.push(Group { item_index, feeds });
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(id: &str, feed: &str, url: Option<&str>) -> RssItem {
        RssItem {
            id: id.into(),
            feed_name: feed.into(),
            title: format!("Item {id}"),
            url: url.map(str::to_owned),
            published_at: None,
            first_seen_at: Timestamp::UNIX_EPOCH,
            downloaded: false,
            downloaded_at: None,
            category: None,
            size_bytes: 0,
        }
    }

    #[test]
    fn extract_info_hash_key_matches_hex_base32_and_torrent_url() {
        let hex_lower = "0123456789abcdef0123456789abcdef01234567";
        let hex_upper = "0123456789ABCDEF0123456789ABCDEF01234567";
        // Base32 encoding of 0123456789abcdef0123456789abcdef01234567
        let base32 = "AERUKZ4JV7ASGSK7QERUKZ4JV7ASGSK7";

        let expected = Some(format!("btih:{hex_lower}"));
        assert_eq!(
            extract_info_hash_key(&format!("magnet:?xt=urn:btih:{hex_lower}&dn=Example")),
            expected
        );
        assert_eq!(
            extract_info_hash_key(&format!("magnet:?xt=urn:btih:{hex_upper}")),
            expected
        );
        assert_eq!(
            extract_info_hash_key(&format!("magnet:?xt=urn:btih:{base32}")),
            expected
        );
        assert_eq!(
            extract_info_hash_key(&format!(
                "https://tracker.example/torrents/{hex_upper}.torrent"
            )),
            expected
        );
        assert_eq!(
            extract_info_hash_key(&format!("https://tracker.example/dl?hash={hex_lower}")),
            expected
        );
        // 64-char hex token must not match as a 40-char SHA-1 hash.
        assert_eq!(
            extract_info_hash_key(
                "https://tracker.example/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.torrent"
            ),
            None
        );
        assert_eq!(
            extract_info_hash_key("https://tracker.example/file.torrent"),
            None
        );
    }

    #[test]
    fn combine_duplicate_items_merges_across_feeds_and_preserves_metadata() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let mut a = make_item("a", "Feed B", Some(&format!("magnet:?xt=urn:btih:{hash}")));
        a.size_bytes = 0;
        let mut b = make_item(
            "b",
            "Feed A",
            Some(&format!("https://example.org/{hash}.torrent")),
        );
        b.downloaded = true;
        b.downloaded_at = Some(Timestamp::UNIX_EPOCH);
        b.size_bytes = 1234;
        b.category = Some("Movies".into());
        let c = make_item(
            "c",
            "Feed A",
            Some("magnet:?xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff"),
        );
        let d = make_item("d", "Feed C", None);

        let combined = combine_duplicate_items(vec![a, b, c, d]);
        assert_eq!(combined.len(), 3);
        assert_eq!(combined[0].id, "a");
        assert_eq!(combined[0].feed_name, "Feed A, Feed B");
        assert!(combined[0].downloaded);
        assert_eq!(combined[0].downloaded_at, Some(Timestamp::UNIX_EPOCH));
        assert_eq!(combined[0].size_bytes, 1234);
        assert_eq!(combined[0].category.as_deref(), Some("Movies"));
        assert_eq!(combined[1].id, "c");
        assert_eq!(combined[2].id, "d");
    }

    #[test]
    fn combine_duplicate_items_does_not_merge_same_feed() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let a = make_item("a", "Feed A", Some(&format!("magnet:?xt=urn:btih:{hash}")));
        let b = make_item(
            "b",
            "Feed A",
            Some(&format!("https://example.org/{hash}.torrent")),
        );

        let combined = combine_duplicate_items(vec![a, b]);
        assert_eq!(combined.len(), 2);
        assert_eq!(combined[0].feed_name, "Feed A");
        assert_eq!(combined[1].feed_name, "Feed A");
    }
}
