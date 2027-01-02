use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use jiff::Timestamp;
use parking_lot::Mutex;
use tokio::time::Instant;
use tracing::{info, warn};

use super::config::RssFeedConfig;
use super::db::{HISTORY_LIMIT_DEFAULT, NewDownload, RssDatabase};
use super::fetch;
use super::models::RssItem;
use super::rules::{self, RuleDecision};
use crate::api::Api;
use crate::session::AddTorrent;

/// Background RSS feed monitor that polls configured feeds for torrent links,
/// persists all discovered items to the database, and automatically enqueues
/// items that match download rules.
pub struct RssMonitor {
    db: Arc<Mutex<RssDatabase>>,
    api: Api,
    rss_history_limit: Option<usize>,
    notify: Arc<tokio::sync::Notify>,
    /// Stored items to look at again on the next poll, by feed: they were
    /// passed over only because another download of the episode was running.
    retry: Mutex<HashMap<String, HashSet<String>>>,
}

impl RssMonitor {
    pub fn new(db: Arc<Mutex<RssDatabase>>, api: Api, rss_history_limit: Option<usize>) -> Self {
        Self {
            db,
            api,
            rss_history_limit,
            notify: Arc::new(tokio::sync::Notify::new()),
            retry: Mutex::default(),
        }
    }

    /// Returns a handle that wakes the monitor loop so it sees feed changes
    /// immediately.
    pub fn notify_handle(&self) -> Arc<tokio::sync::Notify> {
        self.notify.clone()
    }

    /// Run the monitor loop forever, polling each feed at its configured
    /// interval. A feed that was added or changed is polled as soon as the
    /// loop is woken through [`Self::notify_handle`].
    pub async fn run(self) {
        info!("Starting RSS monitor");

        let client = pinned_client().expect("Failed to create HTTP client");
        let (monitor, client) = (&self, &client);
        self.schedule(|feed| async move { monitor.check_feed(client, &feed).await })
            .await;
    }

