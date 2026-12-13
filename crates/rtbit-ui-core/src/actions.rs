//! What a screen asks the daemon to do. The shell posts these through
//! [`crate::LoginAttempt`].

use rtbit_client::{
    AdvancedConfig, AltSpeedConfig, AltSpeedSchedule, DownloadsConfig, FoldersConfig,
    IpFilterConfig, NetworkSettings, OnCompleteConfig, ProxyConfig, QueueConfig, RateLimits,
    SeedLimits, WatchFolder,
};

/// A torrent the user wants the daemon to add.
///
/// Either a magnet link or the bytes of a `.torrent` file, plus the save path,
/// an optional category and whether to start paused. The dialog has already
/// checked the magnet and the path; the daemon checks them again.
#[derive(Clone, Debug, PartialEq)]
pub struct AddRequest {
    pub source: AddSource,
    pub save_path: String,
    pub category: String,
    pub start_paused: bool,
    /// The per-torrent options from the add dialog. The default changes nothing.
    pub options: AddOptions,
}

/// Per-torrent options applied when the torrent is added. Each one left at its
/// default is skipped, so a plain add makes a single request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AddOptions {
    /// File indices to download. `None` downloads every file. Never empty.
    pub only_files: Option<Vec<usize>>,
    /// Tags to assign. Unknown tags are created by the daemon.
    pub tags: Vec<String>,
    /// A new display name. Blank keeps the torrent's own name.
    pub rename: String,
    /// Per-torrent speed caps in bytes per second. `None` is unlimited.
    pub download_limit_bps: Option<u32>,
    pub upload_limit_bps: Option<u32>,
    /// Per-torrent share limits. `None` leaves the global limit in force.
    pub ratio_limit: Option<f64>,
    pub seed_time_limit_secs: Option<u64>,
    /// Move the new torrent to the top of the queue.
    pub top_of_queue: bool,
    /// Download pieces in order.
    pub sequential_download: bool,
    /// Fetch each file's first and last piece first.
    pub first_last_piece_priority: bool,
    /// Where the payload goes under the save path.
    pub content_layout: rtbit_client::ContentLayout,
}

impl AddRequest {
    /// Add the torrent, then apply each option that needs the new id. The first
    /// refused step stops the rest and its error is returned.
    pub async fn send(self, client: &mut rtbit_client::Client) -> Result<(), rtbit_client::Error> {
        let (body, is_url) = match &self.source {
            AddSource::Magnet(magnet) => (magnet.as_bytes().to_vec(), true),
            AddSource::File { bytes, .. } => (bytes.clone(), false),
        };
        let params = rtbit_client::AddParams {
            save_path: Some(self.save_path.clone()).filter(|p| !p.trim().is_empty()),
            paused: self.start_paused,
            only_files: self.options.only_files.clone(),
            list_only: false,
            category: Some(self.category.trim().to_owned()).filter(|c| !c.is_empty()),
            sequential_download: self.options.sequential_download,
            first_last_piece_priority: self.options.first_last_piece_priority,
            content_layout: (self.options.content_layout != rtbit_client::ContentLayout::Original)
                .then_some(self.options.content_layout),
        };
        let added = client.add_with(&body, is_url, &params).await?;
        let Some(id) = added.id.or(added.details.and_then(|d| d.id)) else {
            return Ok(());
        };
        let options = &self.options;
        if !options.tags.is_empty() {
            client.add_torrents_tags(&[id], &options.tags).await?;
        }
        let rename = options.rename.trim();
        if !rename.is_empty() {
            client.rename_torrent(id, rename).await?;
        }
        if options.download_limit_bps.is_some() || options.upload_limit_bps.is_some() {
            client
                .set_torrent_rate_limits(id, options.download_limit_bps, options.upload_limit_bps)
                .await?;
        }
        if options.ratio_limit.is_some() || options.seed_time_limit_secs.is_some() {
            client
                .set_torrent_seed_limits(
                    id,
                    &SeedLimits {
                        ratio_limit: options.ratio_limit,
                        time_limit_secs: options.seed_time_limit_secs,
                        action: None,
                    },
                )
                .await?;
        }
        if options.top_of_queue {
            client.queue_top(id).await?;
        }
        Ok(())
    }
}

/// Where the torrent comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddSource {
    /// A magnet link, already checked as `magnet:?xt=urn:btih:`.
    Magnet(String),
    /// Bytes of a `.torrent` file the user picked.
    File { name: String, bytes: Vec<u8> },
}

/// A row command the daemon understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    Start,
    Pause,
    Delete,
}

/// A change the pane asked for. The shell posts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailAction {
    /// Toggle one file in or out of the download selection.
    SetIncluded { index: usize, included: bool },
    /// Set every listed file the same way. A folder checkbox uses this so the
    /// files under it move together.
    SetIncludedMany { indices: Vec<usize>, included: bool },
    /// Attach one announce URL.
    AddTracker(String),
}

/// One section to post. `None` means that section was not edited.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsChanges {
    pub downloads: Option<DownloadsConfig>,
    /// Saved for the next start. Includes `reset` for "Use startup flags".
    pub network: Option<NetworkSettings>,
    pub advanced: Option<AdvancedConfig>,
    pub proxy: Option<ProxyConfig>,
    pub ip_filter: Option<IpFilterConfig>,
    pub folders: Option<FoldersConfig>,
    pub limits: Option<RateLimits>,
    pub alt_enabled: Option<bool>,
    pub alt_config: Option<AltSpeedConfig>,
    pub schedule: Option<AltSpeedSchedule>,
    pub seed_limits: Option<SeedLimits>,
    pub on_complete: Option<OnCompleteConfig>,
    pub queue: Option<QueueConfig>,
    /// The whole desired list, with the list it was edited from.
    pub watch_folders: Option<(Vec<WatchFolder>, Vec<WatchFolder>)>,
}

impl SettingsChanges {
    pub fn is_empty(&self) -> bool {
        self.downloads.is_none()
            && self.network.is_none()
            && self.advanced.is_none()
            && self.proxy.is_none()
            && self.ip_filter.is_none()
            && self.folders.is_none()
            && self.limits.is_none()
            && self.alt_enabled.is_none()
            && self.alt_config.is_none()
            && self.schedule.is_none()
            && self.seed_limits.is_none()
            && self.on_complete.is_none()
            && self.queue.is_none()
            && self.watch_folders.is_none()
    }
}

impl SettingsChanges {
    /// Only the network reset: forget every saved network value.
    pub fn use_startup_flags() -> Self {
        Self {
            network: Some(NetworkSettings {
                reset: Some(true),
                ..NetworkSettings::default()
            }),
            ..Self::default()
        }
    }
}
