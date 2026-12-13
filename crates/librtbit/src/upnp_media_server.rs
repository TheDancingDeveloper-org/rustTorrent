//! The UPnP media server as a runtime switch.
//!
//! The HTTP server is started once, so `/upnp` is always mounted and forwards
//! to whichever server is running, or answers 404. Turning the server on or
//! off starts or stops the SSDP announcer and swaps that inner router.

use std::{
    net::SocketAddr,
    sync::{Arc, Weak},
    time::Duration,
};

use anyhow::{Context, bail};
use axum::{Router, extract::Request, response::IntoResponse};
use http::StatusCode;
use parking_lot::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use tracing::{info, warn};
use upnp_serve::{UpnpServer, UpnpServerOptions};

use crate::{SavedNetworkStatus, Session, upnp_server_adapter::UpnpServerSessionAdapter};

const HTTP_PREFIX: &str = "/upnp";
/// How long a stopping server may take to say goodbye to the network.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Startup flags for the media server. Saved settings win over them.
pub struct UpnpMediaServerOptions {
    /// Where the HTTP API listens. Devices fetch media from this port.
    pub http_listen_addr: SocketAddr,
    pub enabled: bool,
    pub friendly_name: Option<String>,
    /// The name used when none is set.
    pub default_friendly_name: String,
}

struct Running {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Control {
    running: Option<Running>,
}

type RouterSlot = Arc<RwLock<Option<Router>>>;

pub(crate) struct UpnpMediaServer {
    session: Weak<Session>,
    http_listen_addr: SocketAddr,
    default_friendly_name: String,
    friendly_name: RwLock<Option<String>>,
    /// The running server's routes. `None` while it is off.
    router: RouterSlot,
    /// Held across a start or stop, so two changes can't interleave.
    control: tokio::sync::Mutex<Control>,
}

impl UpnpMediaServer {
    fn is_running(&self) -> bool {
        self.router.read().is_some()
    }

    fn effective_name(&self) -> String {
        self.friendly_name
            .read()
            .clone()
            .unwrap_or_else(|| self.default_friendly_name.clone())
    }

    /// Change the switch, the name (`Some(None)` is the default name), or
    /// both. A new name restarts a running server.
    async fn set(
        &self,
        enabled: Option<bool>,
        friendly_name: Option<Option<String>>,
    ) -> anyhow::Result<()> {
        let mut control = self.control.lock().await;
        let was_running = self.is_running();
        let enabled = enabled.unwrap_or(was_running);
        let old_name = self.effective_name();
        let previous =
            friendly_name.map(|name| std::mem::replace(&mut *self.friendly_name.write(), name));
        let renamed = old_name != self.effective_name();
        if enabled == was_running && !(enabled && renamed) {
            return Ok(());
        }
        Self::stop(&mut control).await;
        if !enabled {
            info!("UPnP media server stopped");
            return Ok(());
        }
        if let Err(e) = self.start(&mut control).await {
            if let Some(previous) = previous {
                *self.friendly_name.write() = previous;
            }
            return Err(e);
        }
        Ok(())
    }

    async fn start(&self, control: &mut Control) -> anyhow::Result<()> {
        if self.http_listen_addr.ip().is_loopback() {
            bail!(
                "the UPnP media server needs the HTTP API on an address other devices can reach, \
                 but it listens on localhost. Change --http-api-listen-addr, e.g. to 0.0.0.0"
            );
        }
        let session = self.session.upgrade().context("session is gone")?;
        let cancel = session.cancellation_token().child_token();
        let mut server = UpnpServer::new(UpnpServerOptions {
            friendly_name: self.effective_name(),
            http_listen_port: self.http_listen_addr.port(),
            http_prefix: HTTP_PREFIX.to_owned(),
            browse_provider: Box::new(UpnpServerSessionAdapter::new(session)),
            cancellation_token: cancel.clone(),
        })
        .await
        .context("error starting the UPnP media server")?;
        *self.router.write() = Some(server.take_router()?);
        // The routes hold the session, so they go when the server ends, also
        // when the session is what stopped it.
        let slot = self.router.clone();
        let task = tokio::spawn(async move {
            if let Err(e) = server.run_ssdp_forever().await {
                warn!("UPnP media server failed: {e:#}");
            }
            *slot.write() = None;
        });
        control.running = Some(Running { cancel, task });
        Ok(())
    }

