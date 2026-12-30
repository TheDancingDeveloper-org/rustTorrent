//! Download-time options set at runtime: excluded file names, trackers added
//! to every new torrent, "add to top of queue", and the list of watch folders.
//! All of them are saved with the session settings and restored at start.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::Session;

/// Most excluded-name patterns, auto trackers or watch folders kept at once.
pub const MAX_LIST_ENTRIES: usize = 256;
/// Longest single pattern, tracker URL or path accepted.
pub const MAX_ENTRY_LEN: usize = 4096;

/// What happens to a `.torrent` (or `.magnet`) file once a watch folder has
/// added it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WatchFileAction {
    /// Leave the file where it is.
    #[default]
    Keep,
    /// Delete the file.
    Delete,
    /// Rename it to `<name>.added`, so it is not picked up again.
    Rename,
}

/// One watched folder and the options applied to what it adds.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchFolder {
    /// Assigned by the session; unique within it. Ignored on create.
    #[serde(default)]
    pub id: u32,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Where the added torrent's data goes. Absent means the category's or
    /// session's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub start_paused: bool,
    #[serde(default)]
    pub after_add: WatchFileAction,
}

impl WatchFolder {
    /// Trim strings, drop empty optionals and refuse what can't work.
    pub fn normalized(mut self) -> anyhow::Result<Self> {
        let path = self.path.to_string_lossy().trim().to_owned();
        if path.is_empty() {
            bail!("path is required");
        }
        if path.len() > MAX_ENTRY_LEN {
            bail!("path is too long");
        }
        self.path = PathBuf::from(path);
        if !self.path.is_absolute() {
            bail!("path must be absolute");
        }
        self.category = self
            .category
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        self.save_path = self
            .save_path
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty());
        if self
            .save_path
            .as_ref()
            .is_some_and(|p| p.len() > MAX_ENTRY_LEN)
        {
            bail!("save_path is too long");
        }
        self.tags = crate::tag::normalize_tags(&self.tags).into_iter().collect();
        Ok(self)
    }
}

/// Download options saved with the session settings. Absent fields are off or empty.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct DownloadsSettings {
    /// Glob patterns (`*`, `?`, case-insensitive) matched against each file's
    /// name and each folder in its path. Matching files are not selected when
    /// a torrent is added without an explicit file selection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_file_names: Vec<String>,
    /// Tracker URLs added to every new public torrent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_trackers: Vec<String>,
    /// Put newly added torrents at the front of the queue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub add_to_top_of_queue: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch_folders: Vec<WatchFolder>,
}

impl DownloadsSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Clean a loaded copy: drop blank or bad entries and give every watch
    /// folder a unique id.
    pub(crate) fn sanitized(mut self) -> Self {
        self.excluded_file_names = clean_list(self.excluded_file_names);
        self.auto_trackers = clean_list(self.auto_trackers)
            .into_iter()
            .filter(|t| url::Url::parse(t).is_ok())
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut next_id = self.watch_folders.iter().map(|w| w.id).max().unwrap_or(0);
        self.watch_folders = std::mem::take(&mut self.watch_folders)
            .into_iter()
            .filter_map(|w| match w.normalized() {
                Ok(w) => Some(w),
                Err(e) => {
                    warn!("ignoring saved watch folder: {e:#}");
                    None
                }
            })
            .map(|mut w| {
                if w.id == 0 || !seen.insert(w.id) {
                    next_id += 1;
                    w.id = next_id;
                    seen.insert(w.id);
                }
                w
            })
            .take(MAX_LIST_ENTRIES)
            .collect();
        self
    }
}

/// Trim, drop blanks and duplicates, keep order.
pub(crate) fn clean_list(items: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let item = item.trim();
        if item.is_empty() || out.iter().any(|o| o == item) {
            continue;
        }
        out.push(item.to_owned());
    }
    out
}

/// Validate a list from the API. Errors name the first bad entry.
#[cfg(feature = "http-api")]
pub fn validate_excluded_names(items: Vec<String>) -> anyhow::Result<Vec<String>> {
    let items = clean_list(items);
    if items.len() > MAX_LIST_ENTRIES {
        bail!("at most {MAX_LIST_ENTRIES} excluded file name patterns");
    }
    if let Some(bad) = items.iter().find(|p| p.len() > MAX_ENTRY_LEN) {
        bail!("excluded file name pattern too long: {:.40}…", bad);
    }
    Ok(items)
}

