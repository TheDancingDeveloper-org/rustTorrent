#!/usr/bin/env python3
"""Driver for tests/mse-interop (run.sh runs it in a container).

Subcommands:
  make-torrent <dir>               write payload.bin, payload.torrent, payload.sha256
  seed                             configure qBittorrent and seed payload.torrent
  cell <rtbit-mode> <qbit-mode>    rtbit leeches from qBittorrent; assert the cell
  check-pcap <cell.json> <pcap>    assert the wire expectation for a finished cell

Outcomes are asserted from transfer completion and rtbit's /stats mse counters.
Deadlines are failure guards only; the one fixed window is the "stalled" check,
which has to wait to show that nothing arrives.
"""
import base64
import hashlib
import http.client
import json
import os
import socket
import sys
import time
import urllib.parse
import urllib.request

WORK = os.environ.get("WORK_DIR", "/work")
QBIT_HOST = os.environ.get("QBIT_HOST", "qbit")
QBIT_API_PORT = 8080
QBIT_BT_PORT = 6881
RTBIT_HOST = os.environ.get("RTBIT_HOST", "rtbit")
RTBIT_USERPASS = os.environ.get("RTBIT_USERPASS", "mse:interop-password")
DEADLINE = float(os.environ.get("MSE_INTEROP_DEADLINE", "90"))
STALL_WINDOW = float(os.environ.get("MSE_INTEROP_STALL_WINDOW", "20"))
PLAIN_MARK = b"BitTorrent protocol"
PAYLOAD_SIZE = 3 * 1024 * 1024
PIECE_LEN = 256 * 1024

# rtbit --encryption value -> qBittorrent `encryption` preference
# (WebUI API v2: 0 prefer, 1 require, 2 disable).
QBIT_PREF = {"prefer": 0, "required": 1, "disabled": 2}

# (rtbit mode, qBittorrent mode) -> expectation. rtbit is the connecting side.
#   result: "complete" | "stalled"
#   mse:    rtbit /stats mse counter checks, "N" exact, ">=N" at least
#   wire:   "encrypted" the plaintext handshake string must never appear
#           "plain"     it must appear (also the capture's positive control)
CELLS = {
    ("disabled", "prefer"): dict(result="complete", wire="plain", mse=dict(out_ok="0", out_fallback="0", fail="0")),
    ("disabled", "required"): dict(result="stalled", wire="plain", mse=dict(out_ok="0", out_fallback="0", fail="0")),
    ("disabled", "disabled"): dict(result="complete", wire="plain", mse=dict(out_ok="0", out_fallback="0", fail="0")),
    ("prefer", "prefer"): dict(result="complete", wire="encrypted", mse=dict(out_ok=">=1", out_fallback="0", fail="0")),
    ("prefer", "required"): dict(result="complete", wire="encrypted", mse=dict(out_ok=">=1", out_fallback="0", fail="0")),
    ("prefer", "disabled"): dict(result="complete", wire="plain", mse=dict(out_ok="0", out_fallback=">=1", fail="0")),
    ("required", "prefer"): dict(result="complete", wire="encrypted", mse=dict(out_ok=">=1", out_fallback="0", fail="0")),
    ("required", "required"): dict(result="complete", wire="encrypted", mse=dict(out_ok=">=1", out_fallback="0", fail="0")),
    # required never falls back, so the plaintext handshake must not be sent.
    ("required", "disabled"): dict(result="stalled", wire="encrypted", mse=dict(out_ok="0", out_fallback="0", fail=">=1")),
}


def fail(msg):
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def bencode(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, bytes):
        return b"%d:%s" % (len(v), v)
    if isinstance(v, str):
        return bencode(v.encode())
    if isinstance(v, list):
        return b"l" + b"".join(bencode(x) for x in v) + b"e"
    if isinstance(v, dict):
        return b"d" + b"".join(bencode(k) + bencode(v[k]) for k in sorted(v)) + b"e"
    raise TypeError(type(v))