    /// Stop and wait, so the SSDP port is free for the next start.
    async fn stop(control: &mut Control) {
        if let Some(Running { cancel, mut task }) = control.running.take() {
            cancel.cancel();
            if tokio::time::timeout(STOP_TIMEOUT, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// Forward to the running server, or 404.
fn forwarding_router(slot: RouterSlot) -> Router {
    Router::new().fallback(move |req: Request| {
        let router = slot.read().clone();
        async move {
            match router {
                Some(router) => router.oneshot(req).await.into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
    })
}

impl Session {
    /// Set up the UPnP media server and start it if the saved settings, or
    /// else the startup flags, say so. Returns the router to mount at `/upnp`.
    ///
    /// A server asked for only by a saved setting never stops the daemon from
    /// starting; it is logged and left off.
    pub async fn init_upnp_server(
        self: &Arc<Self>,
        opts: UpnpMediaServerOptions,
    ) -> anyhow::Result<Router> {
        let saved = match self.saved_network_status() {
            Some(SavedNetworkStatus::Ignored) => None,
            _ => self.pending_network(),
        }
        .unwrap_or_default();
        let friendly_name = match saved.upnp_server_friendly_name {
            Some(name) => Some(name).filter(|n| !n.is_empty()),
            None => opts.friendly_name,
        };
        let server = Arc::new(UpnpMediaServer {
            session: Arc::downgrade(self),
            http_listen_addr: opts.http_listen_addr,
            default_friendly_name: opts.default_friendly_name,
            friendly_name: RwLock::new(friendly_name),
            router: Default::default(),
            control: Default::default(),
        });
        if self.upnp_server.set(server.clone()).is_err() {
            bail!("the UPnP media server is already set up");
        }
        if saved.upnp_server_enabled.unwrap_or(opts.enabled)
            && let Err(e) = server.set(Some(true), None).await
        {
            if opts.enabled {
                return Err(e);
            }
            warn!("saved setting turns the UPnP media server on, but it could not start: {e:#}");
        }
        Ok(forwarding_router(server.router.clone()))
    }

    /// Wait for a server stopped by the session shutting down to leave the
    /// network cleanly.
    pub async fn stop_upnp_server(&self) {
        if let Some(server) = self.upnp_server.get() {
            UpnpMediaServer::stop(&mut *server.control.lock().await).await;
        }
    }

    /// Whether the UPnP media server is running.
    pub fn upnp_server_enabled(&self) -> bool {
        self.upnp_server.get().is_some_and(|s| s.is_running())
    }

    /// The name devices see, or `None` when there is no HTTP server to run on.
    pub fn upnp_server_friendly_name(&self) -> Option<String> {
        self.upnp_server.get().map(|s| s.effective_name())
    }

    /// Turn the UPnP media server on or off, rename it, or both. Applies at
    /// once. `None` keeps the current value; an empty name is the default one.
    /// On an error the server is off and the old name is kept.
    pub async fn set_upnp_server(
        &self,
        enabled: Option<bool>,
        friendly_name: Option<String>,
    ) -> anyhow::Result<()> {
        self.upnp_server
            .get()
            .context("this process has no UPnP media server")?
            .set(
                enabled,
                friendly_name.map(|n| Some(n).filter(|n| !n.is_empty())),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionOptions;

    async fn session(dir: &std::path::Path) -> Arc<Session> {
        Session::new_with_opts(
            dir.to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    fn options(addr: &str, enabled: bool) -> UpnpMediaServerOptions {
        UpnpMediaServerOptions {
            http_listen_addr: addr.parse().unwrap(),
            enabled,
            friendly_name: None,
            default_friendly_name: "rtbit@test".to_owned(),
        }
    }

    async fn description(router: &Router) -> (StatusCode, String) {
        // Nested like the HTTP server does it.
        let app = Router::new().nest(HTTP_PREFIX, router.clone());
        let req = Request::builder()
            .uri("/upnp/description.xml")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn switches_on_renames_and_switches_off_at_runtime() {
        let dir = tempfile::TempDir::new().unwrap();
        let session = session(dir.path()).await;
        let router = session
            .init_upnp_server(options("0.0.0.0:3030", false))
            .await
            .unwrap();
        assert!(!session.upnp_server_enabled());
        assert_eq!(description(&router).await.0, StatusCode::NOT_FOUND);

        // Renaming a stopped server does not start it.
        session
            .set_upnp_server(None, Some("Den & <Attic>".to_owned()))
            .await
            .unwrap();
        assert!(!session.upnp_server_enabled());

        session.set_upnp_server(Some(true), None).await.unwrap();
        assert!(session.upnp_server_enabled());
        let (status, body) = description(&router).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("<friendlyName>Den &amp; &lt;Attic&gt;</friendlyName>"),
            "{body}"
        );

        // An empty name goes back to the default, on the running server.
        session
            .set_upnp_server(None, Some(String::new()))
            .await
            .unwrap();
        assert!(session.upnp_server_enabled());
        assert!(description(&router).await.1.contains("rtbit@test"));

        session.set_upnp_server(Some(false), None).await.unwrap();
        assert!(!session.upnp_server_enabled());
        assert_eq!(description(&router).await.0, StatusCode::NOT_FOUND);
        session.stop().await;
    }

    #[tokio::test]
    async fn refused_on_a_loopback_http_listener() {
        let dir = tempfile::TempDir::new().unwrap();
        let session = session(dir.path()).await;
        assert!(session.set_upnp_server(Some(true), None).await.is_err());
        let _router = session
            .init_upnp_server(options("127.0.0.1:3030", false))
            .await
            .unwrap();
        let err = session
            .set_upnp_server(Some(true), Some("Attic".to_owned()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("localhost"), "{err:#}");
        assert!(!session.upnp_server_enabled());
        assert_eq!(
            session.upnp_server_friendly_name().as_deref(),
            Some("rtbit@test")
        );
        session.stop().await;
    }
}
