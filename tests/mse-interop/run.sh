#!/usr/bin/env bash
# MSE/PE interop: rtbit against qBittorrent (libtorrent), 3x3 modes.
#
#   tests/mse-interop/run.sh                      # builds ./Dockerfile as the rtbit image
#   RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging tests/mse-interop/run.sh
#   tests/mse-interop/run.sh prefer:disabled      # only the named rtbit:qbit cells
#
# Needs a docker daemon. For every (rtbit mode, qBittorrent mode) cell a fresh
# rtbit container leeches a 3 MiB torrent from a qBittorrent seeder while a
# tcpdump sidecar records the rtbit network namespace. interop.py asserts
# completion, the /stats mse counters and the pcap. See README.md.
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$dir/../.." && pwd)

# Pinned by digest. Bump the tag and digest together (see README.md).
QBIT_IMAGE=${QBIT_IMAGE:-lscr.io/linuxserver/qbittorrent:5.1.4@sha256:c9990949e968e99333f47f49da7d16e81ba6e1469c8c46807a65b984c9e8b6ff}
CAPTURE_IMAGE=${CAPTURE_IMAGE:-docker.io/nicolaka/netshoot:v0.13@sha256:a20c2531bf35436ed3766cd6cfe89d352b050ccc4d7005ce6400adf97503da1b}
DRIVER_IMAGE=${DRIVER_IMAGE:-docker.io/library/python:3.12-alpine@sha256:f78d4aeebc7903c6a445e7480e2d765dc0f67e6d235564e66f1f556172e60612}

uid=$(id -u)
gid=$(id -g)
name=${MSE_INTEROP_PROJECT:-mse-interop-$$}
work=${MSE_INTEROP_WORKDIR:-$(mktemp -d "${TMPDIR:-/tmp}/mse-interop.XXXXXX")}
mkdir -p "$work"
work=$(cd "$work" && pwd)
net="$name"
qbit="$name-qbit"
rtbit="$name-rtbit"
dump="$name-dump"

driver() {
  # Runs interop.py in a container on the test network (python -I: no cwd imports).
  docker run --rm --network "$net" --user "$uid:$gid" \
    -v "$dir/interop.py:/interop.py:ro" -v "$work:/work" ${driver_mounts[@]+"${driver_mounts[@]}"} \
    -e QBIT_HOST="$qbit" -e RTBIT_HOST="$rtbit" \
    -e MSE_INTEROP_DEADLINE="${MSE_INTEROP_DEADLINE:-90}" \
    -e MSE_INTEROP_STALL_WINDOW="${MSE_INTEROP_STALL_WINDOW:-20}" \
    "$DRIVER_IMAGE" python3 -I /interop.py "$@"
}
driver_mounts=()

cleanup() {
  docker rm --force "$dump" "$rtbit" "$qbit" >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
  # tcpdump runs as root; hand its files back before deleting the work dir.
  docker run --rm -v "$work:/w" --entrypoint chown "$CAPTURE_IMAGE" -R "$uid:$gid" /w >/dev/null 2>&1 || true
  if [ -z "${MSE_INTEROP_KEEP:-}" ]; then rm -rf "$work"; else echo "kept $work" >&2; fi
}
trap cleanup EXIT

if [ -z "${RTBIT_IMAGE:-}" ]; then
  RTBIT_IMAGE="rtbit-mse-interop:local"
  echo "building $RTBIT_IMAGE from $repo/Dockerfile"
  docker build --quiet --tag "$RTBIT_IMAGE" --file "$repo/Dockerfile" "$repo" >/dev/null
fi

