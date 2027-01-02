use axum::{
    Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use super::ApiState;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::StreamExt;

use crate::{
    ApiError,
    api::Result,
    rss::{
        config::RssFeedConfig,
        db::{
            DownloadClaim, HISTORY_LIMIT_DEFAULT, HISTORY_LIMIT_MAX, HISTORY_LIMIT_MIN, NewDownload,
        },
        fetch::{self, FeedUrlError},
        models::{
            RssItem, RssRule, RssRuleEpisode, RssSeries, RssSeriesCatchUpResult, RssSeriesMatch,
        },
        notify::{
            self, EpisodeNotification, NotificationKind, NotificationTarget, NotificationTargetView,
        },
        rules::{self, PatternError},
    },
    session::{AddTorrent, AddTorrentOptions, AddTorrentResponse},
};

fn feed_url_error(err: FeedUrlError) -> ApiError {
    ApiError::from((
        axum::http::StatusCode::BAD_REQUEST,
        anyhow::anyhow!("invalid feed URL: {err}"),
    ))
}

fn pattern_error(err: PatternError) -> ApiError {
    ApiError::from((
        axum::http::StatusCode::BAD_REQUEST,
        anyhow::anyhow!("invalid filter pattern: {err}"),
    ))
}

/// Refuse a feed whose URL is not http(s) or names a private address, and a
/// filter pattern that is empty, oversized or will not compile.
fn validate_feed(feed: &RssFeedConfig) -> Result<()> {
    fetch::check_feed_url(&feed.url).map_err(feed_url_error)?;
    if let Some(pattern) = &feed.filter_regex {
        rules::BoundedPattern::compile(pattern).map_err(pattern_error)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn rss_db(
    state: &ApiState,
) -> Result<&std::sync::Arc<parking_lot::Mutex<crate::rss::db::RssDatabase>>> {
    state
        .opts
        .rss_db
        .as_ref()
        .ok_or_else(|| ApiError::from(anyhow::anyhow!("RSS is not enabled")))
}

// ---------------------------------------------------------------------------
// RSS feed config handlers
// ---------------------------------------------------------------------------

/// GET /rss/feeds -- List RSS feeds.
pub async fn h_rss_feeds_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let feeds = db.lock().feed_list().map_err(ApiError::from)?;
    Ok(Json(feeds))
}

/// POST /rss/feeds -- Add an RSS feed.
pub async fn h_rss_feed_add(
    State(state): State<ApiState>,
    Json(feed): Json<RssFeedConfig>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    let existing = db.feed_list().map_err(ApiError::from)?;
    if existing.iter().any(|f| f.name == feed.name) {
        return Err(ApiError::from(anyhow::anyhow!(
            "Feed '{}' already exists",
            feed.name
        )));
    }
    validate_feed(&feed)?;
    db.feed_upsert(&feed).map_err(ApiError::from)?;
    if let Some(notify) = &state.opts.rss_notify {
        notify.notify_one();
    }
    Ok(Json(serde_json::json!({"status": true})))
}

/// PUT /rss/feeds/{name} -- Update an RSS feed.
pub async fn h_rss_feed_update(
    State(state): State<ApiState>,
    Path(name): Path<String>,
    Json(feed): Json<RssFeedConfig>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    // Before the rename below deletes anything.
    validate_feed(&feed)?;
    let db = db.lock();
    // If the name changed, delete the old one and update series references.
    if feed.name != name {
        let feeds = db.feed_list().map_err(ApiError::from)?;
        if feeds.iter().any(|f| f.name == feed.name) {
            return Err(conflict(&format!("Feed '{}' already exists", feed.name)));
        }
        db.feed_delete(&name).map_err(ApiError::from)?;
        db.series_rename_feed(&name, &feed.name)
            .map_err(ApiError::from)?;
    }
    db.feed_upsert(&feed).map_err(ApiError::from)?;
    if let Some(notify) = &state.opts.rss_notify {
        notify.notify_one();
    }
    Ok(Json(serde_json::json!({"status": true})))
}

/// DELETE /rss/feeds/{name} -- Delete an RSS feed.
pub async fn h_rss_feed_delete(
    State(state): State<ApiState>,
    Path(name): Path<String>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    db.feed_delete(&name).map_err(ApiError::from)?;
    db.series_remove_feed(&name).map_err(ApiError::from)?;
    drop(db);
    // So a feed added again under this name is polled at once.
    if let Some(notify) = &state.opts.rss_notify {
        notify.notify_one();
    }
    Ok(Json(serde_json::json!({"status": true})))
}

// ---------------------------------------------------------------------------
// RSS item handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct RssItemsQuery {
    pub feed: Option<String>,
    pub limit: Option<usize>,
}

/// GET /rss/items -- List RSS feed items.
pub async fn h_rss_items_list(
    State(state): State<ApiState>,
    Query(q): Query<RssItemsQuery>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let limit = q.limit.unwrap_or(500);
    let (items, combine) = {
        let db = db.lock();
        let items = db
            .rss_items_list_enabled(q.feed.as_deref(), limit)
            .map_err(ApiError::from)?;
        let combine = q.feed.is_none() && db.combine_duplicate_items().map_err(ApiError::from)?;
        (items, combine)
    };
    let items = if combine {
        crate::rss::models::combine_duplicate_items(items)
    } else {
        items
    };
    Ok(Json(items))
}

/// POST /rss/items/{id}/download -- Download a specific RSS feed item as a torrent.
pub async fn h_rss_item_download(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let rss = rss_db(&state)?;

    let item = {
        let db = rss.lock();
        db.rss_item_get(&id)
            .map_err(ApiError::from)?
            .ok_or_else(|| ApiError::from(anyhow::anyhow!("RSS item not found")))?
    };

    let url = item
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| ApiError::from(anyhow::anyhow!("No download URL for this item")))?;

    // The link came from a feed, so it is untrusted: no file:// and the like.
    crate::safe_fetch::check_remote_add_url(url).map_err(ApiError::from)?;

    let episode = rules::parse_episode(&item.title);
    let show_key = rules::series_key(&item.title);
    let claim = rss
        .lock()
        .claim_download(&id, episode.map(|ep| (show_key.as_str(), ep)))
        .ok_or_else(|| conflict("this item or episode is already being downloaded"))?;

    let opts = AddTorrentOptions {
        overwrite: true,
        category: item.category.clone(),
        ..Default::default()
    };
    spawn_add(state.clone(), claim, item, opts, None)
        .await
        .map_err(|e| ApiError::from(anyhow::Error::from(e)))?
        .map_err(|e| ApiError::from(e.context("Failed to add torrent")))?;

    Ok(Json(serde_json::json!({"status": true})))
}

