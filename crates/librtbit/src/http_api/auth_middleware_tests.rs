//! End-to-end checks of the auth middleware on a real in-process server: the
//! pre-setup lock, the read-only role and the bearer paths. The unit tests in
//! `auth.rs` cover the stores; these cover how the router applies them.

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use librqbit_dualstack_sockets::{BindOpts, TcpListener};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::{
    Api, ListenerMode, Session, SessionOptions,
    http_api::{
        HttpApi, HttpApiOptions,
        auth::{ApiKeyStore, CredentialStore, Role},
    },
    listen::ListenerOptions,
};

struct Server {
    addr: std::net::SocketAddr,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    _dirs: Vec<tempfile::TempDir>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start(opts: HttpApiOptions, dirs: Vec<tempfile::TempDir>) -> Server {
    let output = tempfile::TempDir::with_prefix("auth_mw_session").unwrap();
    let session = Session::new_with_opts(
        output.path().to_owned(),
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
    let http_api = HttpApi::new(api, Some(opts));
    let listener = TcpListener::bind_tcp(
        (Ipv4Addr::LOCALHOST, 0).into(),
        BindOpts {
            request_dualstack: false,
            reuseport: false,
            device: None,
        },
    )
    .unwrap();
    let addr = listener.socket().local_addr().unwrap();
    let task = tokio::spawn(http_api.make_http_api_and_run(listener, None));
    let mut dirs = dirs;
    dirs.push(output);
    Server {
        addr,
        task,
        _dirs: dirs,
    }
}

/// Sends a raw HTTP/1.1 request and returns the status code and body.
async fn send(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> (u16, String) {
    send_body(addr, method, path, authorization, "").await
}

/// Like `send`, with a JSON request body.
async fn send_body(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    authorization: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let auth = authorization
        .map(|v| format!("Authorization: {v}\r\n"))
        .unwrap_or_default();
    let len = body.len();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
        .await
        .expect("response timed out")
        .unwrap();
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("no status line in response: {text:?}"));
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

#[tokio::test]
async fn before_setup_only_the_setup_paths_are_reachable() {
    let config = tempfile::TempDir::with_prefix("auth_mw_presetup").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    assert!(!credentials.has_credentials());
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    let (status, body) = send(server.addr, "GET", "/torrents", None).await;
    assert_eq!(status, 403);
    assert!(body.contains("setup required"), "body: {body:?}");
    assert_eq!(send(server.addr, "GET", "/auth/status", None).await.0, 200);
    assert_eq!(send(server.addr, "GET", "/healthz", None).await.0, 200);
}

#[tokio::test]
async fn a_read_only_api_key_can_read_but_not_write() {
    let config = tempfile::TempDir::with_prefix("auth_mw_keys").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, read_only_key) = keys.create("dashboard", Role::ReadOnly).unwrap();
    let (_, admin_key) = keys.create("automation", Role::Admin).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    let ro = format!("Bearer {read_only_key}");
    assert_eq!(
        send(server.addr, "GET", "/torrents", Some(&ro)).await.0,
        200
    );
    let (status, body) = send(server.addr, "POST", "/torrents/0/pause", Some(&ro)).await;
    assert_eq!(status, 403);
    assert!(body.contains("this account is read-only"), "body: {body:?}");

    // An admin key passes the role check (the torrent doesn't exist, so the
    // handler answers, not the middleware)
    let admin = format!("Bearer {admin_key}");
    let (status, _) = send(server.addr, "POST", "/torrents/0/pause", Some(&admin)).await;
    assert_ne!(status, 401);
    assert_ne!(status, 403);
}

/// The web UI manages keys through these routes (#463): admins only, and a revoked key stops
/// working at once.
#[tokio::test]
async fn only_admins_manage_api_keys_and_a_revoked_key_is_refused() {
    let config = tempfile::TempDir::with_prefix("auth_mw_manage_keys").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (viewer_info, viewer_key) = keys.create("dashboard", Role::ReadOnly).unwrap();
    let (_, admin_key) = keys.create("automation", Role::Admin).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let addr = server.addr;
    let route = "/auth/api_keys";
    let viewer_route = format!("{route}/{}", viewer_info.id);
    let viewer = format!("Bearer {viewer_key}");
    let admin = format!("Bearer {admin_key}");
    let new_key = r#"{"name":"new","role":"admin"}"#;

    for (auth, expected) in [(None, 401), (Some(viewer.as_str()), 403)] {
        assert_eq!(send(addr, "GET", route, auth).await.0, expected);
        assert_eq!(
            send_body(addr, "POST", route, auth, new_key).await.0,
            expected
        );
        assert_eq!(send(addr, "DELETE", &viewer_route, auth).await.0, expected);
    }

    let (status, body) = send_body(addr, "POST", route, Some(&admin), new_key).await;
    assert_eq!(status, 201, "body: {body:?}");
    assert!(body.contains("rtb_"), "body: {body:?}");
    let (status, body) = send(addr, "GET", route, Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(body.contains("dashboard"), "body: {body:?}");
    assert!(!body.contains("rtb_"), "the list shows a key: {body:?}");
    assert!(
        !body.contains("key_hash"),
        "the list shows a hash: {body:?}"
    );

    assert_eq!(send(addr, "GET", "/torrents", Some(&viewer)).await.0, 200);
    assert_eq!(
        send(addr, "DELETE", &viewer_route, Some(&admin)).await.0,
        204
    );
    assert_eq!(send(addr, "GET", "/torrents", Some(&viewer)).await.0, 401);
}

#[tokio::test]
async fn unknown_bearer_tokens_and_missing_credentials_are_refused() {
    let config = tempfile::TempDir::with_prefix("auth_mw_bearer").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    for token in ["Bearer rtb_not-a-real-key", "Bearer not-a-session-token"] {
        assert_eq!(
            send(server.addr, "GET", "/torrents", Some(token)).await.0,
            401,
            "{token}"
        );
    }
    assert_eq!(send(server.addr, "GET", "/torrents", None).await.0, 401);
}

#[tokio::test]
async fn read_only_basic_auth_user_is_limited_to_reads() {
    use base64::Engine;

    let config = tempfile::TempDir::with_prefix("auth_mw_basic").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    credentials
        .set_read_only_user("viewer", "viewer-pass")
        .unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    let basic = |user_pass: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(user_pass)
        )
    };
    let viewer = basic("viewer:viewer-pass");
    assert_eq!(
        send(server.addr, "GET", "/torrents", Some(&viewer)).await.0,
        200
    );
    assert_eq!(
        send(server.addr, "POST", "/torrents/0/pause", Some(&viewer))
            .await
            .0,
        403
    );
    assert_eq!(
        send(
            server.addr,
            "GET",
            "/torrents",
            Some(&basic("viewer:wrong"))
        )
        .await
        .0,
        401
    );
}

#[tokio::test]
async fn dht_stats_reports_disabled_and_native_tags_accept_bearer_only_with_credentials() {
    let config = tempfile::TempDir::with_prefix("auth_mw_tags").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, key) = keys.create("webui", Role::Admin).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let bearer = format!("Bearer {key}");