cells=("$@")
if [ ${#cells[@]} -eq 0 ]; then
  for r in disabled prefer required; do
    for q in prefer required disabled; do cells+=("$r:$q"); done
  done
fi

docker network create "$net" >/dev/null
mkdir -p "$work/seed" "$work/qbit-config/qBittorrent"

# Payload, .torrent and checksum.
docker run --rm --user "$uid:$gid" -v "$dir/interop.py:/interop.py:ro" -v "$work:/work" \
  "$DRIVER_IMAGE" python3 -I /interop.py make-torrent /work
mv "$work/payload.bin" "$work/seed/payload.bin"

# qBittorrent: reachable without a login from the test network only (the
# network is internal to this run and nothing is published). Everything else
# (encryption, DHT, PeX, LSD off) is set through its API by interop.py.
cat >"$work/qbit-config/qBittorrent/qBittorrent.conf" <<'CONF'
[Preferences]
WebUI\AuthSubnetWhitelistEnabled=true
WebUI\AuthSubnetWhitelist=0.0.0.0/0
WebUI\CSRFProtection=false
WebUI\HostHeaderValidation=false
WebUI\LocalHostAuth=false
CONF
docker run --detach --name "$qbit" --network "$net" \
  -e PUID="$uid" -e PGID="$gid" -e WEBUI_PORT=8080 -e TORRENTING_PORT=6881 \
  -v "$work/qbit-config:/config" -v "$work/seed:/downloads" \
  "$QBIT_IMAGE" >/dev/null
driver seed || { docker logs --tail 40 "$qbit" >&2; exit 1; }

failed=()
for cell in "${cells[@]}"; do
  rt=${cell%%:*}
  qb=${cell##*:}
  echo "== rtbit=$rt qbit=$qb"
  dl="$work/dl-$rt-$qb"
  pcap="$work/pcap-$rt-$qb"
  mkdir -p "$dl" "$pcap"

  docker run --detach --name "$rtbit" --network "$net" \
    -e PUID="$uid" -e PGID="$gid" \
    -e RTBIT_ENCRYPTION="$rt" \
    -e RUST_LOG="info,librtbit=debug,librtbit::peer_connection=trace,librtbit::mse_stream=trace" \
    -e RTBIT_HTTP_API_LISTEN_ADDR=0.0.0.0:3030 \
    -e RTBIT_HTTP_BASIC_AUTH_USERPASS=mse:interop-password \
    -e RTBIT_LISTEN_PORT=4240 \
    -e RTBIT_DHT_DISABLE=true -e RTBIT_LSD_DISABLE=true -e RTBIT_TRACKERS_DISABLE=true \
    -e RTBIT_UPNP_PORT_FORWARD_DISABLE=true -e RTBIT_UPNP_SERVER_ENABLE=false \
    -e RTBIT_SESSION_PERSISTENCE_DISABLE=true \
    -e RTBIT_DOWNLOAD_FOLDER=/home/rtbit/downloads \
    -v "$dl:/home/rtbit/downloads" \
    "$RTBIT_IMAGE" >/dev/null
  docker run --detach --name "$dump" --network "container:$rtbit" \
    --cap-add NET_ADMIN --cap-add NET_RAW -v "$pcap:/pcap" \
    "$CAPTURE_IMAGE" tcpdump -i any -U -nn -w /pcap/cell.pcap >/dev/null
  # The capture file exists once tcpdump has opened the interface.
  until [ -e "$pcap/cell.pcap" ]; do
    docker ps --quiet --filter "name=^$dump\$" | grep -q . || { docker logs "$dump" >&2; exit 1; }
    sleep 0.2
  done

  status=0
  driver_mounts=(-v "$dl:/dl:ro")
  driver cell "$rt" "$qb" || status=1
  docker stop --time 5 "$dump" >/dev/null
  if [ "$status" -eq 0 ]; then
    driver_mounts=(-v "$pcap:/pcap:ro")
    driver check-pcap "/work/cell-$rt-$qb.json" /pcap/cell.pcap || status=1
  else
    # Peer-level debug lines (why connections ended), not the start-up banner.
    docker logs "$rtbit" 2>&1 | grep -v -e 'rss' -e 'ls.io' -e '^ *$' | tail -200 | sed 's/^/   rtbit: /' >&2 || true
    # Wire summary: SYN/FIN/RST and the first packets, so a drop after the handshake is visible.
    docker run --rm -v "$pcap:/pcap:ro" --entrypoint tcpdump "$CAPTURE_IMAGE" -nn -r /pcap/cell.pcap 2>&1 | head -60 | sed 's/^/   pcap: /' >&2 || true
    docker logs --tail 20 "$qbit" 2>&1 | sed 's/^/   qbit: /' >&2 || true
  fi
  docker rm --force "$dump" "$rtbit" >/dev/null
  [ "$status" -eq 0 ] || failed+=("$cell")
done

if [ ${#failed[@]} -gt 0 ]; then
  echo "FAILED cells (rtbit:qbit): ${failed[*]}" >&2
  exit 1
fi
echo "all ${#cells[@]} cells passed"
