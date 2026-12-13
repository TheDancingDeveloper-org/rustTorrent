#!/usr/bin/env bash
# benchv2 uTP benchmarks (needs docker):
#   1. throughput: rtbit -> rtbit on an unshaped docker bridge, TCP then uTP
#   2. ledbat:     uTP on a shaped link must back off when a TCP flow competes
#
#   benchv2/utp/run.sh                    # both; builds ./Dockerfile
#   benchv2/utp/run.sh throughput         # or: ledbat
#   RTBIT_IMAGE=... UTP_BENCH_MIB=2048 LINK_MBIT=50 benchv2/utp/run.sh
#
# Results (JSON) land in benchv2/utp/results/. See README.md.
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$dir/../.." && pwd)

NETSHOOT_IMAGE=${NETSHOOT_IMAGE:-docker.io/nicolaka/netshoot:v0.13@sha256:a20c2531bf35436ed3766cd6cfe89d352b050ccc4d7005ce6400adf97503da1b}
DRIVER_IMAGE=${DRIVER_IMAGE:-docker.io/library/python:3.12-alpine@sha256:f78d4aeebc7903c6a445e7480e2d765dc0f67e6d235564e66f1f556172e60612}
MIB=${UTP_BENCH_MIB:-1024}
LINK_MBIT=${LINK_MBIT:-20}
LEDBAT_WINDOW=${LEDBAT_WINDOW:-20}

uid=$(id -u)
gid=$(id -g)
name=${UTP_BENCH_PROJECT:-utp-bench-$$}
work=$(mktemp -d "${TMPDIR:-/tmp}/utp-bench.XXXXXX")
results="$dir/results"
mkdir -p "$results"
net="$name"
seeder="$name-seeder"
leecher="$name-leecher"
side_s="$name-shape"
side_l="$name-iperf"

driver() {
  docker run --rm --network "$net" --user "$uid:$gid" \
    -v "$dir/bench.py:/bench.py:ro" -v "$work:/work" \
    -e SEEDER_HOST="$seeder" -e LEECHER_HOST="$leecher" \
    -e LINK_MBIT="$LINK_MBIT" -e LEDBAT_WINDOW="$LEDBAT_WINDOW" \
    -e LEDBAT_MAX_SHARE="${LEDBAT_MAX_SHARE:-0.5}" \
    "$DRIVER_IMAGE" python3 -I /bench.py "$@"
}

