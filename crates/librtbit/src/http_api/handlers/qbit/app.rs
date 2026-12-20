//! App controller (`app/*`): version, build info and preferences.

use super::*;

#[derive(Serialize)]
pub(super) struct NetworkInterfaceEntry {
    name: String,
    value: String,
}

pub(super) async fn h_app_network_interface_list() -> axum::Json<Vec<NetworkInterfaceEntry>> {
    axum::Json(
        NetworkInterface::show()
            .unwrap_or_default()
            .into_iter()
            .map(|interface| NetworkInterfaceEntry {
                name: interface.name.clone(),
                value: interface.name,
            })
            .collect(),
    )
}

#[derive(Deserialize, Default)]
pub(super) struct NetworkInterfaceQuery {
    #[serde(default)]
    iface: String,
}

pub(super) async fn h_app_network_interface_address_list(
    QbitParams(query): QbitParams<NetworkInterfaceQuery>,
) -> axum::response::Response {
    let interfaces = match NetworkInterface::show() {
        Ok(interfaces) => interfaces,
        Err(error) => return qbit_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    if query.iface.is_empty() {
        return axum::Json(Vec::<String>::new()).into_response();
    }
    let Some(interface) = interfaces
        .into_iter()
        .find(|interface| interface.name == query.iface)
    else {
        return qbit_error(StatusCode::NOT_FOUND, "network interface not found");
    };
    axum::Json(
        interface
            .addr
            .into_iter()
            .map(|address| address.ip().to_string())
            .collect::<Vec<_>>(),
    )
    .into_response()
}

pub(super) async fn h_app_shutdown(State(state): State<Arc<QbitState>>) -> &'static str {
    let session = state.api_state.api.session().clone();
    let shutdown_token = state.api_state.opts.shutdown_token.clone();
    tokio::spawn(async move {
        session.stop().await;
        if let Some(token) = shutdown_token {
            token.cancel();
        }
    });
    ""
}

// ---------------------------------------------------------------------------
// App info endpoints
// ---------------------------------------------------------------------------

/// Advertised application version. *arr apps gate features on this string, so
/// it stays on the 5.x line that matches the advertised WebAPI version below.
pub(super) const COMPAT_APP_VERSION: &str = "v5.0.0";

pub(super) async fn h_app_version() -> &'static str {
    COMPAT_APP_VERSION
}

pub(super) async fn h_app_webapi_version() -> &'static str {
    "2.11.3"
}

pub(super) async fn h_app_default_save_path(State(state): State<Arc<QbitState>>) -> String {
    state.api_state.api.api_output_folder()
}

/// Configured download roots: the session output folder plus every category
/// save path.
fn save_roots(api: &crate::Api) -> Vec<std::path::PathBuf> {
    let mut roots = vec![std::path::PathBuf::from(api.api_output_folder())];
    roots.extend(
        api.api_list_categories()
            .into_values()
            .filter_map(|category| category.save_path),
    );
    roots
}

/// Whether `path` is a root or lies beneath one. Compared by path component,
/// and a `..` component never qualifies, so it cannot climb out of a root.
fn path_under_roots(path: &std::path::Path, roots: &[std::path::PathBuf]) -> bool {
    !path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
        && roots.iter().any(|root| path.starts_with(root))
}

/// Free bytes on the volume holding the default save path; 0 when the
/// platform cannot report it.
pub(super) fn free_space_on_save_volume(api: &crate::Api) -> u64 {
    crate::session::scheduler::free_disk_space(std::path::Path::new(&api.api_output_folder()))
        .unwrap_or(0)
}

#[derive(Deserialize, Default)]
pub(super) struct FreeSpaceQuery {
    #[serde(default)]
    pub(super) path: String,
}

