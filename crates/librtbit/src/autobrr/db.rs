//! SQLite persistence for networks, indexers, filters and release history.
//!
//! Configuration rows are stored as JSON so new optional fields need no
//! migration; the release history keeps the columns it is queried by.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

use super::filter::GrabHistory;
use super::models::{Filter, IndexerDef, IrcNetwork, ReleaseEvent, ReleaseStatus};

/// Release history kept by default; older rows are pruned.
pub const DEFAULT_HISTORY_KEEP: usize = 5_000;

pub struct AutobrrDatabase {
    conn: Connection,
}

/// Query for [`AutobrrDatabase::events`].
#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
pub struct EventQuery {
    pub status: Option<String>,
    pub filter_id: Option<String>,
    pub indexer_id: Option<String>,
    /// Substring of the release name, case-insensitive.
    pub search: Option<String>,
    /// Only events with an id above this (for polling the live feed).
    pub after_id: Option<i64>,
    pub limit: Option<usize>,
}

const TABLES: [&str; 3] = ["networks", "indexers", "filters"];

impl AutobrrDatabase {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS networks (id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS indexers (id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS filters (id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS releases (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                at INTEGER NOT NULL,
                status TEXT NOT NULL,
                indexer_id TEXT NOT NULL,
                filter_id TEXT,
                normalized TEXT NOT NULL,
                name TEXT NOT NULL,
                body TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_releases_norm ON releases(normalized, status);
            CREATE INDEX IF NOT EXISTS idx_releases_filter ON releases(filter_id, status, at);
            ",
        )?;
        Ok(Self { conn })
    }

    fn list<T: DeserializeOwned>(&self, table: &str) -> anyhow::Result<Vec<T>> {
        debug_assert!(TABLES.contains(&table));
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT body FROM {table} ORDER BY id"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for body in rows {
            out.push(serde_json::from_str(&body?)?);
        }
        Ok(out)
    }

    fn get<T: DeserializeOwned>(&self, table: &str, id: &str) -> anyhow::Result<Option<T>> {
        debug_assert!(TABLES.contains(&table));
        let body: Option<String> = self
            .conn
            .query_row(
                &format!("SELECT body FROM {table} WHERE id = ?1"),
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        body.map(|b| serde_json::from_str(&b).map_err(Into::into))
            .transpose()
    }

    fn put<T: Serialize>(&self, table: &str, id: &str, value: &T) -> anyhow::Result<()> {
        debug_assert!(TABLES.contains(&table));
        self.conn.execute(
            &format!(
                "INSERT INTO {table} (id, body) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET body = excluded.body"
            ),
            params![id, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    fn delete(&self, table: &str, id: &str) -> anyhow::Result<bool> {
        debug_assert!(TABLES.contains(&table));
        Ok(self
            .conn
            .execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![id])?
            > 0)
    }

    pub fn networks(&self) -> anyhow::Result<Vec<IrcNetwork>> {
        self.list("networks")
    }
    pub fn network(&self, id: &str) -> anyhow::Result<Option<IrcNetwork>> {
        self.get("networks", id)
    }
    pub fn network_put(&self, n: &IrcNetwork) -> anyhow::Result<()> {
        self.put("networks", &n.id, n)
    }
    pub fn network_delete(&self, id: &str) -> anyhow::Result<bool> {
        self.delete("networks", id)
    }

    pub fn indexers(&self) -> anyhow::Result<Vec<IndexerDef>> {
        self.list("indexers")
    }
    pub fn indexer(&self, id: &str) -> anyhow::Result<Option<IndexerDef>> {
        self.get("indexers", id)
    }
    pub fn indexer_put(&self, d: &IndexerDef) -> anyhow::Result<()> {
        self.put("indexers", &d.id, d)
    }
    pub fn indexer_delete(&self, id: &str) -> anyhow::Result<bool> {
        self.delete("indexers", id)
    }

    pub fn filters(&self) -> anyhow::Result<Vec<Filter>> {
        self.list("filters")
    }
    pub fn filter(&self, id: &str) -> anyhow::Result<Option<Filter>> {
        self.get("filters", id)
    }
    pub fn filter_put(&self, f: &Filter) -> anyhow::Result<()> {
        self.put("filters", &f.id, f)
    }
    pub fn filter_delete(&self, id: &str) -> anyhow::Result<bool> {
        self.delete("filters", id)
    }

    /// Record an event and return it with its assigned id.
    pub fn event_insert(&self, mut event: ReleaseEvent) -> anyhow::Result<ReleaseEvent> {
        event.id = 0;
        self.conn.execute(
            "INSERT INTO releases (at, status, indexer_id, filter_id, normalized, name, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                event.at,
                event.status.as_str(),
                event.release.indexer_id,
                event.filter_id,
                event.release.normalized,
                event.release.name,
                serde_json::to_string(&event)?,
            ],
        )?;
        event.id = self.conn.last_insert_rowid();
        Ok(event)
    }

    pub fn events(&self, q: &EventQuery) -> anyhow::Result<Vec<ReleaseEvent>> {
        let limit = q.limit.unwrap_or(200).min(2_000) as i64;
        let search = q
            .search
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace(['%', '_'], "")));
        let mut stmt = self.conn.prepare(
            "SELECT id, body FROM releases
             WHERE (?1 IS NULL OR status = ?1)
               AND (?2 IS NULL OR filter_id = ?2)
               AND (?3 IS NULL OR indexer_id = ?3)
               AND (?4 IS NULL OR name LIKE ?4)
               AND id > ?5
             ORDER BY id DESC LIMIT ?6",
        )?;
        let rows = stmt.query_map(
            params![
                q.status,
                q.filter_id,
                q.indexer_id,
                search,
                q.after_id.unwrap_or(0),
                limit
            ],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (id, body) = row?;
            let mut e: ReleaseEvent = serde_json::from_str(&body)?;
            e.id = id;
            out.push(e);
        }
        Ok(out)
    }

    /// Keep the newest `keep` events.
    pub fn events_prune(&self, keep: usize) -> anyhow::Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM releases WHERE id NOT IN
                 (SELECT id FROM releases ORDER BY id DESC LIMIT ?1)",
            params![keep as i64],
        )?)
    }

    pub fn events_clear(&self) -> anyhow::Result<usize> {
        Ok(self.conn.execute("DELETE FROM releases", [])?)
    }
}

