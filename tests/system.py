#!/usr/bin/env python3
"""Exercise the actual service against loopback RTSP. Never targets a running NAS."""
from concurrent.futures import ThreadPoolExecutor
import http.cookiejar
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess as sp
import sys
import tempfile
from threading import Barrier
import time
import urllib.error
import urllib.request

BINARY = Path(os.environ.get("OPENNVR_TEST_BINARY", "target/debug/opennvr")).resolve()


def wait(predicate, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        result = predicate()
        if result:
            return result
        time.sleep(0.15)
    raise AssertionError(f"condition timed out at line {predicate.__code__.co_firstlineno}")


def decode(file):
    data = sp.check_output(["ffprobe", "-v", "error", "-select_streams", "v:0", "-count_frames",
                           "-show_entries", "stream=codec_name,width,height,nb_read_frames", "-of", "json", file])
    stream = json.loads(data)["streams"][0]
    assert (stream["codec_name"], stream["width"], stream["height"]) == ("h264", 320, 240)
    assert int(stream["nb_read_frames"]) > 0
    sp.run(["ffmpeg", "-v", "error", "-xerror", "-i", file, "-f", "null", "-"], check=True)
    return int(stream["nb_read_frames"])


class TestServer:
    def __init__(self, path):
        self.data = path
        self.process = None
        self.owner = dict(name="owner", password=secrets.token_urlsafe(24))

    def connect(self, origin):
        self.origin = origin
        self.jar = http.cookiejar.CookieJar()
        self.client = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                                 urllib.request.HTTPCookieProcessor(self.jar))
        self.csrf = ""

    def start(self, secure=False):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            addr = "127.0.0.1:" + str(sock.getsockname()[1])
        self.connect("http://" + addr)
        self.process = sp.Popen([BINARY], env={**os.environ, "OPENNVR_DATA": str(self.data),
                                              "OPENNVR_BIND": addr, "OPENNVR_SECURE": "1" if secure else "0"})
        if not self.data.exists():
            time.sleep(1)
            assert not self.data.exists()
            self.data.mkdir(mode=0o700)

        def ready():
            assert self.process.poll() is None
            try:
                return self.request("session")
            except (OSError, TimeoutError):
                return None

        if wait(ready)["setup"]:
            self.request("setup", {**self.owner, "token": (self.data / "setup.token").read_text()})
        else:
            self.request("login", self.owner)

    def stop(self, crash=False):
        if self.process and self.process.poll() is None:
            (self.process.kill if crash else self.process.terminate)()
            self.process.wait(timeout=15)
            if not crash:
                assert self.process.returncode == 0

    def request(self, path, body=None, code=200, **headers):
        expected = (code,) if isinstance(code, int) else code
        if body is not None:
            headers = {"Content-Type": "application/json", "X-CSRF": self.csrf, **headers}
            body = json.dumps(body).encode()
        req = urllib.request.Request(self.origin + "/api/" + path, body, headers)
        try:
            with self.client.open(req, timeout=20) as reply:
                assert reply.status in expected
                if reply.headers.get_content_type() != "application/json":
                    return reply.read()
                result = json.load(reply)
                if isinstance(result, dict) and "csrf" in result:
                    self.csrf = result["csrf"]
                return result
        except urllib.error.HTTPError as error:
            assert error.code in expected, (path.split("?")[0], error.code, code)
            return error.code


def password_change(server):
    def browser():
        client = TestServer(server.data)
        client.connect(server.origin)
        return client.request

    owner = server.request
    previous, racing, viewer, fresh = (browser() for _ in range(4))
    account = dict(name="observer", password=secrets.token_urlsafe(24))
    owner("users", dict(account, cameras=[]))
    viewer("login", account)
    previous("login", server.owner)
    original = owner("session")
    change = dict(current_password=server.owner["password"], new_password=secrets.token_urlsafe(24))
    fresh("password", change, 401)
    owner("password", change, 403, **{"X-CSRF": "invalid"})
    owner("password", dict(change, name=account["name"]), 422)
    for length in (11, 129):
        owner("password", dict(change, new_password="x" * length), 400)
    wrong = dict(change, current_password=secrets.token_urlsafe(24))
    owner("password", wrong, 403)
    assert previous("session")["user"] == original["user"]

    # A simultaneous login may finish before the change or see the new hash.
    # In either case it cannot leave a usable session for the old password.
    start = Barrier(2, timeout=10)

    def concurrent_login():
        start.wait()
        racing("login", server.owner, (200, 403))

    with ThreadPoolExecutor(max_workers=1) as pool:
        login = pool.submit(concurrent_login)
        start.wait()
        assert owner("password", change) == {}
        login.result()

    assert owner("session") == original
    previous("system", code=401)
    racing("system", code=401)
    fresh("login", server.owner, 403)
    server.owner["password"] = change["new_password"]
    assert fresh("login", server.owner)["user"] == original["user"]

    # A different account keeps its session and can change only its own secret.
    assert viewer("session")["user"]["name"] == account["name"]
    replacement = dict(current_password=account["password"], new_password=secrets.token_urlsafe(24))
    viewer("password", dict(replacement, name=server.owner["name"]), 422)
    assert viewer("password", replacement) == {}
    viewer("system", code=403)
    previous("login", account, 403)
    previous("login", dict(account, password=replacement["new_password"]))
    assert owner("session") == original

    # Password verification shares the login rate limiter. The first crash
    # test below restarts this disposable server and checks the new login.
    for _ in range(16):
        if owner("password", wrong, (403, 429)) == 429:
            break
    else:
        raise AssertionError("password attempts were not limited")
    previous("login", server.owner, 429)
    assert owner("session") == original


