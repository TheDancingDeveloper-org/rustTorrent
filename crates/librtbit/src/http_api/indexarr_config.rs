//! The Indexarr connection settings, changeable while the daemon runs.
//!
//! The command line and environment give the startup values. A change made through
//! `POST /indexarr/config` takes effect at once and is saved to `indexarr.json` (owner-only,
//! because it holds the API key). Once that file exists it wins over the startup values;
//! delete it and restart to go back to them.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::auth::write_private_file;

const FILE_NAME: &str = "indexarr.json";

/// Holds the API key, so it has no `Debug`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexarrConfig {
    pub enabled: bool,
    /// Base URL, e.g. `http://indexarr:8080`.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// `POST /indexarr/config` body. An absent field keeps its value; `""` clears it.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexarrConfigUpdate {
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub api_key: Option<String>,
}

/// `GET /indexarr/config`. Says whether an API key is set, never what it is.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct IndexarrConfigView {
    pub enabled: bool,
    pub url: Option<String>,
    pub api_key_set: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum IndexarrUpdateError {
    #[error("{0}")]
    Invalid(String),
    #[error("could not save the Indexarr settings: {0}")]
    Save(#[from] io::Error),
}

/// A ready-to-use connection. Rebuilt whenever the settings change.
pub(crate) struct IndexarrClient {
    pub http: reqwest::Client,
    /// Without a trailing slash.
    pub base_url: String,
    pub api_key: Option<String>,
}

struct State {
    config: IndexarrConfig,
    client: Option<Arc<IndexarrClient>>,
}

pub struct IndexarrStore {
    state: RwLock<State>,
    /// `None` keeps changes in memory only.
    path: Option<PathBuf>,
}

impl Default for IndexarrStore {
    fn default() -> Self {
        Self::in_memory(IndexarrConfig::default())
    }
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn validate(config: &IndexarrConfig) -> Result<(), String> {
    if let Some(url) = &config.url {
        let parsed =
            url::Url::parse(url).map_err(|e| format!("url is not valid ({e}); use http(s)://"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("url must use http:// or https://".into());
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("url must not contain a username or password; use api_key".into());
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err("url must not contain a query or fragment".into());
        }
    } else if config.enabled {
        return Err("url is required when Indexarr is enabled".into());
    }
    if let Some(key) = &config.api_key
        && http::HeaderValue::from_str(key).is_err()
    {
        return Err("api_key contains characters that cannot be sent in a header".into());
    }
    Ok(())
}

fn build_client(config: &IndexarrConfig) -> Option<Arc<IndexarrClient>> {
    let url = config.url.as_deref().filter(|_| config.enabled)?;
    Some(Arc::new(IndexarrClient {
        http: reqwest::Client::new(),
        base_url: url.trim_end_matches('/').to_owned(),
        api_key: config.api_key.clone(),
    }))
}

/// The startup URL may carry a password; do not show it.
fn redact_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut url) if url.password().is_some() => {
            let _ = url.set_password(Some("***"));
            url.into()
        }
        _ => raw.to_owned(),
    }
}

fn read_saved(path: &Path) -> anyhow::Result<Option<IndexarrConfig>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let config: IndexarrConfig = serde_json::from_slice(&bytes).context("invalid JSON")?;
    validate(&config).map_err(anyhow::Error::msg)?;
    Ok(Some(config))
}

impl IndexarrStore {
    /// Changes apply at once but are lost on restart.
    pub fn in_memory(config: IndexarrConfig) -> Self {
        Self::new(config, None)
    }

    /// Uses the settings saved in `dir` if there are any, else `startup`. An unreadable file is
    /// ignored with a warning: Indexarr is optional and must not stop the daemon.
    pub fn load(dir: PathBuf, startup: IndexarrConfig) -> Self {
        let path = dir.join(FILE_NAME);
        let config = match read_saved(&path) {
            Ok(Some(saved)) => {
                info!(
                    "using the Indexarr settings saved in {}; they replace the command line and \
                     environment",
                    path.display()
                );
                saved
            }
            Ok(None) => startup,
            Err(e) => {
                warn!(
                    "ignoring the Indexarr settings saved in {}: {e:#}",
                    path.display()
                );
                startup
            }
        };
        Self::new(config, Some(path))
    }

    fn new(config: IndexarrConfig, path: Option<PathBuf>) -> Self {
        Self {
            state: RwLock::new(State {
                client: build_client(&config),
                config,
            }),
            path,
        }
    }

    /// The current connection, or `None` when Indexarr is disabled.
    pub(crate) fn client(&self) -> Option<Arc<IndexarrClient>> {
        self.state.read().client.clone()
    }