/// `app/getFreeSpaceAtPath?path=` — bytes free on the volume holding `path`,
/// as plain text. Only paths at or under a configured download root (the
/// default save path or a category save path) are answered; anything else is
/// 400, so the endpoint cannot probe the rest of the filesystem.
pub(super) async fn h_app_get_free_space_at_path(
    State(state): State<Arc<QbitState>>,
    QbitParams(query): QbitParams<FreeSpaceQuery>,
) -> axum::response::Response {
    let api = &state.api_state.api;
    let path = std::path::Path::new(&query.path);
    if query.path.is_empty() || !path_under_roots(path, &save_roots(api)) {
        return qbit_error(
            StatusCode::BAD_REQUEST,
            "path must be under a configured download folder",
        );
    }
    match crate::session::scheduler::free_disk_space(path) {
        Some(free) => (StatusCode::OK, free.to_string()).into_response(),
        None => qbit_error(
            StatusCode::BAD_REQUEST,
            "free space is not available for this path",
        ),
    }
}

const fn tls_flavour() -> &'static str {
    if cfg!(feature = "rust-tls") {
        "rustls"
    } else if cfg!(feature = "default-tls") {
        "OpenSSL (native-tls)"
    } else {
        "none"
    }
}

pub(super) async fn h_app_build_info() -> axum::Json<QbitBuildInfo> {
    axum::Json(QbitBuildInfo {
        qt: "N/A",
        libtorrent: "N/A",
        boost: concat!("rtbit ", env!("CARGO_PKG_VERSION")),
        openssl: tls_flavour(),
        bitness: usize::BITS,
    })
}

pub(super) async fn h_app_preferences(
    State(state): State<Arc<QbitState>>,
) -> axum::Json<QbitPreferences> {
    let save_path = state.api_state.api.api_output_folder();
    let session = state.api_state.api.session();
    let (download, upload) = session.normal_rate_limits();
    let alt = session.alt_speed_status().config;
    let seed = session.seed_limits();
    let net = session.pending_network().unwrap_or_default();

    axum::Json(QbitPreferences {
        save_path,
        temp_path_enabled: session.incomplete_folder().is_some(),
        temp_path: session
            .incomplete_folder()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        auto_tmm_enabled: session.auto_tmm_default(),
        max_connec: -1,
        max_connec_per_torrent: -1,
        max_uploads: -1,
        max_uploads_per_torrent: -1,
        dl_limit: pref_limit_to_qbit(download.map(|v| u64::from(v.get()))),
        up_limit: pref_limit_to_qbit(upload.map(|v| u64::from(v.get()))),
        // A saved value applies at the next start; report it so a client that
        // just set it reads it back.
        dht: net.dht_enabled.unwrap_or_else(|| session.dht_enabled()),
        // Peer exchange is part of the peer protocol and has no switch.
        pex: true,
        lsd: net.lsd_enabled.unwrap_or_else(|| session.lsd_enabled()),
        encryption: session.encryption_mode().to_qbit(),
        bittorrent_protocol: net
            .peer_transport
            .unwrap_or_else(|| session.peer_transport())
            .to_qbit(),
        utp_tcp_mixed_mode: session.mixed_mode().as_compat_number(),
        queueing_enabled: session.queueing_enabled(),
        max_active_downloads: limit_to_qbit(session.max_active_downloads()),
        max_active_uploads: limit_to_qbit(session.max_active_seeds()),
        // rtbit has no combined limit; downloads and seeds are limited separately.
        max_active_torrents: -1,
        locale: "en",
        web_ui_port: state.api_state.opts.web_ui_port.unwrap_or(3030),
        listen_port: state.api_state.api.api_listen_port(),
        announce_port: state.api_state.api.api_announce_port(),
        alt_dl_limit: pref_limit_to_qbit(alt.download_rate),
        alt_up_limit: pref_limit_to_qbit(alt.upload_rate),
        scheduler_enabled: false,
        max_ratio_enabled: seed.max_ratio.is_some(),
        max_ratio: seed.max_ratio.unwrap_or(2.0),
        max_ratio_act: seed.action.unwrap_or_default().as_compat(),
        max_seeding_time_enabled: seed.max_seeding_time.is_some(),
        max_seeding_time: minutes_or(seed.max_seeding_time, 1440),
        max_inactive_seeding_time_enabled: seed.max_inactive_seeding_time.is_some(),
        max_inactive_seeding_time: minutes_or(seed.max_inactive_seeding_time, 1440),
        current_network_interface: reported_binding(session).0,
        current_interface_address: reported_binding(session).1,
        anonymous_mode: session.anonymous_mode(),
    })
}

