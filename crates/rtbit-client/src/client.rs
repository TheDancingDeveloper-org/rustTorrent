use std::sync::Arc;
use std::time::Duration;

use http::StatusCode;
use reqwest::Client as Http;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use url::Url;

use crate::error::Error;
use crate::types::{
    AddParams, AddedTorrent, AuthStatus, LoginBody, PieceProgress, RefreshBody, SessionStats,
    SetupBody, TokenPair, Torrent, TorrentList, TrackerList,
};
use serde::Serialize;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Reserved for a later add-by-file call. Item 1 does not send torrent bytes.
const ADD_FILE_TIMEOUT: Duration = Duration::from_secs(30);
/// For calls where the daemon fetches a magnet's metadata (or a URL) before it
/// answers. A little over its 600 s handler timeout, so its own error arrives first.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(610);

#[derive(Clone, Default)]
struct Tokens {
    access: Option<String>,
    refresh: Option<String>,
}

/// Creating a torrent hashes all of its content before the daemon answers.
const CREATE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// A client for the daemon's own HTTP API. It never calls the WebUI API v2 paths.
///
/// A clone shares the sign-in: when one copy refreshes the token pair, the others
/// pick the new pair up instead of refreshing again. Use a clone for a call that can
/// take minutes ([`Client::add_magnet`], [`Client::resolve_magnet`]) when the client
/// itself sits behind a lock.
#[derive(Clone)]
pub struct Client {
    http: Http,
    base: Url,
    access: Option<String>,
    refresh: Option<String>,
    /// The newest pair any clone holds. Locked across a refresh, so clones never
    /// spend the same refresh token twice. A new sign-in or a logout replaces it.
    shared: Arc<Mutex<Tokens>>,
}

impl Client {
    /// `base_url` is the daemon origin, for example `http://127.0.0.1:3030`.
    /// Reads time out after 5 seconds. TLS uses rustls and the platform root store.
    pub fn new(base_url: impl AsRef<str>) -> Result<Self, Error> {
        let base = normalize_base(base_url.as_ref())?;
        let http = Http::builder()
            .timeout(READ_TIMEOUT)
            .connect_timeout(READ_TIMEOUT)
            .use_rustls_tls()
            .build()
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        Ok(Self {
            http,
            base,
            access: None,
            refresh: None,
            shared: Arc::default(),
        })
    }

    /// Whether this client talks to the daemon at `url` (same origin and path).
    #[must_use]
    pub fn is_for(&self, url: &str) -> bool {
        normalize_base(url).is_ok_and(|other| other == self.base)
    }

    /// The timeout a later add-by-file call should use.
    pub const fn add_file_timeout() -> Duration {
        ADD_FILE_TIMEOUT
    }

    /// `POST /auth/login`. Stores the returned token pair.
    pub async fn login(&mut self, username: &str, password: &str) -> Result<TokenPair, Error> {
        let url = self.url("auth/login")?;
        let response = self
            .http
            .post(url)
            .json(&LoginBody { username, password })
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        let tokens: TokenPair = decode(response).await?;
        self.start_session(
            Some(tokens.access_token.clone()),
            Some(tokens.refresh_token.clone()),
        );
        Ok(tokens)
    }

    /// `GET /auth/status`. No credentials. Tells the shell whether first-run
    /// setup is still open.
    pub async fn auth_status(&self) -> Result<AuthStatus, Error> {
        let url = self.url("auth/status")?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        decode(response).await
    }

    /// `POST /auth/setup`. Stores the returned token pair, the same way login does.
    /// The setup token and password are not logged.
    pub async fn setup(
        &mut self,
        username: &str,
        password: &str,
        setup_token: &str,
    ) -> Result<TokenPair, Error> {
        let url = self.url("auth/setup")?;
        let response = self
            .http
            .post(url)
            .json(&SetupBody {
                username,
                password,
                setup_token,
            })
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        let tokens: TokenPair = decode(response).await?;
        self.start_session(
            Some(tokens.access_token.clone()),
            Some(tokens.refresh_token.clone()),
        );
        Ok(tokens)
    }

    /// Resume from a refresh token the caller kept outside this process.
    /// One `POST /auth/refresh` replaces it with the pair the daemon returns.
    pub async fn resume(&mut self, refresh_token: &str) -> Result<(), Error> {
        self.start_session(None, Some(refresh_token.to_owned()));
        self.refresh_once().await
    }

