use anyhow::Context;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
#[cfg(any(feature = "webui", feature = "prometheus"))]
use axum::routing::get;
use base64::Engine;
use futures::FutureExt;
use futures::future::BoxFuture;
use http::{HeaderMap, StatusCode};
use librqbit_dualstack_sockets::TcpListener;
use std::sync::Arc;
use tower_http::trace::{DefaultOnFailure, DefaultOnResponse, OnFailure};
use tracing::{Span, debug, debug_span, info, warn};

use axum::Router;

use crate::api::Api;
use crate::rss::db::RssDatabase;

use crate::ApiError;

#[cfg(feature = "default-tls")]
pub mod acme_ip_cert;
pub mod auth;
#[cfg(test)]
mod auth_middleware_tests;
pub(crate) mod handlers;
pub mod indexarr_config;
#[cfg(test)]
mod runtime_config_tests;
pub use handlers::healthz::{INSTANCE_ID_HEADER, instance_id};
mod timeout;
#[cfg(feature = "webui")]
mod webui;

#[cfg(feature = "swagger")]
#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        handlers::torrents::h_torrents_list,
        handlers::torrents::h_torrents_post,
        handlers::torrents::h_torrent_details,
        handlers::torrents::h_torrent_haves,
        handlers::torrents::h_torrent_stats_v0,
        handlers::torrents::h_torrent_stats_v1,
        handlers::torrents::h_peer_stats,
        handlers::torrents::h_torrent_action_pause,
        handlers::torrents::h_torrent_action_start,
        handlers::torrents::h_torrent_queue_top,
        handlers::torrents::h_torrent_queue_up,
        handlers::torrents::h_torrent_queue_down,
        handlers::torrents::h_torrent_queue_bottom,
        handlers::torrents::h_torrent_action_recheck,
        handlers::torrents::h_torrent_action_add_trackers,
        handlers::torrents::h_torrent_action_remove_trackers,
        handlers::torrents::h_torrent_action_edit_tracker,
        handlers::torrents::h_torrent_action_reannounce,
        handlers::torrents::h_torrent_action_forget,
        handlers::torrents::h_torrent_action_delete,
        handlers::torrents::h_torrent_action_update_only_files,
        handlers::torrents::h_torrent_file_set_included,
        handlers::torrents::h_session_stats,
        handlers::torrents::h_peer_stats_prometheus,
        handlers::torrents::h_metadata,
        handlers::torrents::h_add_peers,
        handlers::torrents::h_create_torrent,
        handlers::configure::h_update_session_ratelimits,
        handlers::configure::h_get_session_ratelimits,
        handlers::dht::h_dht_stats,
        handlers::dht::h_dht_table,
        handlers::logging::h_get_rust_log,
        handlers::logging::h_set_rust_log,
        handlers::streaming::h_torrent_stream_file,
        handlers::playlist::h_torrent_playlist,
        handlers::playlist::h_global_playlist,
        handlers::other::h_resolve_magnet,
    ),
    components(schemas(
        crate::api::TorrentListResponse,
        crate::api::TorrentDetailsResponse,
        crate::api::TorrentDetailsResponseFile,
        crate::api::EmptyJsonResponse,
        crate::api::ApiAddTorrentResponse,
        crate::api::RemoveTrackersResponse,
        crate::api::ReannounceResponse,
        crate::limits::LimitsConfig,
        handlers::torrents::UpdateOnlyFilesRequest,
        handlers::torrents::AddTrackersRequest,
        handlers::torrents::RemoveTrackersRequest,
        handlers::torrents::EditTrackerRequest,
    ))
)]
struct ApiDoc;

/// An HTTP server for the API.
pub struct HttpApi {
    api: Api,
    pub(crate) opts: HttpApiOptions,
    login_limiter: auth::LoginLimiter,
}