/// Add an item's torrent and record it, in a task of its own. Returns whether
/// the torrent is new to the session.
///
/// Dropping an add half way can leave a torrent that never starts, so a caller
/// that stops waiting (a timeout, a client that went away) must not cancel it.
/// The task holds the claim, so nothing else takes the item until it is over.
fn spawn_add(
    state: ApiState,
    claim: DownloadClaim,
    item: RssItem,
    opts: AddTorrentOptions,
    series: Option<Arc<RssSeries>>,
) -> tokio::task::JoinHandle<anyhow::Result<bool>> {
    tokio::spawn(async move {
        let _claim = claim;
        let url = item.url.as_deref().map(str::trim).unwrap_or_default();
        let fallback_magnet = crate::rss::monitor::fallback_magnet_url(url, &item.id);
        let category = opts.category.clone();
        let fallback_opts = fallback_magnet.as_ref().map(|_| AddTorrentOptions {
            overwrite: opts.overwrite,
            category: opts.category.clone(),
            output_folder_root: opts.output_folder_root.clone(),
            magnet_resolution_timeout_secs: opts.magnet_resolution_timeout_secs,
            ..Default::default()
        });
        let response = match state
            .api
            .session()
            .add_torrent(AddTorrent::Url(Cow::Owned(url.to_owned())), Some(opts))
            .await
        {
            Ok(resp) => resp,
            Err(primary_err) => {
                let (Some(magnet), Some(fb_opts)) = (fallback_magnet, fallback_opts) else {
                    return Err(primary_err);
                };
                tracing::warn!(
                    item = %item.id,
                    url = %url,
                    error = %primary_err,
                    "Failed to add RSS torrent URL; falling back to magnet link"
                );
                state
                    .api
                    .session()
                    .add_torrent(AddTorrent::Url(Cow::Owned(magnet)), Some(fb_opts))
                    .await?
            }
        };
        let (torrent_id, newly_added) = match response {
            AddTorrentResponse::Added(id, _) => (Some(id), true),
            AddTorrentResponse::AlreadyManaged(id, _) => (Some(id), false),
            AddTorrentResponse::ListOnly(_) => (None, false),
        };
        record_added(
            &state,
            &item,
            category,
            torrent_id,
            newly_added,
            series.as_deref(),
        );
        Ok(newly_added)
    })
}

/// Mark an added item as downloaded and record its episode, so the monitor and
/// catch-up do not fetch it again. A series also gets its history and notifications.
fn record_added(
    state: &ApiState,
    item: &RssItem,
    category: Option<String>,
    torrent_id: Option<usize>,
    newly_added: bool,
    series: Option<&RssSeries>,
) {
    let Some(rss) = state.opts.rss_db.as_ref() else {
        return;
    };
    let db = rss.lock();
    if let Err(e) = db.rss_item_mark_downloaded(&item.id, category.as_deref()) {
        tracing::warn!(item = %item.id, error = %e, "Failed to mark RSS item as downloaded");
    }
    let Some(episode) = rules::parse_episode(&item.title) else {
        return;
    };
    let show_key = rules::series_key(&item.title);
    if let Err(e) = db.episode_record(&show_key, episode) {
        tracing::warn!(series = %show_key, error = %e, "Failed to record RSS episode");
    }
    let Some(series) = series else {
        return;
    };
    if let Err(e) = db.series_episode_record(
        &series.id,
        &RssRuleEpisode {
            show: show_key,
            season: episode.season,
            episode: episode.episode,
            title: item.title.clone(),
            matched_at: jiff::Timestamp::now(),
            torrent_id,
        },
    ) {
        tracing::warn!(series_id = %series.id, error = %e, "Failed to record series episode history");
    }
    if !newly_added {
        return;
    }
    let targets = db.notification_list().unwrap_or_default();
    drop(db);
    let payload = EpisodeNotification::for_episode(notify::EpisodeNotificationEvent {
        show: series.name.clone(),
        season: Some(episode.season),
        episode: Some(episode.episode),
        title: item.title.clone(),
        feed: item.feed_name.clone(),
        quality: series.quality.clone(),
        release_group: series
            .release_group
            .clone()
            .or_else(|| rules::extract_release_group(&item.title)),
        category,
        torrent_id,
    });
    notify::dispatch_notifications(targets, payload);
}

// ---------------------------------------------------------------------------
// RSS rule handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct RssRuleBody {
    pub name: String,
    pub feed_names: Vec<String>,
    pub category: Option<String>,
    pub priority: Option<i32>,
    pub match_regex: String,
    pub enabled: Option<bool>,
    /// Skip episodes already downloaded. Defaults to on.
    pub track_episodes: Option<bool>,
}

/// GET /rss/rules -- List RSS download rules.
pub async fn h_rss_rules_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let rules = db.lock().rss_rule_list().map_err(ApiError::from)?;
    Ok(Json(rules))
}

