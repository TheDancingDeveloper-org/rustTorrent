//! Protocol encryption (MSE/PE) mode matrix: initiator mode × receiver mode
//! between two in-process sessions, over TCP and over uTP.
//!
//! Every cell asserts its outcome from the sessions' MSE counters and from
//! whether the payload arrives. Deadlines are failure guards only.

use std::{net::Ipv4Addr, time::Duration};

use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use tempfile::TempDir;

use crate::{
    AddTorrent, AddTorrentOptions, ConnectionOptions, EncryptionMode, ListenerMode,
    ListenerOptions, Session, SessionOptions,
    session_stats::MseCountersSnapshot,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging, wait_until},
};

const GUARD: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Tcp,
    Utp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Plaintext BitTorrent from the start; no MSE attempted.
    Plain,
    /// MSE with an RC4 payload.
    Rc4,
    /// MSE attempted, refused, then one plaintext retry that works.
    Fallback,
    /// No connection is possible.
    Fail,
}

fn expected(initiator: EncryptionMode, receiver: EncryptionMode) -> Outcome {
    use EncryptionMode::*;
    match (initiator, receiver) {
        (Disabled, Required) | (Required, Disabled) => Outcome::Fail,
        (Disabled, _) => Outcome::Plain,
        (Prefer, Disabled) => Outcome::Fallback,
        (Prefer | Required, Prefer | Required) => Outcome::Rc4,
    }
}

fn mse(s: &Session) -> MseCountersSnapshot {
    s.stats_snapshot().mse
}

fn session_opts(
    transport: Transport,
    listen: bool,
    encryption: EncryptionMode,
    persistence_dir: &std::path::Path,
) -> SessionOptions {
    let mode = match transport {
        Transport::Tcp => ListenerMode::TcpOnly,
        Transport::Utp => ListenerMode::UtpOnly,
    };
    // A uTP-only client still needs a uTP socket to connect from.
    let listen = (listen || transport == Transport::Utp).then(|| ListenerOptions {
        mode,
        listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
        ..Default::default()
    });
    SessionOptions {
        disable_dht: true,
        disable_dht_persistence: true,
        disable_local_service_discovery: true,
        persistence: Some(crate::SessionPersistenceConfig::Json {
            folder: Some(persistence_dir.to_owned()),
        }),
        listen,
        connect: Some(ConnectionOptions {
            enable_tcp: transport == Transport::Tcp,
            ..Default::default()
        }),
        encryption,
        ..Default::default()
    }
}

