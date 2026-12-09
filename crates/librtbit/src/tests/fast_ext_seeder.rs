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
//! only that chunk may be requested again (WI-5335).

use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use librtbit_core::{Id20, lengths::Lengths};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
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
    /// Pieces of 4 chunks; reject chunk `MID_REJECT.1` of piece
    /// `MID_REJECT.0` once.
    OneMidPiece,
}

/// (piece index, chunk offset) rejected once in `Reject::OneMidPiece` mode.
const MID_REJECT: (u32, u32) = (1, 2 * CHUNK);

impl Reject {
    fn piece_length(self) -> u32 {
        match self {
            Reject::OneMidPiece => 4 * CHUNK,
            _ => CHUNK,
        }
    }
}

/// Requests the seeder received, counted per (piece index, chunk offset).
type RequestCounts = Arc<Mutex<HashMap<(u32, u32), u32>>>;

#[derive(Clone, Copy, Debug)]
enum Announce {
    HaveAll,
    FullBitfield,
}

const MSG_UNCHOKE: u8 = 1;
const MSG_BITFIELD: u8 = 5;
const MSG_REQUEST: u8 = 6;
const MSG_PIECE: u8 = 7;
const MSG_HAVE_ALL: u8 = 0x0E;
const MSG_REJECT_REQUEST: u8 = 0x10;

async fn write_msg(s: &mut TcpStream, id: u8, body: &[u8]) -> anyhow::Result<()> {
    let len = u32::try_from(body.len() + 1)?;
    s.write_all(&len.to_be_bytes()).await?;
    s.write_u8(id).await?;
    s.write_all(body).await?;
    Ok(())
}

async fn serve_peer(
    mut s: TcpStream,
    info_hash: Id20,
    payload: Arc<Vec<u8>>,
    lengths: Lengths,
    announce: Announce,
    reject: Reject,
    counts: RequestCounts,
) -> anyhow::Result<()> {
    let piece_length = reject.piece_length();
    let mut rejected = HashSet::new();
    let mut hs = [0u8; 68];
    s.read_exact(&mut hs).await?;
    anyhow::ensure!(&hs[28..48] == info_hash.0.as_slice(), "wrong info hash");

    // Fast Extension only: no extended messaging, no DHT.
    let mut reply = [0u8; 68];
    reply[0] = 19;
    reply[1..20].copy_from_slice(b"BitTorrent protocol");
    reply[20..28].copy_from_slice(&(1u64 << 2).to_be_bytes());
    reply[28..48].copy_from_slice(&info_hash.0);
    reply[48..68].copy_from_slice(b"-FX0001-fastextseedr");
    s.write_all(&reply).await?;

    match announce {
        Announce::HaveAll => write_msg(&mut s, MSG_HAVE_ALL, &[]).await?,
        Announce::FullBitfield => {
            let bf = crate::torrent_state::live::make_full_piece_bitfield(&lengths);
            write_msg(&mut s, MSG_BITFIELD, bf.as_raw_slice()).await?
        }
    }
    write_msg(&mut s, MSG_UNCHOKE, &[]).await?;

    loop {
        let len = s.read_u32().await? as usize;
        if len == 0 {
            continue;
        }
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).await?;
        if body[0] != MSG_REQUEST {
            continue;
        }
        let index = u32::from_be_bytes(body[1..5].try_into()?);
        let begin = u32::from_be_bytes(body[5..9].try_into()?);
        let length = u32::from_be_bytes(body[9..13].try_into()?);
        *counts
            .lock()
            .expect("request counts lock")
            .entry((index, begin))
            .or_default() += 1;
        let do_reject = match reject {
            Reject::None => false,
            Reject::FirstPerPiece => rejected.insert(index),
            Reject::OneMidPiece => (index, begin) == MID_REJECT && rejected.insert(index),
        };
        if do_reject {
            write_msg(&mut s, MSG_REJECT_REQUEST, &body[1..13]).await?;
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
        write_msg(&mut s, MSG_PIECE, &out).await?;
    }
}

async fn download_from(announce: Announce, reject: Reject) -> anyhow::Result<RequestCounts> {
    setup_test_logging();
    let piece_length = reject.piece_length();
    let file_size = PIECES * piece_length as usize - 1000;
    let counts = RequestCounts::default();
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

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let seeder_addr = listener.local_addr()?;
    let payload = Arc::new(payload);
    let seeder = tokio::spawn({
        let payload = payload.clone();
        let counts = counts.clone();
        async move {
            loop {
                let Ok((s, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve_peer(
                    s,
                    info_hash,
                    payload.clone(),
                    lengths,
                    announce,
                    reject,
                    counts.clone(),
                ));
            }
        }
    });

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
                initial_peers: Some(vec![seeder_addr]),
                output_folder: Some(out_dir.to_string_lossy().into()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("leecher handle")?;

    tokio::time::timeout(GUARD, leech.wait_until_completed())
        .await
        .with_context(|| format!("{announce:?}: download did not complete"))??;
    leecher.stop().await;
    seeder.abort();

    let got = std::fs::read(out_dir.join("payload.bin"))?;
    anyhow::ensure!(got == *payload, "downloaded bytes differ");
    Ok(counts)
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
    let counts = download_from(Announce::HaveAll, Reject::OneMidPiece)
        .await
        .unwrap();
    let counts = counts.lock().expect("request counts lock");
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
