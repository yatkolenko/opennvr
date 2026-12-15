#!/usr/bin/env python3
"""Restart the test recorder with seven unavailable loopback cameras.

Requires the HEVC build and FFmpeg with libx264 and libx265. The outage
lasts ten minutes by default. Only the local RTSP fixtures reject sessions.
"""
import argparse
from contextlib import ExitStack
from pathlib import Path
import signal
import tempfile
import time

from hevc import verify as decode_hevc
from isolation import source
from system import TestServer, decode, wait


def run(seconds):
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        controls = [root / "avc", root / "hevc"]
        ports = [source(context, path, hevc=bool(i)) for i, path in enumerate(controls)]
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        request("system", {"quota_mb": 200, "reserve_mb": 1})
        start = int(time.time() * 1000)
        cameras = {}
        for i in range(7):
            group = i % 2
            settings = dict(name=f"Counter {i}", url=f"rtsp://127.0.0.1:{ports[group]}/stream",
                            mode="continuous", zones=[], sensitivity=90, pre=5,
                            post=2, priority=5, days=0)
            cameras[request("cameras", settings)["id"]] = group
        assert len(cameras) == 7

        def states():
            rows = {c["id"]: c for c in request("cameras")}
            assert rows.keys() == cameras.keys()
            return rows

        def records(kind, camera):
            end = int(time.time() * 1000) + 1000
            return request(f"{kind}?camera={camera}&from={start-1000}&to={end}")

        def recording(since, group=None):
            rows = states()
            if all(c["recording"] and c["last_saved"] >= since
                   for key, c in rows.items() if group is None or cameras[key] == group):
                return rows

        def validate(camera, clip):
            name = f"{camera}_{clip['start']}_{clip['id']}.mp4"
            file = data / "archive" / name
            assert file.stat().st_size == clip["size"]
            return decode_hevc(file.read_bytes()) if cameras[camera] else decode(file)

        before = wait(lambda: recording(start), 30)
        service.stop(crash=True)
        assert service.process.returncode == -signal.SIGKILL
        archive = data / "archive"
        interrupted = {p.stem for p in archive.glob("*.mp4.part")}
        assert len(interrupted) == 7
        for path in controls:
            path.write_text("down")
        service.start()
        wait(lambda: all(c["status"] == "offline" for c in states().values()), 30)
        offline = time.monotonic()
        offline_start = int(time.time() * 1000)
        recovered = {}
        for key in cameras:
            clip, = records("archive", key)
            assert clip["end"] >= before[key]["last_saved"]
            recovered[key] = clip["id"]
            assert validate(key, clip) > 0
        assert {p.name for p in archive.glob("*.mp4")} == interrupted
        assert not list(archive.glob("*.part"))
        print("Decoded seven interrupted clips while all sources were offline", flush=True)

        while time.monotonic() - offline < seconds:
            assert all(c["status"] == "offline" and not c["recording"]
                       for c in states().values())
            remaining = seconds - (time.monotonic() - offline)
            time.sleep(max(0, min(10, remaining)))
        for group, path in enumerate(controls):
            since = int(time.time() * 1000)
            resumed = time.monotonic()
            path.write_text("live")
            wait(lambda: recording(since, group), 60)
            print(path.name, "durable recording after %.1f s" % (time.monotonic() - resumed),
                  flush=True)
            if group == 0:
                assert all(not c["recording"] for k, c in states().items() if cameras[k] == 1)

        # A normal segment rollover exposes the first new file through the API.
        wait(lambda: all(len(records("archive", k)) >= 2 for k in cameras), 50)
        for key in cameras:
            clips = records("archive", key)
            assert clips[0]["id"] == recovered[key]
            assert len({c["id"] for c in clips}) == len(clips)
            first = clips[1]
            assert first["start"] >= offline_start + seconds * 1000 - 1
            assert first["end"] - first["start"] == 30_000
            assert validate(key, first) == 300
            gaps = [e for e in records("events", key) if e["kind"] != "motion"]
            assert sorted(e["kind"] for e in gaps) == ["offline", "restart"], gaps
            for gap in gaps:
                assert gap["start"] <= offline_start and gap["end"] == first["start"], gap
        service.stop()
        assert not list(archive.glob("*.part"))
        print("Verified first post-outage clips and closed gaps for all seven cameras")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=600)
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error("--seconds must be positive")
    run(args.seconds)