    pub fn view(&self) -> IndexarrConfigView {
        let state = self.state.read();
        IndexarrConfigView {
            enabled: state.config.enabled,
            url: state.config.url.as_deref().map(redact_url),
            api_key_set: state.config.api_key.is_some(),
        }
    }

    /// Checks, saves, then applies. On any error the previous settings stay in effect.
    pub fn update(
        &self,
        update: IndexarrConfigUpdate,
    ) -> Result<IndexarrConfigView, IndexarrUpdateError> {
        {
            let mut state = self.state.write();
            let mut next = state.config.clone();
            if let Some(enabled) = update.enabled {
                next.enabled = enabled;
            }
            if let Some(url) = &update.url {
                next.url = non_empty(url);
            }
            if let Some(key) = &update.api_key {
                next.api_key = non_empty(key);
            }
            validate(&next).map_err(IndexarrUpdateError::Invalid)?;
            if let Some(path) = &self.path {
                let json = serde_json::to_vec_pretty(&next).map_err(io::Error::other)?;
                write_private_file(path, &json)?;
            }
            state.client = build_client(&next);
            state.config = next;
        }
        Ok(self.view())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(enabled: bool, url: &str, key: &str) -> IndexarrConfig {
        IndexarrConfig {
            enabled,
            url: non_empty(url),
            api_key: non_empty(key),
        }
    }

    #[test]
    fn update_rebuilds_the_client_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexarrStore::load(dir.path().into(), IndexarrConfig::default());
        assert!(store.client().is_none());

        let view = store
            .update(IndexarrConfigUpdate {
                enabled: Some(true),
                url: Some(" http://one:8080/ ".into()),
                api_key: Some("k1".into()),
            })
            .unwrap();
        assert!(view.enabled && view.api_key_set);
        let client = store.client().unwrap();
        assert_eq!(client.base_url, "http://one:8080");
        assert_eq!(client.api_key.as_deref(), Some("k1"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(dir.path().join(FILE_NAME)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        // The saved file wins over the startup values.
        let reloaded =
            IndexarrStore::load(dir.path().into(), config(true, "http://startup", "other"));
        assert_eq!(reloaded.view(), view);
        assert_eq!(
            reloaded.client().unwrap().api_key.as_deref(),
            Some("k1"),
            "the key is saved too"
        );
    }

    #[test]
    fn absent_fields_are_kept_and_empty_ones_cleared() {
        let store = IndexarrStore::in_memory(config(true, "http://one", "k1"));
        let view = store
            .update(IndexarrConfigUpdate {
                url: Some("http://two".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(view.enabled && view.api_key_set);
        assert_eq!(store.client().unwrap().base_url, "http://two");

        let view = store
            .update(IndexarrConfigUpdate {
                enabled: Some(false),
                api_key: Some(String::new()),
                ..Default::default()
            })
            .unwrap();
        assert!(!view.api_key_set);
        assert_eq!(view.url.as_deref(), Some("http://two"));
        assert!(store.client().is_none(), "disabled");
    }

    #[test]
    fn a_refused_update_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexarrStore::load(dir.path().into(), config(true, "http://one", "k1"));
        let before = store.view();
        for url in [
            "",
            "not a url",
            "ftp://one",
            "http://user:pw@one",
            "http://one/?a=b",
        ] {
            let result = store.update(IndexarrConfigUpdate {
                url: Some(url.into()),
                ..Default::default()
            });
            assert!(
                matches!(result, Err(IndexarrUpdateError::Invalid(_))),
                "{url:?}"
            );
        }
        let result = store.update(IndexarrConfigUpdate {
            api_key: Some("a\nb".into()),
            ..Default::default()
        });
        assert!(matches!(result, Err(IndexarrUpdateError::Invalid(_))));
        assert_eq!(store.view(), before);
        assert!(!dir.path().join(FILE_NAME).exists());
    }

    #[test]
    fn a_failed_save_keeps_the_old_settings() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the directory should be, so nothing can be written below it.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        let store = IndexarrStore::new(
            config(true, "http://one", "k1"),
            Some(blocker.join(FILE_NAME)),
        );
        let result = store.update(IndexarrConfigUpdate {
            enabled: Some(false),
            ..Default::default()
        });
        assert!(matches!(result, Err(IndexarrUpdateError::Save(_))));
        assert!(store.client().is_some());
    }

    #[test]
    fn a_corrupt_file_falls_back_to_the_startup_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), b"{").unwrap();
        let store = IndexarrStore::load(dir.path().into(), config(true, "http://one", ""));
        assert_eq!(store.client().unwrap().base_url, "http://one");
    }

    #[test]
    fn a_startup_url_password_is_not_shown() {
        let store = IndexarrStore::in_memory(config(true, "http://u:hunter2@one/", ""));
        assert!(!store.view().url.unwrap().contains("hunter2"));
    }
}
