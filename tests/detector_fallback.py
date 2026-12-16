#!/usr/bin/env python3
"""Verify motion-mode fail-safe with a healthy main stream and stalled analysis."""
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

from system import TestServer, decode, wait


def source(context, root, name):
    mode, stats = root / name, root / (name + ".stats")
    mode.write_text("still")
    child = sp.Popen([sys.executable, "tests/rtsp_fixture.py", "--port", "0",
                      "--control", mode, "--stats", stats], text=True, stdout=sp.PIPE)
    context.callback(child.wait, timeout=10)
    context.callback(child.terminate)
    port = int(child.stdout.readline())
    return f"rtsp://127.0.0.1:{port}/stream", mode, stats


def run():
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        main, _, main_stats = source(context, root, "primary")
        sub, control, sub_stats = source(context, root, "detector")
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        request("system", {"quota_mb": 10, "reserve_mb": 1})
        started = int(time.time() * 1000)
        settings = dict(name="Counter", url=main, sub_url=sub, mode="motion", zones=[],
                        sensitivity=80, pre=5, post=2, priority=5, days=0)
        cid = request("cameras", settings)["id"]
        query = f"?camera={cid}&from={started-1000}&to={started+120000}"

        def status():
            return request("cameras")[0]

        wait(lambda: status()["last_detection"])
        time.sleep(3.5)
        before = status()
        assert before["status"] == "online"
        assert not before["detector_fallback"] and not before["recording"]
        assert not list((data / "archive").iterdir())

        # No packet loss or intervention on the main connection. Stop only
        # the analysis stream, leaving its TCP session open for <10s.
        control.write_text("stall")
        wait(lambda: status()["detector_fallback"] and status()["recording"], 8)
        during = status()
        assert during["status"] == "online" and during["detector_reason"] == "detector_timeout"
        assert during["last_frame"] > before["last_frame"] and during["last_saved"] is not None
        incident, = request("events" + query)
        assert incident["kind"] == "detector_fallback" and incident["end"] is None
        control.write_text("still")
        wait(lambda: status()["last_detection"] > during["last_detection"])
        recovered = time.monotonic()
        assert status()["detector_fallback"] and status()["recording"]
        wait(lambda: not status()["detector_fallback"] and not status()["recording"], 6)
        assert time.monotonic() - recovered >= 1.5
        assert status()["detector_reason"] is None
        saved, = request("events" + query)
        assert saved["kind"] == "detector_fallback" and saved["id"] == incident["id"]
        assert saved["end"] - saved["start"] >= 1500
        clips = request("archive" + query)
        assert len(clips) == 1 and clips[0]["end"] - clips[0]["start"] >= 5000
        assert saved["video"] == clips[0]["id"]
        assert 0 < clips[0]["size"] <= 10_000_000
        for path in (main_stats, sub_stats):
            stats = json.loads(path.read_text())
            assert stats["plays"] == stats["peak"] == 1
        service.stop()
        files = list((data / "archive").glob("*.mp4"))
        assert len(files) == 1 and not list((data / "archive").glob("*.part"))
        frames = decode(files[0])
        assert frames >= 50
        print(f"Detector stall recovered with {frames} decoded main frames and no false motion")


if __name__ == "__main__":
    run()
