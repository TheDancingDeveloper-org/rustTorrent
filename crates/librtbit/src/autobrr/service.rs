//! The autobrr service: runs the IRC networks, feeds announces through the
//! indexers and filters, grabs matches and keeps the release history.

use std::borrow::Cow;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::db::AutobrrDatabase;
use super::filter::{self, CompiledFilter, GrabHistory, NoHistory};
use super::irc::{self, Announce};
use super::models::{
    EventKind, Filter, FilterActions, FilterVerdict, NetworkStatus, Release, ReleaseEvent,
    ReleaseStatus, Webhook,
};
use super::parse::CompiledIndexer;
use crate::api::Api;
use crate::session::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ShareLimits};

/// Biggest `.torrent` file we fetch.
const MAX_TORRENT_BYTES: usize = 20 * 1024 * 1024;

/// A matched release to add.
#[derive(Debug, Clone)]
pub struct GrabRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub actions: FilterActions,
}

/// Where grabs go. The daemon uses [`SessionSink`]; tests record them.
#[async_trait::async_trait]
pub trait TorrentSink: Send + Sync + 'static {
    /// Fetch and add the torrent. Returns the session's torrent id.
    async fn grab(&self, req: GrabRequest) -> anyhow::Result<Option<usize>>;
}

/// Adds grabs to the running session.
pub struct SessionSink {
    api: Api,
}

impl SessionSink {
    pub fn new(api: Api) -> Self {
        Self { api }
    }
}

fn kib_to_bps(kib: Option<u32>) -> Option<NonZeroU32> {
    kib.and_then(|k| NonZeroU32::new(k.saturating_mul(1024)))
}

#[async_trait::async_trait]
impl TorrentSink for SessionSink {
    async fn grab(&self, req: GrabRequest) -> anyhow::Result<Option<usize>> {
        let add = if req.url.starts_with("magnet:") {
            AddTorrent::Url(Cow::Owned(req.url.clone()))
        } else {
            crate::safe_fetch::check_remote_add_url(&req.url)?;
            let limits = crate::safe_fetch::FetchLimits {
                max_bytes: MAX_TORRENT_BYTES,
                ..Default::default()
            };
            let bytes =
                crate::safe_fetch::fetch_bytes_with_headers(&req.url, &req.headers, &limits)
                    .await?;
            if bytes.first() != Some(&b'd') {
                anyhow::bail!("download did not return a .torrent file");
            }
            AddTorrent::TorrentFileBytes(bytes.into())
        };
        let a = &req.actions;
        let mut opts = AddTorrentOptions {
            paused: a.paused,
            skip_hash_check: a.skip_check,
            output_folder: a.save_path.clone().filter(|s| !s.trim().is_empty()),
            category: a.category.clone().filter(|s| !s.trim().is_empty()),
            tags: a.tags.clone(),
            ..Default::default()
        };
        opts.ratelimits.upload_bps = kib_to_bps(a.upload_limit_kib);
        opts.ratelimits.download_bps = kib_to_bps(a.download_limit_kib);

        let session = self.api.session().clone();
        let response = session
            .add_torrent(add, Some(opts))
            .await
            .map_err(|e| anyhow::anyhow!("add failed: {e:#}"))?;
        let (id, handle) = match response {
            AddTorrentResponse::Added(id, h) => (id, h),
            AddTorrentResponse::AlreadyManaged(id, _) => {
                anyhow::bail!("torrent already in the session (id {id})")
            }
            AddTorrentResponse::ListOnly(_) => return Ok(None),
        };

        if a.ratio_limit.is_some() || a.seeding_time_limit_mins.is_some() {
            let limits = ShareLimits {
                max_ratio: a.ratio_limit,
                max_seeding_time: a
                    .seeding_time_limit_mins
                    .map(|m| Duration::from_secs(m * 60)),
                max_inactive_seeding_time: None,
                action: None,
            };
            session.set_share_limits(&handle, limits).await;
        }

        if a.reannounce_retries > 0 {
            let retries = a.reannounce_retries;
            let interval = Duration::from_secs(a.reannounce_interval_secs.unwrap_or(7).max(1));
            let api = self.api.clone();
            tokio::spawn(async move {
                reannounce_until_registered(api, id, retries, interval).await;
            });
        }
        Ok(Some(id))
    }
}