/// POST /rss/rules -- Add an RSS download rule.
pub async fn h_rss_rule_add(
    State(state): State<ApiState>,
    Json(body): Json<RssRuleBody>,
) -> Result<impl IntoResponse> {
    // Validate the regex
    rules::BoundedPattern::compile(&body.match_regex).map_err(pattern_error)?;

    let rule = RssRule {
        id: uuid::Uuid::new_v4().to_string(),
        name: body.name,
        feed_names: body.feed_names,
        category: body.category,
        priority: body.priority.unwrap_or(1),
        match_regex: body.match_regex,
        enabled: body.enabled.unwrap_or(true),
        track_episodes: body.track_episodes.unwrap_or(true),
    };
    let db = rss_db(&state)?;
    db.lock().rss_rule_insert(&rule).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// PUT /rss/rules/{id} -- Update an RSS download rule.
pub async fn h_rss_rule_update(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<RssRuleBody>,
) -> Result<impl IntoResponse> {
    rules::BoundedPattern::compile(&body.match_regex).map_err(pattern_error)?;

    let rule = RssRule {
        id,
        name: body.name,
        feed_names: body.feed_names,
        category: body.category,
        priority: body.priority.unwrap_or(1),
        match_regex: body.match_regex,
        enabled: body.enabled.unwrap_or(true),
        track_episodes: body.track_episodes.unwrap_or(true),
    };
    let db = rss_db(&state)?;
    db.lock().rss_rule_update(&rule).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// DELETE /rss/rules/{id} -- Delete an RSS download rule.
pub async fn h_rss_rule_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    db.lock().rss_rule_delete(&id).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// Default and maximum number of episodes `GET /rss/rules/{id}/episodes` returns.
pub(crate) const RULE_EPISODES_DEFAULT_LIMIT: usize = 100;
pub(crate) const RULE_EPISODES_MAX_LIMIT: usize = 1000;

#[derive(Deserialize, Default)]
pub struct RuleEpisodesQuery {
    pub limit: Option<usize>,
}

/// GET /rss/rules/{id}/episodes -- Episodes a rule matched, newest first.
pub async fn h_rss_rule_episodes(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<RuleEpisodesQuery>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    if !db.rss_rule_exists(&id).map_err(ApiError::from)? {
        return Err(ApiError::from((
            axum::http::StatusCode::NOT_FOUND,
            anyhow::anyhow!("RSS rule not found"),
        )));
    }
    let limit = q
        .limit
        .unwrap_or(RULE_EPISODES_DEFAULT_LIMIT)
        .clamp(1, RULE_EPISODES_MAX_LIMIT);
    let episodes = db.rule_episodes_list(&id, limit).map_err(ApiError::from)?;
    Ok(Json(episodes))
}

// ---------------------------------------------------------------------------
// RSS tracked series handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct RssSeriesBody {
    pub name: String,
    pub quality: Option<String>,
    pub release_group: Option<String>,
    #[serde(default)]
    pub feed_names: Vec<String>,
    pub category: Option<String>,
    pub destination_path: Option<String>,
    pub enabled: Option<bool>,
}

fn normalize_opt(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn validate_series_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ApiError::from((
            axum::http::StatusCode::BAD_REQUEST,
            anyhow::anyhow!("series name must not be empty"),
        )));
    }
    if rules::normalize_series(trimmed).is_empty() {
        return Err(bad_request(anyhow::anyhow!(
            "series name must contain a letter or a digit"
        )));
    }
    Ok(trimmed.to_string())
}

/// GET /rss/series -- List tracked RSS series.
pub async fn h_rss_series_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let series = db.lock().rss_series_list().map_err(ApiError::from)?;
    Ok(Json(series))
}

/// POST /rss/series -- Add a tracked RSS series.
pub async fn h_rss_series_add(
    State(state): State<ApiState>,
    Json(body): Json<RssSeriesBody>,
) -> Result<impl IntoResponse> {
    let name = validate_series_name(&body.name)?;
    let series = RssSeries {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        quality: normalize_opt(body.quality),
        release_group: normalize_opt(body.release_group),
        feed_names: body.feed_names,
        category: normalize_opt(body.category),
        destination_path: normalize_opt(body.destination_path),
        enabled: body.enabled.unwrap_or(true),
        latest_season: None,
        latest_episode: None,
        episode_count: 0,
    };
    let db = rss_db(&state)?;
    db.lock()
        .rss_series_insert(&series)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true, "id": series.id})))
}

/// PUT /rss/series/{id} -- Update a tracked RSS series.
pub async fn h_rss_series_update(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<RssSeriesBody>,
) -> Result<impl IntoResponse> {
    let name = validate_series_name(&body.name)?;
    let db = rss_db(&state)?;
    let db = db.lock();
    if !db.rss_series_exists(&id).map_err(ApiError::from)? {
        return Err(ApiError::from((
            axum::http::StatusCode::NOT_FOUND,
            anyhow::anyhow!("RSS series not found"),
        )));
    }
    let series = RssSeries {
        id,
        name,
        quality: normalize_opt(body.quality),
        release_group: normalize_opt(body.release_group),
        feed_names: body.feed_names,
        category: normalize_opt(body.category),
        destination_path: normalize_opt(body.destination_path),
        enabled: body.enabled.unwrap_or(true),
        latest_season: None,
        latest_episode: None,
        episode_count: 0,
    };
    db.rss_series_update(&series).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// DELETE /rss/series/{id} -- Delete a tracked RSS series.
pub async fn h_rss_series_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    db.lock().rss_series_delete(&id).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// GET /rss/series/{id}/episodes -- Episodes a tracked series matched, newest first.
pub async fn h_rss_series_episodes(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(q): Query<RuleEpisodesQuery>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    if !db.rss_series_exists(&id).map_err(ApiError::from)? {
        return Err(ApiError::from((
            axum::http::StatusCode::NOT_FOUND,
            anyhow::anyhow!("RSS series not found"),
        )));
    }
    let limit = q
        .limit
        .unwrap_or(RULE_EPISODES_DEFAULT_LIMIT)
        .clamp(1, RULE_EPISODES_MAX_LIMIT);
    let episodes = db
        .series_episodes_list(&id, limit)
        .map_err(ApiError::from)?;
    Ok(Json(episodes))
}

fn collect_series_matches(
    db: &crate::rss::db::RssDatabase,
    series: &RssSeries,
) -> anyhow::Result<Vec<RssSeriesMatch>> {
    let items = db.rss_items_list(None, HISTORY_LIMIT_MAX)?;
    let tracker = db.episodes_load()?;
    let mut matches = Vec::new();
    for item in items {
        if !series.feed_names.is_empty() && !series.feed_names.iter().any(|f| f == &item.feed_name)
        {
            continue;
        }
        if !rules::series_matches_title_criteria(series, &item.title) {
            continue;
        }
        let Some(ep) = rules::parse_episode(&item.title) else {
            continue;
        };
        let key = rules::series_key(&item.title);
        let already_tracked = tracker.contains(&key, ep);
        matches.push(RssSeriesMatch {
            item,
            season: ep.season,
            episode: ep.episode,
            already_tracked,
        });
    }
    matches.sort_by(|a, b| {
        b.season
            .cmp(&a.season)
            .then_with(|| b.episode.cmp(&a.episode))
            .then_with(|| b.item.first_seen_at.cmp(&a.item.first_seen_at))
    });
    Ok(matches)
}

/// GET /rss/series/{id}/matches -- Stored RSS items matching this series.
pub async fn h_rss_series_matches(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    let series = db
        .rss_series_get(&id)
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::from((
                axum::http::StatusCode::NOT_FOUND,
                anyhow::anyhow!("RSS series not found"),
            ))
        })?;
    let matches = collect_series_matches(&db, &series).map_err(ApiError::from)?;
    Ok(Json(matches))
}

