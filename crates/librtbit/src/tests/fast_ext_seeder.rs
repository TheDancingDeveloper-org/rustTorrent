//! A complete seeder that announces itself with BEP 6 `HaveAll` (what
//! libtorrent-based clients send) must be downloaded from, the same as one
//! that sends a full `Bitfield` (WI-5318).
//!
//! The seeder is a minimal raw-TCP peer: it answers the handshake with the
//! Fast Extension bit set, sends its availability and `Unchoke`, then serves
//! every `Request` from the payload in memory. In reject mode it answers the
//! first `Request` for each piece with a BEP 6 `RejectRequest` and serves
//! later ones (WI-5320). In mid-piece reject mode the pieces hold several
//! chunks and the seeder rejects one chunk in the middle of one piece once;
//! only that chunk may be requested again (WI-5335). A chunk the same peer
//! rejects `MAX_CHUNK_REJECTS` times gives its piece back to the queue; a
//! reject followed by a choke is re-asked only after the unchoke; a piece
//! held by a peer that rejected and then choked us is stolen by another
//! seeder (WI-5352).

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use librtbit_core::{Id20, lengths::Lengths};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp::OwnedWriteHalf},
    sync::Notify,
};

use crate::{
    AddTorrent, AddTorrentOptions, ConnectionOptions, CreateTorrentOptions, EncryptionMode,
    Session, SessionOptions, tests::test_util::setup_test_logging,
};

const GUARD: Duration = Duration::from_secs(30);
const CHUNK: u32 = 16384;
// 7 pieces: the last bitfield byte has one spare bit.
const PIECES: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reject {
    None,
    /// Reject the first request for each piece (one chunk per piece).
    FirstPerPiece,
    /// Reject chunk `MID_REJECT.1` of piece `MID_REJECT.0` the first `n`
    /// times it is asked for.
    Mid(u32),
    /// Choke, then reject `MID_REJECT` once; unchoke after `CHOKE_FOR`.
    MidThenChoke,
    /// Choke, then reject `MID_REJECT` once, and never unchoke again.
    MidThenChokeForever,
}

/// (piece index, chunk offset) rejected in the `Mid*` modes.
const MID_REJECT: (u32, u32) = (1, 2 * CHUNK);
/// Pieces of 4 chunks for the mid-piece reject tests.
const MID_PIECE_LENGTH: u32 = 4 * CHUNK;
/// How long `Reject::MidThenChoke` keeps the leecher choked.
const CHOKE_FOR: Duration = Duration::from_millis(200);

/// What one seeder saw.
#[derive(Default, Debug)]
struct SeederLog {
    /// Requests received, per (piece index, chunk offset).
    counts: HashMap<(u32, u32), u32>,
    /// Requests for `MID_REJECT` that arrived while the leecher was choked.
    mid_while_choked: u32,
}

type Log = Arc<Mutex<SeederLog>>;

#[derive(Clone, Debug)]
enum Announce {
    HaveAll,
    FullBitfield,
    /// A bitfield holding only this piece.
    Only(u32),
    /// A bitfield holding every piece but this one; `Have` for it follows
    /// once the notify fires.
    AllBut(u32, Arc<Notify>),
}

#[derive(Clone, Debug)]
struct Seeder {
    announce: Announce,
    reject: Reject,
    /// Fired after this seeder sends its first reject.
    on_reject: Option<Arc<Notify>>,
}

impl Seeder {
    fn new(announce: Announce, reject: Reject) -> Self {
        Self {
            announce,
            reject,
            on_reject: None,
        }
    }
}

const MSG_CHOKE: u8 = 0;
const MSG_UNCHOKE: u8 = 1;
const MSG_HAVE: u8 = 4;
const MSG_BITFIELD: u8 = 5;
const MSG_REQUEST: u8 = 6;
const MSG_PIECE: u8 = 7;
const MSG_HAVE_ALL: u8 = 0x0E;
const MSG_REJECT_REQUEST: u8 = 0x10;

async fn write_msg(s: &mut OwnedWriteHalf, id: u8, body: &[u8]) -> anyhow::Result<()> {
    let len = u32::try_from(body.len() + 1)?;
    s.write_all(&len.to_be_bytes()).await?;
    s.write_u8(id).await?;
    s.write_all(body).await?;
    Ok(())
}

fn bitfield(lengths: &Lengths, has: impl Fn(u32) -> bool) -> Vec<u8> {
    let mut bf = crate::torrent_state::live::make_piece_bitfield(lengths);
    for i in 0..lengths.total_pieces() {
        bf.set(i as usize, has(i));
    }
    bf.as_raw_slice().to_vec()
}

