#!/usr/bin/env bash
# uTP interop: rtbit with --peer-transport utp against qBittorrent (libtorrent)
# and Transmission, both directions, MSE prefer and required.
#
#   tests/utp-interop/run.sh                          # builds ./Dockerfile as the rtbit image
#   RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging tests/utp-interop/run.sh
#   tests/utp-interop/run.sh qbit:seed:required       # only the named peer:direction:mse cells
#
# Every cell starts fresh containers: a one-peer tracker, the peer, rtbit and a
# tcpdump sidecar in rtbit's network namespace. interop.py asserts completion,
# the file hash, rtbit's /stats (no TCP attempts, uTP and MSE handshakes) and
# the pcap; run.sh also asserts that no TCP connection was set up. See README.md.
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$dir/../.." && pwd)
mse_dir="$repo/tests/mse-interop"

# Pinned by digest. Bump the tag and digest together (see README.md).
QBIT_IMAGE=${QBIT_IMAGE:-lscr.io/linuxserver/qbittorrent:5.1.4@sha256:c9990949e968e99333f47f49da7d16e81ba6e1469c8c46807a65b984c9e8b6ff}
TRANSMISSION_IMAGE=${TRANSMISSION_IMAGE:-lscr.io/linuxserver/transmission:4.0.6-r4-ls311@sha256:991b4aed6213fa04e93701523d6303deba8c13dc3d351b2f8cc7178e823fdd20}
CAPTURE_IMAGE=${CAPTURE_IMAGE:-docker.io/nicolaka/netshoot:v0.13@sha256:a20c2531bf35436ed3766cd6cfe89d352b050ccc4d7005ce6400adf97503da1b}
DRIVER_IMAGE=${DRIVER_IMAGE:-docker.io/library/python:3.12-alpine@sha256:f78d4aeebc7903c6a445e7480e2d765dc0f67e6d235564e66f1f556172e60612}

uid=$(id -u)
gid=$(id -g)
name=${UTP_INTEROP_PROJECT:-utp-interop-$$}
work=${UTP_INTEROP_WORKDIR:-$(mktemp -d "${TMPDIR:-/tmp}/utp-interop.XXXXXX")}
mkdir -p "$work"
work=$(cd "$work" && pwd)
net="$name"
peer="$name-peer"
rtbit="$name-rtbit"
dump="$name-dump"
tracker="$name-tracker"

driver_mounts=()
driver() {
  # interop.py on the test network (python -I: no cwd imports); mse-interop's
  # driver is mounted as a library for bencode, payload and qBittorrent helpers.
  docker run --rm --network "$net" --user "$uid:$gid" \
    -v "$dir/interop.py:/interop.py:ro" -v "$mse_dir/interop.py:/lib/mse_interop.py:ro" \
    -v "$work:/work" ${driver_mounts[@]+"${driver_mounts[@]}"} \
    -e PEER_HOST="$peer" -e RTBIT_HOST="$rtbit" -e TRACKER_HOST="$tracker" \
    -e UTP_INTEROP_DEADLINE="${UTP_INTEROP_DEADLINE:-120}" \
    "$DRIVER_IMAGE" python3 -I /interop.py "$@"
}

stop_cell() {
  docker rm --force "$dump" "$rtbit" "$peer" "$tracker" >/dev/null 2>&1 || true
}
cleanup() {
  stop_cell
  docker network rm "$net" >/dev/null 2>&1 || true
  # tcpdump and the linuxserver images write as root; hand files back before deleting.
  docker run --rm -v "$work:/w" --entrypoint chown "$CAPTURE_IMAGE" -R "$uid:$gid" /w >/dev/null 2>&1 || true
  if [ -z "${UTP_INTEROP_KEEP:-}" ]; then rm -rf "$work"; else echo "kept $work" >&2; fi
}
trap cleanup EXIT

if [ -z "${RTBIT_IMAGE:-}" ]; then
  RTBIT_IMAGE="rtbit-utp-interop:local"
  echo "building $RTBIT_IMAGE from $repo/Dockerfile"
  docker build --quiet --tag "$RTBIT_IMAGE" --file "$repo/Dockerfile" "$repo" >/dev/null