def make_torrent(directory):
    # Deterministic, incompressible, unique-looking payload.
    out = bytearray()
    counter = 0
    while len(out) < PAYLOAD_SIZE:
        out += hashlib.sha256(b"rtbit-mse-interop-%d" % counter).digest()
        counter += 1
    data = bytes(out[:PAYLOAD_SIZE])
    pieces = b"".join(
        hashlib.sha1(data[i : i + PIECE_LEN]).digest() for i in range(0, len(data), PIECE_LEN)
    )
    meta = {
        "info": {
            "name": "payload.bin",
            "length": len(data),
            "piece length": PIECE_LEN,
            "pieces": pieces,
            "private": 0,
        },
        "created by": "rtbit mse-interop",
    }
    with open(os.path.join(directory, "payload.bin"), "wb") as f:
        f.write(data)
    with open(os.path.join(directory, "payload.torrent"), "wb") as f:
        f.write(bencode(meta))
    with open(os.path.join(directory, "payload.sha256"), "w") as f:
        f.write(hashlib.sha256(data).hexdigest() + "\n")


def retry(what, fn, deadline=120.0):
    end = time.monotonic() + deadline
    last = None
    while time.monotonic() < end:
        try:
            return fn()
        except Exception as e:  # noqa: BLE001 - any failure means "not ready yet"
            last = e
            time.sleep(1)
    fail(f"{what}: not ready within {deadline:.0f}s ({last})")


def qbit(method, path, form=None, files=None):
    url = f"http://{QBIT_HOST}:{QBIT_API_PORT}{path}"
    headers = {}
    body = None
    if files:
        boundary = "----mseinterop" + hashlib.sha1(path.encode()).hexdigest()[:12]
        parts = []
        for k, v in (form or {}).items():
            parts.append(
                f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
            )
        for k, (name, content) in files.items():
            parts.append(
                f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"; filename="{name}"\r\n'
                "Content-Type: application/x-bittorrent\r\n\r\n".encode()
                + content
                + b"\r\n"
            )
        parts.append(f"--{boundary}--\r\n".encode())
        body = b"".join(parts)
        headers["Content-Type"] = f"multipart/form-data; boundary={boundary}"
    elif form is not None:
        body = urllib.parse.urlencode(form).encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    req = urllib.request.Request(url, data=body, method=method, headers=headers)
    with urllib.request.urlopen(req, timeout=10) as r:
        return r.read()


def qbit_set_base():
    """Settings that never change between cells; set once, before the torrent is added.

    Re-sending listen_port per cell made libtorrent rebind its listen sockets
    right before rtbit dialled in, so only the encryption policy is per cell.
    """
    prefs = {
        "dht": False,
        "pex": False,
        "lsd": False,
        "upnp": False,
        "natpmp": False,
        "queueing_enabled": False,
        "listen_port": QBIT_BT_PORT,
        "max_ratio_enabled": False,
        "max_seeding_time_enabled": False,
        "anonymous_mode": False,
        "ip_filter_enabled": False,
        "limit_lan_peers": False,
        "dl_limit": 0,
        "up_limit": 0,
        "alt_dl_limit": 0,
        "alt_up_limit": 0,
        "scheduler_enabled": False,
        "max_connec_per_torrent": 0,
        "max_uploads_per_torrent": 0,
    }
    qbit("POST", "/api/v2/app/setPreferences", form={"json": json.dumps(prefs)})


def qbit_set_mode(mode):
    qbit("POST", "/api/v2/app/setPreferences", form={"json": json.dumps({"encryption": QBIT_PREF[mode]})})
    got = json.loads(qbit("GET", "/api/v2/app/preferences"))
    if got.get("encryption") != QBIT_PREF[mode]:
        fail(f"qBittorrent did not take encryption={QBIT_PREF[mode]} (got {got.get('encryption')})")


