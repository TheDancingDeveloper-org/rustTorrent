#!/usr/bin/env python3
"""Driver for tests/utp-interop (run.sh runs it in a container).

rtbit runs with --peer-transport utp; the peer (qBittorrent or Transmission)
is set to uTP only as well. Every cell moves one torrent in one direction with
MSE in one mode on both sides.

Subcommands:
  make-torrent <dir> <name>             write <name>.bin, .torrent, .sha256 (announce http://TRACKER/announce)
  tracker                               a one-peer HTTP tracker: every announce gets TRACKER_PEER back
  cell <peer> <direction> <mse>         run one cell; direction is "leech" (rtbit downloads) or "seed"
  check-pcap <cell.json> <pcap>         the wire check for a finished cell

The bencode, payload and qBittorrent helpers come from tests/mse-interop
(mounted at /lib/mse_interop.py by run.sh).
"""
import base64
import hashlib
import http.server
import json
import os
import socket
import struct
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

sys.path.insert(0, "/lib")
import mse_interop as mse  # noqa: E402

WORK = mse.WORK
PEER_HOST = os.environ.get("PEER_HOST", "peer")
TRACKER_HOST = os.environ.get("TRACKER_HOST", "tracker")
TRACKER_PORT = 6969
DEADLINE = float(os.environ.get("UTP_INTEROP_DEADLINE", "120"))
RTBIT_BT_PORT = 4240
PEER_BT_PORT = {"qbit": 6881, "transmission": 51413}

# MSE mode per client. rtbit --encryption; qBittorrent `encryption` pref
# (0 prefer, 1 require); Transmission `encryption` (1 preferred, 2 required).
TRANSMISSION_ENC = {"prefer": 1, "required": 2}

# With both sides in required, or rtbit dialling a peer in prefer, the handshake
# is encrypted and the plaintext marker must never appear. The exception is
# libtorrent in prefer mode: it dials a new peer in plaintext first, so rtbit may
# receive an unencrypted connection from it (see plaintext_allowed).
CELLS = [
    (peer, direction, enc)
    for peer in ("qbit", "transmission")
    for direction in ("leech", "seed")
    for enc in ("prefer", "required")
]


def plaintext_allowed(peer, enc):
    return peer == "qbit" and enc == "prefer"


def make_torrent(directory, name):
    out = bytearray()
    counter = 0
    while len(out) < mse.PAYLOAD_SIZE:
        out += hashlib.sha256(b"rtbit-utp-interop-%s-%d" % (name.encode(), counter)).digest()
        counter += 1
    data = bytes(out[: mse.PAYLOAD_SIZE])
    pieces = b"".join(
        hashlib.sha1(data[i : i + mse.PIECE_LEN]).digest() for i in range(0, len(data), mse.PIECE_LEN)
    )
    meta = {
        "announce": f"http://{TRACKER_HOST}:{TRACKER_PORT}/announce",
        "info": {
            "name": f"{name}.bin",
            "length": len(data),
            "piece length": mse.PIECE_LEN,
            "pieces": pieces,
            "private": 0,
        },
        "created by": "rtbit utp-interop",
    }
    with open(os.path.join(directory, f"{name}.bin"), "wb") as f:
        f.write(data)
    with open(os.path.join(directory, f"{name}.torrent"), "wb") as f:
        f.write(mse.bencode(meta))
    with open(os.path.join(directory, f"{name}.sha256"), "w") as f:
        f.write(hashlib.sha256(data).hexdigest() + "\n")


def tracker():
    """Answer every announce with one peer, TRACKER_PEER (host:port), resolved per request."""
    host, port = os.environ["TRACKER_PEER"].rsplit(":", 1)

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802 - http.server API
            try:
                ip = socket.gethostbyname(host)
                peers = socket.inet_aton(ip) + struct.pack(">H", int(port))
                body = mse.bencode({"interval": 30, "min interval": 5, "peers": peers})
                self.send_response(200)
            except OSError as e:
                body = mse.bencode({"failure reason": str(e)})
                self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, fmt, *args):
            print("tracker: " + fmt % args, file=sys.stderr)

    http.server.ThreadingHTTPServer(("0.0.0.0", TRACKER_PORT), Handler).serve_forever()