async fn serve_peer(
    s: TcpStream,
    info_hash: Id20,
    payload: Arc<Vec<u8>>,
    lengths: Lengths,
    seeder: Seeder,
    log: Log,
) -> anyhow::Result<()> {
    let piece_length = lengths.default_piece_length();
    let (mut r, w) = s.into_split();
    let w = Arc::new(tokio::sync::Mutex::new(w));
    let choked = Arc::new(AtomicBool::new(false));
    let mut rejected_pieces = std::collections::HashSet::new();
    let mut mid_rejects = 0u32;
    let mut hs = [0u8; 68];
    r.read_exact(&mut hs).await?;
    anyhow::ensure!(&hs[28..48] == info_hash.0.as_slice(), "wrong info hash");

    // Fast Extension only: no extended messaging, no DHT.
    let mut reply = [0u8; 68];
    reply[0] = 19;
    reply[1..20].copy_from_slice(b"BitTorrent protocol");
    reply[20..28].copy_from_slice(&(1u64 << 2).to_be_bytes());
    reply[28..48].copy_from_slice(&info_hash.0);
    reply[48..68].copy_from_slice(b"-FX0001-fastextseedr");
    {
        let shared_w = w.clone();
        let mut w = w.lock().await;
        w.write_all(&reply).await?;
        match &seeder.announce {
            Announce::HaveAll => write_msg(&mut w, MSG_HAVE_ALL, &[]).await?,
            Announce::FullBitfield => {
                write_msg(&mut w, MSG_BITFIELD, &bitfield(&lengths, |_| true)).await?
            }
            Announce::Only(p) => {
                write_msg(&mut w, MSG_BITFIELD, &bitfield(&lengths, |i| i == *p)).await?
            }
            Announce::AllBut(p, later) => {
                write_msg(&mut w, MSG_BITFIELD, &bitfield(&lengths, |i| i != *p)).await?;
                let (p, later, w) = (*p, later.clone(), shared_w.clone());
                tokio::spawn(async move {
                    later.notified().await;
                    let mut w = w.lock().await;
                    write_msg(&mut w, MSG_HAVE, &p.to_be_bytes()).await
                });
            }
        }
        write_msg(&mut w, MSG_UNCHOKE, &[]).await?;
    }

    loop {
        let len = r.read_u32().await? as usize;
        if len == 0 {
            continue;
        }
        let mut body = vec![0u8; len];
        r.read_exact(&mut body).await?;
        if body[0] != MSG_REQUEST {
            continue;
        }
        let index = u32::from_be_bytes(body[1..5].try_into()?);
        let begin = u32::from_be_bytes(body[5..9].try_into()?);
        let length = u32::from_be_bytes(body[9..13].try_into()?);
        let is_mid = (index, begin) == MID_REJECT;
        {
            let mut log = log.lock().expect("seeder log lock");
            *log.counts.entry((index, begin)).or_default() += 1;
            if is_mid && choked.load(Ordering::SeqCst) {
                log.mid_while_choked += 1;
            }
        }
        let do_reject = match seeder.reject {
            Reject::None => false,
            Reject::FirstPerPiece => rejected_pieces.insert(index),
            Reject::Mid(n) => is_mid && mid_rejects < n,
            Reject::MidThenChoke | Reject::MidThenChokeForever => is_mid && mid_rejects < 1,
        };
        let mut w_guard = w.lock().await;
        if do_reject {
            if is_mid {
                mid_rejects += 1;
            }
            if matches!(
                seeder.reject,
                Reject::MidThenChoke | Reject::MidThenChokeForever
            ) {
                // Choke first, so the leecher has seen the choke by the time
                // it handles the reject.
                choked.store(true, Ordering::SeqCst);
                write_msg(&mut w_guard, MSG_CHOKE, &[]).await?;
            }
            write_msg(&mut w_guard, MSG_REJECT_REQUEST, &body[1..13]).await?;
            if let Some(n) = &seeder.on_reject {
                n.notify_one();
            }
            if seeder.reject == Reject::MidThenChoke {
                let (w, choked) = (w.clone(), choked.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(CHOKE_FOR).await;
                    let mut w = w.lock().await;
                    choked.store(false, Ordering::SeqCst);
                    write_msg(&mut w, MSG_UNCHOKE, &[]).await
                });
            }
            continue;
        }
        let start = index as usize * piece_length as usize + begin as usize;
        let block = payload
            .get(start..start + length as usize)
            .context("request out of range")?;
        let mut out = Vec::with_capacity(8 + block.len());
        out.extend_from_slice(&index.to_be_bytes());
        out.extend_from_slice(&begin.to_be_bytes());
        out.extend_from_slice(block);
        write_msg(&mut w_guard, MSG_PIECE, &out).await?;
    }
}