/// Episodes catch-up downloads at the same time.
const CATCH_UP_CONCURRENCY: usize = 8;
/// How long catch-up waits for one magnet's metadata; a single download waits longer.
const CATCH_UP_MAGNET_TIMEOUT_SECS: u64 = 15;

/// How long one catch-up request may take: at most `budget` plus `item`.
#[derive(Clone, Copy)]
struct CatchUpTime {
    /// No add starts after this.
    budget: Duration,
    /// How long to wait for one add; it goes on in the background after that.
    item: Duration,
}

const CATCH_UP_TIME: CatchUpTime = CatchUpTime {
    budget: Duration::from_secs(40),
    item: Duration::from_secs(20),
};

/// POST /rss/series/{id}/catch-up -- Download all pending untracked matching episodes.
pub async fn h_rss_series_catch_up(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    catch_up(state, &id, CATCH_UP_TIME).await.map(Json)
}

async fn catch_up(state: ApiState, id: &str, time: CatchUpTime) -> Result<RssSeriesCatchUpResult> {
    let (series, matches) = {
        let db = rss_db(&state)?.lock();
        let series = db
            .rss_series_get(id)
            .map_err(ApiError::from)?
            .ok_or_else(|| not_found("RSS series not found"))?;
        let matches = collect_series_matches(&db, &series).map_err(ApiError::from)?;
        (Arc::new(series), matches)
    };

    // Releases of one episode are tried in turn, different episodes side by side.
    let mut episodes: BTreeMap<_, Vec<RssSeriesMatch>> = BTreeMap::new();
    for entry in matches {
        episodes
            .entry((entry.season, entry.episode))
            .or_default()
            .push(entry);
    }

    let deadline = Instant::now() + time.budget;
    let results: Vec<EpisodeCatchUp> = futures::stream::iter(episodes.into_values())
        .map(|releases| {
            catch_up_episode(state.clone(), series.clone(), releases, deadline, time.item)
        })
        .buffered(CATCH_UP_CONCURRENCY)
        .collect()
        .await;

    let mut total = RssSeriesCatchUpResult {
        downloaded: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    let mut not_started = 0usize;
    for result in results {
        total.downloaded += usize::from(result.downloaded);
        total.skipped += result.skipped;
        total.errors.extend(result.errors);
        not_started += usize::from(result.out_of_time);
    }
    if not_started > 0 {
        total.errors.push(format!(
            "ran out of time with {not_started} episode(s) left; catch up again to continue"
        ));
    }
    Ok(total)
}

#[derive(Default)]
struct EpisodeCatchUp {
    downloaded: bool,
    skipped: usize,
    errors: Vec<String>,
    out_of_time: bool,
}

/// Download the first release of one episode that can be added.
async fn catch_up_episode(
    state: ApiState,
    series: Arc<RssSeries>,
    releases: Vec<RssSeriesMatch>,
    deadline: Instant,
    item_timeout: Duration,
) -> EpisodeCatchUp {
    let mut result = EpisodeCatchUp::default();
    let Some(rss) = state.opts.rss_db.as_ref() else {
        return result;
    };
    let mut done = false;
    for entry in releases {
        let url = entry.item.url.as_deref().map(str::trim).unwrap_or_default();
        if done || entry.item.downloaded || entry.already_tracked || url.is_empty() {
            result.skipped += 1;
            continue;
        }
        let title = entry.item.title.clone();
        if let Err(err) = crate::safe_fetch::check_remote_add_url(url) {
            result.errors.push(format!("{title}: {err}"));
            continue;
        }
        if Instant::now() >= deadline {
            result.out_of_time = true;
            break;
        }

        let show_key = rules::series_key(&title);
        let episode = rules::Episode {
            season: entry.season,
            episode: entry.episode,
        };
        // The list is a snapshot: the monitor or another request may have
        // taken the episode since.
        let claim = rss
            .lock()
            .claim_new_download(&entry.item.id, Some((&show_key, episode)));
        let claim = match claim {
            Ok(NewDownload::Claimed(claim)) => claim,
            Ok(NewDownload::AlreadyDone | NewDownload::InFlight) => {
                result.skipped += 1;
                continue;
            }
            Err(e) => {
                result.errors.push(format!("{title}: {e:#}"));
                continue;
            }
        };

        let output_folder_root = rules::resolve_series_destination(
            series.destination_path.as_deref(),
            Some(series.name.as_str()),
            Some(episode),
        );
        let opts = AddTorrentOptions {
            overwrite: true,
            category: series
                .category
                .clone()
                .or_else(|| entry.item.category.clone()),
            output_folder_root,
            magnet_resolution_timeout_secs: Some(CATCH_UP_MAGNET_TIMEOUT_SECS),
            ..Default::default()
        };
        let add = spawn_add(state.clone(), claim, entry.item, opts, Some(series.clone()));
        match tokio::time::timeout(item_timeout, add).await {
            Ok(Ok(Ok(newly_added))) => {
                done = true;
                if newly_added {
                    result.downloaded = true;
                } else {
                    result.skipped += 1;
                }
            }
            Ok(Ok(Err(e))) => result.errors.push(format!("{title}: {e:#}")),
            Ok(Err(e)) => result.errors.push(format!("{title}: {e}")),
            Err(_) => {
                // It holds the episode, so the other releases have to wait.
                done = true;
                result.errors.push(format!(
                    "{title}: still being added in the background; check again later"
                ));
            }
        }
    }
    result
}

// ---------------------------------------------------------------------------
// RSS outbound notification handlers (Webhook, Pushover, Pushbullet)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct RssNotificationBody {
    pub name: String,
    pub kind: NotificationKind,
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub pushover_user_key: Option<String>,
    pub pushover_api_token: Option<String>,
    pub pushbullet_token: Option<String>,
    pub include_show: Option<bool>,
    pub include_episode: Option<bool>,
    pub include_quality: Option<bool>,
    pub include_release_group: Option<bool>,
    pub include_title: Option<bool>,
    pub include_feed: Option<bool>,
    pub title_template: Option<String>,
    pub message_template: Option<String>,
    pub webhook_body_template: Option<String>,
}