/// Validate a tracker list from the API: each entry must be an http(s) or udp URL.
#[cfg(any(feature = "http-api", test))]
pub fn validate_auto_trackers(items: Vec<String>) -> anyhow::Result<Vec<String>> {
    use anyhow::Context;

    let items = clean_list(items);
    if items.len() > MAX_LIST_ENTRIES {
        bail!("at most {MAX_LIST_ENTRIES} trackers");
    }
    for t in &items {
        if t.len() > MAX_ENTRY_LEN {
            bail!("tracker URL too long");
        }
        let url = url::Url::parse(t).with_context(|| format!("invalid tracker URL {t:?}"))?;
        if !matches!(url.scheme(), "http" | "https" | "udp") {
            bail!("tracker URL {t:?} must be http, https or udp");
        }
    }
    Ok(items)
}

/// Case-insensitive glob match supporting `*` (any run) and `?` (one char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// True when any component of `path` (file name or a folder) matches a pattern.
pub(crate) fn path_is_excluded(path: &Path, patterns: &[String]) -> bool {
    path.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        patterns.iter().any(|p| glob_match(p, &c))
    })
}

impl Session {
    /// The saved download options, watch folders included.
    pub fn downloads_settings(&self) -> DownloadsSettings {
        self.downloads_opts.read().clone()
    }

    /// Excluded file name patterns applied at add time.
    pub fn excluded_file_names(&self) -> Vec<String> {
        self.downloads_opts.read().excluded_file_names.clone()
    }

    /// Replace the excluded file name patterns. Call
    /// [`Self::persist_session_settings`] to keep them.
    pub fn set_excluded_file_names(&self, patterns: Vec<String>) {
        self.downloads_opts.write().excluded_file_names = patterns;
    }

    /// Trackers added to every new public torrent.
    pub fn auto_trackers(&self) -> Vec<String> {
        self.downloads_opts.read().auto_trackers.clone()
    }

    /// Replace the auto-tracker list. Call [`Self::persist_session_settings`] to keep it.
    pub fn set_auto_trackers(&self, trackers: Vec<String>) {
        self.downloads_opts.write().auto_trackers = trackers;
    }

    pub fn add_to_top_of_queue(&self) -> bool {
        self.downloads_opts.read().add_to_top_of_queue
    }

    /// Call [`Self::persist_session_settings`] to keep it.
    pub fn set_add_to_top_of_queue(&self, enabled: bool) {
        self.downloads_opts.write().add_to_top_of_queue = enabled;
    }

    /// Configured watch folders, in the order they were added.
    pub fn watch_folders(&self) -> Vec<WatchFolder> {
        self.downloads_opts.read().watch_folders.clone()
    }

    /// Add a watch folder, start watching it and save the list. Returns the
    /// stored entry with its id.
    pub async fn add_watch_folder(
        self: &Arc<Self>,
        folder: WatchFolder,
    ) -> anyhow::Result<WatchFolder> {
        let mut folder = folder.normalized()?;
        {
            let mut opts = self.downloads_opts.write();
            if opts.watch_folders.len() >= MAX_LIST_ENTRIES {
                bail!("at most {MAX_LIST_ENTRIES} watch folders");
            }
            if opts.watch_folders.iter().any(|w| w.path == folder.path) {
                bail!("{:?} is already watched", folder.path);
            }
            folder.id = opts.watch_folders.iter().map(|w| w.id).max().unwrap_or(0) + 1;
            opts.watch_folders.push(folder.clone());
        }
        self.start_watcher(&folder);
        self.persist_session_settings().await?;
        Ok(folder)
    }

    /// Replace the options of watch folder `id`, restart its watcher and save.
    /// `Ok(None)` when there is no such folder.
    pub async fn update_watch_folder(
        self: &Arc<Self>,
        id: u32,
        folder: WatchFolder,
    ) -> anyhow::Result<Option<WatchFolder>> {
        let mut folder = folder.normalized()?;
        folder.id = id;
        {
            let mut opts = self.downloads_opts.write();
            if opts
                .watch_folders
                .iter()
                .any(|w| w.id != id && w.path == folder.path)
            {
                bail!("{:?} is already watched", folder.path);
            }
            let Some(slot) = opts.watch_folders.iter_mut().find(|w| w.id == id) else {
                return Ok(None);
            };
            *slot = folder.clone();
        }
        self.stop_watcher(id);
        self.start_watcher(&folder);
        self.persist_session_settings().await?;
        Ok(Some(folder))
    }

