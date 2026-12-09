pub mod bep44_crypto;
mod bprotocol;
mod dht;
mod error;
pub mod mutable_item_store;
mod peer_store;
mod persistence;
mod routing_table;
mod timestamp;
mod utils;

use std::sync::Arc;
use std::time::Duration;

pub use error::{Error, Result};

pub use crate::dht::DhtStats;
pub use crate::dht::{DhtConfig, DhtState, RequestPeersStream};
pub use librtbit_core::hash_id::Id20;
pub use persistence::{PersistentDht, PersistentDhtConfig};
pub use timestamp::format_rfc3339;

/// Parse a bencoded DHT packet. Exposed for parser hardening and fuzzing.
pub fn deserialize_message(buf: &[u8]) -> anyhow::Result<()> {
    bprotocol::deserialize_message::<buffers::ByteBuf<'_>>(buf).map(|_| ())
}

pub type Dht = Arc<DhtState>;

// How long do we wait for a response from a DHT node.
pub(crate) const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
// TODO: Not sure if we should re-query tbh.
pub(crate) const REQUERY_INTERVAL: Duration = Duration::from_secs(60);
// After how long we consider a routing table node questionable.
pub(crate) const INACTIVITY_TIMEOUT: Duration = Duration::from_mins(15);

pub struct DhtBuilder {}

impl DhtBuilder {
    #[expect(
        clippy::new_ret_no_self,
        reason = "async constructor that returns the shared `Dht` handle rather than `DhtBuilder`"
    )]
    pub async fn new() -> crate::Result<Dht> {
        DhtState::new().await
    }

    pub async fn with_config(config: DhtConfig<'_>) -> crate::Result<Dht> {
        DhtState::with_config(config).await
    }
}

pub static DHT_BOOTSTRAP: &[&str] = &["dht.transmissionbt.com:6881", "dht.libtorrent.org:25401"];
