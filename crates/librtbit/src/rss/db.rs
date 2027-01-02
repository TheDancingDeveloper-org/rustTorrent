use std::{collections::HashSet, path::Path, sync::Arc};

use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use tracing::info;

use crate::timestamp::{parse_rfc3339, to_rfc3339_offset};

use super::models::{RssItem, RssRule, RssRuleEpisode, RssSeries};
use super::rules::{self, Episode};

/// Matched-episode history kept per rule; older entries are pruned on insert.
pub const RULE_EPISODES_KEEP: usize = 200;

/// Bounds for the saved history limit. The stored items are how the monitor knows an entry is
/// not new, so a limit below the size of a feed would re-add (and re-download) its older
/// entries on every poll. The minimum stays above a usual feed page.
pub const HISTORY_LIMIT_MIN: usize = 100;
pub const HISTORY_LIMIT_MAX: usize = 100_000;
/// Items kept when neither the API nor the embedder sets a limit.
pub const HISTORY_LIMIT_DEFAULT: usize = 500;

/// Database handle for RSS feed item and rule persistence.
pub struct RssDatabase {
    conn: Connection,
    in_flight: Arc<Mutex<HashSet<ClaimKey>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClaimKey {
    Item(String),
    Episode(String, Episode),
}

/// What an automatic download may do with an item.
#[derive(Debug)]
pub enum NewDownload {
    Claimed(DownloadClaim),
    /// The item is downloaded or its episode is recorded: nothing left to do.
    AlreadyDone,
    /// Another download holds the item or episode. It may still fail.
    InFlight,
}

/// Holds an item, and its episode if one was named, for one download at a time.
///
/// The feed monitor, catch-up and the manual download share these through the
/// database handle. Keep the claim until the download is recorded; dropping it
/// (also on failure or when the request is cancelled) releases the item.
#[derive(Debug)]
#[must_use = "dropping the claim releases it"]
pub struct DownloadClaim {
    keys: Vec<ClaimKey>,
    in_flight: Arc<Mutex<HashSet<ClaimKey>>>,
}

impl Drop for DownloadClaim {
    fn drop(&mut self) {
        // Never locks the database, so a claim may be dropped while it is locked.
        let mut in_flight = self.in_flight.lock();
        for key in &self.keys {
            in_flight.remove(key);
        }
    }
}

impl RssDatabase {
    /// Open (or create) the RSS database at the given path.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        restrict_db_permissions(path);
        let db = Self {
            conn,
            in_flight: Arc::default(),
        };
        db.migrate()?;
        restrict_db_permissions(path);
        Ok(db)
    }

