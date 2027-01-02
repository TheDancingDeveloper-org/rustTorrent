//!
//! This crate provides everything necessary to download [torrents](https://en.wikipedia.org/wiki/BitTorrent).
//!
//! # Quick usage example
//!
//! ```no_run
//! use librtbit::*;
//!
//! tokio_test::block_on(async {
//!     let session = Session::new("/tmp/where-to-download".into()).await.unwrap();
//!     let managed_torrent_handle = session.add_torrent(
//!        AddTorrent::from_url("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862"),
//!        None // options
//!     ).await.unwrap().into_handle().unwrap();
//!     managed_torrent_handle.wait_until_completed().await.unwrap();
//! })
//! ```
//!
//! # Overview
//! The main type to start off with is [`Session`].
//!
//! It also proved useful to use the [`Api`] when building the rtbit desktop app, as it provides
//! a facade that works with simple serializable types.
//!

#![warn(clippy::cast_possible_truncation)]

macro_rules! aframe {
    ($e:expr) => {{
        #[cfg(feature = "async-bt")]
        {
            async_backtrace::frame!($e)
        }
        #[cfg(not(feature = "async-bt"))]
        {
            $e
        }
    }};
}

#[macro_use]
mod stat_gen;

pub mod alt_speed;
pub mod anonymous;
pub mod api;
mod api_error;
#[cfg(feature = "rss")]
pub mod autobrr;
mod bitv;
mod bitv_factory;
pub mod category;
mod chunk_tracker;
mod create_torrent_file;
mod dht_utils;
mod error;
mod extract;
pub mod file_info;
mod file_ops;
#[cfg(feature = "http-api")]
pub mod http_api;
#[cfg(feature = "http-api-client")]
pub mod http_api_client;
#[cfg(any(feature = "http-api", feature = "http-api-client"))]
pub mod http_api_types;
mod ip_ranges;
pub mod limits;
mod listen;
pub mod log_ring;
pub mod log_scrub;
mod merge_streams;
mod mse_stream;
pub mod peer_client;
mod peer_connection;
mod peer_info_reader;
mod piece_tracker;
mod read_buf;
#[cfg(feature = "rss")]
pub mod rss;
mod safe_fetch;
mod session;
mod session_persistence;
pub use session_persistence::TorrentRateLimits;
pub use session_persistence::missing_report::{
    MissingFileReport, MissingFileStatus, MissingTorrentDiagnosis, MissingTorrentReport,
    report_missing_files,
};
pub mod session_stats;
pub mod spawn_utils;
pub mod tag;
#[cfg(feature = "rss")]
mod timestamp;

pub mod storage;
mod stream_connect;
mod torrent_state;
#[cfg(feature = "tracing-subscriber-utils")]
pub mod tracing_subscriber_config_utils;
mod type_aliases;
#[cfg(all(feature = "http-api", feature = "upnp-serve-adapter"))]
pub mod upnp_media_server;
#[cfg(all(feature = "http-api", feature = "upnp-serve-adapter"))]
pub mod upnp_server_adapter;
mod vectored_traits;
#[cfg(feature = "watch")]
pub mod watch;

pub use error::{Error, Result};

pub use api::Api;
pub use api_error::{ApiError, WithStatus, WithStatusError};
pub use create_torrent_file::{CreateTorrentOptions, CreateTorrentResult, create_torrent};
pub use dht;
pub use librtbit_core::spawn_utils::spawn as librtbit_spawn;
pub use limits::MixedModeAlgorithm;
pub use listen::{ListenerMode, ListenerOptions, PeerTransport};
pub use peer_connection::PeerConnectionOptions;
pub use session::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, CompletedTorrent, EncryptionMode,
    EventDetails, HookAction, ListOnlyResponse, OnCompleteHook, SUPPORTED_SCHEMES,
    SavedNetworkStatus, Session, SessionOptions, SessionPersistenceConfig, TorrentEvent,
};
pub use session::{BindLinkState, BindStatus, InterfaceInfo, list_interfaces};
pub use stream_connect::ConnectionOptions;
pub use torrent_state::{
    ManagedTorrent, ManagedTorrentShared, ManagedTorrentState, TorrentMetadata, TorrentStats,
    TorrentStatsState,
};
pub use type_aliases::FileInfos;

pub use buffers::*;
pub use clone_to_owned::CloneToOwned;
pub use librtbit_core::magnet::*;
pub use librtbit_core::peer_id::*;
pub use librtbit_core::torrent_metainfo::*;

#[cfg(test)]
mod tests;

/// The cargo version of librtbit.
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub const fn client_name_and_version() -> &'static str {
    concat!("rtbit ", env!("CARGO_PKG_VERSION"))
}

pub fn try_increase_nofile_limit() -> anyhow::Result<u64> {
    Ok(rlimit::increase_nofile_limit(1024 * 1024)?)
}
