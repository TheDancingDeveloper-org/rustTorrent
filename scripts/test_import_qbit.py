#!/usr/bin/env python3
"""Tests for scripts/import-qbit against a fake WebUI API v2 server.

Run: python3 scripts/test_import_qbit.py
"""
import contextlib
import hashlib
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import tempfile
import threading
import unittest
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
_loader = importlib.machinery.SourceFileLoader("import_qbit", os.path.join(HERE, "import-qbit"))
_spec = importlib.util.spec_from_loader("import_qbit", _loader)
iq = importlib.util.module_from_spec(_spec)
_loader.exec_module(iq)


def benc(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, str):
        v = v.encode()
    if isinstance(v, bytes):
        return b"%d:%s" % (len(v), v)
    if isinstance(v, list):
        return b"l" + b"".join(benc(x) for x in v) + b"e"
    if isinstance(v, dict):
        items = sorted((k.encode() if isinstance(k, str) else k, x) for k, x in v.items())
        return b"d" + b"".join(benc(k) + benc(x) for k, x in items) + b"e"
    raise TypeError(v)


def make_torrent(name):
    info = {"name": name, "piece length": 16384, "pieces": b"\0" * 20, "length": 1}
    return benc({"announce": "http://t/a", "info": info}), hashlib.sha1(benc(info)).hexdigest()