def seed():
    retry("qBittorrent API", lambda: qbit("GET", "/api/v2/app/version"))
    qbit_set_base()
    qbit_set_mode("prefer")
    with open(os.path.join(WORK, "payload.torrent"), "rb") as f:
        torrent = f.read()
    qbit(
        "POST",
        "/api/v2/torrents/add",
        form={"savepath": "/downloads", "autoTMM": "false"},
        files={"torrents": ("payload.torrent", torrent)},
    )

    def seeding():
        info = json.loads(qbit("GET", "/api/v2/torrents/info"))
        if not info or info[0]["progress"] < 1.0 or info[0]["state"] in ("checkingUP", "checkingDL", "missingFiles", "error"):
            raise RuntimeError(f"not seeding yet: {info and info[0]['state']}")
        return info[0]["state"]

    state = retry("qBittorrent seeding the payload", seeding)
    print(f"qBittorrent is seeding (state {state})")


class Rtbit:
    def __init__(self):
        self.auth = "Basic " + base64.b64encode(RTBIT_USERPASS.encode()).decode()

    def call(self, method, path, body=None):
        req = urllib.request.Request(
            f"http://{RTBIT_HOST}:3030{path}", data=body, method=method, headers={"Authorization": self.auth}
        )
        with urllib.request.urlopen(req, timeout=15) as r:
            return json.loads(r.read())


def diagnose(rt, tid):
    """Print what both sides think happened; called only when a cell has problems."""
    def show(what, fn):
        try:
            out = fn()
            text = out if isinstance(out, str) else json.dumps(out)
            print(f"   diag {what}: {text[:3000]}", file=sys.stderr)
        except Exception as e:  # noqa: BLE001 - diagnostics must never mask the failure
            print(f"   diag {what}: unavailable ({e})", file=sys.stderr)

    show("rtbit peer_stats", lambda: rt.call("GET", f"/torrents/{tid}/peer_stats?state=all"))
    show("rtbit stats", lambda: rt.call("GET", f"/torrents/{tid}/stats/v1"))
    show("qbit torrent", lambda: json.loads(qbit("GET", "/api/v2/torrents/info")))
    def qbit_torrent_peers():
        h = json.loads(qbit("GET", "/api/v2/torrents/info"))[0]["hash"]
        return json.loads(qbit("GET", f"/api/v2/sync/torrentPeers?hash={h}&rid=0"))

    show("qbit torrent peers", qbit_torrent_peers)
    show("qbit peer log", lambda: json.loads(qbit("GET", "/api/v2/log/peers")))
    show("qbit log", lambda: json.loads(qbit("GET", "/api/v2/log/main")))


def check_counter(name, expr, value):
    ok = value >= int(expr[2:]) if expr.startswith(">=") else value == int(expr)
    return ok, f"mse_{name}={value} (want {expr})"