    // DHT is disabled in this server: a 200 "disabled" state, not a 404.
    let (status, body) = send(server.addr, "GET", "/dht/stats", Some(&bearer)).await;
    assert_eq!(status, 200, "body: {body:?}");
    assert!(body.contains("\"disabled\":true"), "body: {body:?}");

    // The native tag list works with the Web UI's bearer token.
    let (status, body) = send(server.addr, "GET", "/tags", Some(&bearer)).await;
    assert_eq!(status, 200, "body: {body:?}");
    assert!(body.trim().ends_with("[]"), "body: {body:?}");

    // Auth is unchanged: no credentials, no access, on the native route and
    // on the qbit compat route.
    assert_eq!(send(server.addr, "GET", "/tags", None).await.0, 401);
    assert_eq!(send(server.addr, "GET", "/dht/stats", None).await.0, 401);
    let (status, _) = send(server.addr, "GET", "/api/v2/torrents/tags", None).await;
    assert!(status == 401 || status == 403, "status: {status}");
}

#[tokio::test]
async fn native_tag_mutations_accept_bearer_and_refuse_no_credentials() {
    let config = tempfile::TempDir::with_prefix("auth_mw_tag_writes").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, key) = keys.create("webui", Role::Admin).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let bearer = format!("Bearer {key}");
    let post = |path: &'static str, auth: Option<String>, body: &'static str| {
        let addr = server.addr;
        async move { send_body(addr, "POST", path, auth.as_deref(), body).await }
    };

    let routes: [(&str, &str); 4] = [
        ("/tags/create", r#"{"tags":["tv"]}"#),
        ("/tags/rename", r#"{"from":"tv","to":"show"}"#),
        ("/torrents/bulk/tags/set", r#"{"ids":[],"tags":["hd"]}"#),
        ("/tags/delete", r#"{"tags":["show","hd"]}"#),
    ];
    for (path, body) in routes {
        let (status, text) = post(path, Some(bearer.clone()), body).await;
        assert_eq!(status, 200, "{path} with bearer: {text:?}");
        let (status, _) = post(path, None, body).await;
        assert_eq!(status, 401, "{path} without credentials");
    }

    // The qbit compat tag mutations still refuse a bearer without a session.
    for path in [
        "/api/v2/torrents/createTags",
        "/api/v2/torrents/deleteTags",
        "/api/v2/torrents/renameTag",
        "/api/v2/torrents/setTags",
    ] {
        let (status, _) = post(path, Some(bearer.clone()), "").await;
        assert!(status == 401 || status == 403, "{path}: status {status}");
    }
}

#[tokio::test]
async fn native_tag_writes_reject_commas_oversized_names_and_too_many_ids() {
    let config = tempfile::TempDir::with_prefix("auth_mw_tag_limits").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, key) = keys.create("webui", Role::Admin).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let bearer = format!("Bearer {key}");
    let post = |path: &'static str, body: String| {
        let addr = server.addr;
        let bearer = bearer.clone();
        async move { send_body(addr, "POST", path, Some(&bearer), &body).await }
    };

    let long = "x".repeat(129);
    let max = "x".repeat(128);
    for path in [
        "/tags/create",
        "/torrents/bulk/tags/add",
        "/torrents/bulk/tags/set",
    ] {
        let wrap = |tags: &str| {
            if path == "/tags/create" {
                format!(r#"{{"tags":{tags}}}"#)
            } else {
                format!(r#"{{"ids":[],"tags":{tags}}}"#)
            }
        };
        let (status, text) = post(path, wrap(r#"["a,b"]"#)).await;
        assert_eq!(status, 400, "{path} comma: {text:?}");
        assert!(text.contains("comma"), "{path}: {text:?}");
        let (status, text) = post(path, wrap(&format!(r#"["{long}"]"#))).await;
        assert_eq!(status, 400, "{path} too long: {text:?}");
        // The limits are inclusive and ordinary names still work.
        let (status, text) = post(path, wrap(&format!(r#"["ok", "{max}"]"#))).await;
        assert_eq!(status, 200, "{path} valid: {text:?}");
    }

    // Removing never needs the name rules (a stray comma just matches nothing).
    let (status, _) = post(
        "/torrents/bulk/tags/remove",
        r#"{"ids":[],"tags":["a,b"]}"#.to_owned(),
    )
    .await;
    assert_eq!(status, 200);

    // Bulk id cap, for every bulk tag route.
    let ids = |n: usize| vec!["0"; n].join(",");
    for path in [
        "/torrents/bulk/tags/add",
        "/torrents/bulk/tags/remove",
        "/torrents/bulk/tags/set",
    ] {
        let (status, text) =
            post(path, format!(r#"{{"ids":[{}],"tags":["ok"]}}"#, ids(1001))).await;
        assert_eq!(status, 400, "{path} 1001 ids: {text:?}");
        // At the cap the request is processed (unknown ids are per-torrent
        // failures, not a request error).
        let (status, text) =
            post(path, format!(r#"{{"ids":[{}],"tags":["ok"]}}"#, ids(1000))).await;
        assert_eq!(status, 200, "{path} 1000 ids: {text:?}");
    }
}

#[tokio::test]
async fn native_web_seeds_route_accepts_bearer_keys_and_refuses_no_credentials() {
    let config = tempfile::TempDir::with_prefix("auth_mw_web_seeds").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, admin_key) = keys.create("webui", Role::Admin).unwrap();
    let (_, ro_key) = keys.create("dashboard", Role::ReadOnly).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    // Bearer keys pass auth; the torrent doesn't exist, so the handler
    // answers 404 (not 401/403).
    for key in [admin_key, ro_key] {
        let bearer = format!("Bearer {key}");
        let (status, body) = send(server.addr, "GET", "/torrents/0/web_seeds", Some(&bearer)).await;
        assert_eq!(status, 404, "body: {body:?}");
    }
    assert_eq!(
        send(server.addr, "GET", "/torrents/0/web_seeds", None)
            .await
            .0,
        401
    );
    let (status, _) = send(
        server.addr,
        "GET",
        "/torrents/0/web_seeds",
        Some("Bearer not-a-key"),
    )
    .await;
    assert_eq!(status, 401);
}

/// WI-5577: the read-only account is managed over the API, by admins only.
#[tokio::test]
async fn admins_manage_the_read_only_user_over_the_api() {
    use base64::Engine;

    let config = tempfile::TempDir::with_prefix("auth_mw_ro_user").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let basic = |user_pass: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(user_pass)
        )
    };
    let admin = basic("admin:admin-pass");
    let viewer = basic("viewer:viewer-pass");
    let route = "/auth/read_only_user";
    let addr = server.addr;

    assert_eq!(send(addr, "GET", route, None).await.0, 401);
    let (status, body) = send(addr, "GET", route, Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"{"username":null}"#), "body: {body:?}");
    assert_eq!(send(addr, "DELETE", route, Some(&admin)).await.0, 404);

    for (body, want) in [
        (r#"{"username":"","password":"x"}"#, 400),
        (r#"{"username":"viewer","password":""}"#, 400),
        (r#"{"username":"admin","password":"x"}"#, 409),
        (r#"{"username":"viewer","password":"viewer-pass"}"#, 204),
    ] {
        let (status, text) = send_body(addr, "POST", route, Some(&admin), body).await;
        assert_eq!(status, want, "{body}: {text:?}");
    }
    let (_, body) = send(addr, "GET", route, Some(&admin)).await;
    assert!(body.contains(r#"{"username":"viewer"}"#), "body: {body:?}");
    assert!(!body.contains("hash"), "body: {body:?}");

    // The new account works at once, and cannot see or change accounts itself.
    assert_eq!(send(addr, "GET", "/torrents", Some(&viewer)).await.0, 200);
    for method in ["GET", "POST", "DELETE"] {
        let body = r#"{"username":"other","password":"x"}"#;
        assert_eq!(
            send_body(addr, method, route, Some(&viewer), body).await.0,
            403,
            "{method}"
        );
    }

    assert_eq!(send(addr, "DELETE", route, Some(&admin)).await.0, 204);
    assert_eq!(send(addr, "GET", "/torrents", Some(&viewer)).await.0, 401);
}

/// An admin rename onto the read-only username is a conflict, not a server error.
#[tokio::test]
async fn change_credentials_reports_a_username_clash() {
    use base64::Engine;

    let config = tempfile::TempDir::with_prefix("auth_mw_clash").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    credentials
        .set_read_only_user("viewer", "view-pass")
        .unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            ..Default::default()
        },
        vec![config],
    )
    .await;
    let admin = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("admin:admin-pass")
    );
    let (status, body) = send_body(
        server.addr,
        "POST",
        "/auth/change_credentials",
        Some(&admin),
        r#"{"current_password":"admin-pass","new_username":"viewer"}"#,
    )
    .await;
    assert_eq!(status, 409, "body: {body:?}");
    assert!(body.contains("must differ"), "body: {body:?}");
}

/// Sends a browser-like navigation request (`Accept: text/html`, no Authorization header).
async fn send_browser_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/html,application/xhtml+xml\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
        .await
        .expect("response timed out")
        .unwrap();
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("no status line in response: {text:?}"));
    (status, text)
}

#[tokio::test]
async fn stream_ticket_authorizes_browser_stream_without_redirecting() {
    let config = tempfile::TempDir::with_prefix("auth_mw_ticket").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    credentials.set_credentials("admin", "admin-pass").unwrap();
    credentials
        .set_read_only_user("viewer", "view-pass")
        .unwrap();
    let api_keys = ApiKeyStore::load(config.path().to_owned()).unwrap();
    let (_, admin_key) = api_keys.create("admin", Role::Admin).unwrap();
    let (_, viewer_key) = api_keys.create("viewer", Role::ReadOnly).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(Arc::new(api_keys)),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    // Without a ticket, browser navigation redirects to /web/.
    let (status, raw) = send_browser_get(server.addr, "/torrents/0/stream/0/movie.mp4").await;
    assert_eq!(status, 307, "raw: {raw:?}");
    assert!(
        raw.to_lowercase().contains("location: /web/"),
        "raw: {raw:?}"
    );

    // Minting a ticket requires auth.
    assert_eq!(
        send(server.addr, "GET", "/torrents/0/stream_ticket/0", None)
            .await
            .0,
        401
    );

    // Both admin and read-only callers can mint a ticket.
    for key in [&admin_key, &viewer_key] {
        let bearer = format!("Bearer {key}");
        let (status, body) = send(
            server.addr,
            "GET",
            "/torrents/0/stream_ticket/0",
            Some(&bearer),
        )
        .await;
        assert_eq!(status, 200, "body: {body:?}");
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        let ticket = json["ticket"].as_str().unwrap();

        // With the ticket, the request passes auth (handler returns 404 because torrent 0 does
        // not exist in the empty test session, NOT 307 redirect or 401).
        let (status, raw) = send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={ticket}"),
        )
        .await;
        assert_eq!(status, 404, "raw: {raw:?}");

        // The ticket is rejected for a different file.
        let (status, _) = send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/1/other.mp4?ticket={ticket}"),
        )
        .await;
        assert_eq!(status, 307);

        // The ticket is rejected for a non-stream endpoint.
        let (status, _) =
            send_browser_get(server.addr, &format!("/torrents?ticket={ticket}")).await;
        assert_eq!(status, 307);
    }

    // A bogus ticket still redirects to /web/.
    let (status, _) =
        send_browser_get(server.addr, "/torrents/0/stream/0/movie.mp4?ticket=bogus").await;
    assert_eq!(status, 307);
}

#[tokio::test]
async fn stream_ticket_revoked_when_issuing_api_key_is_deleted_without_ro_account() {
    let config = tempfile::TempDir::with_prefix("auth_mw_ticket_apikey").unwrap();
    let credentials = CredentialStore::load(config.path().to_owned()).unwrap();
    // Only admin exists — no read-only account in CredentialStore.
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let api_keys = Arc::new(ApiKeyStore::load(config.path().to_owned()).unwrap());
    let (ro_info, ro_key) = api_keys.create("ro-key", Role::ReadOnly).unwrap();
    let (_other_info, other_key) = api_keys.create("other-key", Role::ReadOnly).unwrap();
    let server = start(
        HttpApiOptions {
            credential_store: Some(Arc::new(credentials)),
            api_keys: Some(api_keys.clone()),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    let ro_bearer = format!("Bearer {ro_key}");
    let (status, body) = send(
        server.addr,
        "GET",
        "/torrents/0/stream_ticket/0",
        Some(&ro_bearer),
    )
    .await;
    assert_eq!(status, 200, "body: {body:?}");
    let ro_ticket = serde_json::from_str::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    let other_bearer = format!("Bearer {other_key}");
    let (status, body) = send(
        server.addr,
        "GET",
        "/torrents/0/stream_ticket/0",
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, 200, "body: {body:?}");
    let other_ticket = serde_json::from_str::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    // Both tickets pass auth initially (404 because no torrent 0 exists).
    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={ro_ticket}"),
        )
        .await
        .0,
        404
    );
    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={other_ticket}"),
        )
        .await
        .0,
        404
    );

    // Deleting ro-key immediately invalidates ro_ticket, while other_ticket remains valid.
    assert!(api_keys.delete(&ro_info.id).unwrap());
    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={ro_ticket}"),
        )
        .await
        .0,
        307
    );
    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={other_ticket}"),
        )
        .await
        .0,
        404
    );
}

#[tokio::test]
async fn stream_ticket_revoked_when_account_password_changes() {
    let config = tempfile::TempDir::with_prefix("auth_mw_ticket_pw").unwrap();
    let credentials = Arc::new(CredentialStore::load(config.path().to_owned()).unwrap());
    credentials.set_credentials("admin", "admin-pass").unwrap();
    let token_store = Arc::new(crate::http_api::auth::TokenStore::new());
    let server = start(
        HttpApiOptions {
            credential_store: Some(credentials.clone()),
            token_store: Some(token_store),
            ..Default::default()
        },
        vec![config],
    )
    .await;

    let (status, login_body) = send_body(
        server.addr,
        "POST",
        "/auth/login",
        None,
        r#"{"username":"admin","password":"admin-pass"}"#,
    )
    .await;
    assert_eq!(status, 200, "login_body: {login_body:?}");
    let access_token =
        serde_json::from_str::<serde_json::Value>(&login_body).unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_owned();

    let bearer = format!("Bearer {access_token}");
    let (status, body) = send(
        server.addr,
        "GET",
        "/torrents/0/stream_ticket/0",
        Some(&bearer),
    )
    .await;
    assert_eq!(status, 200, "body: {body:?}");
    let ticket = serde_json::from_str::<serde_json::Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={ticket}"),
        )
        .await
        .0,
        404
    );

    // Changing the password invalidates the session-minted stream ticket immediately.
    credentials
        .set_credentials("admin", "new-admin-pass")
        .unwrap();
    assert_eq!(
        send_browser_get(
            server.addr,
            &format!("/torrents/0/stream/0/movie.mp4?ticket={ticket}"),
        )
        .await
        .0,
        307
    );
}