    /// The current refresh token, when a login or refresh has stored one.
    #[must_use]
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh.as_deref()
    }

    /// Forget both tokens. The caller also drops whatever it stored.
    pub fn logout(&mut self) {
        self.start_session(None, None);
    }

    /// Hold these tokens and stop sharing with clones of the previous sign-in.
    fn start_session(&mut self, access: Option<String>, refresh: Option<String>) {
        self.access.clone_from(&access);
        self.refresh.clone_from(&refresh);
        self.shared = Arc::new(Mutex::new(Tokens { access, refresh }));
    }

    /// `GET /torrents`.
    pub async fn torrents(&mut self) -> Result<TorrentList, Error> {
        self.authed_get("torrents").await
    }

    /// `GET /torrents?with_stats=true`. The list carries per-torrent state and speeds.
    pub async fn torrents_with_stats(&mut self) -> Result<TorrentList, Error> {
        self.authed_get("torrents?with_stats=true").await
    }

    /// `GET /stats`.
    pub async fn stats(&mut self) -> Result<SessionStats, Error> {
        self.authed_get("stats").await
    }

    /// `POST /torrents/{id}/start`.
    pub async fn start_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/start"))
            .await
    }

    /// `POST /torrents/{id}/pause`.
    pub async fn pause_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/pause"))
            .await
    }

    /// `POST /torrents/{id}/recheck`. Verifies the payload on disk again.
    pub async fn recheck_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/recheck"))
            .await
    }

    /// `POST /torrents/{id}/{toggle}` with `{"enabled": ..}`.
    pub async fn set_torrent_toggle(
        &mut self,
        id: u64,
        toggle: crate::types::TorrentToggle,
        enabled: bool,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/{}", toggle.route()),
            &serde_json::json!({ "enabled": enabled }),
        )
        .await
    }

    /// `POST /torrents/{id}/reannounce`. Announces to every tracker now.
    pub async fn reannounce_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/reannounce"))
            .await
    }

    /// `POST /torrents/{id}/queue/{top|up|down|bottom}`.
    pub async fn move_in_queue(
        &mut self,
        id: u64,
        movement: crate::types::QueueMove,
    ) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/queue/{}", movement.route()))
            .await
    }

    /// `GET /torrents/{id}/limits`.
    pub async fn torrent_rate_limits(
        &mut self,
        id: u64,
    ) -> Result<crate::types::TorrentRateLimits, Error> {
        self.authed_get(&format!("torrents/{id}/limits")).await
    }

    /// `GET /torrents/{id}/seed_limits`.
    pub async fn torrent_share_limits(
        &mut self,
        id: u64,
    ) -> Result<crate::types::TorrentShareLimits, Error> {
        self.authed_get(&format!("torrents/{id}/seed_limits")).await
    }

    /// `POST /torrents/{id}/seed_limits`.
    pub async fn set_torrent_share_limits(
        &mut self,
        id: u64,
        limits: &crate::types::TorrentShareLimits,
    ) -> Result<(), Error> {
        self.authed_post_json(&format!("torrents/{id}/seed_limits"), limits)
            .await
    }

    /// `GET /torrents/{id}/metadata`: the raw `.torrent` file.
    pub async fn torrent_file(&mut self, id: u64) -> Result<Vec<u8>, Error> {
        let path = format!("torrents/{id}/metadata");
        let response = self.get_once(&path).await?;
        let response = if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            self.get_once(&path).await?
        } else {
            response
        };
        let status = response.status();
        if !status.is_success() {
            return Err(error_with_body(status, response).await);
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|err| Error::Unreachable(format!("bad body: {err}")))
    }

    /// `GET /logs/scrubbed`: the scrubbed plain-text log file (or recent buffer).
    pub async fn scrubbed_log(&mut self) -> Result<String, Error> {
        let path = "logs/scrubbed";
        let response = self.get_once(path).await?;
        let response = if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            self.get_once(path).await?
        } else {
            response
        };
        let status = response.status();
        if !status.is_success() {
            return Err(error_with_body(status, response).await);
        }
        response
            .text()
            .await
            .map_err(|err| Error::Unreachable(format!("bad body: {err}")))
    }

    /// `GET /torrents/categories`, sorted by name.
    pub async fn list_categories(&mut self) -> Result<Vec<crate::types::Category>, Error> {
        let map: std::collections::HashMap<String, crate::types::Category> =
            self.authed_get("torrents/categories").await?;
        let mut all: Vec<_> = map.into_values().collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    /// `POST /torrents/categories`. Creates the category or replaces its save path and limits.
    pub async fn save_category(&mut self, body: &crate::types::CategoryBody) -> Result<(), Error> {
        self.authed_post_json("torrents/categories", body).await
    }

    /// `DELETE /torrents/categories/{name}`. Removes a category by name.
    pub async fn delete_category(&mut self, name: &str) -> Result<(), Error> {
        let path = format!("torrents/categories/{}", urlencoding_minimal(name));
        let none: Option<&()> = None;
        let response = self
            .send_json_once(reqwest::Method::DELETE, &path, none)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::DELETE, &path, none)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `POST /torrents/{id}/set_category`. `None` clears the category.
    pub async fn set_torrent_category(
        &mut self,
        id: u64,
        category: Option<&str>,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/set_category"),
            &serde_json::json!({ "category": category }),
        )
        .await
    }

    /// `POST /torrents/{id}/set_location`. Moves the torrent payload to a new root.
    pub async fn set_torrent_location(&mut self, id: u64, location: &str) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/set_location"),
            &serde_json::json!({ "location": location }),
        )
        .await
    }

    /// `POST /torrents/{id}/set_download_path`. Sets (or with `None` clears)
    /// the incomplete-download directory.
    pub async fn set_torrent_download_path(
        &mut self,
        id: u64,
        path: Option<&str>,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/set_download_path"),
            &serde_json::json!({ "path": path }),
        )
        .await
    }

    /// `POST /torrents/{id}/set_auto_management`. Turning it on moves the
    /// data to the category's save path.
    pub async fn set_torrent_auto_management(
        &mut self,
        id: u64,
        enabled: bool,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/set_auto_management"),
            &serde_json::json!({ "enabled": enabled }),
        )
        .await
    }

    /// `POST /torrents/{id}/rename`. Changes the torrent's display name.
    pub async fn rename_torrent(&mut self, id: u64, name: &str) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/rename"),
            &serde_json::json!({ "name": name }),
        )
        .await
    }

    /// Set or clear a category for several torrents in one request.
    pub async fn set_torrents_category(
        &mut self,
        ids: &[u64],
        category: Option<&str>,
    ) -> Result<crate::types::BulkEditResponse, Error> {
        self.authed_post_json_as(
            "torrents/bulk/category",
            &serde_json::json!({ "ids": ids, "category": category }),
        )
        .await
    }

    /// Add tags to several torrents in one request.
    pub async fn add_torrents_tags(
        &mut self,
        ids: &[u64],
        tags: &[String],
    ) -> Result<crate::types::BulkEditResponse, Error> {
        self.authed_post_json_as(
            "torrents/bulk/tags/add",
            &serde_json::json!({ "ids": ids, "tags": tags }),
        )
        .await
    }

    /// Remove tags from several torrents in one request.
    pub async fn remove_torrents_tags(
        &mut self,
        ids: &[u64],
        tags: &[String],
    ) -> Result<crate::types::BulkEditResponse, Error> {
        self.authed_post_json_as(
            "torrents/bulk/tags/remove",
            &serde_json::json!({ "ids": ids, "tags": tags }),
        )
        .await
    }

    /// `POST /torrents/{id}/forget`. Removes the torrent but keeps the files on disk.
    pub async fn forget_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/forget"))
            .await
    }

    /// `POST /torrents/{id}/delete`. Removes the torrent and its files.
    pub async fn delete_torrent(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/delete"))
            .await
    }

    /// `POST /torrents` with a magnet or http URL as the body.
    ///
    /// `save_path` and `category` are optional. An empty string is omitted.
    /// `start_paused` maps to `paused=true`. The body is marked `is_url=true`
    /// so the daemon does not try to read it as a torrent file.
    ///
    /// The daemon answers once it has the metadata from the swarm, so this can
    /// take minutes.
    pub async fn add_magnet(
        &mut self,
        magnet: &str,
        save_path: Option<&str>,
        category: Option<&str>,
        start_paused: bool,
    ) -> Result<(), Error> {
        self.add_torrent(magnet.as_bytes(), true, save_path, category, start_paused)
            .await
    }

    /// `GET /torrents/{id}`. Files, piece count and the download selection.
    pub async fn torrent(&mut self, id: u64) -> Result<Torrent, Error> {
        self.authed_get(&format!("torrents/{id}")).await
    }

    /// `GET /torrents/{id}/trackers`.
    pub async fn trackers(&mut self, id: u64) -> Result<TrackerList, Error> {
        self.authed_get(&format!("torrents/{id}/trackers")).await
    }

    /// `GET /torrents/{id}/peer_stats?state=live`.
    pub async fn peers(&mut self, id: u64) -> Result<crate::types::PeerList, Error> {
        let value: serde_json::Value = self
            .authed_get(&format!("torrents/{id}/peer_stats?state=live"))
            .await?;
        Ok(crate::types::PeerList::from_value(&value))
    }

    /// `GET /torrents/{id}/haves` as the binary bitfield.
    pub async fn haves(&mut self, id: u64) -> Result<PieceProgress, Error> {
        let response = self.get_haves_once(id).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_haves(self.get_haves_once(id).await?).await
        } else {
            decode_haves(response).await
        }
    }

    /// `POST /torrents/{id}/update_only_files`. `indices` is the new selection.
    pub async fn update_only_files(&mut self, id: u64, indices: &[usize]) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/update_only_files"),
            &OnlyFilesBody {
                only_files: indices,
            },
        )
        .await
    }

    /// `POST /torrents/{id}/files/{index}/included`. Include or exclude one
    /// file; the daemon answers 400 when `index` is out of range.
    pub async fn set_file_included(
        &mut self,
        id: u64,
        index: usize,
        included: bool,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/files/{index}/included"),
            &FileIncludedBody { included },
        )
        .await
    }

    /// `POST /torrents/{id}/files/{index}/priority`.
    pub async fn set_file_priority(
        &mut self,
        id: u64,
        index: usize,
        priority: u8,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/files/{index}/priority"),
            &FilePriorityBody { priority },
        )
        .await
    }

    /// Read every route the settings screen shows.
    pub async fn settings(&mut self) -> Result<crate::types::SettingsSnapshot, Error> {
        use crate::types::SettingsSnapshot;
        Ok(SettingsSnapshot {
            downloads: self.authed_get("session/downloads").await?,
            advanced: self.authed_get("session/advanced").await?,
            network: self.authed_get("session/network").await?,
            proxy: self.authed_get("session/proxy").await?,
            ip_filter: self.authed_get("session/ip-filter").await?,
            folders: self.authed_get("session/folders").await?,
            limits: self.authed_get("torrents/limits").await?,
            alt: self.authed_get("speed/alt").await?,
            schedule: self.authed_get("speed/schedule").await?,
            seed_limits: self.authed_get("torrents/seed_limits").await?,
            on_complete: self.authed_get("session/on_complete").await?,
            queue: self.authed_get("session/queue").await?,
            watch_folders: self.authed_get("session/watch_folders").await?,
        })
    }

    /// `GET /session/queue`.
    pub async fn queue(&mut self) -> Result<crate::types::QueueConfig, Error> {
        self.authed_get("session/queue").await
    }

    /// Set the free-space threshold of the low-disk guard, in bytes; `None`
    /// turns the guard off. `POST /session/queue` always sets the queue limits
    /// too, so this reads them first and sends them back unchanged.
    pub async fn set_min_free_disk_space(&mut self, bytes: Option<u64>) -> Result<(), Error> {
        let mut body = self.queue().await?;
        body.min_free_disk_space = Some(bytes.unwrap_or(0));
        self.set_queue(&body).await
    }

    /// `POST /session/queue`. A limit of `None` means unlimited; a
    /// `min_free_disk_space` of `None` keeps the daemon's value.
    pub async fn set_queue(&mut self, body: &crate::types::QueueConfig) -> Result<(), Error> {
        self.authed_post_json("session/queue", body).await
    }

    /// `POST /session/watch_folders`: create one; the reply carries its id.
    pub async fn create_watch_folder(
        &mut self,
        body: &crate::types::WatchFolder,
    ) -> Result<crate::types::WatchFolder, Error> {
        self.authed_post_json_as("session/watch_folders", body)
            .await
    }

    /// `PUT /session/watch_folders/{id}`.
    pub async fn update_watch_folder(
        &mut self,
        id: u32,
        body: &crate::types::WatchFolder,
    ) -> Result<(), Error> {
        let path = format!("session/watch_folders/{id}");
        let response = self
            .send_json_once(reqwest::Method::PUT, &path, Some(body))
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::PUT, &path, Some(body))
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `DELETE /session/watch_folders/{id}`.
    pub async fn delete_watch_folder(&mut self, id: u32) -> Result<(), Error> {
        let path = format!("session/watch_folders/{id}");
        let none: Option<&()> = None;
        let response = self
            .send_json_once(reqwest::Method::DELETE, &path, none)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::DELETE, &path, none)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// Make the daemon's watch folders match `desired`, given what it had
    /// (`current`): remove the missing ids, update the changed ones and create
    /// the entries with id 0.
    pub async fn sync_watch_folders(
        &mut self,
        current: &[crate::types::WatchFolder],
        desired: &[crate::types::WatchFolder],
    ) -> Result<(), Error> {
        for old in current {
            if !desired.iter().any(|d| d.id == old.id) {
                self.delete_watch_folder(old.id).await?;
            }
        }
        for want in desired {
            if want.id == 0 {
                self.create_watch_folder(want).await?;
            } else if current.iter().find(|c| c.id == want.id) != Some(want) {
                self.update_watch_folder(want.id, want).await?;
            }
        }
        Ok(())
    }

    /// `POST /session/downloads`.
    pub async fn set_downloads(
        &mut self,
        body: &crate::types::DownloadsConfig,
    ) -> Result<(), Error> {
        self.authed_post_json("session/downloads", body).await
    }

    /// `POST /session/advanced`. The daemon refuses values outside its caps with 400.
    /// The reply says whether a saved restart knob needs a daemon restart.
    pub async fn set_advanced(
        &mut self,
        body: &crate::types::AdvancedConfig,
    ) -> Result<crate::types::AdvancedSaved, Error> {
        self.authed_post_json_as("session/advanced", body).await
    }

    /// `GET /session/network`.
    pub async fn network(&mut self) -> Result<crate::types::NetworkConfig, Error> {
        self.authed_get("session/network").await
    }

    /// Set the port advertised to trackers, DHT and LSD, through
    /// `POST /session/network`. Applies at once; the listener does not move.
    pub async fn set_announce_port(&mut self, port: std::num::NonZeroU16) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            announce_port: Some(port.get()),
            ..Default::default()
        })
        .await
    }

    /// `POST /session/network`. Saved for the next start; the fields of
    /// [`NetworkSettings`](crate::types::NetworkSettings) that say so also apply
    /// at once. The daemon answers 409 when a field that needs a restart is set
    /// and session persistence is off.
    pub async fn set_network(&mut self, body: &crate::types::NetworkSettings) -> Result<(), Error> {
        self.authed_post_json("session/network", body).await
    }

    /// Switch uploading off or on for the whole session, at once.
    pub async fn set_upload_disabled(&mut self, disabled: bool) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            disable_upload: Some(disabled),
            ..Default::default()
        })
        .await
    }

    /// Switch trackers off or on for the whole session, at once.
    pub async fn set_trackers_disabled(&mut self, disabled: bool) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            disable_trackers: Some(disabled),
            ..Default::default()
        })
        .await
    }

    /// Force a tracker refresh interval (30 to 86400 seconds), or let trackers
    /// decide with `None`.
    pub async fn set_tracker_interval(&mut self, secs: Option<u64>) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            tracker_interval_secs: Some(secs.unwrap_or(0)),
            ..Default::default()
        })
        .await
    }

    /// Turn the UPnP media server on or off. `friendly_name` renames it (`""`
    /// is the default name); `None` keeps the name. The daemon answers 400 when
    /// its HTTP API listens on localhost only.
    pub async fn set_upnp_server(
        &mut self,
        enabled: bool,
        friendly_name: Option<&str>,
    ) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            upnp_server_enabled: Some(enabled),
            upnp_server_friendly_name: friendly_name.map(str::to_owned),
            ..Default::default()
        })
        .await
    }

    /// `GET /session/network/interfaces`: the OS interfaces, for the bind dropdown.
    pub async fn network_interfaces(
        &mut self,
    ) -> Result<Vec<crate::types::NetworkInterface>, Error> {
        self.authed_get("session/network/interfaces").await
    }

    /// `POST /session/network` with `{"reset": true}`: forget the saved values,
    /// so the next start uses the startup flags.
    pub async fn reset_network(&mut self) -> Result<(), Error> {
        self.set_network(&crate::types::NetworkSettings {
            reset: Some(true),
            ..Default::default()
        })
        .await
    }

    /// `POST /session/proxy`. A password in the URL is stored; the daemon never echoes it.
    pub async fn set_proxy(&mut self, body: &crate::types::ProxyConfig) -> Result<(), Error> {
        self.authed_post_json("session/proxy", body).await
    }

    /// `POST /session/ip-filter`. The daemon caps the text and rejects a bad line.
    pub async fn set_ip_filter(
        &mut self,
        body: &crate::types::IpFilterConfig,
    ) -> Result<(), Error> {
        self.authed_post_json("session/ip-filter", body).await
    }

    /// `POST /session/folders`.
    pub async fn set_folders(&mut self, body: &crate::types::FoldersConfig) -> Result<(), Error> {
        self.authed_post_json("session/folders", body).await
    }

    /// `GET /session/on_complete`.
    pub async fn on_complete(&mut self) -> Result<crate::types::OnCompleteConfig, Error> {
        self.authed_get("session/on_complete").await
    }

    /// `POST /session/on_complete`.
    pub async fn set_on_complete(
        &mut self,
        body: &crate::types::OnCompleteConfig,
    ) -> Result<(), Error> {
        self.authed_post_json("session/on_complete", body).await
    }

    /// `POST /torrents/limits`.
    pub async fn set_limits(&mut self, body: &crate::types::RateLimits) -> Result<(), Error> {
        self.authed_post_json("torrents/limits", body).await
    }

    /// `POST /speed/alt`.
    pub async fn set_alt_enabled(&mut self, enabled: bool) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body {
            enabled: bool,
        }
        self.authed_post_json("speed/alt", &Body { enabled }).await
    }

    /// `POST /speed/alt/config`.
    pub async fn set_alt_config(
        &mut self,
        body: &crate::types::AltSpeedConfig,
    ) -> Result<(), Error> {
        self.authed_post_json("speed/alt/config", body).await
    }

    /// `POST /speed/schedule`.
    pub async fn set_schedule(
        &mut self,
        body: &crate::types::AltSpeedSchedule,
    ) -> Result<(), Error> {
        self.authed_post_json("speed/schedule", body).await
    }

    /// `POST /torrents/seed_limits`. `None` turns that limit off.
    pub async fn set_seed_limits(&mut self, body: &crate::types::SeedLimits) -> Result<(), Error> {
        self.authed_post_json("torrents/seed_limits", body).await
    }

    /// `GET /rss/feeds`, `GET /rss/items` and `GET /rss/rules`.
    pub async fn rss(&mut self) -> Result<crate::types::RssSnapshot, Error> {
        Ok(crate::types::RssSnapshot {
            feeds: self.authed_get("rss/feeds").await?,
            items: self.authed_get("rss/items").await?,
            rules: self.rss_rules().await?,
        })
    }

    /// `GET /rss/settings`.
    pub async fn rss_settings(&mut self) -> Result<crate::types::RssSettings, Error> {
        self.authed_get("rss/settings").await
    }

    /// `POST /rss/settings`. Applies from the next feed poll.
    pub async fn set_rss_settings(
        &mut self,
        body: &crate::types::RssSettings,
    ) -> Result<(), Error> {
        self.authed_post_json("rss/settings", body).await
    }

    /// `GET /indexarr/config`.
    pub async fn indexarr_config(&mut self) -> Result<crate::types::IndexarrConfig, Error> {
        self.authed_get("indexarr/config").await
    }

    /// `POST /indexarr/config`. Applies at once and is saved. Returns the new settings.
    pub async fn set_indexarr_config(
        &mut self,
        body: &crate::types::IndexarrConfigUpdate,
    ) -> Result<crate::types::IndexarrConfig, Error> {
        self.authed_post_json_as("indexarr/config", body).await
    }

    /// `GET /autobrr/networks/status`.
    pub async fn autobrr_network_status(
        &mut self,
    ) -> Result<Vec<crate::types::AutobrrNetworkStatus>, Error> {
        self.authed_get("autobrr/networks/status").await
    }

    /// `GET /autobrr/releases`, newest first. `after_id` returns only newer events.
    pub async fn autobrr_releases(
        &mut self,
        after_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<crate::types::AutobrrEvent>, Error> {
        let mut path = format!("autobrr/releases?limit={limit}");
        if let Some(id) = after_id {
            path.push_str(&format!("&after_id={id}"));
        }
        self.authed_get(&path).await
    }

    /// `GET /autobrr/{kind}` for `networks`, `indexers` or `filters`, as raw
    /// JSON so the editor round-trips fields this client does not know.
    /// Secrets come back as `<redacted>` and are kept when sent back unchanged.
    pub async fn autobrr_list(&mut self, kind: &str) -> Result<Vec<serde_json::Value>, Error> {
        self.authed_get(&format!("autobrr/{}", urlencoding_minimal(kind)))
            .await
    }

    /// `PUT /autobrr/{kind}/{id}`. The daemon validates and returns 400 on a bad pattern.
    pub async fn autobrr_put(
        &mut self,
        kind: &str,
        id: &str,
        body: &serde_json::Value,
    ) -> Result<(), Error> {
        let path = format!(
            "autobrr/{}/{}",
            urlencoding_minimal(kind),
            urlencoding_minimal(id)
        );
        self.send_json_authed(reqwest::Method::PUT, &path, Some(body))
            .await
    }

    /// `DELETE /autobrr/{kind}/{id}`.
    pub async fn autobrr_delete(&mut self, kind: &str, id: &str) -> Result<(), Error> {
        let path = format!(
            "autobrr/{}/{}",
            urlencoding_minimal(kind),
            urlencoding_minimal(id)
        );
        self.send_json_authed::<()>(reqwest::Method::DELETE, &path, None)
            .await
    }

    /// `POST /autobrr/filters/test`: dry-run `filter` against a release name.
    pub async fn autobrr_test_filter(
        &mut self,
        filter: &serde_json::Value,
        release_name: &str,
    ) -> Result<crate::types::AutobrrFilterTest, Error> {
        let body = serde_json::json!({ "filter": filter, "release_name": release_name });
        self.authed_post_json_as("autobrr/filters/test", &body)
            .await
    }

    /// Send with one refresh-and-retry on 401, expecting no body back.
    async fn send_json_authed<B: Serialize>(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<(), Error> {
        let response = self.send_json_once(method.clone(), path, body).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(self.send_json_once(method, path, body).await?).await
        } else {
            decode_empty(response).await
        }
    }

    /// `GET /rss/rules`.
    pub async fn rss_rules(&mut self) -> Result<Vec<crate::types::RssRule>, Error> {
        self.authed_get("rss/rules").await
    }

    /// `POST /rss/rules`. The daemon picks the id. A pattern that does not
    /// compile is a 400 whose message says why.
    pub async fn add_rss_rule(&mut self, body: &crate::types::RssRuleBody) -> Result<(), Error> {
        self.authed_post_json("rss/rules", body).await
    }

    /// `GET /rss/rules/{id}/episodes`. The daemon caps the list.
    pub async fn rss_rule_episodes(
        &mut self,
        id: &str,
    ) -> Result<Vec<crate::types::RssRuleEpisode>, Error> {
        let path = format!("rss/rules/{}/episodes", urlencoding_minimal(id));
        self.authed_get(&path).await
    }

    /// `PUT /rss/rules/{id}`. Replaces the whole rule.
    pub async fn update_rss_rule(
        &mut self,
        id: &str,
        body: &crate::types::RssRuleBody,
    ) -> Result<(), Error> {
        let path = format!("rss/rules/{}", urlencoding_minimal(id));
        let response = self
            .send_json_once(reqwest::Method::PUT, &path, Some(body))
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::PUT, &path, Some(body))
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `DELETE /rss/rules/{id}`.
    pub async fn delete_rss_rule(&mut self, id: &str) -> Result<(), Error> {
        let path = format!("rss/rules/{}", urlencoding_minimal(id));
        let none: Option<&()> = None;
        let response = self
            .send_json_once(reqwest::Method::DELETE, &path, none)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::DELETE, &path, none)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `POST /rss/feeds`. Adds an enabled feed; the daemon refuses a duplicate
    /// name or a URL it will not fetch, with a message that says why.
    pub async fn add_rss_feed(&mut self, name: &str, url: &str) -> Result<(), Error> {
        self.authed_post_json(
            "rss/feeds",
            &serde_json::json!({ "name": name, "url": url, "enabled": true }),
        )
        .await
    }

    /// `DELETE /rss/feeds/{name}`.
    pub async fn delete_rss_feed(&mut self, name: &str) -> Result<(), Error> {
        let path = format!("rss/feeds/{}", urlencoding_minimal(name));
        let none: Option<&()> = None;
        let response = self
            .send_json_once(reqwest::Method::DELETE, &path, none)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.send_json_once(reqwest::Method::DELETE, &path, none)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `POST /rss/items/{id}/download`. The daemon adds the item's URL as a torrent.
    pub async fn download_rss_item(&mut self, id: &str) -> Result<(), Error> {
        let path = format!("rss/items/{}/download", urlencoding_minimal(id));
        self.authed_post_json(&path, &serde_json::json!({})).await
    }

    /// `POST /torrents/{id}/trackers`. Merges the announce URLs.
    pub async fn add_trackers(&mut self, id: u64, trackers: &[String]) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/trackers"),
            &TrackersBody { trackers },
        )
        .await
    }

    /// `POST /torrents/{id}/trackers/remove`.
    pub async fn remove_trackers(&mut self, id: u64, trackers: &[String]) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/trackers/remove"),
            &TrackersBody { trackers },
        )
        .await
    }

    /// `POST /torrents/{id}/trackers/edit`. Replaces one announce URL.
    pub async fn edit_tracker(&mut self, id: u64, orig: &str, new: &str) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/trackers/edit"),
            &serde_json::json!({ "orig_url": orig, "new_url": new }),
        )
        .await
    }

    /// `GET /torrents/{id}/web_seeds`. The HTTP source URLs.
    pub async fn web_seeds(&mut self, id: u64) -> Result<Vec<String>, Error> {
        let value: serde_json::Value = self.authed_get(&format!("torrents/{id}/web_seeds")).await?;
        Ok(value
            .as_array()
            .map(|seeds| {
                seeds
                    .iter()
                    .filter_map(|s| s.get("url").and_then(|u| u.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// `POST /torrents/{id}/web_seeds`.
    pub async fn add_web_seeds(&mut self, id: u64, urls: &[String]) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/web_seeds"),
            &serde_json::json!({ "urls": urls }),
        )
        .await
    }

    /// `POST /torrents/{id}/web_seeds/remove`.
    pub async fn remove_web_seeds(&mut self, id: u64, urls: &[String]) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/web_seeds/remove"),
            &serde_json::json!({ "urls": urls }),
        )
        .await
    }

    /// `POST /torrents/{id}/web_seeds/edit`.
    pub async fn edit_web_seed(&mut self, id: u64, orig: &str, new: &str) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/web_seeds/edit"),
            &serde_json::json!({ "orig_url": orig, "new_url": new }),
        )
        .await
    }

    /// `POST /torrents/{id}/add_peers`. `peers` are `ip:port` socket addresses.
    pub async fn add_peers(&mut self, id: u64, peers: &[String]) -> Result<(), Error> {
        let path = format!("torrents/{id}/add_peers");
        let body = peers.join("\n");
        let response = self
            .post_body_once(&path, body.as_bytes(), READ_TIMEOUT)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.post_body_once(&path, body.as_bytes(), READ_TIMEOUT)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `POST /peers/ban`. Bans IPs (`ip` or `ip:port`) and drops their connections.
    pub async fn ban_peers(&mut self, peers: &[String]) -> Result<(), Error> {
        self.authed_post_json("peers/ban", &serde_json::json!({ "peers": peers }))
            .await
    }

    /// `GET /peers/banned`. The manually banned IPs.
    pub async fn banned_peers(&mut self) -> Result<Vec<std::net::IpAddr>, Error> {
        #[derive(serde::Deserialize)]
        struct Banned {
            ips: Vec<std::net::IpAddr>,
        }
        let banned: Banned = self.authed_get("peers/banned").await?;
        Ok(banned.ips)
    }

    /// `POST /peers/unban`. Lifts manual bans (`ip` or `ip:port`).
    pub async fn unban_peers(&mut self, peers: &[String]) -> Result<(), Error> {
        self.authed_post_json("peers/unban", &serde_json::json!({ "peers": peers }))
            .await
    }

    /// `POST /tags/create`. Registers tags without assigning them.
    pub async fn create_tags(&mut self, tags: &[String]) -> Result<(), Error> {
        self.authed_post_json("tags/create", &serde_json::json!({ "tags": tags }))
            .await
    }

    /// `POST /tags/delete`. Unregisters tags and strips them from every torrent.
    pub async fn delete_tags(&mut self, tags: &[String]) -> Result<(), Error> {
        self.authed_post_json("tags/delete", &serde_json::json!({ "tags": tags }))
            .await
    }

    /// `POST /tags/rename`.
    pub async fn rename_tag(&mut self, from: &str, to: &str) -> Result<(), Error> {
        self.authed_post_json(
            "tags/rename",
            &serde_json::json!({ "from": from, "to": to }),
        )
        .await
    }

    /// Replace the tags of several torrents in one request.
    pub async fn set_torrents_tags(
        &mut self,
        ids: &[u64],
        tags: &[String],
    ) -> Result<crate::types::BulkEditResponse, Error> {
        self.authed_post_json_as(
            "torrents/bulk/tags/set",
            &serde_json::json!({ "ids": ids, "tags": tags }),
        )
        .await
    }

    /// `GET /rust_log`. The daemon's log filter in effect.
    pub async fn log_filter(&mut self) -> Result<String, Error> {
        let reply: crate::types::LogFilter = self.authed_get("rust_log").await?;
        Ok(reply.filter)
    }

    /// `POST /rust_log`. Sets the daemon's log filter (`RUST_LOG` syntax) at runtime.
    pub async fn set_log_filter(&mut self, filter: &str) -> Result<(), Error> {
        let response = self
            .post_body_once("rust_log", filter.as_bytes(), READ_TIMEOUT)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.post_body_once("rust_log", filter.as_bytes(), READ_TIMEOUT)
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    /// `POST /auth/change_credentials`. Changes the admin username and/or password.
    pub async fn change_credentials(
        &mut self,
        current_password: &str,
        new_username: Option<&str>,
        new_password: Option<&str>,
    ) -> Result<(), Error> {
        self.authed_post_json(
            "auth/change_credentials",
            &serde_json::json!({
                "current_password": current_password,
                "new_username": new_username,
                "new_password": new_password,
            }),
        )
        .await
    }

    /// `GET /auth/read_only_user`. The read-only account's username, if there is one.
    pub async fn read_only_user(&mut self) -> Result<Option<String>, Error> {
        let reply: crate::types::ReadOnlyUser = self.authed_get("auth/read_only_user").await?;
        Ok(reply.username)
    }

    /// `POST /auth/read_only_user`. Adds or replaces the read-only account.
    /// The daemon answers 409 when `username` is the admin's.
    pub async fn set_read_only_user(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), Error> {
        self.authed_post_json(
            "auth/read_only_user",
            &serde_json::json!({ "username": username, "password": password }),
        )
        .await
    }

    /// `DELETE /auth/read_only_user`. Removes the read-only account and ends its sessions.
    pub async fn remove_read_only_user(&mut self) -> Result<(), Error> {
        self.authed_delete("auth/read_only_user").await
    }

    /// `GET /auth/api_keys`. The keys themselves are never returned here.
    pub async fn api_keys(&mut self) -> Result<Vec<crate::types::ApiKey>, Error> {
        self.authed_get("auth/api_keys").await
    }

    /// `POST /auth/api_keys`. The reply is the only one that holds the key.
    pub async fn create_api_key(
        &mut self,
        name: &str,
        role: crate::types::Role,
    ) -> Result<crate::types::CreatedApiKey, Error> {
        let body = serde_json::json!({ "name": name, "role": role });
        let response = self.post_json_once("auth/api_keys", &body).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode(self.post_json_once("auth/api_keys", &body).await?).await
        } else {
            decode(response).await
        }
    }

    /// `DELETE /auth/api_keys/{id}`.
    pub async fn delete_api_key(&mut self, id: &str) -> Result<(), Error> {
        self.authed_delete(&format!("auth/api_keys/{}", urlencoding_minimal(id)))
            .await
    }

    /// `POST /torrents/create`. Makes a torrent from `path`, a file or folder on the
    /// daemon's machine, and seeds it. The daemon hashes the content before it answers,
    /// so this waits much longer than other calls. It refuses (403) unless it was started
    /// with `--http-api-allow-create`.
    pub async fn create_torrent(
        &mut self,
        path: &str,
        name: Option<&str>,
        trackers: &[String],
    ) -> Result<crate::types::CreatedTorrent, Error> {
        let mut route = "torrents/create?output=magnet".to_owned();
        if let Some(name) = name {
            route.push_str("&name=");
            route.push_str(&urlencoding_minimal(name));
        }
        for tracker in trackers {
            route.push_str("&trackers=");
            route.push_str(&urlencoding_minimal(tracker));
        }
        let response = self.post_create_once(&route, path).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_created(self.post_create_once(&route, path).await?).await
        } else {
            decode_created(response).await
        }
    }

    /// `POST /torrents` with the bytes of a `.torrent` file.
    pub async fn add_torrent_file(
        &mut self,
        bytes: &[u8],
        save_path: Option<&str>,
        category: Option<&str>,
        start_paused: bool,
    ) -> Result<(), Error> {
        self.add_torrent(bytes, false, save_path, category, start_paused)
            .await
    }

    /// `POST /torrents` with every add option, returning the daemon's reply
    /// (the new id and the file list). `is_url` marks the body as a magnet or URL.
    pub async fn add_with(
        &mut self,
        body: &[u8],
        is_url: bool,
        params: &AddParams,
    ) -> Result<AddedTorrent, Error> {
        let path = add_with_path(is_url, params);
        let response = self
            .post_body_once(&path, body, add_timeout(is_url))
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_or_default(
                self.post_body_once(&path, body, add_timeout(is_url))
                    .await?,
            )
            .await
        } else {
            decode_or_default(response).await
        }
    }

    /// `POST /torrents/resolve_magnet`: fetch a magnet's metadata from the swarm and
    /// return the `.torrent` bytes, without adding the torrent.
    pub async fn resolve_magnet(&mut self, magnet: &str) -> Result<Vec<u8>, Error> {
        let path = "torrents/resolve_magnet";
        let mut response = self
            .post_body_once(path, magnet.as_bytes(), RESOLVE_TIMEOUT)
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            response = self
                .post_body_once(path, magnet.as_bytes(), RESOLVE_TIMEOUT)
                .await?;
        }
        let status = response.status();
        if !status.is_success() {
            return Err(error_with_body(status, response).await);
        }
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|err| Error::Unreachable(format!("bad body: {err}")))
    }

    /// `GET /tags`: the tag registry.
    pub async fn list_tags(&mut self) -> Result<Vec<String>, Error> {
        self.authed_get("tags").await
    }

    /// `POST /torrents/{id}/limits`. `None` is unlimited.
    pub async fn set_torrent_rate_limits(
        &mut self,
        id: u64,
        download_bps: Option<u32>,
        upload_bps: Option<u32>,
    ) -> Result<(), Error> {
        self.authed_post_json(
            &format!("torrents/{id}/limits"),
            &serde_json::json!({ "download_bps": download_bps, "upload_bps": upload_bps }),
        )
        .await
    }

    /// `POST /torrents/{id}/seed_limits`. `None` turns that limit off.
    pub async fn set_torrent_seed_limits(
        &mut self,
        id: u64,
        limits: &crate::types::SeedLimits,
    ) -> Result<(), Error> {
        self.authed_post_json(&format!("torrents/{id}/seed_limits"), limits)
            .await
    }

    /// `POST /torrents/{id}/queue/top`.
    pub async fn queue_top(&mut self, id: u64) -> Result<(), Error> {
        self.authed_post_empty(&format!("torrents/{id}/queue/top"))
            .await
    }

    async fn add_torrent(
        &mut self,
        body: &[u8],
        is_url: bool,
        save_path: Option<&str>,
        category: Option<&str>,
        start_paused: bool,
    ) -> Result<(), Error> {
        let path = add_path(is_url, save_path, category, start_paused);
        let response = self
            .post_body_once(&path, body, add_timeout(is_url))
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(
                self.post_body_once(&path, body, add_timeout(is_url))
                    .await?,
            )
            .await
        } else {
            decode_empty(response).await
        }
    }

    async fn authed_get<T: DeserializeOwned>(&mut self, path: &str) -> Result<T, Error> {
        let response = self.get_once(path).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return decode(response).await;
        }
        // Refresh once, then retry the call once. A second 401 is not refreshed again.
        self.refresh_once().await?;
        decode(self.get_once(path).await?).await
    }

    async fn authed_post_json(&mut self, path: &str, body: &impl Serialize) -> Result<(), Error> {
        let response = self.post_json_once(path, body).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(self.post_json_once(path, body).await?).await
        } else {
            decode_empty(response).await
        }
    }

    /// Like `authed_post_json`, but decodes the reply body. An empty body reads as the default.
    async fn authed_post_json_as<T: DeserializeOwned + Default>(
        &mut self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        let response = self.post_json_once(path, body).await?;
        let response = if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            self.post_json_once(path, body).await?
        } else {
            response
        };
        decode_or_default(response).await
    }

    async fn authed_delete(&mut self, path: &str) -> Result<(), Error> {
        let none: Option<&()> = None;
        let delete = reqwest::Method::DELETE;
        let response = self.send_json_once(delete.clone(), path, none).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(self.send_json_once(delete, path, none).await?).await
        } else {
            decode_empty(response).await
        }
    }

    async fn post_create_once(&self, route: &str, path: &str) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        self.http
            .post(self.url(route)?)
            .bearer_auth(token)
            .timeout(CREATE_TIMEOUT)
            .body(path.to_owned())
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn authed_post_empty(&mut self, path: &str) -> Result<(), Error> {
        let response = self.post_once(path).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.refresh_once().await?;
            decode_empty(self.post_once(path).await?).await
        } else {
            decode_empty(response).await
        }
    }

    async fn get_once(&self, path: &str) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(path)?;
        self.http
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn get_haves_once(&self, id: u64) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(&format!("torrents/{id}/haves"))?;
        self.http
            .get(url)
            .bearer_auth(token)
            .header(http::header::ACCEPT, "application/octet-stream")
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn post_json_once(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(path)?;
        self.http
            .post(url)
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn send_json_once(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(path)?;
        let mut request = self.http.request(method, url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(body);
        }
        request
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn post_once(&self, path: &str) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(path)?;
        self.http
            .post(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    /// `timeout` replaces the client's read timeout for this request.
    async fn post_body_once(
        &self,
        path: &str,
        body: &[u8],
        timeout: Duration,
    ) -> Result<reqwest::Response, Error> {
        let token = self.access.as_deref().ok_or(Error::Unauthorised)?;
        let url = self.url(path)?;
        self.http
            .post(url)
            .bearer_auth(token)
            .timeout(timeout)
            .body(body.to_vec())
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))
    }

    async fn refresh_once(&mut self) -> Result<(), Error> {
        let shared = self.shared.clone();
        let mut newest = shared.lock().await;
        if newest.access != self.access {
            // Another clone refreshed first; its pair is the live one.
            self.access.clone_from(&newest.access);
            self.refresh.clone_from(&newest.refresh);
            return Ok(());
        }
        let refresh = self.refresh.clone().ok_or(Error::Unauthorised)?;
        let url = self.url("auth/refresh")?;
        let response = self
            .http
            .post(url)
            .json(&RefreshBody {
                refresh_token: &refresh,
            })
            .send()
            .await
            .map_err(|err| Error::Unreachable(err.to_string()))?;
        let tokens: TokenPair = decode(response).await?;
        self.access = Some(tokens.access_token);
        self.refresh = Some(tokens.refresh_token);
        newest.access.clone_from(&self.access);
        newest.refresh.clone_from(&self.refresh);
        Ok(())
    }

    fn url(&self, path: &str) -> Result<Url, Error> {
        self.base
            .join(path)
            .map_err(|err| Error::Unreachable(err.to_string()))
    }
}