#[derive(Default)]
pub struct HttpApiOptions {
    pub read_only: bool,
    pub basic_auth: Option<(String, String)>,
    // Allow creating torrents via API.
    pub allow_create: bool,
    pub token_store: Option<Arc<auth::TokenStore>>,
    pub credential_store: Option<Arc<auth::CredentialStore>>,
    /// Keys for `Authorization: Bearer rtb_...`. None disables API keys.
    pub api_keys: Option<Arc<auth::ApiKeyStore>>,
    /// Actual port the HTTP API is bound to, reported by compatibility APIs.
    pub web_ui_port: Option<u16>,
    #[cfg(feature = "prometheus")]
    pub prometheus_handle: Option<metrics_exporter_prometheus::PrometheusHandle>,
    /// Indexarr integration settings. The default is disabled and not saved.
    pub indexarr: indexarr_config::IndexarrStore,
    /// RSS database for feed management. None = RSS disabled.
    pub rss_db: Option<Arc<parking_lot::Mutex<RssDatabase>>>,
    /// Wakes the background RSS monitor when feeds are added or updated.
    pub rss_notify: Option<Arc<tokio::sync::Notify>>,
    /// RSS feed history limit (max items to keep) until one is saved in `rss_db`. None = 500.
    pub rss_history_limit: Option<usize>,
    /// Native autobrr service. None = autobrr disabled.
    pub autobrr: Option<Arc<crate::autobrr::service::AutobrrService>>,
    /// Let's Encrypt short-lived IP address certificate manager.
    #[cfg(feature = "default-tls")]
    pub acme_manager: Option<Arc<acme_ip_cert::AcmeManager>>,
    pub shutdown_token: Option<tokio_util::sync::CancellationToken>,
}

/// Constant-time byte comparison to prevent timing attacks on auth credentials.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Runs a request authenticated as `role`. A read-only caller gets 403 for anything that is not
/// a read. The role is recorded in the request for handlers that check it.
async fn admit(role: auth::Role, mut request: axum::extract::Request, next: Next) -> Response {
    if !role.allows_method(request.method()) {
        return (StatusCode::FORBIDDEN, "this account is read-only").into_response();
    }
    request.extensions_mut().insert(auth::Caller(role));
    next.run(request).await
}

/// Origins always allowed to call the API cross-origin (the webui dev server). Anything else
/// needs RTBIT_CORS_ALLOW_REGEXP.
const ALLOWED_ORIGINS: [&[u8]; 2] = [b"http://localhost:3031", b"http://127.0.0.1:3031"];

fn build_cors_layer(allow_regex: Option<regex::bytes::Regex>) -> tower_http::cors::CorsLayer {
    use tower_http::cors::{AllowHeaders, AllowOrigin};

    tower_http::cors::CorsLayer::default()
        .allow_origin(AllowOrigin::predicate(move |v, _| {
            ALLOWED_ORIGINS.contains(&v.as_bytes())
                || allow_regex
                    .as_ref()
                    .map(move |r| r.is_match(v.as_bytes()))
                    .unwrap_or(false)
        }))
        .allow_headers(AllowHeaders::any())
}

/// The extra CORS origin pattern. RTBIT_CORS_ALLOW_REGEXP is the canonical name; the bare
/// CORS_ALLOW_REGEXP is still read so existing deployments keep working. An invalid pattern is
/// ignored with a warning rather than failing startup.
fn cors_allow_regex(rtbit: Option<String>, legacy: Option<String>) -> Option<regex::bytes::Regex> {
    let value = rtbit.or(legacy)?;
    match regex::bytes::Regex::new(&value) {
        Ok(re) => Some(re),
        Err(err) => {
            warn!("ignoring invalid CORS allow regexp: {err}");
            None
        }
    }
}

/// Auth endpoints that need no session. Logout is one: it only revokes the refresh token it is
/// sent, which the caller can only hold if it was issued to them, and it must work for a
/// read-only caller (whose POSTs are otherwise refused) and after the access token has expired.
fn is_public_auth_path(path: &str) -> bool {
    path.starts_with("/.well-known/acme-challenge/")
        || matches!(
            path,
            "/auth/login"
                | "/auth/refresh"
                | "/auth/logout"
                | "/auth/status"
                | "/auth/setup"
                | "/healthz"
        )
}

/// Paths reachable before any credentials exist: the setup status and setup endpoints,
/// and the static web UI that hosts the setup page. Everything else waits for setup.
fn is_pre_setup_path(path: &str) -> bool {
    path == "/auth/status"
        || path == "/auth/setup"
        || path.starts_with("/.well-known/acme-challenge/")
        || is_web_ui_path(path)
}

