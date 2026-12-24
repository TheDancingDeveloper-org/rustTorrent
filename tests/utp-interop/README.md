# uTP interop (rtbit x qBittorrent, Transmission)

Checks rtbit's uTP transport (BEP 29, `--peer-transport utp`) and MSE over uTP
against libtorrent (qBittorrent, `qbittorrent-nox`) and Transmission.

```sh
tests/utp-interop/run.sh                        # needs docker; builds ./Dockerfile
RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging tests/utp-interop/run.sh
tests/utp-interop/run.sh transmission:seed:required   # only some peer:direction:mse cells
UTP_INTEROP_KEEP=1 tests/utp-interop/run.sh     # keep the work dir (pcaps, cell JSON)
```

Cells: peer (`qbit`, `transmission`) x direction x MSE mode (`prefer`,
`required`, set on both sides), eight in all.

- `leech`: the peer seeds a 3 MiB payload; rtbit dials it (`initial_peers`).
- `seed`: rtbit seeds from a pre-filled folder; the peer finds rtbit through a
  one-peer tracker (`interop.py tracker`) and dials in. Transmission has no RPC
  to add a peer, hence the tracker.

Both sides are uTP only: rtbit `RTBIT_PEER_TRANSPORT=utp`, qBittorrent
`bittorrent_protocol=2`, Transmission `tcp-enabled=false` (settings.json).
Every cell starts fresh containers (tracker, peer, rtbit, tcpdump sidecar).

Asserted per cell:

1. The transfer finishes and the file hash matches on the receiving side.
2. rtbit `GET /stats`: no TCP connection attempts; at least one successful
   outgoing uTP connect when leeching; `mse_out_ok` (leech) or `mse_in_ok`
   (seed) at least 1; `mse_out_fallback` 0; when seeding, uploaded bytes at
   least the payload.
3. The pcap: `BitTorrent protocol` never on the wire (except `qbit` in `prefer`:
   libtorrent dials a new peer in plaintext first, so `mse_in_ok` is not required
   there either), no TCP SYN-ACK on a
   BitTorrent port (4240, 6881, 51413), at least 100 UDP packets on them.

`interop.py` imports the bencode, payload and qBittorrent helpers from
`tests/mse-interop/interop.py` (mounted at `/lib/mse_interop.py`).

Images are pinned by digest in `run.sh` (qBittorrent 5.1.4, Transmission
4.0.6, netshoot, Python). Bump tag and digest together.

CI: `.github/workflows/utp-interop.yml`, `merge_group` and `workflow_dispatch`
only, on `[self-hosted, linux, docker]`. Not a required check.