/// The interface and address `app/preferences` reports: the bound ones, or
/// the listener's own address when only that is fixed. Empty means any.
fn reported_binding(session: &crate::Session) -> (String, String) {
    let status = session.bind_status();
    let address = status
        .address
        .or_else(|| session.listen_addr().map(|addr| addr.ip()))
        .filter(|ip| !ip.is_unspecified())
        .map(|ip| ip.to_string())
        .unwrap_or_default();
    (status.device.unwrap_or_default(), address)
}

/// Minutes on the wire for a global limit, or `default` when it is off.
fn minutes_or(limit: Option<std::time::Duration>, default: i64) -> i64 {
    limit.map_or(default, |d| i64::from(minutes_to_qbit(Some(d))))
}

/// Apply an enabled flag and value pair to one global share limit. A flag
/// alone keeps the current value, or `default` when there is none.
fn merge_limit<T: Copy>(
    current: Option<T>,
    enabled: Option<bool>,
    value: Option<T>,
    default: T,
) -> Option<T> {
    match enabled {
        Some(false) => None,
        Some(true) => value.or(current).or(Some(default)),
        None => current.map(|c| value.unwrap_or(c)),
    }
}

/// The global share limits after a preferences update.
fn share_limits_update(preferences: &SetPreferences, current: ShareLimits) -> ShareLimits {
    let minutes = |m: Option<i64>| m.and_then(minutes_from_qbit);
    ShareLimits {
        max_ratio: merge_limit(
            current.max_ratio,
            preferences.max_ratio_enabled,
            preferences.max_ratio.filter(|r| *r >= 0.0),
            2.0,
        ),
        max_seeding_time: merge_limit(
            current.max_seeding_time,
            preferences.max_seeding_time_enabled,
            minutes(preferences.max_seeding_time),
            std::time::Duration::from_mins(1440),
        ),
        max_inactive_seeding_time: merge_limit(
            current.max_inactive_seeding_time,
            preferences.max_inactive_seeding_time_enabled,
            minutes(preferences.max_inactive_seeding_time),
            std::time::Duration::from_mins(1440),
        ),
        action: match preferences.max_ratio_act {
            Some(v) => crate::session::ShareLimitAction::from_compat(v).or(current.action),
            None => current.action,
        },
    }
}