def connection_details(server):
    owner = server.request
    fields = dict(name="Synthetic", mode="off", paused=True, zones=[], sensitivity=70,
                  pre=5, post=5, priority=1, days=0)
    secret = secrets.token_urlsafe(24)
    cid = owner("cameras", dict(fields, url=f"rtsp://camera.invalid/main?token={secret}",
                                sub_url=f"rtsp://[::1]:8554/{secret}/stream",
                                username="synthetic-user", password=secret))["id"]
    path = f"cameras/{cid}/connection"
    with server.client.open(server.origin + "/api/" + path, timeout=10) as response:
        assert response.headers["Cache-Control"] == "no-store"
        assert json.load(response) == {"main": "camera.invalid:554", "secondary": "[::1]:8554",
                                       "authenticated": True}
    visitor = TestServer(server.data)
    visitor.connect(server.origin)
    visitor.request(path, code=401)
    viewer = dict(name="camera-viewer", password=secrets.token_urlsafe(24))
    owner("users", dict(viewer, cameras=[cid]))
    visitor.request("login", viewer)
    visitor.request(path, code=403)
    for request in (owner, visitor.request):
        row = next(c for c in request("cameras") if c["id"] == cid)
        assert not row.keys() & {"main", "secondary", "authenticated", "url", "sub_url",
                                 "username", "password", "secret"}
        assert all(text not in json.dumps(row) for text in
                   ("camera.invalid", "[::1]", "synthetic-user", secret))
    owner("cameras", dict(fields, id=cid, sub_url="", username="", password=""))
    assert owner(path) == {"main": "camera.invalid:554", "secondary": None, "authenticated": False}
    owner("logout", {})
    owner(path, code=401)


def push_status(server):
    # No cameras, no event types and no test command. Check only registration
    # metadata against simulated public points. Nothing leaves the recorder.
    owner = server.request
    account = dict(name="push-viewer", password=secrets.token_urlsafe(24))
    owner("users", dict(account, cameras=[]))
    visitor = TestServer(server.data)
    visitor.connect(server.origin)
    visitor.request("push", code=401)
    visitor.request("login", account)
    key = owner("push")["key"]
    empty = dict(key=key, total=0, apple=0, registered=None)
    assert owner("push") == empty
    ids = []
    for domain in ("web.push.apple.com", "fcm.googleapis.com/fcm/send"):
        keys = dict(p256dh=key, auth=secrets.token_urlsafe(16))
        subscription = dict(endpoint="https://" + domain + "/synthetic", keys=keys)
        reply = owner("push", dict(action="subscribe", subscription=subscription, cameras=[],
                                   types=[], start="", end="", zone="UTC"))
        ids.append(reply["id"])
    headers = {"X-Push-Device": ids[0]}
    assert owner("push", **headers) == dict(empty, total=2, apple=1, registered=True)
    assert visitor.request("push", **headers) == dict(empty, registered=False)
    assert owner("push", code=400, **{"X-Push-Device": "invalid"}) == 400
    for device in ids:
        owner("push", dict(action="unsubscribe", id=device))
    assert owner("push", **headers) == dict(empty, registered=False)