stop_pair() { docker rm --force "$side_s" "$side_l" "$seeder" "$leecher" >/dev/null 2>&1 || true; }
cleanup() {
  stop_pair
  docker network rm "$net" >/dev/null 2>&1 || true
  docker run --rm -v "$work:/w" --entrypoint chown "$NETSHOOT_IMAGE" -R "$uid:$gid" /w >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

if [ -z "${RTBIT_IMAGE:-}" ]; then
  RTBIT_IMAGE="rtbit-utp-bench:local"
  echo "building $RTBIT_IMAGE from $repo/Dockerfile"
  docker build --quiet --tag "$RTBIT_IMAGE" --file "$repo/Dockerfile" "$repo" >/dev/null
fi

start_pair() { # <transport> <payload name>
  local transport=$1 payload=$2
  stop_pair
  rm -rf "$work/seed" "$work/leech" "$work/ledbat-start-tcp"
  mkdir -p "$work/seed" "$work/leech"
  ln "$work/$payload.bin" "$work/seed/$payload.bin" 2>/dev/null || cp "$work/$payload.bin" "$work/seed/"
  for c in "$seeder:$work/seed" "$leecher:$work/leech"; do
    docker run --detach --name "${c%%:*}" --network "$net" \
      -e PUID="$uid" -e PGID="$gid" \
      -e RTBIT_PEER_TRANSPORT="$transport" -e RTBIT_ENCRYPTION=disabled \
      -e RTBIT_HTTP_API_LISTEN_ADDR=0.0.0.0:3030 -e RTBIT_HTTP_BASIC_AUTH_USERPASS=bench:utp-bench \
      -e RTBIT_LISTEN_PORT=4240 \
      -e RTBIT_DHT_DISABLE=true -e RTBIT_LSD_DISABLE=true -e RTBIT_TRACKERS_DISABLE=true \
      -e RTBIT_UPNP_PORT_FORWARD_DISABLE=true -e RTBIT_UPNP_SERVER_ENABLE=false \
      -e RTBIT_SESSION_PERSISTENCE_DISABLE=true \
      -e RTBIT_DOWNLOAD_FOLDER=/home/rtbit/downloads \
      -v "${c#*:}:/home/rtbit/downloads" "$RTBIT_IMAGE" >/dev/null
  done
}

run_throughput() {
  for t in tcp utp; do
    echo "== throughput $t (${MIB} MiB, loopback bridge)"
    start_pair "$t" big
    driver throughput big "$t"
    cp "$work/throughput-$t.json" "$results/"
  done
  python3 -c '
import json, sys
t, u = (json.load(open(f"{sys.argv[1]}/throughput-{k}.json")) for k in ("tcp", "utp"))
print(f"uTP/TCP throughput: {u[\"mb_per_s\"]} / {t[\"mb_per_s\"]} MB/s = {u[\"mb_per_s\"] / t[\"mb_per_s\"]:.0%}")
' "$results"
}

run_ledbat() {
  echo "== ledbat (seeder egress shaped to ${LINK_MBIT} Mbit/s)"
  start_pair utp ledbat
  # Shape the seeder's egress: tbf with a ~200 ms queue, so a TCP flow can fill
  # it and LEDBAT (target delay 100 ms) has a delay signal to back off on.
  docker run --detach --name "$side_s" --network "container:$seeder" --cap-add NET_ADMIN "$NETSHOOT_IMAGE" \
    sh -c "tc qdisc add dev eth0 root tbf rate ${LINK_MBIT}mbit burst 32kbit latency 200ms && sleep infinity" >/dev/null
  docker run --detach --name "$side_l" --network "container:$leecher" "$NETSHOOT_IMAGE" iperf3 -s -p 5201 >/dev/null
  sleep 1
  docker exec "$side_s" tc qdisc show dev eth0
  driver ledbat ledbat &
  drv=$!
  until [ -e "$work/ledbat-start-tcp" ]; do
    kill -0 "$drv" 2>/dev/null || { wait "$drv"; exit 1; }
    sleep 0.5
  done
  # The competing TCP flow, seeder -> leecher through the same shaped egress.
  docker exec "$side_s" iperf3 -c "$leecher" -p 5201 -t $((LEDBAT_WINDOW + 10)) -J >"$results/ledbat-iperf3.json" &
  ip=$!
  status=0
  wait "$drv" || status=1
  wait "$ip" || true
  cp "$work/ledbat.json" "$results/" 2>/dev/null || true
  python3 -c '
import json, sys
j = json.load(open(sys.argv[1]))
bps = j["end"]["sum_received"]["bits_per_second"]
link = float(sys.argv[2]) * 1e6
print(f"competing TCP flow: {bps / 1e6:.1f} Mbit/s of {link / 1e6:.0f} ({bps / link:.0%})")
sys.exit(0 if bps >= 0.5 * link else 1)
' "$results/ledbat-iperf3.json" "$LINK_MBIT" || { echo "FAIL: the TCP flow did not get half the link" >&2; status=1; }
  return "$status"
}

docker network create "$net" >/dev/null
what=${1:-all}
case "$what" in
  throughput|all) driver make-torrent /work big "$MIB" ;;
esac
case "$what" in
  ledbat|all) driver make-torrent /work ledbat 512 ;;
esac
case "$what" in
  throughput) run_throughput ;;
  ledbat) run_ledbat ;;
  all) run_throughput; run_ledbat ;;
  *) echo "usage: $0 [throughput|ledbat|all]" >&2; exit 2 ;;
esac
echo "results in $results"