/// Static web UI. Served without a session so the browser can load the sign-in page
/// instead of a Basic-auth dialog. API calls from the page still authenticate.
fn is_web_ui_path(path: &str) -> bool {
    path == "/" || path == "/web" || path.starts_with("/web/")
}

impl HttpApi {
    pub fn new(api: Api, opts: Option<HttpApiOptions>) -> Self {
        Self {
            api,
            opts: opts.unwrap_or_default(),
            login_limiter: auth::LoginLimiter::default(),
        }
    }

    /// Run the HTTP server forever on the given address.
    /// If read_only is passed, no state-modifying methods will be exposed.
    #[inline(never)]
    pub fn make_http_api_and_run(
        // `allow`, not `expect`: `mut` is only needed under the `prometheus` feature (`take()` below).
        #[allow(unused_mut)] mut self,
        listener: TcpListener,
        upnp_router: Option<Router>,
    ) -> BoxFuture<'static, anyhow::Result<()>> {
        #[cfg(feature = "prometheus")]
        let mut prometheus_handle = self.opts.prometheus_handle.take();

        let state = Arc::new(self);

        let mut main_router = handlers::make_api_router(state.clone());

        #[cfg(feature = "webui")]
        {
            use axum::response::Redirect;

            let webui_router = webui::make_webui_router();
            main_router = main_router.nest("/web/", webui_router);
            main_router = main_router.route("/web", get(|| async { Redirect::permanent("./web/") }))
        }

        #[cfg(feature = "swagger")]
        {
            use utoipa::OpenApi;
            use utoipa_swagger_ui::SwaggerUi;
            main_router = main_router
                .merge(SwaggerUi::new("/swagger").url("/api-docs/openapi.json", ApiDoc::openapi()));
        }

        #[cfg(feature = "prometheus")]
        if let Some(handle) = prometheus_handle.take() {
            let session = state.api.session().clone();
            main_router = main_router.route(
                "/metrics",
                get(move || async move {
                    let mut metrics = handle.render();
                    session.stats_snapshot().as_prometheus(&mut metrics);
                    metrics
                }),
            );
        }

        let cors_layer = build_cors_layer(cors_allow_regex(
            std::env::var("RTBIT_CORS_ALLOW_REGEXP").ok(),
            std::env::var("CORS_ALLOW_REGEXP").ok(),
        ));