/// Trackers often answer "unregistered torrent" for a few seconds after an
/// announce. Reannounce until one tracker accepts it.
async fn reannounce_until_registered(api: Api, id: usize, retries: u32, interval: Duration) {
    for attempt in 1..=retries {
        tokio::time::sleep(interval).await;
        let Ok(status) = api.api_tracker_status(id.into()) else {
            return; // removed
        };
        let registered = status
            .trackers
            .iter()
            .any(|t| t.last_announce_unix.is_some() && t.last_error.is_none());
        if registered {
            return;
        }
        let Ok(handle) = api.mgr_handle(id.into()) else {
            return;
        };
        info!(
            torrent = id,
            attempt, "autobrr: reannouncing unregistered torrent"
        );
        handle.reannounce();
    }
}

/// Request body for a dry run of one filter.
#[derive(Debug, Clone, Deserialize)]
pub struct FilterTestRequest {
    /// The filter to test; it need not be saved.
    pub filter: Filter,
    /// A release name to test against. Used with `indexer_id` left empty.
    #[serde(default)]
    pub release_name: Option<String>,
    /// An announce line to parse with `indexer_id`'s patterns.
    #[serde(default)]
    pub line: Option<String>,
    #[serde(default)]
    pub indexer_id: Option<String>,
    /// Count past grabs for dedupe and max downloads. Off by default.
    #[serde(default)]
    pub use_history: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FilterTestResponse {
    pub release: Release,
    pub verdict: FilterVerdict,
}

/// Request body to push an announce line through the pipeline by hand.
#[derive(Debug, Clone, Deserialize)]
pub struct AnnounceRequest {
    pub network_id: String,
    pub channel: String,
    pub nick: String,
    pub line: String,
    /// Evaluate and record as `dry_run` without adding anything.
    #[serde(default)]
    pub dry_run: bool,
}

struct NetworkHandle {
    cancel: CancellationToken,
    status: Arc<Mutex<NetworkStatus>>,
}

pub struct AutobrrService {
    db: Arc<Mutex<AutobrrDatabase>>,
    sink: Arc<dyn TorrentSink>,
    indexers: RwLock<Arc<Vec<CompiledIndexer>>>,
    filters: RwLock<Arc<Vec<CompiledFilter>>>,
    networks: Mutex<HashMap<String, NetworkHandle>>,
    announce_tx: mpsc::Sender<Announce>,
    announce_rx: Mutex<Option<mpsc::Receiver<Announce>>>,
    events: broadcast::Sender<ReleaseEvent>,
    http: reqwest::Client,
    history_keep: usize,
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl AutobrrService {
    pub fn new(db: Arc<Mutex<AutobrrDatabase>>, sink: Arc<dyn TorrentSink>) -> Arc<Self> {
        let (announce_tx, announce_rx) = mpsc::channel(1024);
        let (events, _) = broadcast::channel(256);
        let svc = Arc::new(Self {
            db,
            sink,
            indexers: RwLock::new(Arc::new(Vec::new())),
            filters: RwLock::new(Arc::new(Vec::new())),
            networks: Mutex::new(HashMap::new()),
            announce_tx,
            announce_rx: Mutex::new(Some(announce_rx)),
            events,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            history_keep: super::db::DEFAULT_HISTORY_KEEP,
        });
        svc.reload_rules();
        svc
    }

    pub fn db(&self) -> &Arc<Mutex<AutobrrDatabase>> {
        &self.db
    }

    /// Subscribe to the live release feed.
    pub fn subscribe(&self) -> broadcast::Receiver<ReleaseEvent> {
        self.events.subscribe()
    }

    /// Start the announce consumer and every enabled network. Call once.
    pub fn start(self: &Arc<Self>) {
        let Some(mut rx) = self.announce_rx.lock().take() else {
            return;
        };
        let svc = self.clone();
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                svc.handle_announce(&a, false).await;
            }
        });
        self.reload_networks();
    }

    /// Recompile indexers and filters from the database. Invalid rows are
    /// logged and skipped; the API refuses them on save.
    pub fn reload_rules(&self) {
        let (defs, filters) = {
            let db = self.db.lock();
            (
                db.indexers().unwrap_or_default(),
                db.filters().unwrap_or_default(),
            )
        };
        let indexers: Vec<CompiledIndexer> = defs
            .into_iter()
            .filter_map(|d| {
                let id = d.id.clone();
                CompiledIndexer::new(d)
                    .inspect_err(|e| warn!(indexer = %id, error = %e, "autobrr: skipping indexer"))
                    .ok()
            })
            .collect();
        let filters: Vec<CompiledFilter> = filters
            .into_iter()
            .filter_map(|f| {
                let id = f.id.clone();
                CompiledFilter::new(f)
                    .inspect_err(|e| warn!(filter = %id, error = %e, "autobrr: skipping filter"))
                    .ok()
            })
            .collect();
        *self.indexers.write() = Arc::new(indexers);
        *self.filters.write() = Arc::new(filters);
    }

    /// Stop every network and start the enabled ones again with the stored
    /// configuration.
    pub fn reload_networks(&self) {
        let networks = self.db.lock().networks().unwrap_or_default();
        let mut handles = self.networks.lock();
        for (_, h) in handles.drain() {
            h.cancel.cancel();
        }
        for n in networks.into_iter().filter(|n| n.enabled) {
            let status = Arc::new(Mutex::new(NetworkStatus {
                network_id: n.id.clone(),
                ..Default::default()
            }));
            let cancel = CancellationToken::new();
            handles.insert(
                n.id.clone(),
                NetworkHandle {
                    cancel: cancel.clone(),
                    status: status.clone(),
                },
            );
            tokio::spawn(irc::run_network(
                n,
                self.announce_tx.clone(),
                status,
                cancel,
            ));
        }
    }

    pub fn shutdown(&self) {
        for (_, h) in self.networks.lock().drain() {
            h.cancel.cancel();
        }
    }

    pub fn network_statuses(&self) -> Vec<NetworkStatus> {
        let mut out: Vec<NetworkStatus> = self
            .networks
            .lock()
            .values()
            .map(|h| h.status.lock().clone())
            .collect();
        out.sort_by(|a, b| a.network_id.cmp(&b.network_id));
        out
    }

    /// Parse an announce with every indexer that reads it, and process each
    /// release. Returns the recorded events.
    pub async fn handle_announce(&self, a: &Announce, dry_run: bool) -> Vec<ReleaseEvent> {
        let indexers = self.indexers.read().clone();
        let releases: Vec<(Release, Vec<(String, String)>)> = indexers
            .iter()
            .filter(|i| i.accepts(&a.network_id, &a.channel, &a.nick))
            .filter_map(|i| {
                i.parse(&a.channel, &a.nick, &a.text).map(|r| {
                    let headers = i.fetch_headers(&r);
                    (r, headers)
                })
            })
            .collect();
        let mut out = Vec::new();
        for (release, headers) in releases {
            out.push(self.process_release(release, headers, dry_run).await);
        }
        out
    }

    /// Run a release through the filters and grab it on a match.
    pub async fn process_release(
        &self,
        release: Release,
        headers: Vec<(String, String)>,
        dry_run: bool,
    ) -> ReleaseEvent {
        let filters = self.filters.read().clone();
        let (verdicts, first) = {
            let db = self.db.lock();
            filter::evaluate_all(&filters, &release, &*db as &dyn GrabHistory)
        };
        let mut event = ReleaseEvent {
            id: 0,
            at: now_unix(),
            status: ReleaseStatus::Rejected,
            release,
            filter_id: None,
            filter_name: None,
            verdicts,
            error: None,
            torrent_id: None,
        };

        let matched = first.and_then(|i| {
            let id = &event.verdicts[i].filter_id;
            filters.iter().find(|f| &f.filter.id == id)
        });
        let webhooks: Vec<Webhook> = match matched {
            Some(f) => f.filter.webhooks.clone(),
            // A reject goes to every filter's reject hooks.
            None => filters
                .iter()
                .flat_map(|f| f.filter.webhooks.iter().cloned())
                .collect(),
        };

        match matched {
            None => {}
            Some(f) => {
                event.filter_id = Some(f.filter.id.clone());
                event.filter_name = Some(f.filter.name.clone());
                if dry_run {
                    event.status = ReleaseStatus::DryRun;
                } else {
                    self.notify(&webhooks, EventKind::Match, &event);
                    match &event.release.download_url {
                        None => {
                            event.status = ReleaseStatus::Error;
                            event.error = Some("indexer gave no download URL".into());
                        }
                        Some(url) => {
                            let req = GrabRequest {
                                url: url.clone(),
                                headers,
                                actions: f.filter.actions.clone(),
                            };
                            match self.sink.grab(req).await {
                                Ok(id) => {
                                    event.status = ReleaseStatus::Grabbed;
                                    event.torrent_id = id;
                                    info!(release = %event.release.name, filter = %f.filter.name, "autobrr: grabbed");
                                }
                                Err(e) => {
                                    event.status = ReleaseStatus::Error;
                                    event.error = Some(format!("{e:#}"));
                                    warn!(release = %event.release.name, error = %format!("{e:#}"), "autobrr: grab failed");
                                }
                            }
                        }
                    }
                }
            }
        }

        let event = {
            let db = self.db.lock();
            let stored = db.event_insert(event.clone()).unwrap_or(event);
            if stored.id % 100 == 0 {
                let _ = db.events_prune(self.history_keep);
            }
            stored
        };
        if !dry_run {
            let kind = match event.status {
                ReleaseStatus::Grabbed => Some(EventKind::Grab),
                ReleaseStatus::Rejected => Some(EventKind::Reject),
                ReleaseStatus::Error => Some(EventKind::Error),
                ReleaseStatus::DryRun => None,
            };
            if let Some(kind) = kind {
                self.notify(&webhooks, kind, &event);
            }
        }
        let _ = self.events.send(event.clone());
        event
    }

    /// Post the event to every webhook that wants this kind. Fire and forget.
    fn notify(&self, hooks: &[Webhook], kind: EventKind, event: &ReleaseEvent) {
        for hook in hooks.iter().filter(|h| h.fires_on(kind)) {
            let client = self.http.clone();
            let url = hook.url.clone();
            let body = serde_json::json!({ "event": kind, "release": event });
            tokio::spawn(async move {
                if let Err(e) = client.post(&url).json(&body).send().await {
                    warn!(error = %e, "autobrr: webhook failed");
                }
            });
        }
    }

    /// Dry-run one (possibly unsaved) filter against a name or announce line.
    pub fn test_filter(&self, req: FilterTestRequest) -> anyhow::Result<FilterTestResponse> {
        let compiled = CompiledFilter::new(req.filter)?;
        let release = match (&req.line, &req.indexer_id) {
            (Some(line), Some(indexer_id)) => {
                let indexers = self.indexers.read().clone();
                let idx = indexers
                    .iter()
                    .find(|i| &i.def.id == indexer_id)
                    .ok_or_else(|| anyhow::anyhow!("unknown indexer {indexer_id}"))?;
                idx.parse("", "", line)
                    .ok_or_else(|| anyhow::anyhow!("no announce pattern matches the line"))?
            }
            _ => {
                let name = req
                    .release_name
                    .as_deref()
                    .or(req.line.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("give release_name, or line with indexer_id"))?;
                release_from_name(name, req.indexer_id.as_deref())
            }
        };
        let verdict = if req.use_history {
            let db = self.db.lock();
            compiled.evaluate(&release, &*db as &dyn GrabHistory)
        } else {
            compiled.evaluate(&release, &NoHistory)
        };
        Ok(FilterTestResponse { release, verdict })
    }
}

