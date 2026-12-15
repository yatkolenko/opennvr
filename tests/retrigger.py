#!/usr/bin/env python3
"""Verify two distinct motion events before the next primary keyframe."""
from contextlib import ExitStack
import json
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

from detector_fallback import source
from system import TestServer, decode, wait


def run():
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        # A continuous 10 fps main stream with IDRs only at 0, 10, 20... s.
        stats = root / "main.stats"
        main = sp.Popen([sys.executable, "tests/rtsp_fixture.py", "--port", "0",
                         "--gop", "100", "--stats", stats], text=True, stdout=sp.PIPE)
        context.callback(main.wait, timeout=10)
        context.callback(main.terminate)
        port = int(main.stdout.readline())
        sub, control, sub_stats = source(context, root, "detector")
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        request("system", {"quota_mb": 10, "reserve_mb": 1})
        started = int(time.time() * 1000)
        cid = request("cameras", dict(name="Counter", url=f"rtsp://127.0.0.1:{port}/stream",
                                      sub_url=sub, mode="motion", zones=[], sensitivity=100,
                                      pre=5, post=1, priority=5, days=0))["id"]
        query = f"?camera={cid}&from={started-1000}&to={started+120000}"

        def status():
            return request("cameras")[0]

        def events():
            rows = request("events" + query)
            assert all(row["kind"] == "motion" for row in rows)
            return sorted(rows, key=lambda e: e["start"])

        wait(lambda: status()["last_detection"] and status()["status"] == "online")
        assert not events() and not status()["detector_fallback"]
        for number in (1, 2):
            control.write_text("live")
            wait(lambda: len(events()) == number, 4)
            if number == 1:
                wait(lambda: status()["recording"], 4)
            control.write_text("still")
            # Tail recording can legitimately continue past the event's end.
            wait(lambda: events()[-1]["end"] is not None, 4)
        first, second = events()
        assert first["end"] < second["start"]
        assert second["end"] < started + 10_000, "bursts must finish in the first GOP"
        assert not status()["detector_fallback"]
        wait(lambda: not status()["recording"] and request("archive" + query), 15)
        clips = {clip["id"]: clip for clip in request("archive" + query)}
        decoded = {}
        archived_events = events()
        assert len(archived_events) == 2
        for number, event in enumerate(archived_events, 1):
            video = event["video"]
            assert video in clips, f"motion event {number} has no archived video"
            clip = clips[video]
            assert clip["start"] < event["start"] < clip["end"]
            if video not in decoded:
                path = root / f"clip-{number}.mp4"
                path.write_bytes(request("video/" + video))
                decoded[video] = decode(path)
            offset = event["start"] - clip["start"]
            assert offset < decoded[video] * 100
            assert request(f"video/{video}/snapshot?at={offset}").startswith(b"\xff\xd8")
        for path in (stats, sub_stats):
            counts = json.loads(path.read_text())
            assert counts["plays"] == counts["peak"] == 1
        print(f"Verified both motion events in one GOP with {sum(decoded.values())} decoded frames")


if __name__ == "__main__":
    run()