async fn run_cell(
    transport: Transport,
    initiator: EncryptionMode,
    receiver: EncryptionMode,
    payload: &std::path::Path,
    torrent: &Bytes,
) -> anyhow::Result<()> {
    let outcome = expected(initiator, receiver);
    let tmp = TempDir::with_prefix("mse_matrix")?;

    // Receiver: seeds the payload in place.
    let seeder = Session::new_with_opts(
        tmp.path().join("seed"),
        session_opts(transport, true, receiver, &tmp.path().join("seed_state")),
    )
    .await
    .context("seeder session")?;
    let seed = seeder
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(payload.to_str().context("utf8")?.to_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("seeder handle")?;
    tokio::time::timeout(GUARD, seed.wait_until_completed())
        .await
        .context("seeder never finished checking")??;
    let seeder_addr = seeder.listen_addr().context("seeder listen addr")?;

    // Initiator: downloads from the seeder only.
    let leecher = Session::new_with_opts(
        tmp.path().join("leech"),
        session_opts(transport, false, initiator, &tmp.path().join("leech_state")),
    )
    .await
    .context("leecher session")?;
    let leech = leecher
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                initial_peers: Some(vec![seeder_addr]),
                output_folder: Some(tmp.path().join("leech_out").to_string_lossy().into()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("leecher handle")?;

    match outcome {
        Outcome::Plain | Outcome::Rc4 | Outcome::Fallback => {
            tokio::time::timeout(GUARD, leech.wait_until_completed())
                .await
                .context("download did not complete")??;
            let (l, s) = (mse(&leecher), mse(&seeder));
            match outcome {
                Outcome::Rc4 => {
                    ensure!(l.mse_out_ok >= 1, "leecher mse_out_ok: {l:?}");
                    ensure!(s.mse_in_ok >= 1, "seeder mse_in_ok: {s:?}");
                    ensure!(l.mse_out_fallback == 0, "unexpected fallback: {l:?}");
                }
                Outcome::Plain => {
                    ensure!(l.mse_out_ok == 0 && l.mse_out_fallback == 0, "{l:?}");
                    ensure!(s.mse_in_ok == 0, "{s:?}");
                }
                Outcome::Fallback => {
                    ensure!(l.mse_out_fallback >= 1, "leecher fallback: {l:?}");
                    ensure!(l.mse_out_ok == 0, "{l:?}");
                    ensure!(s.mse_in_ok == 0, "{s:?}");
                }
                Outcome::Fail => unreachable!(),
            }
            ensure!(
                l.mse_fail == 0 && s.mse_in_rejected_plain == 0,
                "{l:?} {s:?}"
            );
        }
        Outcome::Fail => {
            let (seeder_ref, leecher_ref) = (&seeder, &leecher);
            if initiator == EncryptionMode::Disabled {
                // Required receiver refuses the plaintext handshake.
                wait_until(
                    || {
                        let s = mse(seeder_ref);
                        if s.mse_in_rejected_plain >= 1 {
                            Ok(())
                        } else {
                            bail!("no plaintext rejection yet: {s:?}")
                        }
                    },
                    GUARD,
                )
                .await?;
            } else {
                // Required initiator never falls back; disabled receiver closes MSE.
                wait_until(
                    || {
                        let l = mse(leecher_ref);
                        if l.mse_fail >= 1 {
                            Ok(())
                        } else {
                            bail!("no MSE failure yet: {l:?}")
                        }
                    },
                    GUARD,
                )
                .await?;
            }
            let (l, s) = (mse(&leecher), mse(&seeder));
            ensure!(l.mse_out_ok == 0 && l.mse_out_fallback == 0, "{l:?}");
            ensure!(s.mse_in_ok == 0, "{s:?}");
            ensure!(
                leech.stats().progress_bytes == 0,
                "data arrived although no connection should be possible"
            );
            // A failed handshake is not misbehaviour: the peer is not banned.
            ensure!(!leecher.is_peer_banned(seeder_addr.ip()));
            ensure!(
                seeder.banned_peers().is_empty(),
                "seeder banned the initiator"
            );
        }
    }

    leecher.stop().await;
    seeder.stop().await;
    Ok(())
}

async fn run_matrix(transport: Transport) {
    setup_test_logging();
    let payload = create_default_random_dir_with_torrents(
        2,
        64 * 1024,
        Some(&format!("mse_matrix_{transport:?}")),
    );
    let torrent = crate::create_torrent(
        payload.path(),
        Default::default(),
        &crate::spawn_utils::BlockingSpawner::new(1),
    )
    .await
    .unwrap()
    .as_bytes()
    .unwrap();

    use EncryptionMode::*;
    let mut failures = Vec::new();
    for initiator in [Disabled, Prefer, Required] {
        for receiver in [Disabled, Prefer, Required] {
            if let Err(e) = run_cell(transport, initiator, receiver, payload.path(), &torrent).await
            {
                failures.push(format!(
                    "{transport:?} {initiator:?}→{receiver:?} (expected {:?}): {e:#}",
                    expected(initiator, receiver)
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "failed cells:\n{}",
        failures.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn mse_mode_matrix_tcp() {
    run_matrix(Transport::Tcp).await
}

#[tokio::test(flavor = "multi_thread")]
async fn mse_mode_matrix_utp() {
    run_matrix(Transport::Utp).await
}