def run(root, server, port):
    s = server.request
    server.start()
    password_change(server)
    s("system", {"quota_mb": 80, "reserve_mb": 1}, 403, **{"X-CSRF": "invalid"})
    s("system", {"quota_mb": 80, "reserve_mb": 1})
    camera = dict(name="Counter", mode="continuous", zones=[], sensitivity=100, pre=5,
                  post=2, priority=5, days=0)
    cid = s("cameras", dict(camera, url=f"rtsp://127.0.0.1:{port}/stream"))["id"]
    query = f"?camera={cid}&from={int(time.time() * 1000)-3600000}&to={int(time.time() * 1000)+3600000}"
    media = server.data / "archive"

    def ready():
        cam = s("cameras")[0]
        assert "url" not in cam and "secret" not in cam and "password" not in cam
        return cam["last_saved"] if cam["recording"] else None

    def control(mode):
        (root / "mode").write_text(mode)

    for i in range(3):
        wait(ready)
        assert s(f"cameras/{cid}/snapshot").startswith(b"\xff\xd8")
        time.sleep(0.25)
        server.stop(crash=True)
        assert len(list(media.glob("*.part"))) == 1
        restart = time.monotonic()
        server.start()
        clips = s("archive" + query)
        assert len(clips) == i + 1
        frames = decode(media / (cid + "_" + str(clips[-1]["start"]) + "_" + clips[-1]["id"] + ".mp4"))
        wait(ready)
        assert time.monotonic() - restart < 90
        print(f"crash {i + 1}: {frames} frames recovered, first durable write within {time.monotonic()-restart:.1f}s")
    control("stall")
    wait(lambda: s("cameras")[0]["status"] == "stalled", 20)
    assert s("cameras")[0]["reason"] == "stalled"
    control("live")
    wait(ready, 60)
    assert s("cameras")[0]["reason"] is None
    status = s("cameras")[0]
    assert status["codec"] == status["detector_codec"] == "H.264"
    assert status["detector_size"] == [320, 240] and status["last_detector_input"]
    control("down")
    wait(lambda: s("cameras")[0]["status"] == "offline")
    # Replacing a disconnected worker must preserve the open incident until
    # the first usable frame. A second failed connection is the same outage.
    def open_links():
        return [e["id"] for e in s("events" + query)
                if e["kind"] in ("offline", "stalled") and e["end"] is None]

    gap, = wait(open_links)
    s("cameras", dict(camera, id=cid))
    wait(lambda: s("cameras")[0]["status"] == "offline")
    assert open_links() == [gap]
    control("live")
    wait(ready, 60)
    assert not open_links()
    events = s("events" + query)
    assert all(any(e["kind"] == k and e["end"] is not None for e in events) for k in ("offline", "stalled", "restart"))
    control("still")
    s("cameras", dict(camera, id=cid, mode="motion"))
    time.sleep(3)
    assert not s("cameras")[0]["recording"]
    control("live")
    wait(ready)
    control("still")
    wait(lambda: not s("cameras")[0]["recording"])
    assert any(e["kind"] == "motion" and e["video"] for e in s("events" + query))
    clips = s("archive" + query)
    assert len(set(c["id"] for c in clips)) == len(clips)
    video = "video/" + clips[0]["id"]
    assert s(video, code=206, Range="bytes=4-7") == b"ftyp"
    assert s(video + "/snapshot?at=0").startswith(b"\xff\xd8")
    assert s(video + "/snapshot?at=550").startswith(b"\xff\xd8")
    s(video + "/snapshot?at=9999999", code=400)
    s(video + "/protect", {"protected": True})
    s("cameras", dict(camera, id=cid, mode="motion", paused=True))
    assert s("cameras")[0]["status"] == "paused"
    s(f"cameras/{cid}/snapshot", code=503)
    assert s(video, code=206, Range="bytes=4-7") == b"ftyp"
    viewer = dict(name="viewer", password=secrets.token_urlsafe(22))
    s("users", dict(viewer, cameras=[]))
    s("logout", {})
    s(video, code=401)
    s("login", viewer)
    assert s("cameras") == []
    s(video, code=404)
    s(video + "/snapshot?at=0", code=404)
    s("archive" + query, code=404)
    s(f"cameras/{cid}/snapshot", code=404)
    s("system", code=403)
    server.stop()
    # Simulate the durable rename having happened before the SQLite INSERT.
    with sqlite3.connect(server.data / "index.sqlite") as db:
        db.execute("DELETE FROM clips WHERE id=?", [clips[-1]["id"]])
    for _ in range(2):
        server.start()
        assert len(s("archive" + query)) == len(clips)
        assert s("cameras")[0]["paused"]
        server.stop()
    files = list(media.glob("*.mp4"))
    assert len(files) == len(clips)
    print("verified clips:", len(files), "decoded frames:", sum(map(decode, files)))
    server.start()
    push_status(server)
    connection_details(server)
    server.stop()
    # Test the actual login response with the two browser-visible paths. The
    # cookie jar evaluates synthetic URLs locally without contacting a proxy.
    server.start(secure=True)
    with server.client.open(urllib.request.Request(
            server.origin + "/api/login", json.dumps(server.owner).encode(),
            {"Content-Type": "application/json"}), timeout=20) as response:
        assert response.status == 200
        for mount in ("/", "/opennvr/"):
            jar = http.cookiejar.CookieJar()
            origin = "https://recorder.invalid"
            jar.extract_cookies(response, urllib.request.Request(origin + mount + "api/login"))
            cookie, = list(jar)
            assert cookie.secure and cookie.path == mount + "api"
            assert cookie.has_nonstandard_attr("HttpOnly")
            for url, expected in ((origin + mount + "api/cameras", True),
                                  (origin + "/webapi", False),
                                  (origin + mount + "app.js", False),
                                  ("http://recorder.invalid" + mount + "api/session", False)):
                request = urllib.request.Request(url)
                jar.add_cookie_header(request)
                assert request.has_header("Cookie") == expected
    server.stop()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        test = TestServer(root / "volume")
        rtsp = sp.Popen([sys.executable, "tests/rtsp_fixture.py", "--port", "0", "--control", root / "mode"],
                        text=True, stdout=sp.PIPE)
        try:
            run(root, test, int(rtsp.stdout.readline()))
        finally:
            test.stop()
            rtsp.terminate()
            rtsp.wait(timeout=10)