    /// Stop watching folder `id` and save. False when there is no such folder.
    pub async fn remove_watch_folder(&self, id: u32) -> anyhow::Result<bool> {
        let removed = {
            let mut opts = self.downloads_opts.write();
            let before = opts.watch_folders.len();
            opts.watch_folders.retain(|w| w.id != id);
            opts.watch_folders.len() != before
        };
        if !removed {
            return Ok(false);
        }
        self.stop_watcher(id);
        self.persist_session_settings().await?;
        Ok(true)
    }

    /// Start watchers for every saved folder, then make sure `seed` (the
    /// startup flag) is in the list. Call once after the session starts.
    pub async fn start_watch_folders(self: &Arc<Self>, seed: Option<&Path>) {
        for folder in self.watch_folders() {
            self.start_watcher(&folder);
        }
        let Some(seed) = seed else { return };
        let seed = if seed.is_absolute() {
            seed.to_owned()
        } else {
            match std::path::absolute(seed) {
                Ok(p) => p,
                Err(e) => {
                    warn!(?seed, "can't resolve watch folder: {e:#}");
                    return;
                }
            }
        };
        if self.watch_folders().iter().any(|w| w.path == seed) {
            return;
        }
        info!(path=?seed, "adding the startup watch folder to the saved list");
        if let Err(e) = self
            .add_watch_folder(WatchFolder {
                path: seed,
                ..Default::default()
            })
            .await
        {
            warn!("error adding startup watch folder: {e:#}");
        }
    }

    fn stop_watcher(&self, id: u32) {
        if let Some(token) = self.watch_cancels.lock().remove(&id) {
            token.cancel();
        }
    }

    #[cfg(feature = "watch")]
    fn start_watcher(self: &Arc<Self>, folder: &WatchFolder) {
        let token = self.cancellation_token().child_token();
        if let Some(old) = self.watch_cancels.lock().insert(folder.id, token.clone()) {
            old.cancel();
        }
        if self.is_restoring() {
            // Its adds would be refused until the saved torrents are back.
            let session = self.clone();
            let folder = folder.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = token.cancelled() => {}
                    restored = session.wait_restored() => {
                        if restored {
                            session.spawn_watch_folder(folder, token.clone());
                        }
                    }
                }
            });
            return;
        }
        self.spawn_watch_folder(folder.clone(), token);
    }

    #[cfg(not(feature = "watch"))]
    fn start_watcher(self: &Arc<Self>, folder: &WatchFolder) {
        warn!(path=?folder.path, "watch folders need the `watch` feature; not watching");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_basics() {
        assert!(glob_match("*.nfo", "Movie.NFO"));
        assert!(glob_match("sample*", "Sample.mkv"));
        assert!(glob_match("?.txt", "a.txt"));
        assert!(!glob_match("?.txt", "ab.txt"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("*.nfo", "nfo"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }

    #[test]
    fn excluded_matches_any_component() {
        let pats = vec!["sample".to_owned(), "*.txt".to_owned()];
        assert!(path_is_excluded(Path::new("Sample/movie.mkv"), &pats));
        assert!(path_is_excluded(Path::new("dir/readme.TXT"), &pats));
        assert!(!path_is_excluded(Path::new("dir/movie.mkv"), &pats));
    }

    #[test]
    fn trackers_validated() {
        assert!(validate_auto_trackers(vec!["udp://t.example:80/announce".into()]).is_ok());
        assert!(validate_auto_trackers(vec!["ftp://t.example".into()]).is_err());
        assert!(validate_auto_trackers(vec!["not a url".into()]).is_err());
        assert_eq!(
            validate_auto_trackers(vec![" http://a/ ".into(), "http://a/".into(), "".into()])
                .unwrap(),
            vec!["http://a/".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn sanitize_assigns_unique_ids() {
        let s = DownloadsSettings {
            watch_folders: vec![
                WatchFolder {
                    id: 3,
                    path: "/a".into(),
                    ..Default::default()
                },
                WatchFolder {
                    id: 3,
                    path: "/b".into(),
                    ..Default::default()
                },
                WatchFolder {
                    path: "relative".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
        .sanitized();
        let ids: Vec<u32> = s.watch_folders.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![3, 4]);
    }
}