    fn migrate(&self) -> anyhow::Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER NOT NULL
            );",
        )?;

        let version: u32 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if version < 1 {
            info!("Applying RSS database migration v1");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_items (
                    id TEXT PRIMARY KEY,
                    feed_name TEXT NOT NULL,
                    title TEXT NOT NULL,
                    url TEXT,
                    published_at TEXT,
                    first_seen_at TEXT NOT NULL,
                    downloaded INTEGER NOT NULL DEFAULT 0,
                    downloaded_at TEXT,
                    category TEXT,
                    size_bytes INTEGER DEFAULT 0
                );

                CREATE INDEX IF NOT EXISTS idx_rss_items_feed ON rss_items(feed_name);
                CREATE INDEX IF NOT EXISTS idx_rss_items_seen ON rss_items(first_seen_at DESC);

                CREATE TABLE IF NOT EXISTS rss_rules (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    feed_name TEXT NOT NULL,
                    category TEXT,
                    priority INTEGER NOT NULL DEFAULT 1,
                    match_regex TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 1
                );

                INSERT INTO schema_version (version) VALUES (1);
                ",
            )?;
            tx.commit()?;
        }

        // Store RSS feed configs in the database so they persist across restarts
        // without needing a config file.
        if version < 2 {
            info!("Applying RSS database migration v2");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_feeds (
                    name TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    poll_interval_secs INTEGER NOT NULL DEFAULT 900,
                    category TEXT,
                    filter_regex TEXT,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    auto_download INTEGER NOT NULL DEFAULT 0
                );

                UPDATE schema_version SET version = 2;
                ",
            )?;
            tx.commit()?;
        }

        if version < 3 {
            info!("Applying RSS database migration v3");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_episodes (
                    series TEXT NOT NULL,
                    season INTEGER NOT NULL,
                    episode INTEGER NOT NULL,
                    PRIMARY KEY (series, season, episode)
                );

                UPDATE schema_version SET version = 3;
                ",
            )?;
            tx.commit()?;
        }

        // Per-rule smart-episode setting, and the episodes each rule matched.
        if version < 4 {
            info!("Applying RSS database migration v4");
            let tx = self.conn.unchecked_transaction()?;
            // Idempotent: a v4 run interrupted before the version bump may
            // already have added the column.
            let has_track_episodes: bool = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('rss_rules') WHERE name = 'track_episodes'",
                [],
                |row| row.get::<_, i64>(0).map(|n| n > 0),
            )?;
            if !has_track_episodes {
                tx.execute_batch(
                    "ALTER TABLE rss_rules ADD COLUMN track_episodes INTEGER NOT NULL DEFAULT 1;",
                )?;
            }
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_rule_episodes (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    rule_id TEXT NOT NULL,
                    show TEXT NOT NULL,
                    season INTEGER NOT NULL,
                    episode INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    matched_at TEXT NOT NULL,
                    torrent_id INTEGER
                );

                CREATE INDEX IF NOT EXISTS idx_rss_rule_episodes_rule
                    ON rss_rule_episodes(rule_id, id DESC);

                UPDATE schema_version SET version = 4;
                ",
            )?;
            tx.commit()?;
        }

        // Settings changed through the API.
        if version < 5 {
            info!("Applying RSS database migration v5");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_settings (
                    key TEXT PRIMARY KEY,
                    value INTEGER NOT NULL
                );

                UPDATE schema_version SET version = 5;
                ",
            )?;
            tx.commit()?;
        }

        // FlexGet-style tracked series and per-series episode history.
        if version < 6 {
            info!("Applying RSS database migration v6");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_series (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    quality TEXT,
                    release_group TEXT,
                    feed_names TEXT NOT NULL DEFAULT '',
                    category TEXT,
                    enabled INTEGER NOT NULL DEFAULT 1
                );

                CREATE TABLE IF NOT EXISTS rss_series_episodes (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    series_id TEXT NOT NULL,
                    show TEXT NOT NULL,
                    season INTEGER NOT NULL,
                    episode INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    matched_at TEXT NOT NULL,
                    torrent_id INTEGER
                );

                CREATE INDEX IF NOT EXISTS idx_rss_series_episodes_series
                    ON rss_series_episodes(series_id, id DESC);

                UPDATE schema_version SET version = 6;
                ",
            )?;
            migrate_episode_keys(&tx)?;
            tx.commit()?;
        }

        // Outbound notification targets (Webhook, Pushover, Pushbullet).
        if version < 7 {
            info!("Applying RSS database migration v7");
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS rss_notifications (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    config_json TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 1
                );

                UPDATE schema_version SET version = 7;
                ",
            )?;
            tx.commit()?;
        }

        // Per-series destination path override.
        if version < 8 {
            info!("Applying RSS database migration v8");
            let tx = self.conn.unchecked_transaction()?;
            let has_destination_path: bool = tx.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('rss_series') WHERE name = 'destination_path'",
                [],
                |row| row.get::<_, i64>(0).map(|n| n > 0),
            )?;
            if !has_destination_path {
                tx.execute_batch("ALTER TABLE rss_series ADD COLUMN destination_path TEXT;")?;
            }
            tx.execute_batch("UPDATE schema_version SET version = 8;")?;
            tx.commit()?;
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // RSS feed config operations (stored in DB for API-managed feeds)
    // -----------------------------------------------------------------------

    /// List all RSS feed configs from the database.
    pub fn feed_list(&self) -> anyhow::Result<Vec<super::config::RssFeedConfig>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, url, poll_interval_secs, category, filter_regex, enabled, auto_download
             FROM rss_feeds ORDER BY name ASC",
        )?;
        let feeds = stmt
            .query_map([], |row| {
                Ok(super::config::RssFeedConfig {
                    name: row.get(0)?,
                    url: row.get(1)?,
                    poll_interval_secs: row.get::<_, i64>(2)? as u64,
                    category: row.get(3)?,
                    filter_regex: row.get(4)?,
                    enabled: row.get::<_, i32>(5)? != 0,
                    auto_download: row.get::<_, i32>(6)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(feeds)
    }

    /// Insert or replace an RSS feed config.
    pub fn feed_upsert(&self, feed: &super::config::RssFeedConfig) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO rss_feeds (name, url, poll_interval_secs, category, filter_regex, enabled, auto_download)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                feed.name,
                feed.url,
                feed.poll_interval_secs as i64,
                feed.category,
                feed.filter_regex,
                feed.enabled as i32,
                feed.auto_download as i32,
            ],
        )?;
        Ok(())
    }

    /// Delete an RSS feed config by name, including persisted items and rule references.
    pub fn feed_delete(&self, name: &str) -> anyhow::Result<()> {
        self.conn
            .execute("DELETE FROM rss_feeds WHERE name = ?1", params![name])?;
        self.conn
            .execute("DELETE FROM rss_items WHERE feed_name = ?1", params![name])?;

        for mut rule in self.rss_rule_list()? {
            let original_len = rule.feed_names.len();
            rule.feed_names.retain(|feed_name| feed_name != name);
            if rule.feed_names.len() == original_len {
                continue;
            }

            if rule.feed_names.is_empty() {
                self.rss_rule_delete(&rule.id)?;
            } else {
                self.rss_rule_update(&rule)?;
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // RSS item operations
    // -----------------------------------------------------------------------

    /// Upsert an RSS feed item (insert or ignore if already exists).
    pub fn rss_item_upsert(&self, item: &RssItem) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO rss_items (id, feed_name, title, url, published_at,
             first_seen_at, downloaded, downloaded_at, category, size_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                item.id,
                item.feed_name,
                item.title,
                item.url,
                item.published_at.map(to_rfc3339_offset),
                to_rfc3339_offset(item.first_seen_at),
                item.downloaded as i32,
                item.downloaded_at.map(to_rfc3339_offset),
                item.category,
                item.size_bytes as i64,
            ],
        )?;
        Ok(())
    }

    /// Check if an RSS item ID already exists.
    pub fn rss_item_exists(&self, id: &str) -> anyhow::Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM rss_items WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// List RSS items, optionally filtered by feed name.
    pub fn rss_items_list(
        &self,
        feed_name: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<RssItem>> {
        self.rss_items_list_filtered(feed_name, limit, false)
    }

    /// List RSS items from enabled feeds only, optionally filtered by feed name.
    ///
    /// Items belonging to feeds with `enabled = 0` are excluded in SQL before
    /// `LIMIT` is applied so enabled feeds keep their full page quota.
    pub fn rss_items_list_enabled(
        &self,
        feed_name: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<RssItem>> {
        self.rss_items_list_filtered(feed_name, limit, true)
    }

    fn rss_items_list_filtered(
        &self,
        feed_name: Option<&str>,
        limit: usize,
        enabled_only: bool,
    ) -> anyhow::Result<Vec<RssItem>> {
        let enabled_clause = if enabled_only {
            " AND COALESCE(f.enabled, 1) != 0"
        } else {
            ""
        };
        if let Some(name) = feed_name {
            let sql = format!(
                "SELECT i.id, i.feed_name, i.title, i.url, i.published_at, i.first_seen_at,
                 i.downloaded, i.downloaded_at, i.category, i.size_bytes
                 FROM rss_items i
                 LEFT JOIN rss_feeds f ON f.name = i.feed_name
                 WHERE i.feed_name = ?1{enabled_clause}
                 ORDER BY i.first_seen_at DESC LIMIT ?2"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let items = stmt
                .query_map(params![name, limit as i64], |row| self.map_rss_item(row))?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(items);
        }

        let where_clause = if enabled_only {
            "WHERE COALESCE(f.enabled, 1) != 0"
        } else {
            ""
        };
        let sql = format!(
            "SELECT i.id, i.feed_name, i.title, i.url, i.published_at, i.first_seen_at,
             i.downloaded, i.downloaded_at, i.category, i.size_bytes
             FROM rss_items i
             LEFT JOIN rss_feeds f ON f.name = i.feed_name
             {where_clause}
             ORDER BY i.first_seen_at DESC LIMIT ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let items = stmt
            .query_map(params![limit as i64], |row| self.map_rss_item(row))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    }

    /// Get a single RSS item by ID.
    pub fn rss_item_get(&self, id: &str) -> anyhow::Result<Option<RssItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, feed_name, title, url, published_at, first_seen_at,
             downloaded, downloaded_at, category, size_bytes
             FROM rss_items WHERE id = ?1",
        )?;
        let result = stmt.query_row(params![id], |row| self.map_rss_item(row));
        match result {
            Ok(item) => Ok(Some(item)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Mark an RSS item as downloaded.
    pub fn rss_item_mark_downloaded(&self, id: &str, category: Option<&str>) -> anyhow::Result<()> {
        self.conn.execute(
            "UPDATE rss_items SET downloaded = 1, downloaded_at = ?2, category = ?3 WHERE id = ?1",
            params![id, to_rfc3339_offset(Timestamp::now()), category],
        )?;
        Ok(())
    }

    /// Count total RSS items.
    pub fn rss_item_count(&self) -> anyhow::Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM rss_items", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// The history limit saved through the API, if any.
    pub fn history_limit(&self) -> anyhow::Result<Option<usize>> {
        let mut stmt = self
            .conn
            .prepare("SELECT value FROM rss_settings WHERE key = 'history_limit'")?;
        match stmt.query_row([], |row| row.get::<_, i64>(0)) {
            Ok(limit) => Ok(usize::try_from(limit).ok()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Save the history limit. The monitor applies it on its next poll.
    pub fn set_history_limit(&self, limit: usize) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO rss_settings (key, value) VALUES ('history_limit', ?1)",
            params![i64::try_from(limit)?],
        )?;
        Ok(())
    }

    /// Whether items from different feeds with matching torrent/magnet hashes should be combined.
    pub fn combine_duplicate_items(&self) -> anyhow::Result<bool> {
        let mut stmt = self
            .conn
            .prepare("SELECT value FROM rss_settings WHERE key = 'combine_duplicate_items'")?;
        match stmt.query_row([], |row| row.get::<_, i64>(0)) {
            Ok(value) => Ok(value != 0),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Save whether to combine items from different feeds when their torrent/magnet hash matches.
    pub fn set_combine_duplicate_items(&self, enabled: bool) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO rss_settings (key, value) VALUES ('combine_duplicate_items', ?1)",
            params![i64::from(enabled)],
        )?;
        Ok(())
    }

    /// Prune RSS items to keep only the N most recent.
    pub fn rss_items_prune(&self, keep: usize) -> anyhow::Result<usize> {
        let deleted = self.conn.execute(
            "DELETE FROM rss_items WHERE id NOT IN (
                SELECT id FROM rss_items ORDER BY first_seen_at DESC LIMIT ?1
            )",
            params![keep as i64],
        )?;
        Ok(deleted)
    }

    fn map_rss_item(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<RssItem> {
        Ok(RssItem {
            id: row.get(0)?,
            feed_name: row.get(1)?,
            title: row.get(2)?,
            url: row.get(3)?,
            published_at: row.get::<_, Option<String>>(4)?.map(|s| parse_datetime(&s)),
            first_seen_at: parse_datetime(&row.get::<_, String>(5)?),
            downloaded: row.get::<_, i32>(6)? != 0,
            downloaded_at: row.get::<_, Option<String>>(7)?.map(|s| parse_datetime(&s)),
            category: row.get(8)?,
            size_bytes: row.get::<_, i64>(9)? as u64,
        })
    }

    // -----------------------------------------------------------------------
    // RSS rule operations
    // -----------------------------------------------------------------------

    /// Insert a new RSS download rule.
    pub fn rss_rule_insert(&self, rule: &RssRule) -> anyhow::Result<()> {
        let feed_names_str = rule.feed_names.join(",");
        self.conn.execute(
            "INSERT INTO rss_rules (id, name, feed_name, category, priority, match_regex, enabled,
             track_episodes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                rule.id,
                rule.name,
                feed_names_str,
                rule.category,
                rule.priority,
                rule.match_regex,
                rule.enabled as i32,
                rule.track_episodes as i32,
            ],
        )?;
        Ok(())
    }

    /// List all RSS download rules.
    pub fn rss_rule_list(&self) -> anyhow::Result<Vec<RssRule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, feed_name, category, priority, match_regex, enabled, track_episodes
             FROM rss_rules ORDER BY name ASC",
        )?;
        let rules = stmt
            .query_map([], |row| {
                let feed_names_str: String = row.get(2)?;
                let feed_names: Vec<String> = feed_names_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                Ok(RssRule {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    feed_names,
                    category: row.get(3)?,
                    priority: row.get(4)?,
                    match_regex: row.get(5)?,
                    enabled: row.get::<_, i32>(6)? != 0,
                    track_episodes: row.get::<_, i32>(7)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rules)
    }

    /// Update an RSS download rule.
    pub fn rss_rule_update(&self, rule: &RssRule) -> anyhow::Result<()> {
        let feed_names_str = rule.feed_names.join(",");
        self.conn.execute(
            "UPDATE rss_rules SET name=?2, feed_name=?3, category=?4, priority=?5,
             match_regex=?6, enabled=?7, track_episodes=?8 WHERE id=?1",
            params![
                rule.id,
                rule.name,
                feed_names_str,
                rule.category,
                rule.priority,
                rule.match_regex,
                rule.enabled as i32,
                rule.track_episodes as i32,
            ],
        )?;
        Ok(())
    }

    /// Delete an RSS download rule.
    pub fn rss_rule_delete(&self, id: &str) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM rss_rules WHERE id=?1", params![id])?;
        tx.execute(
            "DELETE FROM rss_rule_episodes WHERE rule_id=?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Episode tracking
    // -----------------------------------------------------------------------

    /// Episodes already downloaded, keyed by the series name.
    pub fn episodes_load(&self) -> anyhow::Result<super::rules::EpisodeTracker> {
        let mut tracker = super::rules::EpisodeTracker::new();
        let mut stmt = self
            .conn
            .prepare("SELECT series, season, episode FROM rss_episodes")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                u32::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                u32::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
            ))
        })?;
        for row in rows {
            let (series, season, episode) = row?;
            tracker.record(&series, super::rules::Episode { season, episode });
        }
        Ok(tracker)
    }

    /// Record one downloaded episode. A repeat or empty series key is ignored.
    pub fn episode_record(
        &self,
        series: &str,
        episode: super::rules::Episode,
    ) -> anyhow::Result<()> {
        if series.trim().is_empty() {
            return Ok(());
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO rss_episodes (series, season, episode) VALUES (?1, ?2, ?3)",
            params![series, episode.season as i64, episode.episode as i64],
        )?;
        Ok(())
    }

    fn episode_recorded(&self, series: &str, episode: Episode) -> anyhow::Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM rss_episodes WHERE series = ?1 AND season = ?2 AND episode = ?3",
            params![series, episode.season as i64, episode.episode as i64],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Claim an item for download, with the `(series key, episode)` it carries.
    /// `None` when another download of the item or the episode is in flight.
    pub fn claim_download(
        &self,
        item_id: &str,
        episode: Option<(&str, Episode)>,
    ) -> Option<DownloadClaim> {
        let mut keys = vec![ClaimKey::Item(item_id.to_owned())];
        if let Some((series, episode)) = episode.filter(|(series, _)| !series.is_empty()) {
            keys.push(ClaimKey::Episode(series.to_owned(), episode));
        }
        let mut in_flight = self.in_flight.lock();
        if keys.iter().any(|key| in_flight.contains(key)) {
            return None;
        }
        in_flight.extend(keys.iter().cloned());
        Some(DownloadClaim {
            keys,
            in_flight: self.in_flight.clone(),
        })
    }

    /// [`Self::claim_download`] for automatic downloads, which leave alone an
    /// item already downloaded or an episode already recorded. The caller
    /// holds the database lock, so the check and the claim are one step.
    pub fn claim_new_download(
        &self,
        item_id: &str,
        episode: Option<(&str, Episode)>,
    ) -> anyhow::Result<NewDownload> {
        if self
            .rss_item_get(item_id)?
            .is_some_and(|item| item.downloaded)
        {
            return Ok(NewDownload::AlreadyDone);
        }
        if let Some((series, episode)) = episode
            && self.episode_recorded(series, episode)?
        {
            return Ok(NewDownload::AlreadyDone);
        }
        Ok(self
            .claim_download(item_id, episode)
            .map_or(NewDownload::InFlight, NewDownload::Claimed))
    }

    /// Record that a rule matched and downloaded an episode, keeping only the
    /// newest [`RULE_EPISODES_KEEP`] entries for the rule.
    pub fn rule_episode_record(&self, rule_id: &str, entry: &RssRuleEpisode) -> anyhow::Result<()> {
        self.rule_episode_record_keep(rule_id, entry, RULE_EPISODES_KEEP)
    }

    fn rule_episode_record_keep(
        &self,
        rule_id: &str,
        entry: &RssRuleEpisode,
        keep: usize,
    ) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO rss_rule_episodes
             (rule_id, show, season, episode, title, matched_at, torrent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                rule_id,
                entry.show,
                entry.season as i64,
                entry.episode as i64,
                entry.title,
                to_rfc3339_offset(entry.matched_at),
                entry.torrent_id.and_then(|id| i64::try_from(id).ok()),
            ],
        )?;
        tx.execute(
            "DELETE FROM rss_rule_episodes WHERE rule_id = ?1 AND id NOT IN (
                SELECT id FROM rss_rule_episodes WHERE rule_id = ?1 ORDER BY id DESC LIMIT ?2
            )",
            params![rule_id, i64::try_from(keep).unwrap_or(i64::MAX)],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Episodes a rule matched, newest first, at most `limit`.
    pub fn rule_episodes_list(
        &self,
        rule_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<RssRuleEpisode>> {
        let mut stmt = self.conn.prepare(
            "SELECT show, season, episode, title, matched_at, torrent_id
             FROM rss_rule_episodes WHERE rule_id = ?1
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![rule_id, limit as i64], |row| {
                Ok(RssRuleEpisode {
                    show: row.get(0)?,
                    season: u32::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                    episode: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    title: row.get(3)?,
                    matched_at: parse_datetime(&row.get::<_, String>(4)?),
                    torrent_id: row
                        .get::<_, Option<i64>>(5)?
                        .and_then(|id| usize::try_from(id).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Whether a rule with this id exists.
    pub fn rss_rule_exists(&self, id: &str) -> anyhow::Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM rss_rules WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    // -----------------------------------------------------------------------
    // Tracked series operations
    // -----------------------------------------------------------------------

    /// Insert a new tracked series entry.
    pub fn rss_series_insert(&self, series: &RssSeries) -> anyhow::Result<()> {
        let feed_names_str = series.feed_names.join(",");
        self.conn.execute(
            "INSERT INTO rss_series (id, name, quality, release_group, feed_names, category, destination_path, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                series.id,
                series.name,
                series.quality,
                series.release_group,
                feed_names_str,
                series.category,
                series.destination_path,
                series.enabled as i32,
            ],
        )?;
        Ok(())
    }

    /// List all tracked series, annotated with their latest tracked episode
    /// and total recorded episode count.
    pub fn rss_series_list(&self) -> anyhow::Result<Vec<RssSeries>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.name, s.quality, s.release_group, s.feed_names, s.category, s.destination_path, s.enabled,
                    (SELECT season FROM rss_series_episodes e WHERE e.series_id = s.id
                     ORDER BY season DESC, episode DESC LIMIT 1),
                    (SELECT episode FROM rss_series_episodes e WHERE e.series_id = s.id
                     ORDER BY season DESC, episode DESC LIMIT 1),
                    (SELECT COUNT(*) FROM rss_series_episodes e WHERE e.series_id = s.id)
             FROM rss_series s ORDER BY s.name ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let feed_names_str: String = row.get(4)?;
                let feed_names: Vec<String> = feed_names_str
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                Ok(RssSeries {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    quality: row.get(2)?,
                    release_group: row.get(3)?,
                    feed_names,
                    category: row.get(5)?,
                    destination_path: row.get(6)?,
                    enabled: row.get::<_, i32>(7)? != 0,
                    latest_season: row
                        .get::<_, Option<i64>>(8)?
                        .and_then(|v| u32::try_from(v).ok()),
                    latest_episode: row
                        .get::<_, Option<i64>>(9)?
                        .and_then(|v| u32::try_from(v).ok()),
                    episode_count: usize::try_from(row.get::<_, i64>(10)?).unwrap_or(0),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Update a tracked series entry.
    pub fn rss_series_update(&self, series: &RssSeries) -> anyhow::Result<()> {
        let feed_names_str = series.feed_names.join(",");
        self.conn.execute(
            "UPDATE rss_series SET name=?2, quality=?3, release_group=?4, feed_names=?5,
             category=?6, destination_path=?7, enabled=?8 WHERE id=?1",
            params![
                series.id,
                series.name,
                series.quality,
                series.release_group,
                feed_names_str,
                series.category,
                series.destination_path,
                series.enabled as i32,
            ],
        )?;
        Ok(())
    }

    /// Delete a tracked series entry and its recorded episode history.
    pub fn rss_series_delete(&self, id: &str) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM rss_series WHERE id=?1", params![id])?;
        tx.execute(
            "DELETE FROM rss_series_episodes WHERE series_id=?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether a tracked series with this id exists.
    pub fn rss_series_exists(&self, id: &str) -> anyhow::Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM rss_series WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Fetch one tracked series by id, if it exists.
    pub fn rss_series_get(&self, id: &str) -> anyhow::Result<Option<RssSeries>> {
        let mut list = self.rss_series_list()?;
        Ok(list.drain(..).find(|s| s.id == id))
    }

    /// Update any tracked series referencing `old_name` so it references `new_name`.
    pub fn series_rename_feed(&self, old_name: &str, new_name: &str) -> anyhow::Result<()> {
        let list = self.rss_series_list()?;
        for mut series in list {
            let mut changed = false;
            for name in &mut series.feed_names {
                if name == old_name {
                    *name = new_name.to_string();
                    changed = true;
                }
            }
            if changed {
                self.rss_series_update(&series)?;
            }
        }
        Ok(())
    }

    /// Remove `feed_name` from any tracked series that references it.
    ///
    /// An empty feed list means every feed, so a series left without one keeps
    /// the name of its last feed and is disabled instead.
    pub fn series_remove_feed(&self, feed_name: &str) -> anyhow::Result<()> {
        let list = self.rss_series_list()?;
        for mut series in list {
            if !series.feed_names.iter().any(|n| n == feed_name) {
                continue;
            }
            if series.feed_names.iter().all(|n| n == feed_name) {
                series.enabled = false;
            } else {
                series.feed_names.retain(|n| n != feed_name);
            }
            self.rss_series_update(&series)?;
        }
        Ok(())
    }

    /// Record that a tracked series matched and downloaded an episode, keeping
    /// only the newest [`RULE_EPISODES_KEEP`] entries for the series.
    pub fn series_episode_record(
        &self,
        series_id: &str,
        entry: &RssRuleEpisode,
    ) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO rss_series_episodes
             (series_id, show, season, episode, title, matched_at, torrent_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                series_id,
                entry.show,
                entry.season as i64,
                entry.episode as i64,
                entry.title,
                to_rfc3339_offset(entry.matched_at),
                entry.torrent_id.and_then(|id| i64::try_from(id).ok()),
            ],
        )?;
        tx.execute(
            "DELETE FROM rss_series_episodes WHERE series_id = ?1 AND id NOT IN (
                SELECT id FROM rss_series_episodes WHERE series_id = ?1 ORDER BY id DESC LIMIT ?2
            )",
            params![
                series_id,
                i64::try_from(RULE_EPISODES_KEEP).unwrap_or(i64::MAX)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Episodes a tracked series matched, newest first, at most `limit`.
    pub fn series_episodes_list(
        &self,
        series_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<RssRuleEpisode>> {
        let mut stmt = self.conn.prepare(
            "SELECT show, season, episode, title, matched_at, torrent_id
             FROM rss_series_episodes WHERE series_id = ?1
             ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![series_id, limit as i64], |row| {
                Ok(RssRuleEpisode {
                    show: row.get(0)?,
                    season: u32::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                    episode: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    title: row.get(3)?,
                    matched_at: parse_datetime(&row.get::<_, String>(4)?),
                    torrent_id: row
                        .get::<_, Option<i64>>(5)?
                        .and_then(|id| usize::try_from(id).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -----------------------------------------------------------------------
    // Outbound notification targets (Webhook, Pushover, Pushbullet)
    // -----------------------------------------------------------------------

    /// Insert a new notification target.
    pub fn notification_insert(
        &self,
        target: &super::notify::NotificationTarget,
    ) -> anyhow::Result<()> {
        let config_json = serde_json::to_string(target)?;
        self.conn.execute(
            "INSERT INTO rss_notifications (id, name, kind, config_json, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                target.id,
                target.name,
                target.kind.as_str(),
                config_json,
                target.enabled as i32,
            ],
        )?;
        Ok(())
    }

    /// List all stored notification targets ordered by name.
    pub fn notification_list(&self) -> anyhow::Result<Vec<super::notify::NotificationTarget>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, config_json, enabled
             FROM rss_notifications ORDER BY name ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let name: String = row.get(1)?;
                let kind_str: String = row.get(2)?;
                let config_json: String = row.get(3)?;
                let enabled: bool = row.get::<_, i32>(4)? != 0;
                let mut target: super::notify::NotificationTarget =
                    serde_json::from_str(&config_json).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                target.id = id;
                target.name = name;
                if let Ok(kind) = super::notify::NotificationKind::from_db(&kind_str) {
                    target.kind = kind;
                }
                target.enabled = enabled;
                Ok(target)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Fetch one notification target by id, if it exists.
    pub fn notification_get(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<super::notify::NotificationTarget>> {
        let mut list = self.notification_list()?;
        Ok(list.drain(..).find(|t| t.id == id))
    }

    /// Update an existing notification target.
    pub fn notification_update(
        &self,
        target: &super::notify::NotificationTarget,
    ) -> anyhow::Result<()> {
        let config_json = serde_json::to_string(target)?;
        self.conn.execute(
            "UPDATE rss_notifications SET name=?2, kind=?3, config_json=?4, enabled=?5
             WHERE id=?1",
            params![
                target.id,
                target.name,
                target.kind.as_str(),
                config_json,
                target.enabled as i32,
            ],
        )?;
        Ok(())
    }

    /// Delete a notification target by id.
    pub fn notification_delete(&self, id: &str) -> anyhow::Result<()> {
        self.conn
            .execute("DELETE FROM rss_notifications WHERE id=?1", params![id])?;
        Ok(())
    }
}

/// Bring the episode history written by older releases under today's series keys.
///
/// Stored keys are already normalized and mostly are the series name, so only a
/// key that still holds its episode marker is changed. Keys that were cut short
/// ("The Sandman" became "the") cannot be repaired; the titles still on file
/// are used to add the right keys next to them.
fn migrate_episode_keys(tx: &rusqlite::Transaction<'_>) -> anyhow::Result<()> {
    const INSERT: &str =
        "INSERT OR IGNORE INTO rss_episodes (series, season, episode) VALUES (?1, ?2, ?3)";

    let stored: Vec<(String, u32, u32)> = {
        let mut stmt = tx.prepare("SELECT series, season, episode FROM rss_episodes")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    for (old, season, episode) in stored {
        let Some(new) = rules::rekey_stored_series(&old, Episode { season, episode }) else {
            continue;
        };
        tx.execute(INSERT, params![new, season, episode])?;
        tx.execute(
            "DELETE FROM rss_episodes WHERE series = ?1 AND season = ?2 AND episode = ?3",
            params![old, season, episode],
        )?;
    }

    let titles: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT title FROM rss_items WHERE downloaded = 1
             UNION SELECT title FROM rss_rule_episodes",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for title in titles {
        let key = rules::series_key(&title);
        if let Some(ep) = rules::parse_episode(&title)
            && !key.is_empty()
        {
            tx.execute(INSERT, params![key, ep.season, ep.episode])?;
        }
    }
    Ok(())
}

/// Parse a stored RFC 3339 text column, falling back to now for bad rows.
///
/// Parsing is jiff's, which is slightly stricter than chrono's was: a
/// fraction of more than 9 digits is rejected (chrono truncated it), and a
/// `,` is accepted as the decimal separator (chrono required `.`). Rows this
/// code writes never hit either case.
fn parse_datetime(s: &str) -> Timestamp {
    parse_rfc3339(s).unwrap_or_else(Timestamp::now)
}

#[cfg(unix)]
fn restrict_db_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let p = Path::new(&os);
        if p.exists() {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(not(unix))]
fn restrict_db_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rss::config::RssFeedConfig;

    fn test_db() -> (tempfile::TempDir, RssDatabase) {
        let dir = tempfile::tempdir().unwrap();
        let db = RssDatabase::open(&dir.path().join("rss.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn history_limit_is_unset_until_saved_and_survives_a_reopen() {
        let (dir, db) = test_db();
        assert_eq!(db.history_limit().unwrap(), None);
        db.set_history_limit(200).unwrap();
        db.set_history_limit(300).unwrap();
        drop(db);
        let db = RssDatabase::open(&dir.path().join("rss.db")).unwrap();
        assert_eq!(db.history_limit().unwrap(), Some(300));
    }

    #[test]
    fn combine_duplicate_items_defaults_false_and_survives_a_reopen() {
        let (dir, db) = test_db();
        assert!(!db.combine_duplicate_items().unwrap());
        db.set_combine_duplicate_items(true).unwrap();
        drop(db);
        let db = RssDatabase::open(&dir.path().join("rss.db")).unwrap();
        assert!(db.combine_duplicate_items().unwrap());
        db.set_combine_duplicate_items(false).unwrap();
        drop(db);
        let db = RssDatabase::open(&dir.path().join("rss.db")).unwrap();
        assert!(!db.combine_duplicate_items().unwrap());
    }

    #[test]
    fn feed_delete_removes_items_and_rule_references() {
        let (_dir, db) = test_db();
        db.feed_upsert(&RssFeedConfig {
            name: "feed-a".into(),
            url: "https://example.invalid/a.xml".into(),
            poll_interval_secs: 15,
            category: None,
            filter_regex: None,
            enabled: true,
            auto_download: false,
        })
        .unwrap();
        db.feed_upsert(&RssFeedConfig {
            name: "feed-b".into(),
            url: "https://example.invalid/b.xml".into(),
            poll_interval_secs: 15,
            category: None,
            filter_regex: None,
            enabled: true,
            auto_download: false,
        })
        .unwrap();
        db.rss_item_upsert(&RssItem {
            id: "item-a".into(),
            feed_name: "feed-a".into(),
            title: "Item A".into(),
            url: None,
            published_at: None,
            first_seen_at: Timestamp::now(),
            downloaded: false,
            downloaded_at: None,
            category: None,
            size_bytes: 0,
        })
        .unwrap();
        db.rss_item_upsert(&RssItem {
            id: "item-b".into(),
            feed_name: "feed-b".into(),
            title: "Item B".into(),
            url: None,
            published_at: None,
            first_seen_at: Timestamp::now(),
            downloaded: false,
            downloaded_at: None,
            category: None,
            size_bytes: 0,
        })
        .unwrap();
        db.rss_rule_insert(&RssRule {
            id: "rule-shared".into(),
            name: "shared".into(),
            feed_names: vec!["feed-a".into(), "feed-b".into()],
            category: None,
            priority: 1,
            match_regex: ".*".into(),
            enabled: true,
            track_episodes: true,
        })
        .unwrap();
        db.rss_rule_insert(&RssRule {
            id: "rule-a".into(),
            name: "a only".into(),
            feed_names: vec!["feed-a".into()],
            category: None,
            priority: 1,
            match_regex: ".*".into(),
            enabled: true,
            track_episodes: true,
        })
        .unwrap();

        db.feed_delete("feed-a").unwrap();

        assert!(
            db.feed_list()
                .unwrap()
                .iter()
                .all(|feed| feed.name != "feed-a")
        );
        assert!(db.rss_items_list(Some("feed-a"), 10).unwrap().is_empty());
        assert_eq!(db.rss_items_list(Some("feed-b"), 10).unwrap().len(), 1);

        let rules = db.rss_rule_list().unwrap();
        assert!(rules.iter().all(|rule| rule.id != "rule-a"));
        let shared = rules.iter().find(|rule| rule.id == "rule-shared").unwrap();
        assert_eq!(shared.feed_names, vec!["feed-b".to_string()]);
    }

    #[test]
    fn disabled_feed_items_are_excluded_from_enabled_listing() {
        let dir = tempfile::tempdir().unwrap();
        let db = RssDatabase::open(&dir.path().join("rss.db")).unwrap();

        let make_feed = |name: &str, enabled: bool| super::super::config::RssFeedConfig {
            name: name.into(),
            url: format!("https://example.com/{name}.xml"),
            poll_interval_secs: 900,
            category: None,
            filter_regex: None,
            enabled,
            auto_download: false,
        };
        let make_item = |id: &str, feed_name: &str, secs: i64| RssItem {
            id: id.into(),
            feed_name: feed_name.into(),
            title: format!("Item {id}"),
            url: None,
            published_at: None,
            first_seen_at: Timestamp::from_second(secs).unwrap(),
            downloaded: false,
            downloaded_at: None,
            category: None,
            size_bytes: 0,
        };

        db.feed_upsert(&make_feed("enabled-feed", true)).unwrap();
        db.feed_upsert(&make_feed("disabled-feed", false)).unwrap();

        // Disabled feed has the newest item; enabled feed has an older item.
        db.rss_item_upsert(&make_item("old-enabled", "enabled-feed", 100))
            .unwrap();
        db.rss_item_upsert(&make_item("new-disabled", "disabled-feed", 200))
            .unwrap();

        // With limit = 1, the disabled item must be excluded *before* LIMIT.
        let items = db.rss_items_list_enabled(None, 1).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "old-enabled");

        // Explicit filter on a disabled feed returns empty.
        assert!(
            db.rss_items_list_enabled(Some("disabled-feed"), 10)
                .unwrap()
                .is_empty()
        );
        // Persisted items remain in rss_items for deduplication / re-enable.
        assert_eq!(db.rss_items_list(None, 10).unwrap().len(), 2);

        // Re-enabling makes the item visible again.
        db.feed_upsert(&make_feed("disabled-feed", true)).unwrap();
        assert_eq!(db.rss_items_list_enabled(None, 10).unwrap().len(), 2);
        assert_eq!(
            db.rss_items_list_enabled(Some("disabled-feed"), 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn migrates_a_v3_database_keeping_rules_with_episode_tracking_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rss.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (3);
                 CREATE TABLE rss_items (id TEXT PRIMARY KEY, feed_name TEXT NOT NULL,
                    title TEXT NOT NULL, url TEXT, published_at TEXT,
                    first_seen_at TEXT NOT NULL, downloaded INTEGER NOT NULL DEFAULT 0,
                    downloaded_at TEXT, category TEXT, size_bytes INTEGER DEFAULT 0);
                 CREATE TABLE rss_rules (id TEXT PRIMARY KEY, name TEXT NOT NULL,
                    feed_name TEXT NOT NULL, category TEXT,
                    priority INTEGER NOT NULL DEFAULT 1, match_regex TEXT NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 1);
                 CREATE TABLE rss_feeds (name TEXT PRIMARY KEY, url TEXT NOT NULL,
                    poll_interval_secs INTEGER NOT NULL DEFAULT 900, category TEXT,
                    filter_regex TEXT, enabled INTEGER NOT NULL DEFAULT 1,
                    auto_download INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE rss_episodes (series TEXT NOT NULL, season INTEGER NOT NULL,
                    episode INTEGER NOT NULL, PRIMARY KEY (series, season, episode));
                 INSERT INTO rss_rules (id, name, feed_name, match_regex)
                    VALUES ('old', 'Old rule', 'feed', 'S01');",
            )
            .unwrap();
        }

        let db = RssDatabase::open(&path).unwrap();
        let rules = db.rss_rule_list().unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].track_episodes, "existing rules keep tracking on");
        assert!(db.rule_episodes_list("old", 10).unwrap().is_empty());

        // Opening again does not re-run the migration.
        drop(db);
        let db = RssDatabase::open(&path).unwrap();
        assert!(db.rss_rule_list().unwrap()[0].track_episodes);
    }

    #[test]
    fn rule_episodes_are_listed_newest_first_capped_and_dropped_with_the_rule() {
        let (_dir, db) = test_db();
        let mut rule = RssRule {
            id: "r".into(),
            name: "r".into(),
            feed_names: vec!["f".into()],
            category: None,
            priority: 1,
            match_regex: ".*".into(),
            enabled: true,
            track_episodes: false,
        };
        db.rss_rule_insert(&rule).unwrap();
        assert!(!db.rss_rule_list().unwrap()[0].track_episodes);
        rule.track_episodes = true;
        db.rss_rule_update(&rule).unwrap();
        assert!(db.rss_rule_list().unwrap()[0].track_episodes);

        for episode in 1..=3 {
            db.rule_episode_record(
                "r",
                &RssRuleEpisode {
                    show: "show".into(),
                    season: 1,
                    episode,
                    title: format!("Show S01E0{episode}"),
                    matched_at: Timestamp::now(),
                    torrent_id: (episode != 2).then_some(episode as usize),
                },
            )
            .unwrap();
        }
        let listed = db.rule_episodes_list("r", 2).unwrap();
        assert_eq!(listed.iter().map(|e| e.episode).collect::<Vec<_>>(), [3, 2]);
        assert_eq!(listed[1].torrent_id, None);

        db.rss_rule_delete("r").unwrap();
        assert!(db.rule_episodes_list("r", 10).unwrap().is_empty());
    }

    #[test]
    fn reopens_after_a_v4_migration_interrupted_before_the_version_bump() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rss.db");
        drop(RssDatabase::open(&path).unwrap());
        {
            // Column added, but the run died before recording version 4.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "DROP TABLE rss_rule_episodes; UPDATE schema_version SET version = 3;",
            )
            .unwrap();
        }

        let db = RssDatabase::open(&path).unwrap();
        let version: u32 = db
            .conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 8, "later migrations run too");
        assert!(db.rule_episodes_list("any", 10).unwrap().is_empty());
        drop(db);
        RssDatabase::open(&path).unwrap();
    }

    /// Every key here is one the release before v6 really stored.
    #[test]
    fn v6_upgrade_keeps_history_and_adds_keys_from_stored_titles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rss.db");
        drop(RssDatabase::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "DROP TABLE rss_series;
                 DROP TABLE rss_series_episodes;
                 DROP TABLE rss_notifications;
                 INSERT INTO rss_episodes (series, season, episode) VALUES
                    ('the expanse', 1, 1),
                    ('the', 1, 2),
                    ('groupa example show', 1, 3),
                    ('grey s anatomy', 21, 5),
                    ('show name s01e02 1080p', 1, 2);
                 INSERT INTO rss_items (id, feed_name, title, first_seen_at, downloaded) VALUES
                    ('1', 'f', 'The Sandman S01E02 1080p', '2026-01-01T00:00:00Z', 1),
                    ('2', 'f', '[GroupA] Example Show S01E03', '2026-01-01T00:00:00Z', 1),
                    ('3', 'f', 'Not Fetched S01E09', '2026-01-01T00:00:00Z', 0),
                    ('4', 'f', 'Distro - 24.04', '2026-01-01T00:00:00Z', 1);
                 INSERT INTO rss_rule_episodes (rule_id, show, season, episode, title, matched_at)
                    VALUES ('r', 'grey s anatomy', 21, 5, 'Grey''s Anatomy S21E05 720p',
                            '2026-01-01T00:00:00Z');
                 UPDATE schema_version SET version = 5;",
            )
            .unwrap();
        }

        let db = RssDatabase::open(&path).unwrap();
        let mut stmt = db
            .conn
            .prepare("SELECT series, season, episode FROM rss_episodes ORDER BY series")
            .unwrap();
        let rows: Vec<(String, u32, u32)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let expected = [
            ("example show", 1, 3),
            ("grey s anatomy", 21, 5),
            ("greys anatomy", 21, 5),
            ("groupa example show", 1, 3),
            ("show name", 1, 2),
            ("the", 1, 2),
            ("the expanse", 1, 1),
            ("the sandman", 1, 2),
        ]
        .map(|(series, season, episode)| (series.to_owned(), season, episode));
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_claim_blocks_the_item_and_episode_until_it_is_dropped() {
        let (_dir, db) = test_db();
        let episode = Episode {
            season: 1,
            episode: 1,
        };
        let claim = db.claim_new_download("a", Some(("show", episode))).unwrap();
        assert!(matches!(claim, NewDownload::Claimed(_)));
        assert!(matches!(
            db.claim_new_download("b", Some(("show", episode))).unwrap(),
            NewDownload::InFlight
        ));
        assert!(db.claim_download("a", None).is_none(), "same item");
        assert!(
            db.claim_download("b", Some(("show", episode))).is_none(),
            "another release of the episode"
        );
        assert!(db.claim_download("b", None).is_some());

        drop(claim);
        assert!(db.claim_download("a", Some(("show", episode))).is_some());

        db.episode_record("show", episode).unwrap();
        assert!(matches!(
            db.claim_new_download("b", Some(("show", episode))).unwrap(),
            NewDownload::AlreadyDone
        ));
    }

    #[test]
    fn removing_the_only_feed_of_a_series_disables_it() {
        let (_dir, db) = test_db();
        db.rss_series_insert(&RssSeries {
            id: "s1".into(),
            name: "Example Show".into(),
            quality: None,
            release_group: None,
            feed_names: vec!["only".into()],
            category: None,
            destination_path: None,
            enabled: true,
            latest_season: None,
            latest_episode: None,
            episode_count: 0,
        })
        .unwrap();

        db.series_remove_feed("only").unwrap();

        let series = db.rss_series_get("s1").unwrap().unwrap();
        assert!(!series.enabled);
        assert_eq!(series.feed_names, ["only"], "still not every feed");
    }

    #[cfg(unix)]
    #[test]
    fn db_file_permissions_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rss.db");
        let _db = RssDatabase::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn ignores_empty_series_key_when_recording_episode() {
        let (_dir, db) = test_db();
        db.episode_record(
            "",
            Episode {
                season: 1,
                episode: 1,
            },
        )
        .unwrap();
        let count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM rss_episodes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn renaming_or_deleting_feed_updates_series() {
        let (_dir, db) = test_db();
        db.rss_series_insert(&RssSeries {
            id: "s1".into(),
            name: "Example Show".into(),
            quality: Some("1080p".into()),
            release_group: None,
            feed_names: vec!["old-feed".into(), "keep-feed".into()],
            category: None,
            destination_path: None,
            enabled: true,
            latest_season: None,
            latest_episode: None,
            episode_count: 0,
        })
        .unwrap();

        db.series_rename_feed("old-feed", "new-feed").unwrap();
        assert_eq!(
            db.rss_series_get("s1").unwrap().unwrap().feed_names,
            vec!["new-feed".to_string(), "keep-feed".to_string()]
        );

        db.series_remove_feed("new-feed").unwrap();
        assert_eq!(
            db.rss_series_get("s1").unwrap().unwrap().feed_names,
            vec!["keep-feed".to_string()]
        );
    }

    #[test]
    fn rule_episodes_are_capped_to_the_newest_per_rule() {
        let (_dir, db) = test_db();
        let entry = |episode: u32| RssRuleEpisode {
            show: "show".into(),
            season: 1,
            episode,
            title: format!("E{episode}"),
            matched_at: Timestamp::now(),
            torrent_id: None,
        };
        for episode in 1..=5 {
            db.rule_episode_record_keep("a", &entry(episode), 3)
                .unwrap();
        }
        db.rule_episode_record_keep("b", &entry(1), 3).unwrap();

        let listed = db.rule_episodes_list("a", 10).unwrap();
        assert_eq!(
            listed.iter().map(|e| e.episode).collect::<Vec<_>>(),
            [5, 4, 3]
        );
        assert_eq!(db.rule_episodes_list("b", 10).unwrap().len(), 1);
    }

    #[test]
    fn series_destination_path_persists_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rss.db");
        let db = RssDatabase::open(&path).unwrap();
        let mut s = RssSeries {
            id: "s1".into(),
            name: "Severance".into(),
            quality: Some("1080p".into()),
            release_group: Some("FLUX".into()),
            feed_names: vec!["tv".into()],
            category: Some("tv".into()),
            destination_path: Some("/path/to/tv/show/season {season}/".into()),
            enabled: true,
            latest_season: None,
            latest_episode: None,
            episode_count: 0,
        };
        db.rss_series_insert(&s).unwrap();
        assert_eq!(
            db.rss_series_list().unwrap()[0].destination_path.as_deref(),
            Some("/path/to/tv/show/season {season}/")
        );

        s.destination_path = Some("/path/to/anime/show/season 1".into());
        db.rss_series_update(&s).unwrap();
        drop(db);

        let db = RssDatabase::open(&path).unwrap();
        assert_eq!(
            db.rss_series_list().unwrap()[0].destination_path.as_deref(),
            Some("/path/to/anime/show/season 1")
        );
    }
}