/// How long to wait for `POST /torrents`: a magnet or URL is fetched first.
const fn add_timeout(is_url: bool) -> Duration {
    if is_url {
        RESOLVE_TIMEOUT
    } else {
        ADD_FILE_TIMEOUT
    }
}

/// Query string the daemon's add handler already accepts.
fn add_path(
    is_url: bool,
    save_path: Option<&str>,
    category: Option<&str>,
    start_paused: bool,
) -> String {
    let mut path = String::from("torrents?overwrite=true");
    if is_url {
        path.push_str("&is_url=true");
    }
    if start_paused {
        path.push_str("&paused=true");
    }
    if let Some(folder) = save_path.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("&output_folder=");
        path.push_str(&urlencoding_minimal(folder));
    }
    if let Some(name) = category.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("&category=");
        path.push_str(&urlencoding_minimal(name));
    }
    path
}

fn add_with_path(is_url: bool, params: &AddParams) -> String {
    let mut path = add_path(
        is_url,
        params.save_path.as_deref(),
        params.category.as_deref(),
        params.paused,
    );
    if let Some(files) = &params.only_files {
        let list = files
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        path.push_str("&only_files=");
        path.push_str(&urlencoding_minimal(&list));
    }
    if params.list_only {
        path.push_str("&list_only=true");
    }
    if params.sequential_download {
        path.push_str("&sequential_download=true");
    }
    if params.first_last_piece_priority {
        path.push_str("&first_last_piece_priority=true");
    }
    if let Some(layout) = params.content_layout {
        path.push_str("&content_layout=");
        path.push_str(layout.as_str());
    }
    path
}

