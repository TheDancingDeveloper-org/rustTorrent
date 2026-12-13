//! API-driven end-to-end tests for rtbit.
//!
//! Each test boots a real `rtbit` binary via HTTP API and verifies the full
//! download → extract → move → forget/delete flow, SIGKILL resume, and RSS.
//!
//! Run deterministic mode:
//!   cargo nextest run -p rtbit --test api_e2e
//!
//! Run with real Linux ISO torrents over the public swarm (opt-in, needs
//! internet; see docs/TESTING.md):
//!   RTBIT_E2E_LIVE_ISOS=1 cargo nextest run -p rtbit --test api_e2e \
//!     --run-ignored only -E 'test(live_iso)' --no-capture
#![cfg(target_os = "linux")]

mod harness;
mod test_download_flow;
mod test_live_iso;
mod test_rss;
mod test_sigkill_resume;