async fn download_from(announce: Announce, reject: Reject) -> anyhow::Result<SeederLog> {
    let piece_length = match reject {
        Reject::None | Reject::FirstPerPiece => CHUNK,
        _ => MID_PIECE_LENGTH,
    };
    let mut logs = download_from_seeders(piece_length, vec![Seeder::new(announce, reject)]).await?;
    Ok(logs.remove(0))
}

/// Download a `PIECES`-piece torrent from the given seeders and return what
/// each one saw.
async fn download_from_seeders(
    piece_length: u32,
    seeders: Vec<Seeder>,
) -> anyhow::Result<Vec<SeederLog>> {
    run_seeders(piece_length, seeders, None).await
}

/// Like `download_from_seeders`, but with `run_for` set it only lets the
/// leecher run that long and does not require the download to complete.
async fn run_seeders(
    piece_length: u32,
    seeders: Vec<Seeder>,
    run_for: Option<Duration>,
) -> anyhow::Result<Vec<SeederLog>> {
    setup_test_logging();
    let file_size = PIECES * piece_length as usize - 1000;
    let tmp = TempDir::with_prefix("fast_ext_seeder")?;
    let src = tmp.path().join("payload.bin");
    let payload: Vec<u8> = (0..file_size)
        .map(|i| u8::try_from(i * 31 % 251).expect("a value mod 251 fits in u8"))
        .collect();
    std::fs::write(&src, &payload)?;

    let torrent = crate::create_torrent(
        &src,
        CreateTorrentOptions {
            piece_length: Some(piece_length),
            ..Default::default()
        },
        &crate::spawn_utils::BlockingSpawner::new(1),
    )
    .await?;
    let info_hash = torrent.info_hash();
    let lengths = Lengths::new(file_size as u64, piece_length)?;
    assert_eq!(lengths.total_pieces() as usize, PIECES);

    let payload = Arc::new(payload);
    let mut addrs = Vec::new();
    let mut logs = Vec::new();
    let mut tasks = Vec::new();
    for seeder in seeders {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        addrs.push(listener.local_addr()?);
        let log = Log::default();
        logs.push(log.clone());
        let payload = payload.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                let Ok((s, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve_peer(
                    s,
                    info_hash,
                    payload.clone(),
                    lengths,
                    seeder.clone(),
                    log.clone(),
                ));
            }
        }));
    }

    let leecher = Session::new_with_opts(
        tmp.path().join("leech"),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_local_service_discovery: true,
            persistence: None,
            listen: None,
            connect: Some(ConnectionOptions {
                enable_tcp: true,
                ..Default::default()
            }),
            encryption: EncryptionMode::Disabled,
            ..Default::default()
        },
    )
    .await
    .context("leecher session")?;
    let out_dir = tmp.path().join("out");
    let leech = leecher
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent.as_bytes()?),
            Some(AddTorrentOptions {
                overwrite: true,
                initial_peers: Some(addrs),
                output_folder: Some(out_dir.to_string_lossy().into()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("leecher handle")?;

    if let Some(d) = run_for {
        let done = tokio::time::timeout(d, leech.wait_until_completed()).await;
        anyhow::ensure!(
            done.is_err(),
            "the download completed despite the rejecting seeder"
        );
        leecher.stop().await;
        for t in tasks {
            t.abort();
        }
    } else {
        tokio::time::timeout(GUARD, leech.wait_until_completed())
            .await
            .context("download did not complete")??;
        leecher.stop().await;
        for t in tasks {
            t.abort();
        }

        let got = std::fs::read(out_dir.join("payload.bin"))?;
        anyhow::ensure!(got == *payload, "downloaded bytes differ");
    }
    Ok(logs
        .into_iter()
        .map(|l| std::mem::take(&mut *l.lock().expect("seeder log lock")))
        .collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_from_have_all_seeder() {
    download_from(Announce::HaveAll, Reject::None)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_from_full_bitfield_seeder() {
    download_from(Announce::FullBitfield, Reject::None)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_after_seeder_rejects_first_requests() {
    download_from(Announce::HaveAll, Reject::FirstPerPiece)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_piece_reject_requeues_only_the_rejected_chunk() {
    let log = download_from(Announce::HaveAll, Reject::Mid(1))
        .await
        .unwrap();
    let counts = &log.counts;
    assert_eq!(
        counts.get(&MID_REJECT),
        Some(&2),
        "the rejected chunk is requested again exactly once: {counts:?}"
    );
    let repeated: Vec<_> = counts
        .iter()
        .filter(|(k, n)| **k != MID_REJECT && **n > 1)
        .collect();
    assert!(
        repeated.is_empty(),
        "chunks other than the rejected one were requested again: {repeated:?}"
    );
}

/// A peer that stays unchoked but keeps rejecting one chunk: after
/// `MAX_CHUNK_REJECTS` rejects the piece goes back to the queue. The chunks
/// already received are kept, so the next reservation asks only for the
/// rejected one (WI-5352).
#[tokio::test(flavor = "multi_thread")]
async fn repeated_rejects_release_the_piece() {
    use crate::torrent_state::live::peer_handler::MAX_CHUNK_REJECTS;
    let log = download_from(Announce::HaveAll, Reject::Mid(MAX_CHUNK_REJECTS))
        .await
        .unwrap();
    let counts = &log.counts;
    assert_eq!(
        counts.get(&MID_REJECT),
        Some(&(MAX_CHUNK_REJECTS + 1)),
        "{counts:?}"
    );
    for begin in (0..MID_PIECE_LENGTH).step_by(CHUNK as usize) {
        if (MID_REJECT.0, begin) == MID_REJECT {
            continue;
        }
        assert_eq!(
            counts.get(&(MID_REJECT.0, begin)),
            Some(&1),
            "received chunks of the released piece were fetched again: {counts:?}"
        );
    }
    let other: Vec<_> = counts
        .iter()
        .filter(|((index, _), n)| *index != MID_REJECT.0 && **n > 1)
        .collect();
    assert!(
        other.is_empty(),
        "other pieces were re-requested: {other:?}"
    );
}

/// A reject followed by a choke: the chunk is re-requested only once the
/// peer unchokes us, and only that chunk (WI-5352, WI-5335 logic).
#[tokio::test(flavor = "multi_thread")]
async fn reject_then_choke_requeues_after_unchoke() {
    let log = download_from(Announce::HaveAll, Reject::MidThenChoke)
        .await
        .unwrap();
    let counts = &log.counts;
    assert_eq!(counts.get(&MID_REJECT), Some(&2), "{counts:?}");
    assert_eq!(
        log.mid_while_choked, 0,
        "the rejected chunk was re-requested while choked: {log:?}"
    );
    let repeated: Vec<_> = counts
        .iter()
        .filter(|(k, n)| **k != MID_REJECT && **n > 1)
        .collect();
    assert!(repeated.is_empty(), "{repeated:?}");
}

/// A reject followed by a choke that never lifts: the piece stays reserved
/// by the choking peer until another seeder, which gains the piece later,
/// steals it and completes the download (WI-5352, WI-5335 logic).
#[tokio::test(flavor = "multi_thread")]
async fn reject_then_steal_completes_from_another_peer() {
    let rejected = Arc::new(Notify::new());
    let holder = Seeder {
        announce: Announce::Only(MID_REJECT.0),
        reject: Reject::MidThenChokeForever,
        on_reject: Some(rejected.clone()),
    };
    let thief = Seeder::new(Announce::AllBut(MID_REJECT.0, rejected), Reject::None);
    let logs = download_from_seeders(MID_PIECE_LENGTH, vec![holder, thief])
        .await
        .unwrap();
    let (holder, thief) = (&logs[0], &logs[1]);
    assert_eq!(
        holder.counts.get(&MID_REJECT),
        Some(&1),
        "the choking peer is not asked again: {holder:?}"
    );
    assert_eq!(
        thief.counts.get(&MID_REJECT),
        Some(&1),
        "the other peer fetched the stolen piece: {thief:?}"
    );
}

/// A single seeder that rejects one chunk forever: the piece is released
/// after every `MAX_CHUNK_REJECTS` rejects, but the chunks already received
/// are never fetched again, and the releasing peer waits out a cooldown
/// before it takes the piece back, so the rejected chunk is not re-asked
/// every round trip (WI-5352 review note a).
#[tokio::test(flavor = "multi_thread")]
async fn always_rejecting_seeder_does_not_refetch_received_chunks() {
    use crate::torrent_state::live::peer_handler::{MAX_CHUNK_REJECTS, REJECT_RELEASE_COOLDOWN};
    let run_for = Duration::from_secs(5);
    let logs = run_seeders(
        MID_PIECE_LENGTH,
        vec![Seeder::new(Announce::HaveAll, Reject::Mid(u32::MAX))],
        Some(run_for),
    )
    .await
    .unwrap();
    let counts = &logs[0].counts;
    let refetched: Vec<_> = counts
        .iter()
        .filter(|(k, n)| **k != MID_REJECT && **n > 1)
        .collect();
    assert!(
        refetched.is_empty(),
        "received chunks were fetched again: {counts:?}"
    );
    let mid = counts.get(&MID_REJECT).copied().unwrap_or(0);
    let rounds =
        1 + u32::try_from(run_for.as_millis() / REJECT_RELEASE_COOLDOWN.as_millis()).unwrap();
    assert!(
        mid >= MAX_CHUNK_REJECTS && mid <= MAX_CHUNK_REJECTS * rounds,
        "the rejected chunk was asked {mid} times in {run_for:?}"
    );
}