    /// The loop behind [`Self::run`], with the feed check passed in.
    async fn schedule<F>(&self, check: impl Fn(RssFeedConfig) -> F)
    where
        F: Future<Output = anyhow::Result<()>>,
    {
        // What each feed looked like when it was last polled, and when.
        let mut polled: HashMap<String, (RssFeedConfig, Instant)> = HashMap::new();

        loop {
            // Load feeds from the database each iteration so API changes are picked up
            let mut feeds = {
                let db = self.db.lock();
                db.feed_list().unwrap_or_default()
            };
            feeds.retain(|f| f.enabled);
            // Forget removed and disabled feeds, so they poll at once if they return.
            polled.retain(|name, _| feeds.iter().any(|f| &f.name == name));

            for feed in &feeds {
                let due = polled.get(&feed.name).is_none_or(|(seen, at)| {
                    seen != feed || at.elapsed() >= Duration::from_secs(feed.poll_interval_secs)
                });
                if !due {
                    continue;
                }

                if let Err(e) = check(feed.clone()).await {
                    warn!(feed = %feed.name, error = %e, "RSS feed check failed");
                }
                polled.insert(feed.name.clone(), (feed.clone(), Instant::now()));
            }

            // Prune old items based on config
            self.prune_items();

            // Sleep until the next feed is due, or check again in a minute when
            // there is none.
            let wait = polled
                .values()
                .map(|(feed, at)| {
                    Duration::from_secs(feed.poll_interval_secs).saturating_sub(at.elapsed())
                })
                .min()
                .unwrap_or(Duration::from_secs(60));

            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.notify.notified() => {}
            }
        }
    }

    fn prune_items(&self) {
        let db = self.db.lock();
        // Read every time, so a change made through the API applies on the next poll.
        let limit = match db.history_limit() {
            Ok(saved) => saved
                .or(self.rss_history_limit)
                .unwrap_or(HISTORY_LIMIT_DEFAULT),
            Err(e) => {
                warn!(error = %e, "could not read the RSS history limit; not pruning");
                return;
            }
        };
        if let Ok(count) = db.rss_item_count()
            && count > limit
            && let Ok(pruned) = db.rss_items_prune(limit)
            && pruned > 0
        {
            info!(pruned, "Pruned old RSS items");
        }
    }

    async fn read_feed_body(client: &reqwest::Client, url: &str) -> anyhow::Result<Vec<u8>> {
        // file:// is only a test seam. A feed URL has already been refused
        // unless it is http(s), so this branch never runs for a stored feed.
        if url.starts_with("file://") {
            let path = file_url_to_path(url)?;
            let bytes = tokio::fs::read(&path).await.map_err(|e| {
                anyhow::anyhow!("error reading RSS feed file {}: {e}", path.display())
            })?;
            return fetch::cap_feed_body(&bytes);
        }

        let _ = client;
        let limits = crate::safe_fetch::FetchLimits {
            max_bytes: fetch::MAX_FEED_BYTES,
            ..Default::default()
        };
        let headers = [
            (
                reqwest::header::USER_AGENT.as_str().to_owned(),
                format!("rustTorrent/{}", env!("CARGO_PKG_VERSION")),
            ),
            (
                reqwest::header::ACCEPT.as_str().to_owned(),
                "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9, */*;q=0.8".to_owned(),
            ),
        ];
        crate::safe_fetch::fetch_bytes_with_headers(url, &headers, &limits).await
    }

    async fn check_feed(
        &self,
        client: &reqwest::Client,
        feed: &RssFeedConfig,
    ) -> anyhow::Result<()> {
        info!(feed = %feed.name, url = %feed.url, "Checking RSS feed");

        fetch::check_feed_url(&feed.url).map_err(|e| anyhow::anyhow!("{e}"))?;
        let body = Self::read_feed_body(client, &feed.url).await?;
        let parsed = feed_rs::parser::parse(&body[..])?;
        self.process_feed(feed, &parsed).await
    }

    /// Store the new entries of a fetched feed and download the wanted ones.
    async fn process_feed(
        &self,
        feed: &RssFeedConfig,
        parsed: &feed_rs::model::Feed,
    ) -> anyhow::Result<()> {
        // Compile the feed filter if one is set. An oversized or invalid
        // pattern filters everything out rather than running unbounded.
        let filter = feed
            .filter_regex
            .as_ref()
            .and_then(|r| rules::BoundedPattern::compile(r).ok());

        // Load download rules for this feed
        let (rules, series_list) = {
            let db = self.db.lock();
            let rules = db
                .rss_rule_list()
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.enabled && r.feed_names.iter().any(|n| n == &feed.name))
                .collect::<Vec<_>>();
            let series_list = db
                .rss_series_list()
                .unwrap_or_default()
                .into_iter()
                .filter(|s| {
                    s.enabled
                        && (s.feed_names.is_empty() || s.feed_names.iter().any(|n| n == &feed.name))
                })
                .collect::<Vec<_>>();
            (rules, series_list)
        };

        let mut new_items = 0;
        // Taken out, so an entry the feed no longer lists is forgotten.
        let mut retry = self.retry.lock().remove(&feed.name).unwrap_or_default();

        for entry in &parsed.entries {
            let title = entry
                .title
                .as_ref()
                .map(|t| t.content.clone())
                .unwrap_or_default();
            let entry_id = entry.id.clone();

            // Find torrent URL from links or media content
            let torrent_url = Self::extract_torrent_url(entry);

            // Extract size from enclosure/media, falling back to magnet `xl=` length.
            let size_bytes = entry
                .media
                .iter()
                .flat_map(|m| &m.content)
                .filter_map(|c| c.size)
                .next()
                .filter(|&s| s > 0)
                .or_else(|| torrent_url.as_deref().and_then(extract_magnet_size))
                .unwrap_or(0);

            // Extract published date (feed-rs reports jiff zoned timestamps)
            let published_at: Option<Timestamp> = entry
                .published
                .as_ref()
                .or(entry.updated.as_ref())
                .map(|d| d.timestamp());

            // Persist ALL items to DB (regardless of filter)
            let item = RssItem {
                id: entry_id.clone(),
                feed_name: feed.name.clone(),
                title: title.clone(),
                url: torrent_url.clone(),
                published_at,
                first_seen_at: Timestamp::now(),
                downloaded: false,
                downloaded_at: None,
                category: feed.category.clone(),
                size_bytes,
            };

            // Check if already in DB (dedup)
            let already_exists = {
                let db = self.db.lock();
                db.rss_item_exists(&entry_id).unwrap_or(false)
            };

            if !already_exists {
                let db = self.db.lock();
                let _ = db.rss_item_upsert(&item);
                new_items += 1;
            } else if !retry.remove(&entry_id) {
                continue; // Already processed
            }

            let Some(ref url) = torrent_url else {
                continue;
            };

            // Check if this item should be auto-downloaded:
            // 1. Feed-level filter must pass (if set)
            let passes_filter = match filter {
                Some(ref re) => re.is_match(&title),
                None => true,
            };

            if !passes_filter {
                continue;
            }

            // 2. Check per-feed rules, skipping episodes already downloaded.
            let tracker = {
                let db = self.db.lock();
                db.episodes_load().unwrap_or_default()
            };
            let decision = rules::decide(&rules, &title, &tracker);

            // The rule or series that matched, and whether it tracks episodes.
            // A feed-level auto-download or tracked series always tracks.
            let (should_download, category, matched_rule, matched_series_id, destination_path) =
                match decision {
                    RuleDecision::Download {
                        category,
                        rule_id,
                        track_episodes,
                    } => (
                        true,
                        category.or_else(|| feed.category.clone()),
                        Some((rule_id, track_episodes)),
                        None,
                        None,
                    ),
                    RuleDecision::Skip => {
                        if let Some(series_match) =
                            rules::decide_series(&series_list, &feed.name, &title, &tracker)
                        {
                            (
                                true,
                                series_match.category.or_else(|| feed.category.clone()),
                                None,
                                Some(series_match.series_id),
                                series_match.destination_path,
                            )
                        } else if feed.auto_download && feed.filter_regex.is_none() {
                            (true, feed.category.clone(), None, None, None)
                        } else {
                            (false, None, None, None, None)
                        }
                    }
                };

            if !should_download {
                continue;
            }

            // Catch-up or a manual download may be fetching this item, or
            // another release of the episode, right now. Claimed until the
            // download is recorded below; a failure releases it.
            let parsed_episode = rules::parse_episode(&title);
            let series = rules::series_key(&title);
            let skips_seen = matched_series_id.is_some()
                || matched_rule.as_ref().is_some_and(|(_, track)| *track);
            let episode_claim = parsed_episode
                .filter(|_| skips_seen && !series.is_empty())
                .map(|episode| (series.as_str(), episode));
            let claim = self.db.lock().claim_new_download(&entry_id, episode_claim);
            let _claim = match claim {
                Ok(NewDownload::Claimed(claim)) => claim,
                Ok(NewDownload::AlreadyDone) => {
                    info!(title = %title, "RSS item is already downloaded");
                    continue;
                }
                Ok(NewDownload::InFlight) => {
                    info!(title = %title, "RSS item is being downloaded; checking again on the next poll");
                    self.retry
                        .lock()
                        .entry(feed.name.clone())
                        .or_default()
                        .insert(entry_id);
                    continue;
                }
                Err(e) => {
                    warn!(title = %title, error = %e, "Failed to check RSS download history");
                    continue;
                }
            };

            let matched_series_name = matched_series_id
                .as_deref()
                .and_then(|sid| series_list.iter().find(|s| s.id == sid))
                .map(|s| s.name.as_str());
            let output_folder_root = rules::resolve_series_destination(
                destination_path.as_deref(),
                matched_series_name,
                parsed_episode,
            );

            info!(feed = %feed.name, title = %title, url = %url, "Auto-downloading RSS item");

            match self
                .add_torrent_with_fallback(
                    url,
                    &entry_id,
                    category.as_deref(),
                    output_folder_root.as_deref(),
                )
                .await
            {
                Ok((torrent_id, newly_added)) => {
                    let db = self.db.lock();
                    if let Err(e) = db.rss_item_mark_downloaded(&entry_id, category.as_deref()) {
                        warn!(item = %entry_id, error = %e, "Failed to mark RSS item as downloaded");
                    }
                    if let Some(episode) = parsed_episode {
                        let has_key = !series.is_empty();
                        let track = matched_rule.as_ref().is_none_or(|(_, track)| *track);
                        if track
                            && has_key
                            && let Err(e) = db.episode_record(&series, episode)
                        {
                            warn!(series = %series, error = %e, "Failed to record RSS episode");
                        }
                        if let Some((rule_id, _)) = &matched_rule
                            && let Err(e) = db.rule_episode_record(
                                rule_id,
                                &super::models::RssRuleEpisode {
                                    show: series.clone(),
                                    season: episode.season,
                                    episode: episode.episode,
                                    title: title.clone(),
                                    matched_at: Timestamp::now(),
                                    torrent_id,
                                },
                            )
                        {
                            warn!(rule_id = %rule_id, error = %e, "Failed to record rule episode history");
                        }
                        if let Some(series_id) = &matched_series_id
                            && let Err(e) = db.series_episode_record(
                                series_id,
                                &super::models::RssRuleEpisode {
                                    show: series.clone(),
                                    season: episode.season,
                                    episode: episode.episode,
                                    title: title.clone(),
                                    matched_at: Timestamp::now(),
                                    torrent_id,
                                },
                            )
                        {
                            warn!(series_id = %series_id, error = %e, "Failed to record series episode history");
                        }
                    }
                    let targets = if newly_added {
                        db.notification_list().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    drop(db);
                    if newly_added && !targets.is_empty() {
                        let matched_series = matched_series_id
                            .as_deref()
                            .and_then(|sid| series_list.iter().find(|s| s.id == sid));
                        let show_name = matched_series
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| series.clone());
                        let quality = matched_series.and_then(|s| s.quality.clone());
                        let release_group = matched_series
                            .and_then(|s| s.release_group.clone())
                            .or_else(|| rules::extract_release_group(&title));
                        let payload = super::notify::EpisodeNotification::for_episode(
                            super::notify::EpisodeNotificationEvent {
                                show: show_name,
                                season: parsed_episode.map(|ep| ep.season),
                                episode: parsed_episode.map(|ep| ep.episode),
                                title: title.clone(),
                                feed: feed.name.clone(),
                                quality,
                                release_group,
                                category: category.clone(),
                                torrent_id,
                            },
                        );
                        super::notify::dispatch_notifications(targets, payload);
                    }
                    info!(title = %title, newly_added, "RSS torrent processed");
                }
                Err(e) => {
                    warn!(title = %title, error = %e, "Failed to add RSS torrent");
                }
            }
        }

        if new_items > 0 {
            info!(feed = %feed.name, new_items, "RSS feed check complete");
        }

        Ok(())
    }

    /// Extract torrent URL from a feed entry's links or media content.
    /// Looks for .torrent files, magnet links, or application/x-bittorrent media types.
    fn extract_torrent_url(entry: &feed_rs::model::Entry) -> Option<String> {
        let is_magnet = |s: &str| {
            s.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"))
        };

        // Check for magnet links first (trim whitespace/newlines inside RSS <link>).
        entry
            .links
            .iter()
            .map(|l| l.href.trim())
            .find(|href| is_magnet(href))
            .map(str::to_string)
            .or_else(|| {
                // Check for .torrent file links
                entry.links.iter().find_map(|l| {
                    let href = l.href.trim();
                    if href.is_empty() {
                        return None;
                    }
                    let is_torrent = href.ends_with(".torrent")
                        || l.media_type
                            .as_deref()
                            .is_some_and(|mt| mt == "application/x-bittorrent");
                    is_torrent.then(|| href.to_string())
                })
            })
            .or_else(|| {
                // Check media content for torrent URLs
                entry.media.iter().flat_map(|m| &m.content).find_map(|c| {
                    let s = c.url.as_ref()?.as_str().trim();
                    (!s.is_empty() && (s.ends_with(".torrent") || is_magnet(s)))
                        .then(|| s.to_string())
                })
            })
            .or_else(|| {
                // Check enclosure-style links (RSS 2.0 enclosures often appear as links)
                entry.links.iter().find_map(|l| {
                    let href = l.href.trim();
                    if href.is_empty() {
                        return None;
                    }
                    let matches_type = l
                        .media_type
                        .as_deref()
                        .is_some_and(|mt| mt.contains("torrent") || mt.contains("magnet"));
                    matches_type.then(|| href.to_string())
                })
            })
            .or_else(|| {
                // Fall back to first non-empty link
                entry
                    .links
                    .iter()
                    .map(|l| l.href.trim())
                    .find(|href| !href.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                // Some magnet RSS feeds leave <link> empty and put the bare info hash in <guid>.
                magnet_from_info_hash(&entry.id)
            })
    }

    /// Add a torrent from `url`, falling back to a magnet URI derived from
    /// `item_id` when `url` is a valid non-magnet remote URL that fails to add.
    async fn add_torrent_with_fallback(
        &self,
        url: &str,
        item_id: &str,
        category: Option<&str>,
        output_folder_root: Option<&str>,
    ) -> anyhow::Result<(Option<usize>, bool)> {
        let url = url.trim();
        // Refuse forbidden schemes (e.g. file://) without falling back.
        crate::safe_fetch::check_remote_add_url(url)?;

        match self.add_torrent(url, category, output_folder_root).await {
            Ok(added) => Ok(added),
            Err(primary_err) => {
                let Some(magnet) = fallback_magnet_url(url, item_id) else {
                    return Err(primary_err);
                };
                warn!(
                    item = %item_id,
                    url = %url,
                    error = %primary_err,
                    "Failed to add RSS torrent URL; falling back to magnet link"
                );
                self.add_torrent(&magnet, category, output_folder_root)
                    .await
            }
        }
    }

    /// Add a torrent to the session from a URL (magnet or .torrent URL).
    /// Add the torrent; returns its id when the session reports one and whether it was newly added.
    async fn add_torrent(
        &self,
        url: &str,
        category: Option<&str>,
        output_folder_root: Option<&str>,
    ) -> anyhow::Result<(Option<usize>, bool)> {
        use std::borrow::Cow;

        let url = url.trim();

        // Feed-supplied links are untrusted; refuse file:// and other local schemes.
        crate::safe_fetch::check_remote_add_url(url)?;

        let opts = crate::session::AddTorrentOptions {
            overwrite: true,
            category: category.map(|s| s.to_string()),
            output_folder_root: output_folder_root.map(|s| s.to_string()),
            ..Default::default()
        };

        let add = AddTorrent::Url(Cow::Owned(url.to_string()));

        let response = self
            .api
            .session()
            .add_torrent(add, Some(opts))
            .await
            .map_err(|e| anyhow::anyhow!("Failed to add torrent: {e:#}"))?;

        Ok(match response {
            crate::session::AddTorrentResponse::Added(id, _) => (Some(id), true),
            crate::session::AddTorrentResponse::AlreadyManaged(id, _) => (Some(id), false),
            crate::session::AddTorrentResponse::ListOnly(_) => (None, false),
        })
    }
}

