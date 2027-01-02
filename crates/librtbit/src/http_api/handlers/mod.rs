pub(crate) mod autobrr;
pub(crate) mod configure;
pub(crate) mod dht;
#[cfg(test)]
mod file_included_tests;
pub(crate) mod healthz;
pub(crate) mod indexarr;
pub(crate) mod logging;
pub(crate) mod other;
pub(crate) mod playlist;
pub(crate) mod qbit;
#[cfg(test)]
mod qbit_parity;
#[cfg(test)]
mod qbit_replay;
mod qbit_sync;
#[cfg(test)]
pub(crate) mod remote_add_guard_tests;
pub(crate) mod rss;
pub(crate) mod speed;
pub(crate) mod streaming;
#[cfg(all(test, feature = "tracing-subscriber-utils"))]
mod torrent_logs_tests;
pub(crate) mod torrents;

use std::sync::Arc;

#[cfg(feature = "webui")]
use axum::response::Redirect;

use axum::{
    Router,
    response::IntoResponse,
    routing::{delete, get, post, put},
};
use http::request::Parts;

use super::HttpApi;
type ApiState = Arc<HttpApi>;

// `allow`, not `expect`: `parts` is only read under the `webui` feature.
#[allow(unused_variables)]
async fn h_api_root(parts: Parts) -> impl IntoResponse {
    // If browser, and webui enabled, redirect to web
    #[cfg(feature = "webui")]
    {
        if parts
            .headers
            .get("Accept")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.contains("text/html"))
        {
            return Redirect::temporary("./web/").into_response();
        }
    }

    (
        [("Content-Type", "application/json")],
        axum::Json(api_listing()),
    )
        .into_response()
}

/// The JSON body of `GET /`. The `GET /web/` entry is listed only when the
/// web UI is compiled in, because without it the router has no such route.
fn api_listing() -> serde_json::Value {
    // `allow`, not `expect`: `mut` is only needed when the `webui` feature adds the `GET /web/` entry.
    #[allow(unused_mut)]
    let mut json = serde_json::json!({
        "apis": {
            "GET /": "list all available APIs",
            "GET /dht/stats": "DHT stats",
            "GET /dht/table": "DHT routing table",
            "GET /torrents": "List torrents",
            "GET /torrents/playlist": "Generate M3U8 playlist for all files in all torrents",
            "GET /stats": "Global session stats",
            "GET /metrics": "Prometheus metrics",
            "GET /stream_logs": "Continuously stream logs",
            "GET /torrents/playlist": "Playlist for supported players",
            "GET /torrents/{id_or_infohash}": "Torrent details",
            "GET /torrents/{id_or_infohash}/metadata": "Download the corresponding torrent file",
            "GET /torrents/{id_or_infohash}/haves": "The bitfield of have pieces",
            "GET /torrents/{id_or_infohash}/playlist": "Generate M3U8 playlist for this torrent",
            "GET /torrents/{id_or_infohash}/stats/v1": "Torrent stats",
            "GET /torrents/{id_or_infohash}/trackers": "Per-tracker announce status",
            "GET /torrents/{id_or_infohash}/logs": "Recent log lines of this torrent (?last_known_id=N for newer ones)",
            "GET /torrents/{id_or_infohash}/web_seeds": "Web seed URLs",
            "GET /torrents/{id_or_infohash}/peer_stats": "Per peer stats",
            "GET /torrents/{id_or_infohash}/peer_stats/prometheus": "Per peer stats in prometheus format",
            "GET /torrents/{id_or_infohash}/stream/{file_idx}": "Stream a file. Accepts Range header to seek.",
            "GET /torrents/{id_or_infohash}/playlist": "Playlist for supported players",
            "POST /torrents": "Add a torrent here. magnet: or http:// or a local file.",
            "POST /torrents/create": "Create a torrent and start seeding. Body should be a local folder",
            "POST /torrents/resolve_magnet": "Resolve a magnet to torrent file bytes",
            "GET /torrents/seed_limits": "Global seed ratio and time limits",
            "POST /torrents/seed_limits": "Set global seed limits: {\"ratio_limit\": n, \"time_limit_secs\": n}, null = off",
            "GET /torrents/{id_or_infohash}/seed_limits": "Per-torrent seed ratio and time limits",
            "POST /torrents/{id_or_infohash}/seed_limits": "Set per-torrent seed limits",
            "GET /torrents/{id_or_infohash}/limits": "Per-torrent speed limits",
            "POST /torrents/{id_or_infohash}/limits": "Set per-torrent speed limits: {\"download_bps\": n, \"upload_bps\": n}, omitted = unlimited",
            "POST /torrents/{id_or_infohash}/pause": "Pause torrent",
            "POST /torrents/{id_or_infohash}/start": "Resume torrent",
            "POST /torrents/{id_or_infohash}/recheck": "Force a full integrity check",
            "POST /torrents/{id_or_infohash}/trackers": "Attach tracker announce URLs",
            "POST /torrents/{id_or_infohash}/forget": "Forget about the torrent, keep the files",
            "POST /torrents/{id_or_infohash}/delete": "Forget about the torrent, remove the files",
            "POST /torrents/{id_or_infohash}/add_peers": "Add peers (newline-delimited)",
            "POST /torrents/{id_or_infohash}/update_only_files": "Change the selection of files to download. You need to POST json of the following form {\"only_files\": [0, 1, 2]}",
            "POST /torrents/{id_or_infohash}/files/{index}/included": "Include or exclude one file. POST json of the form {\"included\": true}; 400 if the index is out of range",
            "POST /rust_log": "Set RUST_LOG to this post launch (for debugging)",
        },
        "server": "rtbit",
        "version": env!("CARGO_PKG_VERSION"),
    });

    // Added outside the macro: one more entry inside it exceeds the recursion limit.
    for (route, what) in [
        ("sequential", "Sequential download"),
        ("first_last_piece", "First/last piece priority"),
        ("force_start", "Force start outside the queue"),
        ("super_seeding", "Super seeding"),
    ] {
        json["apis"][format!("POST /torrents/{{id_or_infohash}}/{route}")] =
            serde_json::Value::from(format!("{what}: {{\"enabled\": bool}}"));
    }

    for (route, what) in [
        (
            "GET /rust_log",
            "The log filter in effect: {\"filter\": \"info\"}",
        ),
        (
            "GET /logs/scrubbed",
            "Scrubbed plain-text log file (or recent in-memory log buffer)",
        ),
        ("GET /rss/settings", "RSS settings"),
        (
            "POST /rss/settings",
            "Set RSS settings: {\"rss_history_limit\": n}",
        ),
        (
            "GET /indexarr/config",
            "Indexarr connection settings; the API key is never returned",
        ),
        (
            "POST /indexarr/config",
            "Change them live: {\"enabled\": bool, \"url\": s, \"api_key\": s}, omitted = keep, \"\" = clear",
        ),
    ] {
        json["apis"][route] = serde_json::Value::from(what);
    }

    #[cfg(feature = "webui")]
    {
        json["apis"]["GET /web/"] = serde_json::Value::from("Web UI");
    }

    json
}

