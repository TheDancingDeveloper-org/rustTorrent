use std::{net::SocketAddr, str::FromStr, time::Duration};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::{AddTorrentOptions, PeerConnectionOptions};

pub struct OnlyFiles(Vec<usize>);
pub struct InitialPeers(pub Vec<SocketAddr>);

pub use crate::torrent_state::peer::stats::snapshot::{PeerStatsFilter, PeerStatsSnapshot};

#[derive(Serialize, Deserialize, Default)]
#[cfg_attr(feature = "swagger", derive(utoipa::IntoParams))]
pub struct TorrentAddQueryParams {
    pub overwrite: Option<bool>,
    pub output_folder: Option<String>,
    pub sub_folder: Option<String>,
    /// With `output_folder`: record the parent as the save-path root when the
    /// folder ends with the torrent's own folder name. Only the Web UI add
    /// dialog (which sends `<downloads>/<name>`) opts in; a native-API add
    /// reports its `output_folder` as given.
    pub output_folder_root_from_name: Option<bool>,
    pub only_files_regex: Option<String>,
    #[cfg_attr(feature = "swagger", param(value_type = Option<String>))]
    pub only_files: Option<OnlyFiles>,
    pub peer_connect_timeout: Option<u64>,
    pub peer_read_write_timeout: Option<u64>,
    #[cfg_attr(feature = "swagger", param(value_type = Option<String>))]
    pub initial_peers: Option<InitialPeers>,
    pub paused: Option<bool>,
    /// Will force interpreting the content as a URL.
    pub is_url: Option<bool>,
    pub list_only: Option<bool>,
    /// Category to assign on add.
    pub category: Option<String>,
    /// Download pieces in order.
    pub sequential_download: Option<bool>,
    /// Fetch each file's first and last piece first.
    pub first_last_piece_priority: Option<bool>,
    /// `Original` (default), `Subfolder` or `NoSubfolder`: where the payload
    /// goes under the save path (`output_folder`, else the session default).
    pub content_layout: Option<String>,
}

impl Serialize for OnlyFiles {
    fn serialize<S>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let s = self.0.iter().map(|id| id.to_string()).join(",");
        s.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OnlyFiles {
    fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;

        let s = String::deserialize(deserializer)?;
        let list = s
            .split(',')
            .try_fold(Vec::<usize>::new(), |mut acc, c| match c.parse() {
                Ok(i) => {
                    acc.push(i);
                    Ok(acc)
                }
                Err(_) => Err(D::Error::custom(format!(
                    "only_files: failed to parse {c:?} as integer"
                ))),
            })?;
        if list.is_empty() {
            return Err(D::Error::custom(
                "only_files: should contain at least one file id",
            ));
        }
        Ok(OnlyFiles(list))
    }
}

impl<'de> Deserialize<'de> for InitialPeers {
    fn deserialize<D>(deserializer: D) -> std::prelude::v1::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let string = String::deserialize(deserializer)?;
        let mut addrs = Vec::new();
        for addr_str in string.split(',').filter(|s| !s.is_empty()) {
            addrs.push(SocketAddr::from_str(addr_str).map_err(D::Error::custom)?);
        }
        Ok(InitialPeers(addrs))
    }
}

impl Serialize for InitialPeers {
    fn serialize<S>(&self, serializer: S) -> std::prelude::v1::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0
            .iter()
            .map(|s| s.to_string())
            .join(",")
            .serialize(serializer)
    }
}

impl TorrentAddQueryParams {
    pub fn into_add_torrent_options(self) -> AddTorrentOptions {
        AddTorrentOptions {
            overwrite: self.overwrite.unwrap_or(false),
            paused: self.paused.unwrap_or(false),
            only_files_regex: self.only_files_regex,
            only_files: self.only_files.map(|o| o.0),
            output_folder: self.output_folder,
            output_folder_root_from_name: self.output_folder_root_from_name.unwrap_or(false),
            sub_folder: self.sub_folder,
            list_only: self.list_only.unwrap_or(false),
            category: self.category.filter(|c| !c.is_empty()),
            sequential_download: self.sequential_download.unwrap_or(false),
            first_last_piece_priority: self.first_last_piece_priority.unwrap_or(false),
            initial_peers: self.initial_peers.map(|i| i.0),
            peer_opts: Some(PeerConnectionOptions {
                connect_timeout: self.peer_connect_timeout.map(Duration::from_secs),
                read_write_timeout: self.peer_read_write_timeout.map(Duration::from_secs),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod root_from_name_tests {
    use super::*;

    #[test]
    fn native_api_add_does_not_derive_root_from_name_by_default() {
        let opts = TorrentAddQueryParams {
            output_folder: Some("/downloads/name".into()),
            ..Default::default()
        }
        .into_add_torrent_options();
        assert!(!opts.output_folder_root_from_name);
    }

    #[test]
    fn web_ui_add_opts_in_to_root_from_name() {
        let params: TorrentAddQueryParams =
            serde_urlencoded::from_str("output_folder=/d/n&output_folder_root_from_name=true")
                .unwrap();
        assert!(
            params
                .into_add_torrent_options()
                .output_folder_root_from_name
        );
    }
}

#[cfg(test)]
mod add_fields_tests {
    use super::*;

    #[test]
    fn category_and_piece_order_reach_the_add_options() {
        let params: TorrentAddQueryParams = serde_urlencoded::from_str(
            "category=tv&sequential_download=true&first_last_piece_priority=true",
        )
        .unwrap();
        let opts = params.into_add_torrent_options();
        assert_eq!(opts.category.as_deref(), Some("tv"));
        assert!(opts.sequential_download);
        assert!(opts.first_last_piece_priority);
    }

    #[test]
    fn absent_or_blank_fields_change_nothing() {
        let params: TorrentAddQueryParams = serde_urlencoded::from_str("category=").unwrap();
        let opts = params.into_add_torrent_options();
        assert_eq!(opts.category, None);
        assert!(!opts.sequential_download);
        assert!(!opts.first_last_piece_priority);
    }
}