/// `app/setPreferences`. `encryption` (0 = prefer, 1 = require, 2 = disable,
/// anything else is a 400; applied to new connections and saved),
/// `bittorrent_protocol` (0 = TCP and uTP, 1 = TCP, 2 = uTP, anything else is
/// a 400; saved for the next start), `announce_port`, the global share limits
/// (`max_ratio*`, `max_seeding_time*`, `max_inactive_seeding_time*`), `dht` and
/// `lsd` (saved for the next start; `pex` is always on), `anonymous_mode`
/// (applied at once and saved), the queue settings
/// (`queueing_enabled`, `max_active_downloads`, `max_active_uploads`) and the
/// normal and alternative speed limits (`dl_limit`, `up_limit`,
/// `alt_dl_limit`, `alt_up_limit`, bytes/s, 0 or -1 unlimited) are applied;
/// other keys are ignored. `announce_port`, when present, must be a
/// valid port. Absent keys leave their setting alone, so
/// read-modify-write clients that post their whole preferences object work.
pub(super) async fn h_app_set_preferences(
    State(state): State<Arc<QbitState>>,
    body: Bytes,
) -> axum::response::Response {
    let Ok(form) = serde_urlencoded::from_bytes::<SetPreferencesForm>(&body) else {
        return qbit_error(
            StatusCode::BAD_REQUEST,
            "preferences form field `json` is required",
        );
    };
    let Ok(preferences) = serde_json::from_str::<SetPreferences>(&form.json) else {
        return qbit_error(
            StatusCode::BAD_REQUEST,
            "preferences `json` is not a valid object",
        );
    };
    // Validate before anything is applied, so a bad value changes nothing.
    let encryption = match preferences.encryption.as_ref() {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match value.as_i64().and_then(crate::EncryptionMode::from_qbit) {
            Some(mode) => Some(mode),
            None => {
                return qbit_error(
                    StatusCode::BAD_REQUEST,
                    "encryption must be 0 (prefer), 1 (require) or 2 (disable)",
                );
            }
        },
    };
    let peer_transport = match preferences.bittorrent_protocol.as_ref() {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match value.as_i64().and_then(crate::PeerTransport::from_qbit) {
            Some(transport) => Some(transport),
            None => {
                return qbit_error(
                    StatusCode::BAD_REQUEST,
                    "bittorrent_protocol must be 0 (TCP and uTP), 1 (TCP) or 2 (uTP)",
                );
            }
        },
    };
    let mixed_mode = match preferences.utp_tcp_mixed_mode.as_ref() {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match value
            .as_i64()
            .and_then(crate::MixedModeAlgorithm::from_compat_number)
        {
            Some(mode) => Some(mode),
            None => {
                return qbit_error(
                    StatusCode::BAD_REQUEST,
                    "utp_tcp_mixed_mode must be 0 (prefer TCP) or 1 (peer proportional)",
                );
            }
        },
    };
    let bind_session = state.api_state.api.session();
    // Read-modify-write clients post the binding back unchanged; only a value
    // that differs from what preferences reported is a change.
    let (reported_device, reported_address) = reported_binding(bind_session);
    fn changed<'a>(posted: &'a Option<String>, reported: &str) -> Option<&'a str> {
        posted.as_deref().map(str::trim).filter(|p| *p != reported)
    }
    let bind = match crate::http_api::handlers::configure::validate_bind_update(
        changed(&preferences.current_network_interface, &reported_device),
        changed(&preferences.current_interface_address, &reported_address),
        bind_session.bind_device_name(),
        bind_session.bind_status().address,
    ) {
        Ok(bind) => bind,
        Err(message) => return qbit_error(StatusCode::BAD_REQUEST, message),
    };
    if let Some(announce_port) = preferences.announce_port {
        let Some(port) = NonZeroU16::new(announce_port) else {
            return qbit_error(
                StatusCode::BAD_REQUEST,
                "announce_port must be between 1 and 65535",
            );
        };
        state.api_state.api.api_set_announce_port(port);
    }
    let session = state.api_state.api.session();
    if let Some(bind) = bind
        && let Err(error) = session.rebind(bind.device, bind.address).await
    {
        warn!(%error, "qbit compat: could not bind to the interface");
        return qbit_error(
            StatusCode::BAD_REQUEST,
            "could not bind to the network interface",
        );
    }
    let current = (session.max_active_downloads(), session.max_active_seeds());
    if let Some((downloads, seeds)) = queue_limits_update(&preferences, current)
        && let Err(error) = session.set_queue_limits(downloads, seeds).await
    {
        warn!(%error, "qbit compat: error saving queue limits");
    }
    let current = session.seed_limits();
    let limits = share_limits_update(&preferences, current);
    if limits != current
        && let Err(error) = session.set_seed_limits(limits).await
    {
        warn!(%error, "qbit compat: error saving global share limits");
    }
    if preferences.dht.is_some() || preferences.lsd.is_some() {
        // Discovery is chosen at startup, so these are saved for the next start.
        if session.has_persistence() {
            session.set_pending_network(crate::session_persistence::NetworkSettings {
                dht_enabled: preferences.dht,
                lsd_enabled: preferences.lsd,
                ..Default::default()
            });
            if let Err(error) = session.persist_session_settings().await {
                warn!(%error, "qbit compat: error saving network settings");
            }
        }
    }
    let folders_changed = preferences.temp_path_enabled.is_some()
        || preferences.temp_path.is_some()
        || preferences.auto_tmm_enabled.is_some();
    if let Some(enabled) = preferences.auto_tmm_enabled {
        session.set_auto_tmm_default(enabled);
    }
    if preferences.temp_path_enabled.is_some() || preferences.temp_path.is_some() {
        let enabled = preferences
            .temp_path_enabled
            .unwrap_or_else(|| session.incomplete_folder().is_some());
        let path = preferences
            .temp_path
            .clone()
            .filter(|p| !p.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| session.incomplete_folder());
        session.set_incomplete_folder(if enabled { path } else { None });
    }
    if folders_changed && let Err(error) = session.persist_session_settings().await {
        warn!(%error, "qbit compat: error saving incomplete-folder settings");
    }
    if let Some(transport) = peer_transport
        && session.has_persistence()
    {
        // The transport is chosen at startup, so this is saved for the next start.
        session.set_pending_network(crate::session_persistence::NetworkSettings {
            peer_transport: Some(transport),
            ..Default::default()
        });
        if let Err(error) = session.persist_session_settings().await {
            warn!(%error, "qbit compat: error saving peer transport");
        }
    }
    if let Some(mode) = mixed_mode {
        // Applies at once and is saved for the next start.
        session.set_mixed_mode(mode);
        if session.has_persistence() {
            session.set_pending_network(crate::session_persistence::NetworkSettings {
                mixed_mode: Some(mode),
                ..Default::default()
            });
            if let Err(error) = session.persist_session_settings().await {
                warn!(%error, "qbit compat: error saving mixed mode");
            }
        }
    }
    if let Some(mode) = encryption {
        // Applies to new connections at once and is saved for the next start.
        session.set_encryption_mode(mode);
        if session.has_persistence() {
            session.set_pending_network(crate::session_persistence::NetworkSettings {
                encryption: Some(mode),
                ..Default::default()
            });
            if let Err(error) = session.persist_session_settings().await {
                warn!(%error, "qbit compat: error saving encryption mode");
            }
        }
    }
    if let Some(anonymous) = preferences.anonymous_mode {
        // Applies to new connections at once and is saved for the next start.
        session.set_anonymous_mode(anonymous);
        if session.has_persistence() {
            session.set_pending_network(crate::session_persistence::NetworkSettings {
                anonymous_mode: Some(anonymous),
                ..Default::default()
            });
            if let Err(error) = session.persist_session_settings().await {
                warn!(%error, "qbit compat: error saving anonymous mode");
            }
        }
    }
    if preferences.dl_limit.is_some() || preferences.up_limit.is_some() {
        let (download, upload) = session.normal_rate_limits();
        let bps = |limit: i64| pref_limit(limit).and_then(limit_to_bps);
        session.set_normal_rate_limits(
            preferences.dl_limit.map_or(download, bps),
            preferences.up_limit.map_or(upload, bps),
        );
    }
    if preferences.alt_dl_limit.is_some() || preferences.alt_up_limit.is_some() {
        let current = session.alt_speed_status().config;
        session.set_alt_speed_config(AltSpeedConfig {
            download_rate: preferences
                .alt_dl_limit
                .map_or(current.download_rate, pref_limit),
            upload_rate: preferences
                .alt_up_limit
                .map_or(current.upload_rate, pref_limit),
        });
    }
    (StatusCode::OK, String::new()).into_response()
}