fi

docker network create "$net" >/dev/null
mkdir -p "$work/src"
for t in topeer fromrtbit; do
  driver make-torrent /work/src "$t"
done

cells=("$@")
if [ ${#cells[@]} -eq 0 ]; then
  read -r -a cells <<<"$(driver cells)"
fi

start_peer() { # <peer> <cell dir>
  local p=$1 c=$2
  mkdir -p "$c/peer-config" "$c/peer-dl"
  case "$p" in
    qbit)
      mkdir -p "$c/peer-config/qBittorrent"
      # Reachable without a login from the test network only (nothing is published).
      cat >"$c/peer-config/qBittorrent/qBittorrent.conf" <<'CONF'
[Preferences]
WebUI\AuthSubnetWhitelistEnabled=true
WebUI\AuthSubnetWhitelist=0.0.0.0/0
WebUI\CSRFProtection=false
WebUI\HostHeaderValidation=false
WebUI\LocalHostAuth=false
CONF
      docker run --detach --name "$peer" --network "$net" \
        -e PUID="$uid" -e PGID="$gid" -e WEBUI_PORT=8080 -e TORRENTING_PORT=6881 \
        -v "$c/peer-config:/config" -v "$c/peer-dl:/downloads" "$QBIT_IMAGE" >/dev/null
      ;;
    transmission)
      # TCP off, uTP on; tcp-enabled is a settings.json key only.
      cat >"$c/peer-config/settings.json" <<'JSON'
{
  "download-dir": "/downloads",
  "incomplete-dir-enabled": false,
  "peer-port": 51413,
  "peer-port-random-on-start": false,
  "port-forwarding-enabled": false,
  "dht-enabled": false,
  "pex-enabled": false,
  "lpd-enabled": false,
  "tcp-enabled": false,
  "utp-enabled": true,
  "encryption": 1,
  "rpc-enabled": true,
  "rpc-port": 9091,
  "rpc-authentication-required": false,
  "rpc-whitelist-enabled": false,
  "rpc-host-whitelist-enabled": false,
  "speed-limit-down-enabled": false,
  "speed-limit-up-enabled": false,
  "ratio-limit-enabled": false,
  "idle-seeding-limit-enabled": false,
  "download-queue-enabled": false,
  "seed-queue-enabled": false
}
JSON
      # Run a copy of the daemon: a host with an AppArmor profile for
      # /usr/bin/transmission-daemon (Ubuntu) applies it by path inside a
      # privileged Docker-in-Docker too, and it denies reading /config.
      docker run --detach --name "$peer" --network "$net" --user "$uid:$gid" \
        -v "$c/peer-config:/config" -v "$c/peer-dl:/downloads" --entrypoint /bin/sh "$TRANSMISSION_IMAGE" \
        -c 'cp /usr/bin/transmission-daemon /tmp/td && exec /tmp/td --foreground --config-dir /config' >/dev/null
      ;;
    *) echo "unknown peer $p" >&2; return 1 ;;
  esac
}