def cell(rt_mode, qb_mode):
    exp = CELLS[(rt_mode, qb_mode)]
    label = f"rtbit={rt_mode} qbit={qb_mode}"
    rt = Rtbit()
    retry("rtbit API", lambda: rt.call("GET", "/stats"))
    qbit_set_mode(qb_mode)

    qbit_ip = socket.gethostbyname(QBIT_HOST)
    with open(os.path.join(WORK, "payload.torrent"), "rb") as f:
        torrent = f.read()
    added = rt.call(
        "POST",
        "/torrents?" + urllib.parse.urlencode({"initial_peers": f"{qbit_ip}:{QBIT_BT_PORT}", "overwrite": "true"}),
        body=torrent,
    )
    tid = added["id"]
    counters = lambda: rt.call("GET", "/stats")["mse"]  # noqa: E731
    stats = lambda: rt.call("GET", f"/torrents/{tid}/stats/v1")  # noqa: E731

    problems = []
    if exp["result"] == "complete":
        end = time.monotonic() + DEADLINE
        while not stats()["finished"]:
            if time.monotonic() > end:
                problems.append(f"transfer did not complete within {DEADLINE:.0f}s ({stats()['progress_bytes']} bytes)")
                break
            time.sleep(1)
        else:
            want = open(os.path.join(WORK, "payload.sha256")).read().strip()
            found = [os.path.join(d, "payload.bin") for d, _, fs in os.walk("/dl") if "payload.bin" in fs]
            if not found:
                problems.append("completed but payload.bin is not in the download folder")
            elif hashlib.sha256(open(found[0], "rb").read()).hexdigest() != want:
                problems.append("downloaded payload.bin differs from the seeded payload")
    else:
        # Evidence first where rtbit has some: a required handshake that fails shows in mse_fail.
        if exp["mse"].get("fail", "0") != "0":
            end = time.monotonic() + DEADLINE
            while counters()["mse_fail"] < 1 and time.monotonic() < end:
                time.sleep(1)
            # Outcome, not just time: the stall must be the failed handshake.
            if counters()["mse_fail"] < 1:
                problems.append(f"no mse_fail within {DEADLINE:.0f}s: the stall is not an MSE handshake failure")
        # A stall must never be rtbit rejecting a plaintext peer: qBittorrent does
        # not connect in here, so mse_in_rejected_plain stays 0 (checked below).
        # ("disabled", "required") has no rtbit-side counter: rtbit sends plain
        # and qBittorrent drops it, so only the window and zero counters show it.
        # Absence can only be shown over a window.
        time.sleep(STALL_WINDOW)
        s = stats()
        if s["finished"] or s["progress_bytes"] > 0:
            problems.append(f"expected no transfer, got {s['progress_bytes']} bytes (finished={s['finished']})")

    snap = counters()
    for name, expr in exp["mse"].items():
        ok, text = check_counter(name, expr, snap[f"mse_{name}"])
        if not ok:
            problems.append(text)
    for name in ("in_ok", "in_rejected_plain"):  # qBittorrent never connects to rtbit here
        if snap[f"mse_{name}"] != 0:
            problems.append(f"mse_{name}={snap[f'mse_{name}']} (want 0)")

    if problems:
        diagnose(rt, tid)

    result = dict(cell=label, rtbit=rt_mode, qbit=qb_mode, expect=exp, mse=snap, problems=problems)
    with open(os.path.join(WORK, f"cell-{rt_mode}-{qb_mode}.json"), "w") as f:
        json.dump(result, f, indent=2)
    print(f"{'FAIL' if problems else 'ok  '} {label}: {exp['result']}, mse {json.dumps(snap)}")
    for p in problems:
        print(f"     - {p}", file=sys.stderr)
    return not problems


def check_pcap(cell_json, pcap):
    with open(cell_json) as f:
        res = json.load(f)
    with open(pcap, "rb") as f:
        raw = f.read()
    label = res["cell"]
    n = raw.count(PLAIN_MARK)
    if len(raw) < 1000:
        fail(f"{label}: capture is empty or truncated ({len(raw)} bytes), so it proves nothing")
    wire = res["expect"]["wire"]
    if wire == "encrypted" and n:
        fail(f'{label}: "BitTorrent protocol" appears {n} time(s) on the wire')
    if wire == "plain" and not n:
        fail(f'{label}: expected a plaintext handshake on the wire, found none (capture not working?)')
    print(f'ok   {label}: wire={wire}, "BitTorrent protocol" seen {n} time(s), {len(raw)} bytes captured')


def main(argv):
    if argv[0] == "make-torrent":
        make_torrent(argv[1])
    elif argv[0] == "seed":
        seed()
    elif argv[0] == "cell":
        sys.exit(0 if cell(argv[1], argv[2]) else 1)
    elif argv[0] == "check-pcap":
        check_pcap(argv[1], argv[2])
    else:
        fail(f"unknown subcommand {argv[0]}")


if __name__ == "__main__":
    http.client.HTTPConnection.debuglevel = 0
    main(sys.argv[1:])
