//! Native autobrr: IRC announce listener, release filter engine and auto-add.
//!
//! The pieces, in the order a release flows through them:
//!
//! * [`irc`] keeps a connection to each configured IRC network and hands every
//!   channel message to the service.
//! * [`parse`] turns an announce line into a [`models::Release`] using the
//!   indexer definitions, and pulls resolution, source, codec and the rest out
//!   of the release name.
//! * [`filter`] decides, for every enabled filter, whether the release matches
//!   and records why it does not.
//! * [`service`] grabs matched releases (fetching the `.torrent` with the
//!   indexer's cookie, passkey or API key), adds them to the session with the
//!   filter's options, records every decision in [`db`] and publishes it on a
//!   live feed.

pub mod db;
pub mod filter;
pub mod irc;
pub mod models;
pub mod parse;
pub mod service;