impl GrabHistory for AutobrrDatabase {
    fn grabs_since(&self, filter_id: &str, since: Option<i64>) -> u32 {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM releases WHERE filter_id = ?1 AND status = ?2 AND at >= ?3",
                params![
                    filter_id,
                    ReleaseStatus::Grabbed.as_str(),
                    since.unwrap_or(i64::MIN)
                ],
                |r| r.get::<_, u32>(0),
            )
            .unwrap_or(0)
    }

    fn already_grabbed(&self, normalized: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM releases WHERE normalized = ?1 AND status = ?2 LIMIT 1",
                params![normalized, ReleaseStatus::Grabbed.as_str()],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autobrr::models::Release;

    fn event(status: ReleaseStatus, name: &str, filter: Option<&str>, at: i64) -> ReleaseEvent {
        ReleaseEvent {
            id: 0,
            at,
            status,
            release: Release {
                indexer_id: "t1".into(),
                name: name.into(),
                normalized: crate::autobrr::parse::normalize_name(name),
                ..Default::default()
            },
            filter_id: filter.map(Into::into),
            filter_name: None,
            verdicts: vec![],
            error: None,
            torrent_id: None,
        }
    }

    #[test]
    fn config_round_trip() {
        let db = AutobrrDatabase::open_in_memory().unwrap();
        let f = crate::autobrr::filter::tests_support::filter("a");
        db.filter_put(&f).unwrap();
        assert_eq!(db.filters().unwrap(), vec![f.clone()]);
        assert_eq!(db.filter("a").unwrap(), Some(f.clone()));
        let mut f2 = f.clone();
        f2.name = "renamed".into();
        db.filter_put(&f2).unwrap();
        assert_eq!(db.filters().unwrap().len(), 1);
        assert!(db.filter_delete("a").unwrap());
        assert!(!db.filter_delete("a").unwrap());
        assert!(db.filters().unwrap().is_empty());
    }

    #[test]
    fn history_queries() {
        let db = AutobrrDatabase::open_in_memory().unwrap();
        let now = 1_000_000;
        db.event_insert(event(
            ReleaseStatus::Grabbed,
            "A.Movie-G",
            Some("f"),
            now - 100,
        ))
        .unwrap();
        db.event_insert(event(
            ReleaseStatus::Grabbed,
            "B-G",
            Some("f"),
            now - 10_000,
        ))
        .unwrap();
        let last = db
            .event_insert(event(ReleaseStatus::Rejected, "C-G", None, now))
            .unwrap();
        assert!(last.id > 0);

        assert!(db.already_grabbed("a movie g"));
        assert!(!db.already_grabbed("c g"));
        assert_eq!(db.grabs_since("f", Some(now - 3600)), 1);
        assert_eq!(db.grabs_since("f", None), 2);

        let all = db.events(&EventQuery::default()).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, last.id, "newest first");
        let grabbed = db
            .events(&EventQuery {
                status: Some("grabbed".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(grabbed.len(), 2);
        let searched = db
            .events(&EventQuery {
                search: Some("movie".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(searched.len(), 1);
        let after = db
            .events(&EventQuery {
                after_id: Some(last.id - 1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after.len(), 1);

        assert_eq!(db.events_prune(1).unwrap(), 2);
        assert_eq!(db.events(&EventQuery::default()).unwrap().len(), 1);
    }
}