failed=()
for cell in "${cells[@]}"; do
  IFS=: read -r p direction enc <<<"$cell"
  echo "== peer=$p direction=$direction mse=$enc"
  c="$work/cell-$p-$direction-$enc"
  mkdir -p "$c/rtbit-dl" "$c/pcap"
  if [ "$direction" = seed ]; then
    cp "$work/src/fromrtbit.bin" "$c/rtbit-dl/"
  else
    mkdir -p "$c/peer-dl"
    cp "$work/src/topeer.bin" "$c/peer-dl/"
  fi
  cp "$work/src/"*.torrent "$work/src/"*.sha256 "$work/"

  docker run --detach --name "$tracker" --network "$net" --user "$uid:$gid" \
    -v "$dir/interop.py:/interop.py:ro" -v "$mse_dir/interop.py:/lib/mse_interop.py:ro" \
    -e TRACKER_PEER="$rtbit:4240" "$DRIVER_IMAGE" python3 -I /interop.py tracker >/dev/null
  start_peer "$p" "$c"
  docker run --detach --name "$rtbit" --network "$net" \
    -e PUID="$uid" -e PGID="$gid" \
    -e RTBIT_PEER_TRANSPORT=utp \
    -e RTBIT_ENCRYPTION="$enc" \
    -e RUST_LOG="info,librtbit=debug,librqbit_utp=debug,librtbit::mse_stream=trace" \
    -e RTBIT_HTTP_API_LISTEN_ADDR=0.0.0.0:3030 \
    -e RTBIT_HTTP_BASIC_AUTH_USERPASS=mse:interop-password \
    -e RTBIT_LISTEN_PORT=4240 \
    -e RTBIT_DHT_DISABLE=true -e RTBIT_LSD_DISABLE=true -e RTBIT_TRACKERS_DISABLE=true \
    -e RTBIT_UPNP_PORT_FORWARD_DISABLE=true -e RTBIT_UPNP_SERVER_ENABLE=false \
    -e RTBIT_SESSION_PERSISTENCE_DISABLE=true \
    -e RTBIT_DOWNLOAD_FOLDER=/home/rtbit/downloads \
    -v "$c/rtbit-dl:/home/rtbit/downloads" \
    "$RTBIT_IMAGE" >/dev/null
  docker run --detach --name "$dump" --network "container:$rtbit" \
    --cap-add NET_ADMIN --cap-add NET_RAW -v "$c/pcap:/pcap" \
    "$CAPTURE_IMAGE" tcpdump -i any -U -nn -w /pcap/cell.pcap >/dev/null
  until [ -e "$c/pcap/cell.pcap" ]; do
    docker ps --quiet --filter "name=^$dump\$" | grep -q . || { docker logs "$dump" >&2; exit 1; }
    sleep 0.2
  done

  status=0
  driver_mounts=(-v "$c/rtbit-dl:/dl:ro" -v "$c/peer-dl:/peerdl:ro")
  driver cell "$p" "$direction" "$enc" || status=1
  docker stop --time 5 "$dump" >/dev/null
  if [ "$status" -eq 0 ]; then
    driver_mounts=(-v "$c/pcap:/pcap:ro")
    driver check-pcap "/work/cell-$p-$direction-$enc.json" /pcap/cell.pcap || status=1
    # No TCP connection may be set up on a BitTorrent port: count SYN-ACKs.
    synacks=$(docker run --rm -v "$c/pcap:/pcap:ro" --entrypoint tcpdump "$CAPTURE_IMAGE" -nn -r /pcap/cell.pcap \
      'tcp[tcpflags] & (tcp-syn|tcp-ack) == (tcp-syn|tcp-ack) and (port 4240 or port 6881 or port 51413)' 2>/dev/null | wc -l)
    udp=$(docker run --rm -v "$c/pcap:/pcap:ro" --entrypoint tcpdump "$CAPTURE_IMAGE" -nn -r /pcap/cell.pcap \
      'udp and (port 4240 or port 6881 or port 51413)' 2>/dev/null | wc -l)
    if [ "$synacks" -ne 0 ]; then echo "FAIL $cell: $synacks TCP SYN-ACK(s) on a BitTorrent port" >&2; status=1; fi
    if [ "$udp" -lt 100 ]; then echo "FAIL $cell: only $udp uTP packets captured" >&2; status=1; fi
    [ "$status" -eq 0 ] && echo "ok   $cell: no TCP connection, $udp uTP packets"
  else
    docker logs "$rtbit" 2>&1 | grep -v -e 'rss' -e 'ls.io' -e '^ *$' | tail -200 | sed 's/^/   rtbit: /' >&2 || true
    docker run --rm -v "$c/pcap:/pcap:ro" --entrypoint tcpdump "$CAPTURE_IMAGE" -nn -r /pcap/cell.pcap 2>&1 | head -60 | sed 's/^/   pcap: /' >&2 || true
    docker logs --tail 30 "$peer" 2>&1 | sed 's/^/   peer: /' >&2 || true
  fi
  stop_cell
  [ "$status" -eq 0 ] || failed+=("$cell")
done

if [ ${#failed[@]} -gt 0 ]; then
  echo "FAILED cells (peer:direction:mse): ${failed[*]}" >&2
  exit 1
fi
echo "all ${#cells[@]} cells passed"
