#!/usr/bin/env python3
"""Prove a stalled camera does not interrupt healthy streams on the same service."""
from contextlib import ExitStack
from pathlib import Path
import subprocess as sp
import sqlite3
import sys
import tempfile
import time

from system import TestServer, decode, wait


def source(context, mode, *, hevc=False):
    command = [sys.executable, "tests/rtsp_fixture.py", "--port", "0", "--control", mode]
    if hevc:
        command.append("--hevc")
    child = sp.Popen(command, text=True, stdout=sp.PIPE)
    context.callback(child.wait, timeout=10)
    context.callback(child.terminate)
    return int(child.stdout.readline())


def run():
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        healthy = source(context, root / "healthy")
        isolated = source(context, root / "isolated")
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        request("system", {"quota_mb": 100, "reserve_mb": 1})
        started = int(time.time() * 1000)
        cameras = []
        for i in range(7):
            port = healthy if i else isolated
            settings = dict(name=f"Counter {i}", url=f"rtsp://127.0.0.1:{port}/stream",
                            mode="continuous", zones=[], sensitivity=90, pre=5,
                            post=2, priority=5, days=0)
            cameras.append(request("cameras", settings)["id"])

        def states():
            return {c["id"]: c for c in request("cameras")}

        wait(lambda: all(c["recording"] for c in states().values()), 30)
        previous = states()
        (root / "isolated").write_text("stall")
        wait(lambda: states()[cameras[0]]["status"] == "stalled", 20)
        during = states()
        for camera in cameras[1:]:
            assert during[camera]["recording"]
            assert during[camera]["last_saved"] > previous[camera]["last_saved"]
        (root / "isolated").write_text("live")
        wait(lambda: states()[cameras[0]]["recording"], 60)

        def clips(camera):
            return request(f"archive?camera={camera}&from={started-1000}&to={started+120000}")

        wait(lambda: all(clips(c) for c in cameras), 45)
        for camera in cameras:
            interval = f"?camera={camera}&from={started-1000}&to={started+120000}"
            failures = [e for e in request("events" + interval) if e["kind"] != "motion"]
            if camera != cameras[0]:
                assert not failures
                first = clips(camera)[0]
                assert 29000 <= first["end"] - first["start"] <= 32000
            else:
                assert any(e["kind"] == "stalled" and e["end"] for e in failures)
        service.stop()
        with sqlite3.connect(data / "index.sqlite") as db:
            timestamps = dict(db.execute("SELECT camera,last FROM heartbeat"))
        assert set(timestamps) == set(cameras)
        assert all(timestamps[c] > previous[c]["last_frame"] for c in cameras)
        files = list((data / "archive").glob("*.mp4"))
        assert len(files) >= 14
        assert not list((data / "archive").glob("*.part"))
        print("Independent streams:", len(cameras), "files:", len(files),
              "decoded frames:", sum(map(decode, files)))


if __name__ == "__main__":
    run()