# ---- peers ------------------------------------------------------------------


class Qbit:
    name = "qbit"

    def __init__(self):
        mse.QBIT_HOST = PEER_HOST

    def ready(self):
        mse.retry("qBittorrent API", lambda: mse.qbit("GET", "/api/v2/app/version"))
        mse.qbit_set_base()

    def configure(self, enc):
        # bittorrent_protocol: 0 TCP and uTP, 1 TCP, 2 uTP.
        prefs = {"bittorrent_protocol": 2, "encryption": mse.QBIT_PREF[enc]}
        mse.qbit("POST", "/api/v2/app/setPreferences", form={"json": json.dumps(prefs)})
        got = json.loads(mse.qbit("GET", "/api/v2/app/preferences"))
        for k, v in prefs.items():
            if got.get(k) != v:
                mse.fail(f"qBittorrent did not take {k}={v} (got {got.get(k)})")

    def add(self, torrent):
        mse.qbit(
            "POST",
            "/api/v2/torrents/add",
            form={"savepath": "/downloads", "autoTMM": "false"},
            files={"torrents": ("t.torrent", torrent)},
        )

    def progress(self):
        info = json.loads(mse.qbit("GET", "/api/v2/torrents/info"))
        if not info:
            return 0.0, "absent"
        return info[0]["progress"], info[0]["state"]

    def seeding(self):
        p, state = self.progress()
        return p >= 1.0 and state not in ("checkingUP", "checkingDL", "missingFiles", "error")

    def diagnose(self):
        info = json.loads(mse.qbit("GET", "/api/v2/torrents/info"))
        h = info[0]["hash"] if info else ""
        return {
            "torrents": info,
            "peers": json.loads(mse.qbit("GET", f"/api/v2/sync/torrentPeers?hash={h}&rid=0")) if h else None,
            "peer_log": json.loads(mse.qbit("GET", "/api/v2/log/peers"))[-50:],
        }


class Transmission:
    name = "transmission"

    def __init__(self):
        self.sid = ""

    def rpc(self, method, args=None):
        body = json.dumps({"method": method, "arguments": args or {}}).encode()
        for _ in range(2):
            req = urllib.request.Request(
                f"http://{PEER_HOST}:9091/transmission/rpc",
                data=body,
                method="POST",
                headers={"X-Transmission-Session-Id": self.sid, "Content-Type": "application/json"},
            )
            try:
                with urllib.request.urlopen(req, timeout=10) as r:
                    out = json.loads(r.read())
            except urllib.error.HTTPError as e:
                if e.code == 409:
                    self.sid = e.headers.get("X-Transmission-Session-Id", "")
                    continue
                raise
            if out.get("result") != "success":
                raise RuntimeError(f"transmission {method}: {out}")
            return out.get("arguments", {})
        raise RuntimeError("transmission: no session id")

    def ready(self):
        mse.retry("Transmission RPC", lambda: self.rpc("session-get"))

    def configure(self, enc):
        # tcp-enabled is read from settings.json only (run.sh writes it false);
        # uTP and encryption are checked here.
        self.rpc("session-set", {"utp-enabled": True, "encryption": ["tolerated", "preferred", "required"][TRANSMISSION_ENC[enc]]})
        got = self.rpc("session-get")
        want = ["tolerated", "preferred", "required"][TRANSMISSION_ENC[enc]]
        if got.get("encryption") != want or not got.get("utp-enabled"):
            mse.fail(f"Transmission did not take encryption={want} utp-enabled=true (got {got.get('encryption')}, {got.get('utp-enabled')})")

    def add(self, torrent):
        self.rpc("torrent-add", {"metainfo": base64.b64encode(torrent).decode(), "download-dir": "/downloads"})
        # Make it look at data already in /downloads (the leech direction pre-fills it).
        self.rpc("torrent-verify", {})

    def progress(self):
        ts = self.rpc("torrent-get", {"fields": ["percentDone", "status", "error", "errorString"]})["torrents"]
        if not ts:
            return 0.0, "absent"
        return ts[0]["percentDone"], ts[0]["status"]

    def seeding(self):
        p, status = self.progress()
        return p >= 1.0 and status == 6  # 6 = seeding

    def diagnose(self):
        return self.rpc(
            "torrent-get", {"fields": ["percentDone", "status", "errorString", "peers", "peersFrom", "trackerStats"]}
        )


