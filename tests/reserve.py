#!/usr/bin/env python3
"""Exceed the free-space threshold on a scratch instance without filling a disk."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import time

from isolation import source
from system import TestServer, decode, wait


def run():
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        port = source(context, root / "stream")
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        reserve = request("system")["free_mb"] + 100_000
        request("system", {"quota_mb": 80, "reserve_mb": reserve})
        settings = dict(name="Counter", url=f"rtsp://127.0.0.1:{port}/stream",
                        mode="continuous", zones=[], sensitivity=90, pre=5,
                        post=2, priority=5, days=0)
        cid = request("cameras", settings)["id"]
        archive = data / "archive"
        wait(lambda: request("cameras")[0]["status"] == "storage")
        # Include the first automatic retry while space is still unavailable.
        time.sleep(6)
        assert not list(archive.iterdir())
        assert not request("cameras")[0]["recording"]
        request("system", {"quota_mb": 80, "reserve_mb": 1})
        start = time.monotonic()
        wait(lambda: request("cameras")[0]["recording"], 30)
        elapsed = time.monotonic() - start
        assert request("cameras")[0]["reason"] is None
        end = int(time.time() * 1000) + 60_000
        events = request(f"events?camera={cid}&from={end-180000}&to={end}")
        assert any(e["kind"] == "storage" and e["end"] is not None for e in events)
        service.stop()
        files = list(archive.glob("*.mp4"))
        assert len(files) == 1 and not list(archive.glob("*.part"))
        print(f"Reserve restored, recording resumed in {elapsed:.1f}s, "
              f"decoded {decode(files[0])} frames")


if __name__ == "__main__":
    run()