class FakeApi:
    def __init__(self, hashes=(), categories=(), password=None):
        self.hashes = set(hashes)
        self.categories = set(categories)
        self.password = password
        self.calls = []
        self.adds = []
        self.tracker_posts = []
        self.auto_trackers = []
        self.downloads_posts = []
        self.reject = None  # substring: URLs containing it get a 400 echoing the URL
        self.bad_downloads_json = False

    def serve(self):
        api = self

        class H(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def _send(self, code, body, headers=()):
                data = body if isinstance(body, bytes) else body.encode()
                self.send_response(code)
                for k, v in headers:
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def _authed(self):
                return api.password is None or "SID=good" in (self.headers.get("Cookie") or "")

            def do_GET(self):
                path = urllib.parse.urlparse(self.path).path
                api.calls.append(("GET", path))
                if not self._authed():
                    return self._send(403, "Forbidden")
                if path == "/session/downloads":
                    if not self.headers.get("Authorization", "").startswith("Basic "):
                        return self._send(401, "no basic auth")
                    if api.bad_downloads_json:
                        return self._send(200, "<html>not json")
                    return self._send(200, json.dumps({"incomplete_file_suffix": True,
                                                       "auto_trackers": api.auto_trackers}))
                if path == "/api/v2/torrents/info":
                    return self._send(200, json.dumps([{"hash": h} for h in api.hashes]))
                if path == "/api/v2/torrents/categories":
                    return self._send(200, json.dumps(
                        {c: {"name": c, "savePath": ""} for c in api.categories}))
                self._send(404, "")

            def do_POST(self):
                path = self.path
                body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
                api.calls.append(("POST", path))
                if path == "/session/downloads":
                    if not self.headers.get("Authorization", "").startswith("Basic "):
                        return self._send(401, "no basic auth")
                    payload = json.loads(body)
                    for u in payload["auto_trackers"]:
                        if api.reject and api.reject in u:
                            return self._send(400, f'invalid tracker URL "{u}"')
                    api.downloads_posts.append(payload)
                    api.auto_trackers = payload["auto_trackers"]
                    return self._send(200, "{}")
                if path == "/api/v2/auth/login":
                    form = urllib.parse.parse_qs(body.decode())
                    if form.get("password") == [api.password]:
                        return self._send(200, "Ok.", [("Set-Cookie", "SID=good; path=/")])
                    return self._send(200, "Fails.")
                if not self._authed():
                    return self._send(403, "Forbidden")
                if path == "/api/v2/torrents/createCategory":
                    api.categories.add(urllib.parse.parse_qs(body.decode())["category"][0])
                elif path == "/api/v2/torrents/add":
                    api.adds.append(self._multipart(body))
                elif path == "/api/v2/torrents/addTrackers":
                    form = urllib.parse.parse_qs(body.decode())
                    for u in form["urls"][0].split("\n"):
                        if api.reject and api.reject in u:
                            return self._send(400, f'invalid tracker URL "{u}"')
                    api.tracker_posts.append((form["hash"][0], form["urls"][0].split("\n")))
                elif path == "/api/v2/torrents/recheck":
                    api.calls[-1] = ("POST", path, urllib.parse.parse_qs(body.decode())["hashes"][0])
                else:
                    return self._send(404, "")
                self._send(200, "Ok.")

            def _multipart(self, body):
                boundary = self.headers["Content-Type"].split("boundary=")[1].encode()
                fields = {}
                for part in body.split(b"--" + boundary):
                    head, sep, val = part.partition(b"\r\n\r\n")
                    if not sep:
                        continue
                    name = head.split(b'name="')[1].split(b'"')[0].decode()
                    fields[name] = val[:-2]
                return fields

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return f"http://127.0.0.1:{self.server.server_address[1]}"


class ImportTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.bt = self.tmp.name
        self.hashes = {}
        for name, cat, tags, save in [("alpha", "movies", ["hd"], "/qbtdownloads/movies"),
                                      ("beta", "tv", [], "/qbtdownloads/tv"),
                                      ("gamma", "", [], "/qbtdownloads")]:
            data, h = make_torrent(name)
            self.hashes[name] = h
            with open(os.path.join(self.bt, h + ".torrent"), "wb") as f:
                f.write(data)
            with open(os.path.join(self.bt, h + ".fastresume"), "wb") as f:
                fr = {"qBt-savePath": save, "qBt-category": cat, "qBt-tags": tags,
                      "paused": 0, "qBt-ratioLimit": -2000}
                if name == "alpha":
                    fr["trackers"] = [[b"https://t1.example/announce?pk=SECRET",
                                       b"udp://t2.example:80/announce"],
                                      [b"https://t1.example/announce?pk=SECRET"]]
                elif name == "beta":
                    fr["trackers"] = [b"http://t3.example/a", b"ftp://nope", b"garbage"]
                f.write(benc(fr))
        with open(os.path.join(self.bt, "0" * 40 + ".fastresume"), "wb") as f:
            f.write(benc({"qBt-savePath": "/x"}))  # orphan: no .torrent

    def tearDown(self):
        self.tmp.cleanup()
        api = getattr(self, "api", None)
        if api:
            api.server.shutdown()
            api.server.server_close()

    def run_tool(self, *args, env=None):
        out, err = io.StringIO(), io.StringIO()
        old = dict(os.environ)
        os.environ.pop("RUSTTORRENT_USERNAME", None)
        os.environ.pop("RUSTTORRENT_PASSWORD", None)
        os.environ.update(env or {})
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = iq.main(list(args))
        finally:
            os.environ.clear()
            os.environ.update(old)
        return code, (json.loads(out.getvalue()) if out.getvalue() else None)

    def snapshot(self):
        snap = {}
        for f in os.listdir(self.bt):
            with open(os.path.join(self.bt, f), "rb") as fh:
                snap[f] = fh.read()
        return snap

    def test_dry_run_is_default_and_writes_nothing(self):
        self.api = FakeApi(hashes=[self.hashes["beta"]], categories=["tv"])
        url = self.api.serve()
        before = self.snapshot()
        code, rep = self.run_tool(self.bt, "--url", url)
        self.assertEqual(code, 0)
        self.assertEqual(rep["mode"], "dry-run")
        self.assertEqual(rep["status"], {"new": 2, "already-present": 1})
        self.assertEqual(rep["missing_categories"], ["movies"])
        self.assertEqual(rep["errors"], 1)
        self.assertFalse(any(c[0] == "POST" for c in self.api.calls))
        self.assertEqual(self.api.adds, [])
        self.assertEqual(self.snapshot(), before)

    def test_apply_adds_stopped_with_path_category_tags(self):
        self.api = FakeApi(hashes=[self.hashes["beta"]], categories=["tv"], password="pw")
        url = self.api.serve()
        code, rep = self.run_tool(self.bt, "--url", url, "--apply",
                                  env={"RUSTTORRENT_USERNAME": "admin",
                                       "RUSTTORRENT_PASSWORD": "pw"})
        self.assertEqual(code, 0)
        self.assertEqual(rep["result"]["categories_created"], ["movies"])
        self.assertIn("movies", self.api.categories)
        self.assertEqual(len(self.api.adds), 2)
        by_path = {a["savepath"]: a for a in self.api.adds}
        alpha = by_path[b"/qbtdownloads/movies"]
        self.assertEqual(alpha["stopped"], b"true")
        self.assertEqual(alpha["category"], b"movies")
        self.assertEqual(alpha["tags"], b"hd")
        self.assertEqual(hashlib.sha1(iq.info_slice(alpha["torrents"])).hexdigest(),
                         self.hashes["alpha"])
        gamma = by_path[b"/qbtdownloads"]
        self.assertNotIn("category", gamma)

    def test_apply_restores_trackers_from_fastresume(self):
        self.api = FakeApi()
        url = self.api.serve()
        code, rep = self.run_tool(self.bt, "--url", url, "--apply")
        self.assertEqual(code, 0)
        posts = dict(self.api.tracker_posts)
        self.assertEqual(posts[self.hashes["alpha"]],
                         ["https://t1.example/announce?pk=SECRET",
                          "udp://t2.example:80/announce"])
        self.assertEqual(posts[self.hashes["beta"]], ["http://t3.example/a"])
        # a torrent with no fastresume trackers triggers no call
        self.assertNotIn(self.hashes["gamma"], posts)
        self.assertEqual(rep["result"]["trackers_restored"], 2)

    def test_no_trackers_flag(self):
        self.api = FakeApi()
        url = self.api.serve()
        code, _ = self.run_tool(self.bt, "--url", url, "--apply", "--no-trackers")
        self.assertEqual(code, 0)
        self.assertEqual(self.api.tracker_posts, [])

    def test_dry_run_reports_tracker_counts_without_urls(self):
        code, rep = self.run_tool(self.bt, "--offline", "--details")
        self.assertEqual(code, 0)
        self.assertEqual(rep["with_trackers_in_fastresume"], 2)
        self.assertEqual(rep["trackers_in_fastresume"], 3)
        self.assertNotIn("SECRET", json.dumps(rep))

    def test_parse_trackers_shapes(self):
        self.assertEqual(iq.parse_trackers([b"http://a/x", [b"udp://b:1/x"]]),
                         ["http://a/x", "udp://b:1/x"])
        self.assertEqual(iq.parse_trackers(b"http://a/x,https://b/y\nhttp://a/x"),
                         ["http://a/x", "https://b/y"])
        self.assertEqual(iq.parse_trackers(None), [])
        self.assertEqual(iq.parse_trackers([b"magnet:?x", 5]), [])

    def write_conf(self, body):
        path = os.path.join(self.tmp.name, "qBittorrent.conf")
        with open(path, "w") as f:
            f.write(body)
        return path

    CONF = ('[BitTorrent]\nSession\\AddTrackersEnabled=true\n'
            'Session\\AdditionalTrackers="udp://x.example:1/a\\nhttps://y.example/a\\nbogus"\n')

    def test_read_additional_trackers(self):
        urls, enabled = iq.read_additional_trackers(self.write_conf(self.CONF))
        self.assertEqual(urls, ["udp://x.example:1/a", "https://y.example/a"])
        self.assertTrue(enabled)
        _, enabled = iq.read_additional_trackers(self.write_conf(
            self.CONF.replace("Enabled=true", "Enabled=false")))
        self.assertFalse(enabled)

    def test_qbit_conf_merges_auto_trackers(self):
        self.api = FakeApi(password="pw")
        self.api.auto_trackers = ["https://y.example/a", "http://keep.example/a"]
        url = self.api.serve()
        conf = self.write_conf(self.CONF)
        code, rep = self.run_tool(self.bt, "--url", url, "--apply", "--qbit-conf", conf,
                                  env={"RUSTTORRENT_USERNAME": "admin",
                                       "RUSTTORRENT_PASSWORD": "pw"})
        self.assertEqual(code, 0)
        self.assertEqual(self.api.auto_trackers,
                         ["https://y.example/a", "http://keep.example/a", "udp://x.example:1/a"])
        self.assertEqual(self.api.downloads_posts[0]["incomplete_file_suffix"], True)
        self.assertEqual(rep["result"]["auto_trackers"], {"before": 2, "after": 3, "capped": False})
        self.assertNotIn("example", json.dumps(rep))

    def test_qbit_conf_dry_run_and_disabled_do_not_post(self):
        self.api = FakeApi()
        url = self.api.serve()
        conf = self.write_conf(self.CONF)
        code, rep = self.run_tool(self.bt, "--url", url, "--qbit-conf", conf)
        self.assertEqual(code, 0)
        self.assertEqual(rep["qbit_conf"], {"additional_trackers": 2, "enabled_in_source": True})
        off = self.write_conf(self.CONF.replace("Enabled=true", "Enabled=false"))
        self.run_tool(self.bt, "--url", url, "--apply", "--qbit-conf", off)
        self.assertEqual(self.api.downloads_posts, [])

    # --- review fixes ---------------------------------------------------

    def test_error_bodies_and_urls_never_reach_the_report(self):
        # B1: the server echoes a rejected URL (with passkey) in its 400 body.
        self.api = FakeApi(password="pw")
        self.api.reject = "SECRET"
        url = self.api.serve()
        conf = self.write_conf('Session\\AdditionalTrackers="https://z.example/a?pk=SECRET"\n')
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            os.environ["RUSTTORRENT_USERNAME"], os.environ["RUSTTORRENT_PASSWORD"] = "a", "pw"
            try:
                code = iq.main([self.bt, "--url", url, "--apply", "--qbit-conf", conf])
            finally:
                del os.environ["RUSTTORRENT_USERNAME"], os.environ["RUSTTORRENT_PASSWORD"]
        self.assertNotIn("SECRET", out.getvalue() + err.getvalue())
        rep = json.loads(out.getvalue())
        self.assertEqual(code, 1)  # alpha has a SECRET tracker too, rejected and counted
        self.assertEqual(rep["result"]["auto_trackers"]["rejected"], 1)
        self.assertEqual(self.api.downloads_posts, [])

    def test_alpha_tracker_rejection_keeps_valid_urls_and_hides_url(self):
        self.api = FakeApi()
        self.api.reject = "SECRET"
        url = self.api.serve()
        code, rep = self.run_tool(self.bt, "--url", url, "--apply")
        posts = dict(self.api.tracker_posts)
        # alpha's batch has one SECRET url: retried one by one, the good one lands
        self.assertEqual(posts[self.hashes["alpha"]], ["udp://t2.example:80/announce"])
        self.assertEqual(code, 1)
        self.assertNotIn("SECRET", json.dumps(rep))

    def test_scrub_hides_urls(self):
        self.assertEqual(iq.scrub('HTTP 400 invalid tracker URL "http://h/a?pk=S"'),
                         'HTTP 400 invalid tracker URL "<url>')
        self.assertNotIn("S", iq.scrub("udp://x:1/y?pk=S").replace("<url>", ""))

    def test_invalid_entries_are_dropped_not_fatal(self):
        # B2
        long_url = b"http://h.example/" + b"a" * 5000
        got = iq.parse_trackers([b"http://", b"https:///x", b"udp://:80/x", long_url,
                                 b"http://has space/x", b"http://ok.example/a"])
        self.assertEqual(got, ["http://ok.example/a"])

    def test_merge_is_capped_and_deduped(self):
        existing = [f"http://e{i}.example/a" for i in range(250)]
        wanted = [f"http://w{i}.example/a" for i in range(20)] + [existing[0]]
        merged = iq.merge_trackers(existing, wanted)
        self.assertEqual(len(merged), 256)
        self.assertEqual(merged[:250], existing)
        self.assertEqual(len(set(merged)), 256)

    def test_comma_inside_url_is_kept(self):
        # R1
        self.assertEqual(iq.parse_trackers([b"http://t/announce?a=1,2"]),
                         ["http://t/announce?a=1,2"])
        self.assertEqual(iq.parse_trackers(b"http://a/x,http://b/y?q=1,2"),
                         ["http://a/x", "http://b/y?q=1"])  # top-level string splits on commas
        urls, _ = iq.read_additional_trackers(self.write_conf(
            'Session\\AdditionalTrackers="http://t/a?x=1,2\\nudp://u:1/a"\n'))
        self.assertEqual(urls, ["http://t/a?x=1,2", "udp://u:1/a"])

    def test_bad_downloads_json_still_prints_report(self):
        # R2: ValueError from a non-JSON body must not crash after torrents were added
        self.api = FakeApi(password="pw")
        self.api.bad_downloads_json = True
        url = self.api.serve()
        conf = self.write_conf(self.CONF)
        code, rep = self.run_tool(self.bt, "--url", url, "--apply", "--qbit-conf", conf,
                                  env={"RUSTTORRENT_USERNAME": "a", "RUSTTORRENT_PASSWORD": "pw"})
        self.assertEqual(code, 1)
        self.assertEqual(len(rep["result"]["added"]), 3)
        self.assertIn("auto_trackers_error", rep["result"])

    def test_unexpected_exception_still_prints_report(self):
        self.api = FakeApi()
        url = self.api.serve()
        orig = iq.restore_torrent_trackers
        iq.restore_torrent_trackers = lambda *a, **k: 1 / 0
        try:
            code, rep = self.run_tool(self.bt, "--url", url, "--apply")
        finally:
            iq.restore_torrent_trackers = orig
        self.assertEqual(code, 1)
        self.assertTrue(rep["result"]["tracker_failures"] or rep["result"].get("fatal"))

    def test_bad_backup_file_reports_class_name_only(self):
        with open(os.path.join(self.bt, "1" * 40 + ".fastresume"), "wb") as f:
            f.write(b"diSECRETBYTESee")
        with open(os.path.join(self.bt, "1" * 40 + ".torrent"), "wb") as f:
            f.write(b"junk")
        _, rep = self.run_tool(self.bt, "--offline")
        text = json.dumps(rep)
        self.assertNotIn("SECRETBYTES", text)
        self.assertNotIn("junk", text)

    def test_rerun_is_idempotent(self):
        self.api = FakeApi()
        url = self.api.serve()
        self.run_tool(self.bt, "--url", url, "--apply")
        self.api.hashes.update(self.hashes.values())
        code, rep = self.run_tool(self.bt, "--url", url, "--apply")
        self.assertEqual(code, 0)
        self.assertEqual(rep["result"]["added"], [])
        self.assertEqual(len(self.api.adds), 3)

    def test_recheck_batches(self):
        self.api = FakeApi()
        url = self.api.serve()
        code, rep = self.run_tool(self.bt, "--url", url, "--apply", "--recheck",
                                  "--recheck-batch", "2", "--recheck-delay", "0")
        self.assertEqual(code, 0)
        rechecks = [c for c in self.api.calls if c[1] == "/api/v2/torrents/recheck"]
        self.assertEqual([len(c[2].split("|")) for c in rechecks], [2, 1])
        self.assertEqual(rep["result"]["rechecked"], 3)

    def test_credentials_file(self):
        self.api = FakeApi(password="s3cret")
        url = self.api.serve()
        cred = os.path.join(self.tmp.name, "creds")
        with open(cred, "w") as f:
            f.write("# comment\nusername=admin\npassword=s3cret\n")
        code, rep = self.run_tool(os.path.join(self.bt), "--url", url,
                                  "--credentials-file", cred)
        self.assertEqual(code, 0)
        self.assertEqual(rep["status"]["new"], 3)

    def test_bad_login_fails(self):
        self.api = FakeApi(password="right")
        url = self.api.serve()
        code, rep = self.run_tool(self.bt, "--url", url,
                                  env={"RUSTTORRENT_USERNAME": "a", "RUSTTORRENT_PASSWORD": "wrong"})
        self.assertEqual(code, 2)
        self.assertIsNone(rep)

    def test_offline(self):
        code, rep = self.run_tool(self.bt, "--offline", "--details")
        self.assertEqual(code, 0)
        self.assertEqual(rep["status"], {"new": 3})
        self.assertNotIn("torrent_path", rep["torrents"][0])

    def test_rejected_auto_trackers_fail_the_run(self):
        class Refusing:
            def get_downloads(self):
                return {"auto_trackers": []}

            def set_auto_trackers(self, current, trackers):
                raise iq.ApiError("HTTP 500")

        info = iq.merge_auto_trackers(Refusing(), ["http://a.example/announce"])
        self.assertEqual(info["rejected"], 1)
        self.assertEqual(iq.exit_code({"result": {"auto_trackers": info}}), 1)
        self.assertEqual(iq.exit_code({"result": {}}), 0)

    def test_password_not_accepted_on_argv(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            iq.main([self.bt, "--password", "x"])


if __name__ == "__main__":
    unittest.main()