PEERS = {"qbit": Qbit, "transmission": Transmission}


# ---- cells ------------------------------------------------------------------


def wait(what, cond, deadline=DEADLINE):
    end = time.monotonic() + deadline
    while time.monotonic() < end:
        try:
            if cond():
                return True
        except Exception as e:  # noqa: BLE001 - not ready yet
            print(f"   ({what}: {e})", file=sys.stderr)
        time.sleep(1)
    return False


def cell(peer_name, direction, enc):
    label = f"peer={peer_name} direction={direction} mse={enc}"
    peer = PEERS[peer_name]()
    rt = mse.Rtbit()
    mse.retry("rtbit API", lambda: rt.call("GET", "/stats"))
    peer.ready()
    peer.configure(enc)

    name = "fromrtbit" if direction == "seed" else "topeer"
    torrent = open(os.path.join(WORK, f"{name}.torrent"), "rb").read()
    want = open(os.path.join(WORK, f"{name}.sha256")).read().strip()
    problems = []

    if direction == "leech":
        # The peer seeds; rtbit dials it (over uTP: rtbit has TCP off).
        peer.add(torrent)
        if not wait("peer seeding", peer.seeding, 120):
            problems.append(f"{peer_name} never started seeding ({peer.progress()})")
        peer_ip = socket.gethostbyname(PEER_HOST)
        added = rt.call(
            "POST",
            "/torrents?"
            + urllib.parse.urlencode({"initial_peers": f"{peer_ip}:{PEER_BT_PORT[peer_name]}", "overwrite": "true"}),
            body=torrent,
        )
        tid = added["id"]
        if not wait("rtbit finished", lambda: rt.call("GET", f"/torrents/{tid}/stats/v1")["finished"]):
            problems.append(f"rtbit did not finish within {DEADLINE:.0f}s")
        else:
            found = [os.path.join(d, f"{name}.bin") for d, _, fs in os.walk("/dl") if f"{name}.bin" in fs]
            if not found:
                problems.append("finished but the payload is not in rtbit's download folder")
            elif hashlib.sha256(open(found[0], "rb").read()).hexdigest() != want:
                problems.append("rtbit's payload differs from the seeded one")
    else:
        # rtbit seeds from its pre-filled folder; the peer finds it through the tracker.
        added = rt.call("POST", "/torrents?" + urllib.parse.urlencode({"overwrite": "true"}), body=torrent)
        tid = added["id"]
        if not wait("rtbit seeding", lambda: rt.call("GET", f"/torrents/{tid}/stats/v1")["finished"], 60):
            problems.append("rtbit did not recognise its pre-filled payload as complete")
        peer.add(torrent)
        if not wait("peer finished", lambda: peer.progress()[0] >= 1.0):
            problems.append(f"{peer_name} did not finish within {DEADLINE:.0f}s ({peer.progress()})")
        else:
            found = [os.path.join(d, f"{name}.bin") for d, _, fs in os.walk("/peerdl") if f"{name}.bin" in fs]
            if not found:
                problems.append(f"{peer_name} finished but the payload is not in its download folder")
            elif hashlib.sha256(open(found[0], "rb").read()).hexdigest() != want:
                problems.append(f"{peer_name}'s payload differs from rtbit's")

    s = rt.call("GET", "/stats")
    conns = s["connections"]
    tcp_attempts = sum(conns["tcp"][fam]["attempts"] for fam in ("v4", "v6"))
    utp_ok = sum(conns["utp"][fam]["successes"] for fam in ("v4", "v6"))
    if tcp_attempts:
        problems.append(f"rtbit made {tcp_attempts} TCP connection attempt(s) with --peer-transport utp")
    if direction == "leech" and utp_ok < 1:
        problems.append("rtbit has no successful outgoing uTP connection")
    m = s["mse"]
    mse_ok = m["mse_out_ok"] if direction == "leech" else m["mse_in_ok"]
    # An inbound libtorrent connection in prefer mode need not be encrypted;
    # rtbit's own outgoing one (leech) still must be.
    if mse_ok < 1 and not (direction == "seed" and plaintext_allowed(peer_name, enc)):
        problems.append(f"no MSE handshake completed in the expected direction (mse {json.dumps(m)})")
    if m["mse_out_fallback"]:
        problems.append(f"mse_out_fallback={m['mse_out_fallback']}: a peer in {enc} mode was reached in plaintext")
    if direction == "seed" and s["counters"]["uploaded_bytes"] < mse.PAYLOAD_SIZE:
        problems.append(f"rtbit uploaded {s['counters']['uploaded_bytes']} bytes, less than the payload")

    if problems:
        for what, fn in (
            ("rtbit peer_stats", lambda: rt.call("GET", f"/torrents/{tid}/peer_stats?state=all")),
            ("rtbit stats", lambda: s),
            (peer_name, peer.diagnose),
        ):
            try:
                print(f"   diag {what}: {json.dumps(fn())[:3000]}", file=sys.stderr)
            except Exception as e:  # noqa: BLE001 - diagnostics must not mask the failure
                print(f"   diag {what}: unavailable ({e})", file=sys.stderr)

    result = dict(cell=label, peer=peer_name, direction=direction, mse_mode=enc, mse=m, connections=conns, problems=problems)
    with open(os.path.join(WORK, f"cell-{peer_name}-{direction}-{enc}.json"), "w") as f:
        json.dump(result, f, indent=2)
    print(f"{'FAIL' if problems else 'ok  '} {label}: mse {json.dumps(m)}, utp connects {utp_ok}")
    for p in problems:
        print(f"     - {p}", file=sys.stderr)
    return not problems