        // Unified auth: supports Bearer token, Basic auth, and credential store.
        // The middleware checks credentials dynamically so runtime changes are picked up.
        {
            let token_store = state.opts.token_store.clone();
            let api_keys = state.opts.api_keys.clone();
            let basic_auth = state.opts.basic_auth.clone();
            let credential_store = state.opts.credential_store.clone();

            let has_initial_creds = basic_auth.is_some()
                || credential_store
                    .as_ref()
                    .is_some_and(|cs| cs.has_credentials());

            if has_initial_creds {
                info!("Enabling authentication in HTTP API");
            } else if let Some(cs) = &credential_store {
                info!("Authentication not yet configured; the API is closed until setup is done");
                if let Some(token) = cs.setup_token() {
                    // Written to stderr, not through tracing: the token is a secret, and log
                    // filters, JSON output and log shippers would otherwise keep a copy of it.
                    eprintln!("rtbit first-time setup token: {token}");
                    eprintln!(
                        "Send it as \"setup_token\" to POST /auth/setup, or enter it on the setup page."
                    );
                    eprintln!(
                        "It is also written to {} (owner-only) until setup completes.",
                        cs.setup_token_path().display()
                    );
                }
            }

            let limiter_state = state.clone();
            main_router = main_router.route_layer(axum::middleware::from_fn(
                move |headers: HeaderMap, request: axum::extract::Request, next: Next| {
                    let token_store = token_store.clone();
                    let api_keys = api_keys.clone();
                    let basic_auth = basic_auth.clone();
                    let credential_store = credential_store.clone();
                    let limiter_state = limiter_state.clone();
                    async move {
                        // Always skip auth for these public endpoints
                        let path = request.uri().path();
                        if is_public_auth_path(path) || is_web_ui_path(path) {
                            return Ok(next.run(request).await);
                        }

                        // Determine if any credentials are configured
                        let has_stored_creds = credential_store
                            .as_ref()
                            .is_some_and(|cs| cs.has_credentials());
                        let has_env_creds = basic_auth.is_some();

                        if !has_stored_creds && !has_env_creds {
                            // Without a credential store, auth cannot be configured at all.
                            if credential_store.is_none() {
                                return Ok(next.run(request).await);
                            }
                            // Setup is pending: nothing but the setup page may be reached.
                            if is_pre_setup_path(path) {
                                return Ok(next.run(request).await);
                            }
                            return Ok((StatusCode::FORBIDDEN, "setup required").into_response());
                        }

                        // Try Bearer first: an API key, or a session's access token.
                        let bearer = headers
                            .get("Authorization")
                            .and_then(|h| h.to_str().ok())
                            .and_then(|h| h.strip_prefix("Bearer "));
                        if let Some(token) =
                            bearer.filter(|_| token_store.is_some() || api_keys.is_some())
                        {
                            let current = |role: auth::Role| {
                                auth::fingerprint_for(
                                    credential_store.as_deref(),
                                    basic_auth.as_ref(),
                                    role,
                                )
                            };
                            let role = if token.starts_with(auth::API_KEY_PREFIX) {
                                api_keys.as_ref().and_then(|keys| keys.authenticate(token))
                            } else {
                                token_store
                                    .as_ref()
                                    .and_then(|ts| ts.validate_access_token(token, &current))
                            };
                            return match role {
                                Some(role) => Ok(admit(role, request, next).await),
                                None => Err(ApiError::unauthorized()),
                            };
                        }

                        // Try Basic auth — check credential store first, then env var
                        let user_pass = headers
                            .get("Authorization")
                            .and_then(|h| h.to_str().ok())
                            .and_then(|h| h.strip_prefix("Basic "))
                            .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
                            .and_then(|v| String::from_utf8(v).ok());

                        let user_pass = match user_pass {
                            Some(up) => up,
                            None => {
                                // Browser navigation to the UI gets the sign-in page, not a
                                // Basic challenge. API clients still receive the challenge.
                                if headers
                                    .get("Accept")
                                    .and_then(|h| h.to_str().ok())
                                    .is_some_and(|h| h.contains("text/html"))
                                {
                                    return Ok((
                                        StatusCode::TEMPORARY_REDIRECT,
                                        [("Location", "/web/")],
                                        "sign in",
                                    )
                                        .into_response());
                                }
                                return Ok((
                                    StatusCode::UNAUTHORIZED,
                                    [("WWW-Authenticate", "Basic realm=\"API\"")],
                                )
                                    .into_response());
                            }
                        };

                        // Failed Basic attempts count as login attempts. A locked-out client is
                        // refused before any password hash is computed.
                        let client = auth::client_addr_from_extensions(request.extensions());
                        let now = std::time::Instant::now();
                        if let Some(wait) = limiter_state.login_limiter.check(client, now) {
                            return Ok(auth::too_many_login_attempts(wait));
                        }

                        if let Some((u, p)) = user_pass.split_once(':') {
                            // Check credential store
                            if has_stored_creds && let Some(cs) = &credential_store {
                                let verdict = auth::verify_credentials(
                                    &limiter_state.login_limiter,
                                    cs.clone(),
                                    u.to_owned(),
                                    p.to_owned(),
                                )
                                .await;
                                match verdict {
                                    auth::Verdict::Valid(role) => {
                                        limiter_state.login_limiter.record_success(client);
                                        return Ok(admit(role, request, next).await);
                                    }
                                    auth::Verdict::Busy => return Ok(auth::busy_response()),
                                    auth::Verdict::Invalid => {}
                                }
                            }

                            // Check env var credentials
                            if let Some((env_u, env_p)) = &basic_auth
                                && constant_time_eq(u.as_bytes(), env_u.as_bytes())
                                && constant_time_eq(p.as_bytes(), env_p.as_bytes())
                            {
                                limiter_state.login_limiter.record_success(client);
                                return Ok(admit(auth::Role::Admin, request, next).await);
                            }
                        }

                        limiter_state.login_limiter.record_failure(client, now);
                        Err(ApiError::unauthorized())
                    }
                },
            ));
        }

        // qBittorrent WebUI API v2 compatibility layer.
        // Mounted after auth so it handles its own cookie-based auth.
        {
            let qbit_router = handlers::qbit::make_qbit_router(state.clone());
            main_router = main_router.nest("/api/v2", qbit_router);
        }