/// Encode one path or query segment. `.` and `..` are percent-encoded so a
/// segment cannot be a dot path. Space is `%20` (a `+` would be a literal plus
/// once the segment is in a path). The client has no `urlencoding` dependency.
fn urlencoding_minimal(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn normalize_base(raw: &str) -> Result<Url, Error> {
    let mut base =
        Url::parse(raw).map_err(|err| Error::Unreachable(format!("bad base url: {err}")))?;
    let path = base.path();
    if !path.ends_with('/') {
        let next = if path.is_empty() {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        base.set_path(&next);
    }
    Ok(base)
}

async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, Error> {
    let status = response.status();
    if !status.is_success() {
        return Err(error_with_body(status, response).await);
    }
    response
        .json()
        .await
        .map_err(|err| Error::Unreachable(format!("bad json: {err}")))
}

async fn decode_empty(response: reqwest::Response) -> Result<(), Error> {
    let status = response.status();
    if !status.is_success() {
        return Err(error_with_body(status, response).await);
    }
    Ok(())
}

async fn decode_or_default<T: DeserializeOwned + Default>(
    response: reqwest::Response,
) -> Result<T, Error> {
    let status = response.status();
    if !status.is_success() {
        return Err(error_with_body(status, response).await);
    }
    let text = response
        .text()
        .await
        .map_err(|err| Error::Unreachable(format!("bad body: {err}")))?;
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(&text).map_err(|err| Error::Unreachable(format!("bad json: {err}")))
}

async fn error_with_body(status: http::StatusCode, response: reqwest::Response) -> Error {
    if !matches!(
        status,
        http::StatusCode::BAD_REQUEST | http::StatusCode::CONFLICT
    ) {
        return Error::from_status(status);
    }
    let body = response.text().await.unwrap_or_default();
    Error::from_status_body(status, &body)
}

#[derive(Serialize)]
struct OnlyFilesBody<'a> {
    only_files: &'a [usize],
}

#[derive(Serialize)]
struct FileIncludedBody {
    included: bool,
}

#[derive(Serialize)]
struct FilePriorityBody {
    priority: u8,
}

#[derive(Serialize)]
struct TrackersBody<'a> {
    trackers: &'a [String],
}