/// Unused handle kept for the call shape; fetches go through [`crate::safe_fetch`].
fn pinned_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().build()
}

fn file_url_to_path(url: &str) -> anyhow::Result<PathBuf> {
    let parsed =
        url::Url::parse(url).map_err(|e| anyhow::anyhow!("invalid file URL {url:?}: {e}"))?;
    if parsed.scheme() != "file" {
        anyhow::bail!("URL is not a file URL: {url:?}");
    }
    parsed
        .to_file_path()
        .map_err(|_| anyhow::anyhow!("file URL cannot be converted to a local path: {url:?}"))
}

fn is_magnet_url(url: &str) -> bool {
    url.trim()
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"))
}

/// Build a magnet URI from a bare 32-char base32 or 40-char hex info hash.
pub(crate) fn magnet_from_info_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let is_base32 = trimmed.len() == 32
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || (b'2'..=b'7').contains(&b));
    let is_hex = trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
    (is_base32 || is_hex).then(|| format!("magnet:?xt=urn:btih:{trimmed}"))
}

/// Return a fallback magnet URI derived from an RSS item's info-hash ID when
/// `primary_url` is not already a magnet link.
pub(crate) fn fallback_magnet_url(primary_url: &str, item_id: &str) -> Option<String> {
    if is_magnet_url(primary_url) {
        return None;
    }
    magnet_from_info_hash(item_id)
}