pub fn make_api_router(state: ApiState) -> Router {
    let mut api_router = Router::new()
        .route("/", get(h_api_root))
        .route("/healthz", get(healthz::h_healthz))
        .route(
            "/rust_log",
            get(logging::h_get_rust_log).post(logging::h_set_rust_log),
        )
        .route("/logs/scrubbed", get(logging::h_get_scrubbed_log))
        .route("/dht/stats", get(dht::h_dht_stats))
        .route("/dht/table", get(dht::h_dht_table))
        .route("/stats", get(torrents::h_session_stats))
        .route("/torrents", get(torrents::h_torrents_list))
        .route("/torrents/{id}", get(torrents::h_torrent_details))
        .route("/torrents/{id}/haves", get(torrents::h_torrent_haves))
        .route("/torrents/{id}/metadata", get(torrents::h_metadata))
        .route("/torrents/{id}/stats", get(torrents::h_torrent_stats_v0))
        .route("/torrents/{id}/stats/v1", get(torrents::h_torrent_stats_v1))
        .route("/torrents/{id}/trackers", get(torrents::h_torrent_trackers))
        .route("/torrents/{id}/logs", get(torrents::h_torrent_logs))
        .route(
            "/torrents/{id}/web_seeds",
            get(torrents::h_torrent_web_seeds),
        )
        .route("/torrents/{id}/peer_stats", get(torrents::h_peer_stats))
        .route("/peers/banned", get(torrents::h_banned_peers))
        .route(
            "/torrents/{id}/peer_stats/prometheus",
            get(torrents::h_peer_stats_prometheus),
        )
        .route("/torrents/{id}/playlist", get(playlist::h_torrent_playlist))
        .route("/torrents/playlist", get(playlist::h_global_playlist))
        .route("/torrents/resolve_magnet", post(other::h_resolve_magnet))
        .route(
            "/torrents/{id}/stream/{file_id}",
            get(streaming::h_torrent_stream_file),
        )
        .route(
            "/torrents/{id}/stream/{file_id}/{*filename}",
            get(streaming::h_torrent_stream_file),
        )
        .route("/torrents/seed_limits", get(torrents::h_get_seed_limits))
        .route("/torrents/limits", get(configure::h_get_session_ratelimits))
        .route(
            "/torrents/{id}/seed_limits",
            get(torrents::h_get_torrent_seed_limits),
        )
        .route(
            "/torrents/{id}/limits",
            get(torrents::h_get_torrent_rate_limits),
        )
        .route("/speed/alt", get(speed::h_get_alt_speed))
        .route("/speed/schedule", get(speed::h_get_speed_schedule))
        .route("/torrents/categories", get(torrents::h_list_categories))
        .route("/tags", get(torrents::h_list_tags))
        .route("/session/folders", get(configure::h_get_folders))
        .route("/session/downloads", get(configure::h_get_downloads))
        .route("/session/queue", get(configure::h_get_queue))
        .route(
            "/session/watch_folders",
            get(configure::h_list_watch_folders),
        )
        .route("/session/advanced", get(configure::h_get_advanced))
        .route("/session/proxy", get(configure::h_get_proxy))
        .route("/session/ip-filter", get(configure::h_get_ip_filter))
        .route("/session/network", get(configure::h_get_network))
        .route(
            "/session/network/interfaces",
            get(configure::h_get_network_interfaces),
        )
        .route("/session/on_complete", get(configure::h_get_on_complete))
        .route("/fs/browse", get(configure::h_browse_directory));

    #[cfg(feature = "tracing-subscriber-utils")]
    {
        api_router = api_router.route("/stream_logs", get(logging::h_stream_logs));
    }

    if !state.opts.read_only {
        api_router = api_router
            .route("/torrents", post(torrents::h_torrents_post))
            .route(
                "/torrents/bulk/category",
                post(torrents::h_bulk_set_torrent_category),
            )
            .route(
                "/torrents/bulk/tags/add",
                post(torrents::h_bulk_add_torrent_tags),
            )
            .route(
                "/torrents/bulk/tags/remove",
                post(torrents::h_bulk_remove_torrent_tags),
            )
            .route(
                "/torrents/bulk/tags/set",
                post(torrents::h_bulk_set_torrent_tags),
            )
            .route("/tags/create", post(torrents::h_create_tags))
            .route("/tags/delete", post(torrents::h_delete_tags))
            .route("/tags/rename", post(torrents::h_rename_tag))
            .route("/torrents/seed_limits", post(torrents::h_set_seed_limits))
            .route(
                "/torrents/limits",
                post(configure::h_update_session_ratelimits),
            )
            .route(
                "/torrents/{id}/pause",
                post(torrents::h_torrent_action_pause),
            )
            .route(
                "/torrents/{id}/start",
                post(torrents::h_torrent_action_start),
            )
            .route(
                "/torrents/{id}/recheck",
                post(torrents::h_torrent_action_recheck),
            )
            .route(
                "/torrents/{id}/trackers",
                post(torrents::h_torrent_action_add_trackers),
            )
            .route(
                "/torrents/{id}/trackers/remove",
                post(torrents::h_torrent_action_remove_trackers),
            )
            .route(
                "/torrents/{id}/trackers/edit",
                post(torrents::h_torrent_action_edit_tracker),
            )
            .route(
                "/torrents/{id}/reannounce",
                post(torrents::h_torrent_action_reannounce),
            )
            .route(
                "/torrents/{id}/forget",
                post(torrents::h_torrent_action_forget),
            )
            .route(
                "/torrents/{id}/delete",
                post(torrents::h_torrent_action_delete),
            )
            .route(
                "/torrents/{id}/update_only_files",
                post(torrents::h_torrent_action_update_only_files),
            )
            .route(
                "/torrents/{id}/files/{index}/included",
                post(torrents::h_torrent_file_set_included),
            )
            .route(
                "/torrents/{id}/files/{index}/priority",
                post(torrents::h_torrent_file_set_priority),
            )
            .route("/torrents/{id}/add_peers", post(torrents::h_add_peers))
            .route("/peers/ban", post(torrents::h_ban_peers))
            .route("/torrents/{id}/web_seeds", post(torrents::h_add_web_seeds))
            .route(
                "/torrents/{id}/web_seeds/remove",
                post(torrents::h_remove_web_seeds),
            )
            .route(
                "/torrents/{id}/web_seeds/edit",
                post(torrents::h_edit_web_seed),
            )
            .route("/peers/unban", post(torrents::h_unban_peers))
            .route("/torrents/create", post(torrents::h_create_torrent))
            .route(
                "/torrents/categories",
                post(torrents::h_create_or_edit_category),
            )
            .route(
                "/torrents/categories/{name}",
                delete(torrents::h_delete_category),
            )
            .route(
                "/torrents/{id}/set_category",
                post(torrents::h_set_torrent_category),
            )
            .route(
                "/torrents/{id}/set_location",
                post(torrents::h_set_torrent_location),
            )
            .route(
                "/torrents/{id}/set_save_path",
                post(torrents::h_set_torrent_save_path),
            )
            .route(
                "/torrents/{id}/set_download_path",
                post(torrents::h_set_torrent_download_path),
            )
            .route(
                "/torrents/{id}/set_auto_management",
                post(torrents::h_set_torrent_auto_management),
            )
            .route("/torrents/{id}/rename", post(torrents::h_rename_torrent))
            .route(
                "/torrents/{id}/seed_limits",
                post(torrents::h_set_torrent_seed_limits),
            )
            .route(
                "/torrents/{id}/limits",
                post(torrents::h_set_torrent_rate_limits),
            )
            .route(
                "/torrents/{id}/sequential",
                post(torrents::h_torrent_set_sequential),
            )
            .route(
                "/torrents/{id}/first_last_piece",
                post(torrents::h_torrent_set_first_last_piece),
            )
            .route(
                "/torrents/{id}/force_start",
                post(torrents::h_torrent_set_force_start),
            )
            .route(
                "/torrents/{id}/super_seeding",
                post(torrents::h_torrent_set_super_seeding),
            )
            .route(
                "/torrents/{id}/queue/top",
                post(torrents::h_torrent_queue_top),
            )
            .route(
                "/torrents/{id}/queue/up",
                post(torrents::h_torrent_queue_up),
            )
            .route(
                "/torrents/{id}/queue/down",
                post(torrents::h_torrent_queue_down),
            )
            .route(
                "/torrents/{id}/queue/bottom",
                post(torrents::h_torrent_queue_bottom),
            )
            .route("/session/folders", post(configure::h_set_folders))
            .route("/session/downloads", post(configure::h_set_downloads))
            .route("/session/queue", post(configure::h_set_queue))
            .route(
                "/session/watch_folders",
                post(configure::h_create_watch_folder),
            )
            .route(
                "/session/watch_folders/{id}",
                put(configure::h_update_watch_folder).delete(configure::h_delete_watch_folder),
            )
            .route("/session/advanced", post(configure::h_set_advanced))
            .route("/session/proxy", post(configure::h_set_proxy))
            .route("/session/ip-filter", post(configure::h_set_ip_filter))
            .route("/session/network", post(configure::h_set_network))
            .route("/session/on_complete", post(configure::h_set_on_complete))
            .route("/speed/alt", post(speed::h_toggle_alt_speed))
            .route("/speed/alt/config", post(speed::h_set_alt_speed_config))
            .route("/speed/schedule", post(speed::h_set_speed_schedule))
            .route("/rss/feeds", post(rss::h_rss_feed_add))
            .route("/rss/feeds/{name}", put(rss::h_rss_feed_update))
            .route("/rss/feeds/{name}", delete(rss::h_rss_feed_delete))
            .route("/rss/items/{id}/download", post(rss::h_rss_item_download))
            .route("/rss/rules", post(rss::h_rss_rule_add))
            .route("/rss/settings", post(rss::h_rss_settings_set))
            .route("/indexarr/config", post(indexarr::h_indexarr_config_set))
            .route("/rss/rules/{id}", put(rss::h_rss_rule_update))
            .route("/rss/rules/{id}", delete(rss::h_rss_rule_delete))
            .route("/rss/series", post(rss::h_rss_series_add))
            .route("/rss/series/{id}", put(rss::h_rss_series_update))
            .route("/rss/series/{id}", delete(rss::h_rss_series_delete))
            .route(
                "/rss/series/{id}/catch-up",
                post(rss::h_rss_series_catch_up),
            )
            .route("/rss/notifications", post(rss::h_rss_notification_add))
            .route(
                "/rss/notifications/{id}",
                put(rss::h_rss_notification_update).delete(rss::h_rss_notification_delete),
            )
            .route(
                "/rss/notifications/{id}/test",
                post(rss::h_rss_notification_test),
            )
            .route(
                "/autobrr/networks/{id}",
                put(autobrr::h_network_put).delete(autobrr::h_network_delete),
            )
            .route(
                "/autobrr/indexers/{id}",
                put(autobrr::h_indexer_put).delete(autobrr::h_indexer_delete),
            )
            .route(
                "/autobrr/filters/{id}",
                put(autobrr::h_filter_put).delete(autobrr::h_filter_delete),
            )
            .route("/autobrr/filters/test", post(autobrr::h_filter_test))
            .route("/autobrr/announce", post(autobrr::h_announce))
            .route("/autobrr/releases", delete(autobrr::h_releases_clear));
    }

    // Indexarr integration proxy endpoints
    api_router = api_router
        .route("/indexarr/status", get(indexarr::h_indexarr_status))
        .route("/indexarr/config", get(indexarr::h_indexarr_config_get))
        .route("/indexarr/search", get(indexarr::h_indexarr_search))
        .route("/indexarr/recent", get(indexarr::h_indexarr_recent))
        .route("/indexarr/trending", get(indexarr::h_indexarr_trending))
        .route(
            "/indexarr/torrent/{info_hash}",
            get(indexarr::h_indexarr_torrent_detail),
        )
        .route(
            "/indexarr/identity/status",
            get(indexarr::h_indexarr_identity_status),
        )
        .route(
            "/indexarr/identity/acknowledge",
            post(indexarr::h_indexarr_identity_acknowledge),
        )
        .route(
            "/indexarr/sync/preferences",
            get(indexarr::h_indexarr_sync_preferences_get),
        )
        .route(
            "/indexarr/sync/preferences",
            post(indexarr::h_indexarr_sync_preferences_set),
        );

    // RSS reads stay available in read-only mode. Writes are registered above,
    // inside the read-only gate.
    api_router = api_router
        .route("/rss/feeds", get(rss::h_rss_feeds_list))
        .route("/rss/items", get(rss::h_rss_items_list))
        .route("/rss/rules", get(rss::h_rss_rules_list))
        .route("/rss/rules/{id}/episodes", get(rss::h_rss_rule_episodes))
        .route("/rss/series", get(rss::h_rss_series_list))
        .route("/rss/series/{id}/episodes", get(rss::h_rss_series_episodes))
        .route("/rss/series/{id}/matches", get(rss::h_rss_series_matches))
        .route("/rss/notifications", get(rss::h_rss_notifications_list))
        .route("/rss/settings", get(rss::h_rss_settings_get));

    // autobrr reads; writes are registered above, inside the read-only gate.
    api_router = api_router
        .route("/autobrr/networks", get(autobrr::h_networks_list))
        .route("/autobrr/networks/status", get(autobrr::h_networks_status))
        .route("/autobrr/indexers", get(autobrr::h_indexers_list))
        .route("/autobrr/filters", get(autobrr::h_filters_list))
        .route("/autobrr/releases", get(autobrr::h_releases_list));

    // Auth endpoints — status is always available; login/refresh/logout need token store;
    // setup, change_credentials and read_only_user need credential store.
    api_router = api_router.route("/auth/status", get(super::auth::h_auth_status));

    if state.opts.token_store.is_some() {
        api_router = api_router
            .route("/auth/login", post(super::auth::h_auth_login))
            .route("/auth/refresh", post(super::auth::h_auth_refresh))
            .route("/auth/logout", post(super::auth::h_auth_logout));
    }

    if state.opts.credential_store.is_some() {
        api_router = api_router
            .route("/auth/setup", post(super::auth::h_auth_setup))
            .route(
                "/auth/change_credentials",
                post(super::auth::h_auth_change_credentials),
            )
            .route(
                "/auth/read_only_user",
                get(super::auth::h_read_only_user_get)
                    .post(super::auth::h_read_only_user_set)
                    .delete(super::auth::h_read_only_user_delete),
            );
    }

    if state.opts.api_keys.is_some() {
        api_router = api_router
            .route(
                "/auth/api_keys",
                get(super::auth::h_api_keys_list).post(super::auth::h_api_key_create),
            )
            .route("/auth/api_keys/{id}", delete(super::auth::h_api_key_delete));
    }

    api_router.with_state(state)
}

#[cfg(test)]
mod api_listing_tests {
    use super::api_listing;

    #[test]
    fn web_ui_is_listed_only_when_compiled_in() {
        let listing = api_listing();
        let advertised = listing["apis"].get("GET /web/").is_some();
        assert_eq!(advertised, cfg!(feature = "webui"));
    }
}