fn bad_request(err: anyhow::Error) -> ApiError {
    ApiError::from((axum::http::StatusCode::BAD_REQUEST, err))
}

fn conflict(msg: &str) -> ApiError {
    ApiError::from((axum::http::StatusCode::CONFLICT, anyhow::anyhow!("{msg}")))
}

fn not_found(msg: &str) -> ApiError {
    ApiError::from((axum::http::StatusCode::NOT_FOUND, anyhow::anyhow!("{msg}")))
}

/// GET /rss/notifications -- List configured notification targets (secrets redacted).
pub async fn h_rss_notifications_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let list = db.lock().notification_list().map_err(ApiError::from)?;
    let views: Vec<NotificationTargetView> =
        list.iter().map(NotificationTargetView::from).collect();
    Ok(Json(views))
}

/// POST /rss/notifications -- Add a notification target.
pub async fn h_rss_notification_add(
    State(state): State<ApiState>,
    Json(body): Json<RssNotificationBody>,
) -> Result<impl IntoResponse> {
    let target = NotificationTarget {
        id: uuid::Uuid::new_v4().to_string(),
        name: body.name.trim().to_string(),
        kind: body.kind,
        enabled: body.enabled.unwrap_or(true),
        url: normalize_opt(body.url),
        pushover_user_key: normalize_opt(body.pushover_user_key),
        pushover_api_token: normalize_opt(body.pushover_api_token),
        pushbullet_token: normalize_opt(body.pushbullet_token),
        include_show: body.include_show.unwrap_or(true),
        include_episode: body.include_episode.unwrap_or(true),
        include_quality: body.include_quality.unwrap_or(true),
        include_release_group: body.include_release_group.unwrap_or(true),
        include_title: body.include_title.unwrap_or(true),
        include_feed: body.include_feed.unwrap_or(true),
        title_template: normalize_opt(body.title_template),
        message_template: normalize_opt(body.message_template),
        webhook_body_template: normalize_opt(body.webhook_body_template),
    };
    notify::validate_target(&target).map_err(bad_request)?;
    let db = rss_db(&state)?;
    db.lock()
        .notification_insert(&target)
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true, "id": target.id})))
}

/// PUT /rss/notifications/{id} -- Update a notification target (keeps stored tokens when omitted).
pub async fn h_rss_notification_update(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(body): Json<RssNotificationBody>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    let db = db.lock();
    let existing = db
        .notification_get(&id)
        .map_err(ApiError::from)?
        .ok_or_else(|| not_found("RSS notification target not found"))?;
    let target = NotificationTarget {
        id,
        name: body.name.trim().to_string(),
        kind: body.kind,
        enabled: body.enabled.unwrap_or(existing.enabled),
        url: normalize_opt(body.url).or(existing.url),
        pushover_user_key: normalize_opt(body.pushover_user_key).or(existing.pushover_user_key),
        pushover_api_token: normalize_opt(body.pushover_api_token).or(existing.pushover_api_token),
        pushbullet_token: normalize_opt(body.pushbullet_token).or(existing.pushbullet_token),
        include_show: body.include_show.unwrap_or(existing.include_show),
        include_episode: body.include_episode.unwrap_or(existing.include_episode),
        include_quality: body.include_quality.unwrap_or(existing.include_quality),
        include_release_group: body
            .include_release_group
            .unwrap_or(existing.include_release_group),
        include_title: body.include_title.unwrap_or(existing.include_title),
        include_feed: body.include_feed.unwrap_or(existing.include_feed),
        title_template: normalize_opt(body.title_template),
        message_template: normalize_opt(body.message_template),
        webhook_body_template: normalize_opt(body.webhook_body_template),
    };
    notify::validate_target(&target).map_err(bad_request)?;
    db.notification_update(&target).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// DELETE /rss/notifications/{id} -- Delete a notification target.
pub async fn h_rss_notification_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let db = rss_db(&state)?;
    db.lock().notification_delete(&id).map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

/// POST /rss/notifications/{id}/test -- Send a sample show/episode notification.
pub async fn h_rss_notification_test(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let target = {
        let db = rss_db(&state)?;
        let db = db.lock();
        db.notification_get(&id)
            .map_err(ApiError::from)?
            .ok_or_else(|| not_found("RSS notification target not found"))?
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| ApiError::from(anyhow::anyhow!("failed to build HTTP client: {e}")))?;
    notify::send_notification(&client, &target, &EpisodeNotification::test_sample())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({"status": true})))
}