/// A release built from just a name, for dry runs.
pub fn release_from_name(name: &str, indexer_id: Option<&str>) -> Release {
    let meta = super::parse::ReleaseMeta::from_name(name);
    Release {
        indexer_id: indexer_id.unwrap_or_default().to_string(),
        raw: name.to_string(),
        name: name.to_string(),
        normalized: super::parse::normalize_name(name),
        resolution: meta.resolution,
        source: meta.source,
        codec: meta.codec,
        hdr: meta.hdr,
        group: meta.group,
        year: meta.year,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autobrr::filter::tests_support::filter;
    use crate::autobrr::models::IndexerDef;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Recorder {
        grabs: Mutex<Vec<GrabRequest>>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl TorrentSink for Recorder {
        async fn grab(&self, req: GrabRequest) -> anyhow::Result<Option<usize>> {
            self.grabs.lock().push(req);
            if self.fail {
                anyhow::bail!("tracker said no");
            }
            Ok(Some(7))
        }
    }

    fn setup(fail: bool) -> (Arc<AutobrrService>, Arc<Recorder>) {
        let db = AutobrrDatabase::open_in_memory().unwrap();
        let mut settings = BTreeMap::new();
        settings.insert("passkey".into(), "PK".into());
        db.indexer_put(&IndexerDef {
            id: "t1".into(),
            name: "T1".into(),
            enabled: true,
            network_id: "net".into(),
            channels: vec!["#a".into()],
            announcers: vec![],
            patterns: vec![
                r"^(?P<torrentName>\S+) \[(?P<category>[^\]]+)\] (?P<size>\S+ \S+) id=(?P<torrentId>\d+)$"
                    .into(),
            ],
            download_url_template: "https://t.example/dl/{torrentId}?pk={passkey}".into(),
            settings,
            headers: BTreeMap::new(),
        })
        .unwrap();
        let mut f = filter("hd");
        f.resolutions = vec!["1080p".into()];
        f.actions.category = Some("movies".into());
        db.filter_put(&f).unwrap();
        let rec = Arc::new(Recorder {
            fail,
            ..Default::default()
        });
        let svc = AutobrrService::new(Arc::new(Mutex::new(db)), rec.clone());
        (svc, rec)
    }

    fn announce(text: &str) -> Announce {
        Announce {
            network_id: "net".into(),
            channel: "#a".into(),
            nick: "Bot".into(),
            text: text.into(),
        }
    }

    #[tokio::test]
    async fn grabs_a_match_then_dedupes() {
        let (svc, rec) = setup(false);
        let mut feed = svc.subscribe();
        let line = "Movie.2024.1080p.WEB-DL.x264-G [Movies] 4 GB id=42";
        let events = svc.handle_announce(&announce(line), false).await;
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.status, ReleaseStatus::Grabbed);
        assert_eq!(e.filter_id.as_deref(), Some("hd"));
        assert_eq!(e.torrent_id, Some(7));
        assert!(e.id > 0);
        {
            let grabs = rec.grabs.lock();
            assert_eq!(grabs.len(), 1);
            assert_eq!(grabs[0].url, "https://t.example/dl/42?pk=PK");
            assert_eq!(grabs[0].actions.category.as_deref(), Some("movies"));
        }
        assert_eq!(feed.recv().await.unwrap().id, e.id);

        let again = svc.handle_announce(&announce(line), false).await;
        assert_eq!(again[0].status, ReleaseStatus::Rejected);
        assert_eq!(again[0].verdicts[0].reasons, vec!["already grabbed"]);
        assert_eq!(rec.grabs.lock().len(), 1);
    }

    #[tokio::test]
    async fn rejects_with_reasons_and_ignores_other_channels() {
        let (svc, rec) = setup(false);
        let line = "Movie.2024.720p.WEB-DL.x264-G [Movies] 4 GB id=43";
        let e = &svc.handle_announce(&announce(line), false).await[0];
        assert_eq!(e.status, ReleaseStatus::Rejected);
        assert_eq!(e.verdicts[0].reasons, vec!["resolution 720p not allowed"]);

        let mut other = announce("Movie.2024.1080p-G [M] 1 GB id=1");
        other.channel = "#chat".into();
        assert!(svc.handle_announce(&other, false).await.is_empty());
        assert!(
            svc.handle_announce(&announce("chatter"), false)
                .await
                .is_empty()
        );
        assert!(rec.grabs.lock().is_empty());
    }

    #[tokio::test]
    async fn dry_run_adds_nothing_and_does_not_dedupe() {
        let (svc, rec) = setup(false);
        let line = "Movie.2024.1080p.WEB-DL.x264-G [Movies] 4 GB id=42";
        let e = &svc.handle_announce(&announce(line), true).await[0];
        assert_eq!(e.status, ReleaseStatus::DryRun);
        assert!(rec.grabs.lock().is_empty());
        let e = &svc.handle_announce(&announce(line), false).await[0];
        assert_eq!(e.status, ReleaseStatus::Grabbed);
    }

    #[tokio::test]
    async fn failed_grab_is_an_error_and_can_retry() {
        let (svc, _) = setup(true);
        let line = "Movie.2024.1080p.WEB-DL.x264-G [Movies] 4 GB id=42";
        let e = &svc.handle_announce(&announce(line), false).await[0];
        assert_eq!(e.status, ReleaseStatus::Error);
        assert_eq!(e.error.as_deref(), Some("tracker said no"));
        // An error is not a grab, so the next announce is tried again.
        let e = &svc.handle_announce(&announce(line), false).await[0];
        assert_eq!(e.status, ReleaseStatus::Error);
    }

    #[tokio::test]
    async fn test_filter_dry_runs() {
        let (svc, _) = setup(false);
        let mut f = filter("x");
        f.match_releases = vec!["*.S01E*".into()];
        let r = svc
            .test_filter(FilterTestRequest {
                filter: f.clone(),
                release_name: Some("Show.S01E01.1080p.WEB.h264-G".into()),
                line: None,
                indexer_id: None,
                use_history: false,
            })
            .unwrap();
        assert!(r.verdict.matched);
        assert_eq!(r.release.resolution.as_deref(), Some("1080p"));

        let r = svc
            .test_filter(FilterTestRequest {
                filter: f,
                release_name: None,
                line: Some("Movie.2024.1080p-G [Movies] 4 GB id=1".into()),
                indexer_id: Some("t1".into()),
                use_history: false,
            })
            .unwrap();
        assert!(!r.verdict.matched);
        assert_eq!(r.release.category.as_deref(), Some("Movies"));
    }
}
