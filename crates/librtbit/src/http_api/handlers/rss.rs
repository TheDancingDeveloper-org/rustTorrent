use axum::{
    Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use super::ApiState;
use crate::{
    ApiError,
    api::Result,
    rss::{
        config::RssFeedConfig,
        db::{HISTORY_LIMIT_DEFAULT, HISTORY_LIMIT_MAX, HISTORY_LIMIT_MIN},
        fetch::{self, FeedUrlError},
        models::{RssRule, RssRuleEpisode, RssSeries, RssSeriesCatchUpResult, RssSeriesMatch},
        notify::{
            self, EpisodeNotification, NotificationKind, NotificationTarget, NotificationTargetView,
        },
        rules::{self, PatternError},
    },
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
    let db = db.lock();
    // If the name changed, delete the old one and update series references.
    if feed.name != name {
        db.feed_delete(&name).map_err(ApiError::from)?;
        db.series_rename_feed(&name, &feed.name)
            .map_err(ApiError::from)?;
    }
    validate_feed(&feed)?;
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
    let items = db
        .lock()
        .rss_items_list(q.feed.as_deref(), limit)
        .map_err(ApiError::from)?;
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

    // Add the torrent via the session
    use crate::session::{AddTorrent, AddTorrentOptions};
    use std::borrow::Cow;

    let opts = AddTorrentOptions {
        overwrite: true,
        category: item.category.clone(),
        ..Default::default()
    };

    state
        .api
        .session()
        .add_torrent(AddTorrent::Url(Cow::Owned(url.to_string())), Some(opts))
        .await
        .map_err(|e| ApiError::from(anyhow::anyhow!("Failed to add torrent: {:#}", e)))?;

    // Mark as downloaded and record the episode so monitor/catch-up do not re-fetch it.
    {
        let db = rss.lock();
        if let Err(e) = db.rss_item_mark_downloaded(&id, item.category.as_deref()) {
            tracing::warn!(item = %id, error = %e, "Failed to mark RSS item as downloaded");
        }
        if let Some(ep) = rules::parse_episode(&item.title) {
            let show_key = rules::series_key(&item.title);
            if !show_key.is_empty()
                && let Err(e) = db.episode_record(&show_key, ep)
            {
                tracing::warn!(series = %show_key, error = %e, "Failed to record RSS episode");
            }
        }
    }

    Ok(Json(serde_json::json!({"status": true})))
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

/// POST /rss/series/{id}/catch-up -- Download all pending untracked matching episodes.
pub async fn h_rss_series_catch_up(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let rss = rss_db(&state)?;
    let (series, matches) = {
        let db = rss.lock();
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
        (series, matches)
    };

    use crate::session::{AddTorrent, AddTorrentOptions, AddTorrentResponse};
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    let mut queued_episodes: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut downloaded = 0usize;
    let mut skipped = 0usize;
    let mut errors = Vec::new();

    for entry in matches {
        let ep_key = (entry.season, entry.episode);
        if entry.item.downloaded || entry.already_tracked || queued_episodes.contains(&ep_key) {
            skipped += 1;
            continue;
        }
        let Some(url) = entry
            .item
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        else {
            skipped += 1;
            continue;
        };
        if let Err(err) = crate::safe_fetch::check_remote_add_url(url) {
            errors.push(format!("{}: {err}", entry.item.title));
            continue;
        }
        let category = series
            .category
            .clone()
            .or_else(|| entry.item.category.clone());
        let opts = AddTorrentOptions {
            overwrite: true,
            category: category.clone(),
            ..Default::default()
        };
        let show_key = rules::series_key(&entry.item.title);
        let episode = rules::Episode {
            season: entry.season,
            episode: entry.episode,
        };
        // Re-check right before adding in case the RSS monitor recorded it concurrently.
        if !show_key.is_empty() {
            let already_done = rss
                .lock()
                .episodes_load()
                .map(|t| t.contains(&show_key, episode))
                .unwrap_or(false);
            if already_done {
                skipped += 1;
                continue;
            }
        }
        match state
            .api
            .session()
            .add_torrent(AddTorrent::Url(Cow::Owned(url.to_string())), Some(opts))
            .await
        {
            Ok(response) => {
                let (torrent_id, newly_added) = match response {
                    AddTorrentResponse::Added(tid, _) => (Some(tid), true),
                    AddTorrentResponse::AlreadyManaged(tid, _) => (Some(tid), false),
                    AddTorrentResponse::ListOnly(_) => (None, false),
                };
                let db = rss.lock();
                if let Err(e) = db.rss_item_mark_downloaded(&entry.item.id, category.as_deref()) {
                    tracing::warn!(item = %entry.item.id, error = %e, "Failed to mark RSS item as downloaded");
                }
                if !show_key.is_empty()
                    && let Err(e) = db.episode_record(&show_key, episode)
                {
                    tracing::warn!(series = %show_key, error = %e, "Failed to record RSS episode");
                }
                if let Err(e) = db.series_episode_record(
                    &series.id,
                    &RssRuleEpisode {
                        show: show_key,
                        season: entry.season,
                        episode: entry.episode,
                        title: entry.item.title.clone(),
                        matched_at: jiff::Timestamp::now(),
                        torrent_id,
                    },
                ) {
                    tracing::warn!(series_id = %series.id, error = %e, "Failed to record series episode history");
                }
                let targets = if newly_added {
                    db.notification_list().unwrap_or_default()
                } else {
                    Vec::new()
                };
                drop(db);
                if newly_added && !targets.is_empty() {
                    let release_group = series
                        .release_group
                        .clone()
                        .or_else(|| rules::extract_release_group(&entry.item.title));
                    let payload =
                        EpisodeNotification::for_episode(notify::EpisodeNotificationEvent {
                            show: series.name.clone(),
                            season: Some(entry.season),
                            episode: Some(entry.episode),
                            title: entry.item.title.clone(),
                            feed: entry.item.feed_name.clone(),
                            quality: series.quality.clone(),
                            release_group,
                            category: category.clone(),
                            torrent_id,
                        });
                    notify::dispatch_notifications(targets, payload);
                }
                queued_episodes.insert(ep_key);
                downloaded += 1;
            }
            Err(e) => {
                errors.push(format!("{}: {e:#}", entry.item.title));
            }
        }
    }

    Ok(Json(RssSeriesCatchUpResult {
        downloaded,
        skipped,
        errors,
    }))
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
}

fn bad_request(err: anyhow::Error) -> ApiError {
    ApiError::from((axum::http::StatusCode::BAD_REQUEST, err))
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
}

/// GET /rss/settings -- Get RSS settings.
pub async fn h_rss_settings_get(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let saved = match &state.opts.rss_db {
        Some(db) => db.lock().history_limit().map_err(ApiError::from)?,
        None => None,
    };
    Ok(Json(RssSettings {
        rss_history_limit: saved
            .or(state.opts.rss_history_limit)
            .unwrap_or(HISTORY_LIMIT_DEFAULT),
    }))
}

/// POST /rss/settings -- Save RSS settings. They apply from the next poll.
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
    rss_db(&state)?
        .lock()
        .set_history_limit(limit)
        .map_err(ApiError::from)?;
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use axum::{
        Json,
        extract::{Path, Query, State},
        response::IntoResponse,
    };
    use http::StatusCode;

    use super::*;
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
}