        if let Some(upnp_router) = upnp_router {
            main_router = main_router.nest("/upnp", upnp_router);
        }

        #[cfg(feature = "default-tls")]
        let acme_mgr_for_route = state.opts.acme_manager.clone();
        #[cfg(feature = "default-tls")]
        if let Some(mgr) = acme_mgr_for_route {
            main_router = main_router.route(
                "/.well-known/acme-challenge/{token}",
                axum::routing::get(
                    move |axum::extract::Path(token): axum::extract::Path<String>| {
                        let mgr = mgr.clone();
                        async move {
                            match mgr.challenge_response(&token) {
                                Some(body) => (
                                    StatusCode::OK,
                                    [("content-type", "text/plain")],
                                    body,
                                )
                                    .into_response(),
                                None => StatusCode::NOT_FOUND.into_response(),
                            }
                        }
                    },
                ),
            );
        }

        #[cfg(feature = "default-tls")]
        let acme_identity = state.opts.acme_manager.as_ref().map(|m| m.identity_handle());

        let router_with_layers = main_router
            .layer(axum::extract::DefaultBodyLimit::max(100 * 1024 * 1024)) // 100 MB max request body
            .layer(cors_layer)
            .layer(
                tower_http::trace::TraceLayer::new_for_http()
                    .make_span_with(|req: &Request| {
                        let method = req.method();
                        let uri = req.uri();
                        if let Some(ConnectInfo(addr)) = req
                            .extensions()
                            .get::<ConnectInfo<librqbit_dualstack_sockets::WrappedSocketAddr>>()
                        {
                            debug_span!("request", %method, %uri, addr=%addr.0)
                        } else {
                            debug_span!("request", %method, %uri)
                        }
                    })
                    .on_request(|req: &Request, _: &Span| {
                        if req.uri().path().starts_with("/upnp") {
                            debug!(headers=?req.headers())
                        }
                    })
                    .on_response(DefaultOnResponse::new().include_headers(true))
                    .on_failure({
                        let mut default = DefaultOnFailure::new();
                        move |failure_class, latency, span: &Span| match failure_class {
                            tower_http::classify::ServerErrorsFailureClass::StatusCode(
                                StatusCode::NOT_IMPLEMENTED,
                            ) => {}
                            _ => default.on_failure(failure_class, latency, span),
                        }
                    }),
            );

        #[cfg(feature = "default-tls")]
        let router_for_tls = if acme_identity.is_some() {
            Some(router_with_layers.clone())
        } else {
            None
        };

        let app = router_with_layers
            .into_make_service_with_connect_info::<librqbit_dualstack_sockets::WrappedSocketAddr>();

        async move {
            #[cfg(feature = "default-tls")]
            if let (Some(identity_swap), Some(router)) = (acme_identity, router_for_tls) {
                return serve_with_optional_tls(listener, router, identity_swap).await;
            }
            axum::serve(listener, app)
                .await
                .context("error running HTTP API")
        }
        .boxed()
    }
}

#[cfg(feature = "default-tls")]
fn https_redirect_location(host: Option<&str>, uri: &http::Uri) -> Option<String> {
    let host = host?.trim();
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .filter(|pq| pq.starts_with('/'))
        .unwrap_or("/");
    Some(format!("https://{host}{path_and_query}"))
}