/// Extract exact byte length (`xl=`) from a magnet URI, if present.
fn extract_magnet_size(url: &str) -> Option<u64> {
    let trimmed = url.trim();
    if !is_magnet_url(trimmed) {
        return None;
    }
    let query = trimmed.split_once('?')?.1;
    query.split('&').find_map(|param| {
        let (key, value) = param.split_once('=')?;
        key.eq_ignore_ascii_case("xl")
            .then(|| value.parse::<u64>().ok())
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_feed_body_supports_file_urls() {
        let dir = tempfile::tempdir().unwrap();
        let feed_path = dir.path().join("feed.xml");
        tokio::fs::write(&feed_path, b"<rss version=\"2.0\"></rss>")
            .await
            .unwrap();
        let url = url::Url::from_file_path(&feed_path).unwrap().to_string();
        let client = reqwest::Client::new();

        let body = RssMonitor::read_feed_body(&client, &url).await.unwrap();

        assert_eq!(body, b"<rss version=\"2.0\"></rss>");
    }

    #[cfg(feature = "http-api")]
    #[tokio::test]
    async fn pruning_follows_the_saved_history_limit() {
        let dir = tempfile::tempdir().unwrap();
        let session =
            crate::http_api::handlers::remote_add_guard_tests::session_in(dir.path()).await;
        let api = Api::new(
            session,
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        for id in ["a", "b", "c"] {
            db.lock()
                .rss_item_upsert(&RssItem {
                    id: id.into(),
                    feed_name: "feed".into(),
                    title: id.into(),
                    url: None,
                    published_at: None,
                    first_seen_at: Timestamp::now(),
                    downloaded: false,
                    downloaded_at: None,
                    category: None,
                    size_bytes: 0,
                })
                .unwrap();
        }
        let monitor = RssMonitor::new(db.clone(), api, Some(500));
        monitor.prune_items();
        assert_eq!(db.lock().rss_item_count().unwrap(), 3);

        db.lock().set_history_limit(2).unwrap();
        monitor.prune_items();
        assert_eq!(db.lock().rss_item_count().unwrap(), 2);
    }

    #[cfg(feature = "http-api")]
    #[tokio::test]
    async fn an_episode_being_downloaded_elsewhere_is_not_added_twice() {
        use crate::http_api::handlers::remote_add_guard_tests::{TorrentServer, session_in};

        let dir = tempfile::tempdir().unwrap();
        let session = session_in(dir.path()).await;
        let server = TorrentServer::start(dir.path()).await;
        let api = Api::new(
            session.clone(),
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        db.lock()
            .rss_series_insert(&crate::rss::models::RssSeries {
                id: "s1".into(),
                name: "Example Show".into(),
                quality: None,
                release_group: None,
                feed_names: vec![],
                category: None,
                destination_path: None,
                enabled: true,
                latest_season: None,
                latest_episode: None,
                episode_count: 0,
            })
            .unwrap();
        let monitor = RssMonitor::new(db.clone(), api, None);
        let feed_config = RssFeedConfig {
            name: "feed".into(),
            url: "https://example.invalid/a.xml".into(),
            poll_interval_secs: 3600,
            category: None,
            filter_regex: None,
            enabled: true,
            auto_download: false,
        };
        let feed = |id: &str| {
            let xml = format!(
                r#"<rss version="2.0"><channel><title>t</title><item>
                   <title>Example Show S01E01 1080p {id}</title>
                   <link>{}</link><guid isPermaLink="false">{id}</guid>
                   </item></channel></rss>"#,
                server.url
            );
            feed_rs::parser::parse(xml.as_bytes()).unwrap()
        };
        let episode = rules::Episode {
            season: 1,
            episode: 1,
        };

        // As catch-up holds it while its own release downloads.
        let claim = db
            .lock()
            .claim_download("other", Some(("example show", episode)));
        assert!(claim.is_some());
        server.release();
        monitor
            .process_feed(&feed_config, &feed("one"))
            .await
            .unwrap();
        assert_eq!(server.hits(), 0);
        assert!(!db.lock().rss_item_get("one").unwrap().unwrap().downloaded);

        // Still in flight on the next poll: it stays eligible.
        monitor
            .process_feed(&feed_config, &feed("one"))
            .await
            .unwrap();
        assert_eq!(server.hits(), 0);

        // The other download failed, so the next poll takes the stored item.
        drop(claim);
        monitor
            .process_feed(&feed_config, &feed("one"))
            .await
            .unwrap();
        assert_eq!(server.hits(), 1);
        assert!(db.lock().rss_item_get("one").unwrap().unwrap().downloaded);
        assert_eq!(session.with_torrents(|t| t.count()), 1);

        // Recorded now, so another release is not.
        monitor
            .process_feed(&feed_config, &feed("two"))
            .await
            .unwrap();
        assert_eq!(server.hits(), 1);
    }

    #[cfg(feature = "http-api")]
    #[tokio::test]
    async fn monitor_refuses_a_feed_supplied_file_url() {
        use crate::http_api::handlers::remote_add_guard_tests::{
            REFUSAL, session_in, valid_torrent_file_url,
        };

        let dir = tempfile::tempdir().unwrap();
        let file_url = valid_torrent_file_url(dir.path()).await;
        let session = session_in(dir.path()).await;
        let api = Api::new(
            session.clone(),
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        let monitor = RssMonitor::new(db, api, None);

        let error = monitor
            .add_torrent(&file_url, None, None)
            .await
            .unwrap_err();

        assert!(error.to_string().contains(REFUSAL), "{error:#}");
        assert_eq!(session.with_torrents(|t| t.count()), 0);
    }

    #[test]
    fn a_redirect_target_on_loopback_is_the_same_refusal_as_the_first_hop() {
        // Every hop runs check_feed_url before it is resolved or connected.
        // A 30x Location of a loopback (or any other forbidden) address is
        // the error send_following_checked_redirects returns instead of
        // issuing the next request.
        for location in [
            "http://127.0.0.1/secret",
            "http://10.0.0.1/secret",
            "http://0.1.2.3/secret",
            "http://[::1]/secret",
            "http://[64:ff9b::8.8.8.8]/secret",
        ] {
            assert_eq!(
                fetch::check_feed_url(location),
                Err(fetch::FeedUrlError::ForbiddenAddress),
                "{location}"
            );
        }
    }

    #[test]
    fn parses_nyaa_and_subsplease_rss_entries() {
        let nyaa_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<rss xmlns:atom="http://www.w3.org/2005/Atom" xmlns:nyaa="https://nyaa.si/xmlns/nyaa" version="2.0">
  <channel>
    <title>Nyaa - Home - Torrent File RSS</title>
    <link>https://nyaa.si/</link>
    <item>
      <title>[SubsPlease] Sample Show - 01 (1080p) [ABCDEF12].mkv</title>
      <link>https://nyaa.si/download/1234567.torrent</link>
      <guid isPermaLink="true">https://nyaa.si/view/1234567</guid>
      <pubDate>Sun, 27 Dec 2026 02:00:00 -0000</pubDate>
      <nyaa:size>1.4 GiB</nyaa:size>
    </item>
  </channel>
</rss>"#;

        let nyaa = feed_rs::parser::parse(&nyaa_xml[..]).expect("nyaa RSS should parse");
        assert_eq!(nyaa.entries.len(), 1);
        assert_eq!(
            RssMonitor::extract_torrent_url(&nyaa.entries[0]).as_deref(),
            Some("https://nyaa.si/download/1234567.torrent")
        );

        let subsplease_magnet = br#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom" xmlns:subsplease="https://subsplease.org/rss">
  <channel>
    <title>SubsPlease RSS</title>
    <link>https://subsplease.org/</link>
    <item>
      <title>[SubsPlease] Sample Show - 01 (1080p) [ABCDEF12].mkv</title>
      <link>magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&amp;dn=Sample</link>
      <guid isPermaLink="false">ABCDEF1234567890</guid>
      <pubDate>Sun, 27 Dec 2026 02:00:00 +0000</pubDate>
      <subsplease:size>1.40 GiB</subsplease:size>
    </item>
  </channel>
</rss>"#;

        let sp = feed_rs::parser::parse(&subsplease_magnet[..])
            .expect("subsplease magnet RSS should parse");
        assert_eq!(sp.entries.len(), 1);
        assert!(
            RssMonitor::extract_torrent_url(&sp.entries[0])
                .as_deref()
                .is_some_and(|u| u.starts_with("magnet:"))
        );
    }

    #[cfg(feature = "http-api")]
    #[tokio::test]
    async fn waking_the_monitor_polls_only_new_or_changed_feeds() {
        let dir = tempfile::tempdir().unwrap();
        let session =
            crate::http_api::handlers::remote_add_guard_tests::session_in(dir.path()).await;
        let api = Api::new(
            session,
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        let monitor = RssMonitor::new(db.clone(), api, Some(500));
        let notify = monitor.notify_handle();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = tokio::spawn(async move {
            monitor
                .schedule(|feed| {
                    let tx = tx.clone();
                    async move {
                        tx.send(feed.name)?;
                        Ok(())
                    }
                })
                .await
        });
        // Far shorter than the loop's own 60 s and hourly sleeps, so a poll
        // seen in time can only come from the wake-up.
        let soon = Duration::from_secs(5);
        let quiet = Duration::from_millis(200);
        let feed = |name: &str, url: &str| RssFeedConfig {
            name: name.into(),
            url: url.into(),
            poll_interval_secs: 3600,
            category: None,
            filter_regex: None,
            enabled: true,
            auto_download: false,
        };
        let save = |config: RssFeedConfig| {
            db.lock().feed_upsert(&config).unwrap();
            notify.notify_one();
        };

        // Let the monitor go to sleep with no feeds.
        assert!(tokio::time::timeout(quiet, rx.recv()).await.is_err());

        save(feed("a", "https://example.invalid/a.xml"));
        let polled = tokio::time::timeout(soon, rx.recv()).await.unwrap();
        assert_eq!(polled.as_deref(), Some("a"));

        // Adding a second feed polls it, and not the first one again.
        save(feed("b", "https://example.invalid/b.xml"));
        let polled = tokio::time::timeout(soon, rx.recv()).await.unwrap();
        assert_eq!(polled.as_deref(), Some("b"));
        assert!(tokio::time::timeout(quiet, rx.recv()).await.is_err());

        // So does editing one.
        save(feed("a", "https://example.invalid/a2.xml"));
        let polled = tokio::time::timeout(soon, rx.recv()).await.unwrap();
        assert_eq!(polled.as_deref(), Some("a"));
        assert!(tokio::time::timeout(quiet, rx.recv()).await.is_err());

        handle.abort();
    }

    fn link(href: &str) -> feed_rs::model::Link {
        feed_rs::model::Link {
            href: href.to_string(),
            target: None,
            rel: None,
            media_type: None,
            href_lang: None,
            title: None,
            length: None,
        }
    }

    fn entry(id: &str, href: Option<&str>) -> feed_rs::model::Entry {
        feed_rs::model::Entry {
            id: id.to_string(),
            links: href.map(link).into_iter().collect(),
            ..Default::default()
        }
    }

    #[test]
    fn extract_torrent_url_trims_magnet_and_handles_guid_fallback() {
        let padded = entry(
            "",
            Some("\n  magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&xl=123456\n"),
        );
        assert_eq!(
            RssMonitor::extract_torrent_url(&padded).as_deref(),
            Some("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&xl=123456")
        );

        let empty_link = entry("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB", Some("  \n  "));
        assert_eq!(
            RssMonitor::extract_torrent_url(&empty_link).as_deref(),
            Some("magnet:?xt=urn:btih:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB")
        );

        let non_hash = entry("https://example.com/item/1", None);
        assert_eq!(RssMonitor::extract_torrent_url(&non_hash), None);
    }

    #[test]
    fn extract_magnet_size_reads_xl_param() {
        assert_eq!(
            extract_magnet_size(
                "magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&dn=Example&xl=987654321&tr=udp%3A%2F%2Fexample.com"
            ),
            Some(987_654_321)
        );
        assert_eq!(
            extract_magnet_size("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
            None
        );
        assert_eq!(
            extract_magnet_size("https://example.com/file.torrent?xl=42"),
            None
        );
    }

    #[test]
    fn non_ascii_links_do_not_panic() {
        let link = "abcdef\u{00e9}gh";
        assert_eq!(
            RssMonitor::extract_torrent_url(&entry("", Some(link))).as_deref(),
            Some(link)
        );
        assert_eq!(extract_magnet_size(link), None);
    }

    #[test]
    fn fallback_magnet_url_only_for_non_magnet_with_info_hash_id() {
        assert_eq!(
            fallback_magnet_url(
                "https://subsplease.org/torrents/123.torrent",
                "HMF3GIFQK4OWPIBNADFNBYP4KQRQBEOF"
            )
            .as_deref(),
            Some("magnet:?xt=urn:btih:HMF3GIFQK4OWPIBNADFNBYP4KQRQBEOF")
        );
        assert_eq!(
            fallback_magnet_url(
                "https://example.com/file.torrent",
                "0123456789abcdef0123456789abcdef01234567"
            )
            .as_deref(),
            Some("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(
            fallback_magnet_url(
                "magnet:?xt=urn:btih:HMF3GIFQK4OWPIBNADFNBYP4KQRQBEOF",
                "HMF3GIFQK4OWPIBNADFNBYP4KQRQBEOF"
            ),
            None
        );
        assert_eq!(
            fallback_magnet_url(
                "https://example.com/file.torrent",
                "https://example.com/view/123"
            ),
            None
        );
    }
}
