# benchv2 uTP benchmarks

Two benchmarks for rtbit's uTP transport (`--peer-transport utp`), run with
docker. They sit beside the main benchv2 orchestrator (`../run.sh`), which
compares rtbit with qBittorrent over TCP; these compare rtbit with itself.

```sh
benchv2/utp/run.sh                 # throughput, then ledbat; builds ./Dockerfile
benchv2/utp/run.sh throughput
benchv2/utp/run.sh ledbat
RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging UTP_BENCH_MIB=2048 benchv2/utp/run.sh
```

Results (JSON) are written to `benchv2/utp/results/` (git-ignored).

## throughput

Two rtbit containers on an unshaped docker bridge, MSE off. The leecher
downloads a `UTP_BENCH_MIB` (default 1024) MiB payload from the seeder, once
with both on `tcp`, once with both on `utp`. Reports MB/s from first byte to
finish and the uTP/TCP ratio. It also checks that the live peer used the
transport under test. No pass/fail threshold: the numbers are for tracking.

## ledbat

LEDBAT sanity check (BEP 29): uTP must yield to TCP on a full link.

1. The seeder's egress is shaped with `tc tbf` to `LINK_MBIT` (default 20)
   Mbit/s with a ~200 ms queue (netshoot sidecar with `NET_ADMIN`).
2. uTP alone is measured over `LEDBAT_WINDOW` (default 20) s. It must use at
   least half the link, or the run cannot judge back-off.
3. An iperf3 TCP flow then runs seeder -> leecher through the same egress, and
   uTP is measured again.

Fails when uTP keeps more than `LEDBAT_MAX_SHARE` (default 0.5) of its
alone-rate beside the TCP flow, or the TCP flow gets less than half the link.

Images are pinned by digest in `run.sh` (netshoot, Python).
