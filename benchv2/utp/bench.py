#!/usr/bin/env python3
"""Driver for benchv2/utp (run.sh runs it in a container on the bench network).

Subcommands:
  make-torrent <dir> <name> <MiB>   deterministic payload <name>.bin and <name>.torrent
  throughput <name> <transport>     leecher downloads <name> from seeder; print one JSON line
  ledbat <name>                     on a shaped link: uTP rate alone, then beside a TCP flow

The seeder and leecher are two rtbit containers (SEEDER_HOST, LEECHER_HOST);
run.sh starts them with the transport under test and has the seeder seed.
"""
import base64
import hashlib
import json
import os
import random
import socket
import sys
import time
import urllib.parse
import urllib.request

WORK = os.environ.get("WORK_DIR", "/work")
SEEDER = os.environ.get("SEEDER_HOST", "seeder")
LEECHER = os.environ.get("LEECHER_HOST", "leecher")
USERPASS = "bench:utp-bench"
PIECE_LEN = 1024 * 1024
DEADLINE = float(os.environ.get("UTP_BENCH_DEADLINE", "600"))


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


def make_torrent(directory, name, mib):
    rng = random.Random(f"rtbit-utp-bench-{name}")
    pieces = []
    with open(os.path.join(directory, f"{name}.bin"), "wb") as f:
        for _ in range(int(mib)):
            chunk = rng.randbytes(PIECE_LEN)
            pieces.append(hashlib.sha1(chunk).digest())
            f.write(chunk)
    meta = {
        "info": {"name": f"{name}.bin", "length": int(mib) * PIECE_LEN, "piece length": PIECE_LEN, "pieces": b"".join(pieces)},
        "created by": "rtbit benchv2 utp",
    }
    with open(os.path.join(directory, f"{name}.torrent"), "wb") as f:
        f.write(bencode(meta))


def api(host, method, path, body=None):
    auth = "Basic " + base64.b64encode(USERPASS.encode()).decode()
    req = urllib.request.Request(f"http://{host}:3030{path}", data=body, method=method, headers={"Authorization": auth})
    with urllib.request.urlopen(req, timeout=15) as r:
        return json.loads(r.read())


def retry(what, fn, deadline=120.0):
    end = time.monotonic() + deadline
    while True:
        try:
            return fn()
        except Exception as e:  # noqa: BLE001 - not ready yet
            if time.monotonic() > end:
                fail(f"{what}: not ready within {deadline:.0f}s ({e})")
            time.sleep(1)


def start(name):
    """Seeder seeds <name>, leecher adds it with the seeder as its only peer. Returns the leecher's torrent id."""
    torrent = open(os.path.join(WORK, f"{name}.torrent"), "rb").read()
    for h in (SEEDER, LEECHER):
        retry(f"{h} API", lambda h=h: api(h, "GET", "/stats"))
    sid = api(SEEDER, "POST", "/torrents?overwrite=true", body=torrent)["id"]
    end = time.monotonic() + DEADLINE
    while not api(SEEDER, "GET", f"/torrents/{sid}/stats/v1")["finished"]:
        if time.monotonic() > end:
            fail("seeder never finished checking its payload")
        time.sleep(1)
    peer = f"{socket.gethostbyname(SEEDER)}:4240"
    q = urllib.parse.urlencode({"initial_peers": peer, "overwrite": "true"})
    return api(LEECHER, "POST", f"/torrents?{q}", body=torrent)["id"]


def progress(tid):
    s = api(LEECHER, "GET", f"/torrents/{tid}/stats/v1")
    return s["progress_bytes"], s["total_bytes"], s["finished"]


def live_kinds():
    p = api(LEECHER, "GET", "/stats")["peers"]
    return {"tcp": p["live_tcp"], "utp": p["live_utp"]}


def throughput(name, transport):
    tid = start(name)
    t0 = None
    kinds = None
    end = time.monotonic() + DEADLINE
    while True:
        got, total, done = progress(tid)
        if got and t0 is None:
            t0, b0 = time.monotonic(), got
        if got and kinds is None:
            kinds = live_kinds()
        if done:
            break
        if time.monotonic() > end:
            fail(f"{transport}: {got}/{total} bytes after {DEADLINE:.0f}s")
        time.sleep(0.2)
    secs = time.monotonic() - t0
    mbps = (total - b0) / secs / 1e6
    if kinds and kinds[transport] < 1:
        fail(f"{transport}: the leecher's live peer was not {transport} ({kinds})")
    out = dict(bench="throughput", transport=transport, bytes=total, seconds=round(secs, 2), mb_per_s=round(mbps, 1), live=kinds)
    print(json.dumps(out))
    with open(os.path.join(WORK, f"throughput-{transport}.json"), "w") as f:
        json.dump(out, f)


def rate(tid, secs):
    a, _, _ = progress(tid)
    t = time.monotonic()
    time.sleep(secs)
    b, _, done = progress(tid)
    if done:
        fail("payload finished during a measurement window: make it larger")
    return (b - a) / (time.monotonic() - t)


def ledbat(name):
    """uTP must yield to TCP on a full link (LEDBAT, BEP 29).

    run.sh shapes the seeder's egress to LINK_MBIT and starts an iperf3 server
    in the leecher's namespace. Measure uTP alone, then while an iperf3 TCP
    flow runs seeder -> leecher over the same link (IPERF_CMD runs it).
    """
    link = float(os.environ["LINK_MBIT"]) * 1e6 / 8
    window = float(os.environ.get("LEDBAT_WINDOW", "20"))
    tid = start(name)
    end = time.monotonic() + 120
    while progress(tid)[0] == 0:
        if time.monotonic() > end:
            fail("no uTP transfer started")
        time.sleep(0.5)
    time.sleep(5)  # past slow start
    alone = rate(tid, window)
    print(f"uTP alone: {alone / 1e6:.2f} MB/s (link {link / 1e6:.2f} MB/s)", flush=True)
    # The TCP flow is started by run.sh when it sees this marker file.
    open(os.path.join(WORK, "ledbat-start-tcp"), "w").close()
    time.sleep(5)  # let LEDBAT see the queueing delay
    beside = rate(tid, window)
    print(f"uTP beside TCP: {beside / 1e6:.2f} MB/s", flush=True)
    res = dict(bench="ledbat", link_bytes_per_s=link, utp_alone=alone, utp_beside_tcp=beside, ratio=round(beside / alone, 3) if alone else None)
    with open(os.path.join(WORK, "ledbat.json"), "w") as f:
        json.dump(res, f)
    print(json.dumps(res))
    max_share = float(os.environ.get("LEDBAT_MAX_SHARE", "0.5"))
    if alone < 0.5 * link:
        fail(f"uTP alone used {alone / link:.0%} of the link: the baseline is too weak to judge back-off")
    if beside > max_share * alone:
        fail(f"uTP kept {beside / alone:.0%} of its rate beside a TCP flow (want <= {max_share:.0%}): no LEDBAT back-off")


def main(argv):
    if argv[0] == "make-torrent":
        make_torrent(argv[1], argv[2], argv[3])
    elif argv[0] == "throughput":
        throughput(argv[1], argv[2])
    elif argv[0] == "ledbat":
        ledbat(argv[1])
    else:
        fail(f"unknown subcommand {argv[0]}")


if __name__ == "__main__":
    main(sys.argv[1:])