#[cfg(feature = "default-tls")]
async fn https_redirect_middleware(req: Request, next: Next) -> Response {
    if req.uri().path().starts_with("/.well-known/acme-challenge/") {
        return next.run(req).await;
    }
    let host = req
        .headers()
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok());
    match https_redirect_location(host, req.uri()) {
        Some(location) => match http::HeaderValue::from_str(&location) {
            Ok(header_value) => (
                StatusCode::TEMPORARY_REDIRECT,
                [(http::header::LOCATION, header_value)],
            )
                .into_response(),
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        },
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[cfg(feature = "default-tls")]
async fn serve_with_optional_tls(
    listener: TcpListener,
    router: Router,
    identity_swap: Arc<arc_swap::ArcSwap<Option<native_tls::Identity>>>,
) -> anyhow::Result<()> {
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto::Builder;
    use hyper_util::service::TowerToHyperService;

    loop {
        let Ok((stream, remote_addr)) = listener.accept().await else {
            continue;
        };
        let identity_opt = identity_swap.load_full();
        let router = router.clone();
        tokio::spawn(async move {
            let mut first = [0u8; 1];
            let is_tls = stream.peek(&mut first).await.ok() == Some(1) && first[0] == 0x16;

            if let Some(id) = identity_opt.as_ref().clone() {
                if !is_tls {
                    // HTTPS is enabled and active: redirect plain HTTP requests to HTTPS,
                    // while keeping ACME HTTP-01 challenge responses reachable over HTTP.
                    let redirect_router =
                        router.layer(axum::middleware::from_fn(https_redirect_middleware));
                    let redirect_svc = tower::ServiceBuilder::new()
                        .map_request(move |mut req: http::Request<hyper::body::Incoming>| {
                            req.extensions_mut().insert(ConnectInfo(
                                librqbit_dualstack_sockets::WrappedSocketAddr(remote_addr),
                            ));
                            req
                        })
                        .service(redirect_router);
                    let io = TokioIo::new(stream);
                    let _ = Builder::new(TokioExecutor::new())
                        .serve_connection(io, TowerToHyperService::new(redirect_svc))
                        .await;
                    return;
                }
                let Ok(acceptor) = native_tls::TlsAcceptor::new(id) else {
                    return;
                };
                let acceptor = tokio_native_tls::TlsAcceptor::from(acceptor);
                let Ok(tls_stream) = acceptor.accept(stream).await else {
                    return;
                };
                let svc = tower::ServiceBuilder::new()
                    .map_request(move |mut req: http::Request<hyper::body::Incoming>| {
                        req.extensions_mut().insert(ConnectInfo(
                            librqbit_dualstack_sockets::WrappedSocketAddr(remote_addr),
                        ));
                        req
                    })
                    .service(router);
                let io = TokioIo::new(tls_stream);
                let _ = Builder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(io, TowerToHyperService::new(svc))
                    .await;
            } else {
                let svc = tower::ServiceBuilder::new()
                    .map_request(move |mut req: http::Request<hyper::body::Incoming>| {
                        req.extensions_mut().insert(ConnectInfo(
                            librqbit_dualstack_sockets::WrappedSocketAddr(remote_addr),
                        ));
                        req
                    })
                    .service(router);
                let io = TokioIo::new(stream);
                let _ = Builder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(io, TowerToHyperService::new(svc))
                    .await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{build_cors_layer, cors_allow_regex, is_pre_setup_path, is_public_auth_path};

    async fn cors_allow_origin(layer: tower_http::cors::CorsLayer, origin: &str) -> Option<String> {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(layer);
        let req = axum::http::Request::builder()
            .uri("/")
            .header("origin", origin)
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        resp.headers()
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn cors_no_longer_allows_the_retired_tauri_origins() {
        for origin in ["http://localhost:1420", "tauri://localhost"] {
            assert_eq!(
                cors_allow_origin(build_cors_layer(None), origin).await,
                None,
                "{origin}"
            );
        }
    }

    #[tokio::test]
    async fn cors_still_allows_webui_dev_origins_and_the_configured_pattern() {
        for origin in ["http://localhost:3031", "http://127.0.0.1:3031"] {
            assert_eq!(
                cors_allow_origin(build_cors_layer(None), origin)
                    .await
                    .as_deref(),
                Some(origin),
                "{origin}"
            );
        }
        let re = regex::bytes::Regex::new("^https://extra\\.test$").unwrap();
        assert_eq!(
            cors_allow_origin(build_cors_layer(Some(re.clone())), "https://extra.test")
                .await
                .as_deref(),
            Some("https://extra.test")
        );
        assert_eq!(
            cors_allow_origin(build_cors_layer(Some(re)), "https://other.test").await,
            None
        );
    }

    #[test]
    fn cors_regex_prefers_the_rtbit_name_and_ignores_invalid_patterns() {
        let re = |rtbit: Option<&str>, legacy: Option<&str>| {
            cors_allow_regex(rtbit.map(str::to_owned), legacy.map(str::to_owned))
        };
        assert!(re(None, None).is_none());

        let legacy = re(None, Some("^https://legacy\\.test$")).unwrap();
        assert!(legacy.is_match(b"https://legacy.test"));

        let both = re(
            Some("^https://new\\.test$"),
            Some("^https://legacy\\.test$"),
        )
        .unwrap();
        assert!(both.is_match(b"https://new.test"));
        assert!(!both.is_match(b"https://legacy.test"));

        // An invalid canonical value disables the extra pattern; it doesn't fall back.
        assert!(re(Some("(unclosed"), Some("^https://legacy\\.test$")).is_none());
    }

    #[test]
    fn logout_needs_no_session_but_other_auth_writes_do() {
        for path in [
            "/auth/login",
            "/auth/refresh",
            "/auth/logout",
            "/auth/status",
            "/auth/setup",
            "/healthz",
        ] {
            assert!(is_public_auth_path(path), "{path}");
        }
        assert!(!is_public_auth_path("/auth/change_credentials"));
        assert!(!is_public_auth_path("/auth/api_keys"));
        assert!(!is_public_auth_path("/auth/logout/extra"));
        assert!(!is_public_auth_path("/torrents"));
    }

    #[test]
    fn only_setup_status_and_web_ui_are_reachable_before_setup() {
        assert!(is_pre_setup_path("/auth/status"));
        assert!(is_pre_setup_path("/auth/setup"));
        assert!(is_pre_setup_path("/web"));
        assert!(is_pre_setup_path("/web/"));
        assert!(is_pre_setup_path("/web/assets/index.js"));

        // `/` is the browser entry point; it redirects to the sign-in page.
        assert!(is_pre_setup_path("/"));
        assert!(!is_pre_setup_path("/torrents"));
        assert!(!is_pre_setup_path("/fs/browse"));
        assert!(!is_pre_setup_path("/auth/change_credentials"));
        assert!(!is_pre_setup_path("/webhooks/secret"));
    }

    #[cfg(feature = "default-tls")]
    #[test]
    fn https_redirect_location_builds_safe_urls() {
        use super::https_redirect_location;

        let uri: http::Uri = "/web/?foo=bar".parse().unwrap();
        assert_eq!(
            https_redirect_location(Some("203.0.113.10:3030"), &uri).as_deref(),
            Some("https://203.0.113.10:3030/web/?foo=bar")
        );
        assert_eq!(
            https_redirect_location(Some("[2001:db8::1]:3030"), &uri).as_deref(),
            Some("https://[2001:db8::1]:3030/web/?foo=bar")
        );
        assert_eq!(
            https_redirect_location(Some("example.com"), &"/".parse().unwrap()).as_deref(),
            Some("https://example.com/")
        );

        for bad in [
            None,
            Some(""),
            Some("   "),
            Some("evil.com/path"),
            Some("user@evil.com"),
            Some("host\r\ninjected"),
            Some("host?query"),
            Some("host#frag"),
        ] {
            assert_eq!(https_redirect_location(bad, &uri), None, "{bad:?}");
        }
    }

    #[cfg(feature = "default-tls")]
    #[tokio::test]
    async fn https_redirect_middleware_redirects_but_allows_acme_challenge() {
        use super::https_redirect_middleware;
        use http::StatusCode;
        use tower::ServiceExt;

        let app = axum::Router::new()
            .route("/web/", axum::routing::get(|| async { "ui" }))
            .route(
                "/.well-known/acme-challenge/{token}",
                axum::routing::get(|| async { "challenge-token" }),
            )
            .layer(axum::middleware::from_fn(https_redirect_middleware));

        let req = http::Request::builder()
            .uri("/web/?tab=settings")
            .header(http::header::HOST, "203.0.113.10:3030")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            resp.headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("https://203.0.113.10:3030/web/?tab=settings")
        );

        let challenge_req = http::Request::builder()
            .uri("/.well-known/acme-challenge/abc123")
            .header(http::header::HOST, "203.0.113.10:3030")
            .body(axum::body::Body::empty())
            .unwrap();
        let challenge_resp = app.clone().oneshot(challenge_req).await.unwrap();
        assert_eq!(challenge_resp.status(), StatusCode::OK);

        let missing_host = http::Request::builder()
            .uri("/web/")
            .body(axum::body::Body::empty())
            .unwrap();
        let missing_host_resp = app.oneshot(missing_host).await.unwrap();
        assert_eq!(missing_host_resp.status(), StatusCode::BAD_REQUEST);
    }
}