async fn decode_created(
    response: reqwest::Response,
) -> Result<crate::types::CreatedTorrent, Error> {
    let status = response.status();
    if !status.is_success() {
        return Err(error_with_body(status, response).await);
    }
    let header = |name: &str| {
        let value = response.headers().get(name)?;
        value.to_str().ok().map(str::to_owned)
    };
    let id = header("torrent-id").and_then(|id| id.parse().ok());
    let info_hash = header("torrent-info-hash");
    let (Some(id), Some(info_hash)) = (id, info_hash) else {
        return Err(Error::Unreachable("the reply names no torrent".to_owned()));
    };
    let magnet = response
        .text()
        .await
        .map_err(|err| Error::Unreachable(format!("bad body: {err}")))?;
    Ok(crate::types::CreatedTorrent {
        id,
        info_hash,
        magnet,
    })
}

async fn decode_haves(response: reqwest::Response) -> Result<PieceProgress, Error> {
    let status = response.status();
    if !status.is_success() {
        return Err(error_with_body(status, response).await);
    }
    let len = response
        .headers()
        .get("x-bitfield-len")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let bytes = response
        .bytes()
        .await
        .map_err(|err| Error::Unreachable(err.to_string()))?;
    Ok(PieceProgress::from_bytes(&bytes, len))
}

#[cfg(test)]
mod encoding {
    use super::urlencoding_minimal;

    #[test]
    fn spaces_are_percent_twenty_and_dots_are_encoded() {
        assert_eq!(urlencoding_minimal("a b"), "a%20b");
        assert_eq!(urlencoding_minimal("."), "%2E");
        assert_eq!(urlencoding_minimal(".."), "%2E%2E");
        assert_eq!(urlencoding_minimal("keep-it_ok~"), "keep-it_ok~");
        assert_eq!(urlencoding_minimal("a/b"), "a%2Fb");
    }
}
