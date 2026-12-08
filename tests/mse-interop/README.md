# MSE/PE interop (rtbit x qBittorrent)

Checks rtbit's protocol encryption (MSE/PE) against a libtorrent-based client,
qBittorrent (`qbittorrent-nox`), in all nine mode pairs.

```sh
tests/mse-interop/run.sh                       # needs docker; builds ./Dockerfile
RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging tests/mse-interop/run.sh
tests/mse-interop/run.sh prefer:disabled       # only some rtbit:qbit cells
MSE_INTEROP_KEEP=1 tests/mse-interop/run.sh    # keep the work dir (pcaps, cell JSON)
```

Each cell starts a fresh rtbit (`--encryption <mode>`), sets qBittorrent's
`encryption` preference (WebUI API v2: 0 prefer, 1 require, 2 disable), and has
rtbit leech a 3 MiB torrent from the qBittorrent seeder. rtbit is always the
connecting side; peers are given directly (DHT, PeX, LSD, trackers off). A
tcpdump sidecar records rtbit's network namespace.

| rtbit \ qBittorrent | prefer | require | disable |
|---|---|---|---|
| **disabled** | plain, completes | stalls | plain, completes |
| **prefer** | MSE, completes | MSE, completes | MSE refused, plaintext fallback, completes |
| **required** | MSE, completes | MSE, completes | stalls, `mse_fail` |

Asserted per cell (`interop.py`, table `CELLS`):

1. Outcome: the torrent finishes and the file hash matches, or nothing arrives.
2. rtbit's `GET /stats` `mse` counters (`mse_out_ok`, `mse_out_fallback`,
   `mse_fail`; `mse_in_*` stay 0 because qBittorrent never connects in).
3. The pcap: where MSE is in play (`prefer`/`required` against a peer that
   takes it, and `required` against anything) `BitTorrent protocol` never
   appears on the wire. Plaintext cells must show it, which proves the capture
   works.

Deadlines (`MSE_INTEROP_DEADLINE`, default 180 s) only guard failures. The
"stalls" cells need a fixed window (`MSE_INTEROP_STALL_WINDOW`, default 20 s)
because absence cannot be observed any other way; `required` x `disable` also
waits for `mse_fail`.

The image references are pinned by digest in `run.sh` (qBittorrent 5.1.4, a
netshoot capture image, a Python driver image). Bump tag and digest together.

CI: `.github/workflows/mse-interop.yml` runs this on `merge_group` and
`workflow_dispatch` only, on `[self-hosted, linux, docker]`. It is not a
required check and has no `pull_request` trigger.