// ---------------------------------------------------------------------------
// RSS settings handler
// ---------------------------------------------------------------------------

/// `POST /rss/settings` body, and the reply of both routes.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RssSettings {
    /// Feed items to keep; older ones are pruned after a poll.
    pub rss_history_limit: usize,
    /// Combine RSS items from different feeds when their torrent or magnet hash matches.
    #[serde(default)]
    pub combine_duplicate_items: bool,
}

/// GET /rss/settings -- Get RSS settings.
pub async fn h_rss_settings_get(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let (saved_limit, combine_duplicate_items) = match &state.opts.rss_db {
        Some(db) => {
            let db = db.lock();
            (
                db.history_limit().map_err(ApiError::from)?,
                db.combine_duplicate_items().map_err(ApiError::from)?,
            )
        }
        None => (None, false),
    };
    Ok(Json(RssSettings {
        rss_history_limit: saved_limit
            .or(state.opts.rss_history_limit)
            .unwrap_or(HISTORY_LIMIT_DEFAULT),
        combine_duplicate_items,
    }))
}

/// POST /rss/settings -- Save RSS settings. History limit applies from the next poll.
pub async fn h_rss_settings_set(
    State(state): State<ApiState>,
    Json(body): Json<RssSettings>,
) -> Result<impl IntoResponse> {
    let limit = body.rss_history_limit;
    if !(HISTORY_LIMIT_MIN..=HISTORY_LIMIT_MAX).contains(&limit) {
        return Err(ApiError::from((
            axum::http::StatusCode::BAD_REQUEST,
            anyhow::anyhow!(
                "rss_history_limit must be between {HISTORY_LIMIT_MIN} and {HISTORY_LIMIT_MAX}"
            ),
        )));
    }
    let db = rss_db(&state)?;
    let db = db.lock();
    db.set_history_limit(limit).map_err(ApiError::from)?;
    db.set_combine_duplicate_items(body.combine_duplicate_items)
        .map_err(ApiError::from)?;
    drop(db);
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use axum::{
        Json,
        extract::{Path, Query, State},
        response::IntoResponse,
    };
    use http::StatusCode;

    use super::*;
    use crate::http_api::handlers::remote_add_guard_tests::TorrentServer;
    use crate::{
        Api, ListenerMode, Session, SessionOptions,
        http_api::{HttpApi, HttpApiOptions},
        listen::ListenerOptions,
        rss::{db::RssDatabase, models::RssRuleEpisode},
    };

    async fn rss_state() -> (
        ApiState,
        Arc<parking_lot::Mutex<RssDatabase>>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::TempDir::with_prefix("rss_handlers").unwrap();
        let session = Session::new_with_opts(
            dir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_local_service_discovery: true,
                listen: Some(ListenerOptions {
                    mode: ListenerMode::TcpOnly,
                    listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let api = Api::new(
            session,
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(parking_lot::Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        let state = Arc::new(HttpApi::new(
            api,
            Some(HttpApiOptions {
                rss_db: Some(db.clone()),
                ..Default::default()
            }),
        ));
        (state, db, dir)
    }

    fn body(track_episodes: Option<bool>) -> RssRuleBody {
        RssRuleBody {
            name: "Show".into(),
            feed_names: vec!["feed".into()],
            category: None,
            priority: None,
            match_regex: "S01".into(),
            enabled: None,
            track_episodes,
        }
    }

    async fn json(response: axum::response::Response) -> (StatusCode, serde_json::Value) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn item_download_is_refused_with_503_while_restoring() {
        let dir = tempfile::TempDir::with_prefix("rss_restoring").unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let session = Session::new_with_opts(
            dir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_local_service_discovery: true,
                defer_restore: true,
                restore_gate: Some(gate),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let api = Api::new(
            session.clone(),
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let db = Arc::new(parking_lot::Mutex::new(
            RssDatabase::open(&dir.path().join("rss.db")).unwrap(),
        ));
        db.lock()
            .rss_item_upsert(&crate::rss::models::RssItem {
                id: "item".into(),
                feed_name: "feed".into(),
                title: "Show S01E01".into(),
                url: Some(format!("magnet:?xt=urn:btih:{}", "f".repeat(40))),
                published_at: None,
                first_seen_at: jiff::Timestamp::now(),
                downloaded: false,
                downloaded_at: None,
                category: None,
                size_bytes: 0,
            })
            .unwrap();
        let state = Arc::new(HttpApi::new(
            api,
            Some(HttpApiOptions {
                rss_db: Some(db.clone()),
                ..Default::default()
            }),
        ));

        let response = h_rss_item_download(State(state), Path("item".into()))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().contains_key(http::header::RETRY_AFTER));
        assert!(!db.lock().rss_item_get("item").unwrap().unwrap().downloaded);
        session.stop().await;
    }

    #[tokio::test]
    async fn track_episodes_defaults_on_and_can_be_turned_off() {
        let (state, db, _dir) = rss_state().await;
        h_rss_rule_add(State(state.clone()), Json(body(None)))
            .await
            .unwrap();
        let id = db.lock().rss_rule_list().unwrap()[0].id.clone();
        assert!(db.lock().rss_rule_list().unwrap()[0].track_episodes);

        h_rss_rule_update(State(state.clone()), Path(id), Json(body(Some(false))))
            .await
            .unwrap();
        let (status, listed) = json(
            h_rss_rules_list(State(state))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed[0]["track_episodes"], false);
    }

    #[tokio::test]
    async fn rule_episodes_lists_matches_newest_first_and_caps_the_limit() {
        let (state, db, _dir) = rss_state().await;
        h_rss_rule_add(State(state.clone()), Json(body(None)))
            .await
            .unwrap();
        let id = db.lock().rss_rule_list().unwrap()[0].id.clone();
        for episode in 1..=3 {
            db.lock()
                .rule_episode_record(
                    &id,
                    &RssRuleEpisode {
                        show: "show".into(),
                        season: 1,
                        episode,
                        title: format!("Show S01E0{episode}"),
                        matched_at: jiff::Timestamp::now(),
                        torrent_id: Some(episode as usize),
                    },
                )
                .unwrap();
        }

        let (status, listed) = json(
            h_rss_rule_episodes(
                State(state.clone()),
                Path(id.clone()),
                Query(RuleEpisodesQuery { limit: None }),
            )
            .await
            .unwrap()
            .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0]["episode"], 3);
        assert_eq!(listed[0]["show"], "show");
        assert_eq!(listed[0]["season"], 1);
        assert_eq!(listed[0]["title"], "Show S01E03");
        assert_eq!(listed[0]["torrent_id"], 3);
        assert!(listed[0]["matched_at"].is_string());

        let (_, capped) = json(
            h_rss_rule_episodes(
                State(state),
                Path(id),
                Query(RuleEpisodesQuery { limit: Some(1) }),
            )
            .await
            .unwrap()
            .into_response(),
        )
        .await;
        assert_eq!(capped.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rule_episodes_for_an_unknown_rule_is_not_found() {
        let (state, _db, _dir) = rss_state().await;
        let response = h_rss_rule_episodes(
            State(state),
            Path("missing".into()),
            Query(RuleEpisodesQuery::default()),
        )
        .await
        .map(IntoResponse::into_response)
        .unwrap_or_else(IntoResponse::into_response);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    fn series_named(name: &str) -> RssSeriesBody {
        RssSeriesBody {
            name: name.into(),
            quality: None,
            release_group: None,
            feed_names: vec![],
            category: None,
            destination_path: None,
            enabled: None,
        }
    }

    async fn add_series(state: &ApiState, name: &str) -> String {
        let response = h_rss_series_add(State(state.clone()), Json(series_named(name)))
            .await
            .unwrap()
            .into_response();
        json(response).await.1["id"].as_str().unwrap().to_owned()
    }

    fn store_item(db: &parking_lot::Mutex<RssDatabase>, id: &str, title: &str, url: &str) {
        db.lock()
            .rss_item_upsert(&RssItem {
                id: id.into(),
                feed_name: "feed".into(),
                title: title.into(),
                url: Some(url.into()),
                published_at: None,
                first_seen_at: jiff::Timestamp::now(),
                downloaded: false,
                downloaded_at: None,
                category: None,
                size_bytes: 0,
            })
            .unwrap();
    }

    async fn download_status(state: &ApiState, id: &str) -> StatusCode {
        h_rss_item_download(State(state.clone()), Path(id.into()))
            .await
            .into_response()
            .status()
    }

    #[tokio::test]
    async fn one_episode_is_added_once_across_catch_up_and_manual_downloads() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        let id = add_series(&state, "Example Show").await;
        store_item(&db, "a", "Example Show S01E01 720p", &server.url);
        store_item(&db, "b", "Example Show S01E01 1080p", &server.url);

        let first = tokio::spawn({
            let (state, id) = (state.clone(), id.clone());
            async move { catch_up(state, &id, CATCH_UP_TIME).await.unwrap() }
        });
        server.wait_for_hits(1).await;

        // Everything else leaves the episode alone while that is in flight.
        let second = catch_up(state.clone(), &id, CATCH_UP_TIME).await.unwrap();
        assert_eq!((second.downloaded, second.skipped), (0, 2));
        assert_eq!(download_status(&state, "a").await, StatusCode::CONFLICT);
        assert_eq!(download_status(&state, "b").await, StatusCode::CONFLICT);
        assert_eq!(server.hits(), 1);

        server.release();
        let first = first.await.unwrap();
        assert_eq!((first.downloaded, first.skipped), (1, 1));
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        let third = catch_up(state.clone(), &id, CATCH_UP_TIME).await.unwrap();
        assert_eq!((third.downloaded, third.skipped), (0, 2));
        assert_eq!(server.hits(), 1);
    }

    async fn wait_until_downloaded(db: &parking_lot::Mutex<RssDatabase>, id: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !db.lock().rss_item_get(id).unwrap().unwrap().downloaded {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the add should finish and be recorded");
    }

    #[tokio::test]
    async fn an_add_goes_on_after_catch_up_stops_waiting() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        let id = add_series(&state, "Example Show").await;
        store_item(&db, "a", "Example Show S01E01 720p", &server.url);
        store_item(&db, "b", "Example Show S01E01 1080p", &server.url);

        let time = CatchUpTime {
            item: Duration::from_millis(200),
            ..CATCH_UP_TIME
        };
        let result = catch_up(state.clone(), &id, time).await.unwrap();
        assert_eq!((result.downloaded, result.skipped), (0, 1));
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].contains("in the background"));
        // Still claimed.
        assert_eq!(download_status(&state, "a").await, StatusCode::CONFLICT);
        assert_eq!(download_status(&state, "b").await, StatusCode::CONFLICT);

        server.release();
        let started = if result.errors[0].contains("720p") {
            "a"
        } else {
            "b"
        };
        wait_until_downloaded(&db, started).await;
        assert_eq!(server.hits(), 1);
        assert_eq!(db.lock().series_episodes_list(&id, 10).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_manual_add_goes_on_after_the_client_disconnects() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        store_item(&db, "a", "Example Show S01E01", &server.url);

        let request = tokio::spawn({
            let state = state.clone();
            async move { download_status(&state, "a").await }
        });
        server.wait_for_hits(1).await;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());

        server.release();
        wait_until_downloaded(&db, "a").await;
        assert_eq!(server.hits(), 1);
    }

    #[tokio::test]
    async fn a_failed_download_can_be_tried_again() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        server.release();
        server.set_failing(true);
        let id = add_series(&state, "Example Show").await;
        store_item(&db, "a", "Example Show S01E01 720p", &server.url);

        let failed = catch_up(state.clone(), &id, CATCH_UP_TIME).await.unwrap();
        assert_eq!((failed.downloaded, failed.errors.len()), (0, 1));
        assert!(!download_status(&state, "a").await.is_success());

        server.set_failing(false);
        let retried = catch_up(state.clone(), &id, CATCH_UP_TIME).await.unwrap();
        assert_eq!((retried.downloaded, retried.errors.len()), (1, 0));
    }

    #[tokio::test]
    async fn catch_up_does_not_count_a_torrent_already_in_the_session() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        server.release();
        let id = add_series(&state, "Example Show").await;
        store_item(&db, "a", "Unrelated name", &server.url);
        assert_eq!(download_status(&state, "a").await, StatusCode::OK);

        store_item(&db, "b", "Example Show S01E01", &server.url);
        let result = catch_up(state.clone(), &id, CATCH_UP_TIME).await.unwrap();
        assert_eq!((result.downloaded, result.skipped), (0, 1));
        assert!(db.lock().rss_item_get("b").unwrap().unwrap().downloaded);
    }

    #[tokio::test]
    async fn catch_up_stops_starting_downloads_when_its_time_is_up() {
        let (state, db, dir) = rss_state().await;
        let server = TorrentServer::start(dir.path()).await;
        let id = add_series(&state, "Example Show").await;
        store_item(&db, "a", "Example Show S01E01", &server.url);
        store_item(&db, "b", "Example Show S01E02", &server.url);

        let result = catch_up(
            state,
            &id,
            CatchUpTime {
                budget: Duration::ZERO,
                ..CATCH_UP_TIME
            },
        )
        .await
        .unwrap();

        assert_eq!(result.downloaded, 0);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].contains("2 episode(s) left"));
        assert_eq!(server.hits(), 0);
    }

    #[tokio::test]
    async fn a_series_name_without_letters_or_digits_is_refused() {
        let (state, _db, _dir) = rss_state().await;
        for name in ["", "  ", "!!!", "'"] {
            let status = h_rss_series_add(State(state.clone()), Json(series_named(name)))
                .await
                .into_response()
                .status();
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
        }
        add_series(&state, "\u{846c}\u{9001}").await;
    }

    #[tokio::test]
    async fn a_refused_rename_leaves_the_feed_and_its_items() {
        let (state, db, _dir) = rss_state().await;
        let feed = |name: &str, url: &str| RssFeedConfig {
            name: name.into(),
            url: url.into(),
            poll_interval_secs: 900,
            category: None,
            filter_regex: None,
            enabled: true,
            auto_download: false,
        };
        for name in ["feed", "taken"] {
            db.lock()
                .feed_upsert(&feed(name, "https://example.com/a.xml"))
                .unwrap();
        }
        store_item(&db, "a", "Item", "https://example.com/a.torrent");

        for (renamed, expected) in [
            (feed("new", "file:///etc/passwd"), StatusCode::BAD_REQUEST),
            (
                feed("taken", "https://example.com/b.xml"),
                StatusCode::CONFLICT,
            ),
        ] {
            let status =
                h_rss_feed_update(State(state.clone()), Path("feed".into()), Json(renamed))
                    .await
                    .into_response()
                    .status();
            assert_eq!(status, expected);
            assert_eq!(db.lock().feed_list().unwrap().len(), 2);
            assert_eq!(db.lock().rss_items_list(Some("feed"), 10).unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn series_destination_path_round_trips_through_handlers() {
        let (state, db, _dir) = rss_state().await;
        h_rss_series_add(
            State(state.clone()),
            Json(RssSeriesBody {
                name: "Severance".into(),
                quality: Some("1080p".into()),
                release_group: Some("FLUX".into()),
                feed_names: vec!["tv".into()],
                category: Some("tv".into()),
                destination_path: Some("  /path/to/tv/show/season {season}/  ".into()),
                enabled: Some(true),
            }),
        )
        .await
        .unwrap();
        let id = db.lock().rss_series_list().unwrap()[0].id.clone();

        let (status, listed) = json(
            h_rss_series_list(State(state.clone()))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            listed[0]["destination_path"],
            "/path/to/tv/show/season {season}/"
        );

        h_rss_series_update(
            State(state.clone()),
            Path(id),
            Json(RssSeriesBody {
                name: "Severance".into(),
                quality: Some("1080p".into()),
                release_group: Some("FLUX".into()),
                feed_names: vec!["tv".into()],
                category: Some("tv".into()),
                destination_path: Some("   ".into()),
                enabled: Some(true),
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            db.lock().rss_series_list().unwrap()[0].destination_path,
            None
        );
    }

    #[tokio::test]
    async fn disabling_a_feed_hides_its_items_from_items_list() {
        let (state, db, _dir) = rss_state().await;
        let feed = |enabled: bool| RssFeedConfig {
            name: "feed".into(),
            url: "https://example.com/a.xml".into(),
            poll_interval_secs: 900,
            category: None,
            filter_regex: None,
            enabled,
            auto_download: false,
        };
        db.lock().feed_upsert(&feed(true)).unwrap();
        store_item(&db, "a", "Item", "https://example.com/a.torrent");

        let (status, items) = json(
            h_rss_items_list(State(state.clone()), Query(RssItemsQuery::default()))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(items.as_array().unwrap().len(), 1);

        h_rss_feed_update(State(state.clone()), Path("feed".into()), Json(feed(false)))
            .await
            .unwrap();

        let (status, items) = json(
            h_rss_items_list(State(state.clone()), Query(RssItemsQuery::default()))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(items.as_array().unwrap().is_empty());

        let (status, items) = json(
            h_rss_items_list(
                State(state.clone()),
                Query(RssItemsQuery {
                    feed: Some("feed".into()),
                    limit: None,
                }),
            )
            .await
            .unwrap()
            .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(items.as_array().unwrap().is_empty());

        // Still persisted so re-enabling does not lose history.
        assert_eq!(db.lock().rss_items_list(Some("feed"), 10).unwrap().len(), 1);

        h_rss_feed_update(State(state.clone()), Path("feed".into()), Json(feed(true)))
            .await
            .unwrap();

        let (status, items) = json(
            h_rss_items_list(State(state.clone()), Query(RssItemsQuery::default()))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(items.as_array().unwrap().len(), 1);
    }
}
