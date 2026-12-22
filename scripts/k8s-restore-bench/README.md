# Restore benchmark on Kubernetes (attempt to reproduce #397 / #398)

Kit and results from an attempt to reproduce the startup blackout reported in
#397 and the HDD behaviour in #398. It compares the released `v0.2.0-beta.9`
against a candidate (main + the draft PRs for these issues) restoring a copy of
a real, deployed library. **It did not reproduce the blackout** (see Results).
The files are templates: replace the `<PLACEHOLDER>` values for your cluster.

## What was tested

Library under test: 155 saved torrents, about 1.4 TB of payload on an HDD pool
(mergerfs), session metadata about 8 MB, `RTBIT_FASTRESUME=true`, default
`concurrent_init_limit` (2), IPv4 only.

Builds (both from source with the release recipe: `rust:1.100-alpine`,
`--profile release-github`, web UI included):

- **baseline**: tag `v0.2.0-beta.9` (`bc7342e`)
- **candidate**: `main` + PR #399 (head `191924d`, API binds before restore) +
  PR #400 (`set_len_if_different`), merged with `CHANGELOG.md merge=union`

Safety:

- the session directory is **copied** to scratch; the live data is never opened
  for writing by the test
- the pod has a deny-all NetworkPolicy (no announces, no peers); DHT, TCP
  listen, LSD and UPnP are off
- run at the lowest CPU and I/O priority (`nice -n 19`, `ionice -c3`)
- a time box per run

Runs:

1. **Read-only** (`job-readonly.yaml`): payload mounted read-only and
   `RTBIT_STORAGE_READ_ONLY=true`. Writes are impossible. Read-only mode skips
   `set_len` and the session writes, so it cannot show #400's effect.
2. **Writable** (`job-writable.yaml`): payload mounted read-write, network
   still denied. A preflight (`preflight.yaml`, `rtbit diagnose missing`)
   confirmed no payload file was missing or the wrong size, so nothing could be
   created. The only change to payload is modification times from the same-size
   `set_len`, which a normal restart already causes. 20 min per build.

`harness.sh` starts one `rtbit server`, polls `/healthz` every 15 s and records
time until the API answers, torrents logged as added, initial checks logged as
finished, and bytes read (from `/proc/<pid>/io`). Order was baseline first, so
the candidate may have warmer metadata caches.

## Results

| | baseline | candidate |
|---|---|---|
| API answered (first 15 s sample) | 15 s | 15 s |
| torrents added back | 155/155 by 15 s | 155/155 by 15 s |
| checks finished at 5 min (writable) | 54/155 | 58/155 |
| checks finished at 10 min (writable) | 96/155 | 102/155 |
| all 155 checks finished (writable) | about 20 min | about 20 min |
| read from disk, writable run | about 9.4 GB | about 8.8 GB |
| checks finished at 15 min (read-only) | 132/155 | 141/155 |

Raw samples: `results-readonly.txt`, `results-writable.txt` (columns: seconds,
API up, torrents listed (unreliable, always 0), added log lines, check log
lines, MB read).

## Conclusions and limits

- The 14 min 33 s API blackout reported in #397 was **not** reproduced, even on
  the baseline with writable payload. Here the baseline restores every torrent
  in under 15 s.
- No measurable benefit from the PRs on this library: differences are within
  noise (single runs, shared pool, run order, 15 s sampling).
- Differences from the reporter's setup that may matter: 443 vs 155 torrents,
  4x18 TB RAID5 + dm-crypt + Btrfs vs a mergerfs pool, file counts per torrent,
  RAM and page-cache state, concurrent load.
- Throughput here is throttled by design (lowest I/O priority), so the check
  rate is not a measure of real restore speed.

Follow-up ideas: a synthetic library of about 450 multi-file torrents on a
rotational pool; an HDD scenario in `benchv2`.