def check_pcap(cell_json, pcap):
    """MSE on uTP: the plaintext handshake string must never be on the wire, and
    there must be UDP traffic to show the capture holds the transfer."""
    res = json.load(open(cell_json))
    raw = open(pcap, "rb").read()
    label = res["cell"]
    if len(raw) < mse.PAYLOAD_SIZE // 2:
        mse.fail(f"{label}: capture holds {len(raw)} bytes, less than half the payload, so it proves nothing")
    n = raw.count(mse.PLAIN_MARK)
    if plaintext_allowed(res["peer"], res["mse_mode"]):
        print(f"ok   {label}: {n} plaintext handshake(s) allowed, {len(raw)} bytes captured")
        return
    if n:
        mse.fail(f'{label}: "BitTorrent protocol" appears {n} time(s) on the wire')
    print(f'ok   {label}: wire encrypted, {len(raw)} bytes captured')


def main(argv):
    if argv[0] == "make-torrent":
        make_torrent(argv[1], argv[2])
    elif argv[0] == "tracker":
        tracker()
    elif argv[0] == "cell":
        sys.exit(0 if cell(argv[1], argv[2], argv[3]) else 1)
    elif argv[0] == "check-pcap":
        check_pcap(argv[1], argv[2])
    elif argv[0] == "cells":
        print(" ".join(":".join(c) for c in CELLS))
    else:
        mse.fail(f"unknown subcommand {argv[0]}")


if __name__ == "__main__":
    main(sys.argv[1:])
