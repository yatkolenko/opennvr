#!/usr/bin/env python3
"""Exercise HEVC copy, crash recovery, previews and motion with a loopback source."""
from contextlib import ExitStack
from pathlib import Path
import json
import subprocess as sp
import sys
import tempfile
import time

from system import TestServer, wait


def verify(data):
    stream = json.loads(sp.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=codec_name,codec_tag_string,width,height", "-of", "json", "pipe:0"
    ], input=data))["streams"][0]
    assert stream == dict(codec_name="hevc", codec_tag_string="hvc1", width=320, height=240)
    result = sp.run([
        "ffmpeg", "-v", "error", "-xerror", "-i", "pipe:0", "-f", "framemd5", "-"
    ], input=data, capture_output=True, check=True)
    assert not result.stderr, result.stderr
    rows = [r.split(b",")[-1] for r in result.stdout.splitlines() if r.startswith(b"0,")]
    assert len(set(rows)) >= 2
    return len(rows)


def run():
    with tempfile.TemporaryDirectory() as folder, ExitStack() as context:
        root = Path(folder)
        mode = root / "stream"
        child = sp.Popen([sys.executable, "tests/rtsp_fixture.py", "--hevc", "--port", "0",
                          "--control", mode], text=True, stdout=sp.PIPE)
        context.callback(child.wait, timeout=10)
        context.callback(child.terminate)
        port = int(child.stdout.readline())
        data = root / "data"
        data.mkdir(mode=0o700)
        service = TestServer(data)
        context.callback(service.stop)
        service.start()
        request = service.request
        request("system", {"quota_mb": 80, "reserve_mb": 1})
        started = int(time.time() * 1000)
        settings = dict(name="Counter", url=f"rtsp://127.0.0.1:{port}/stream",
                        mode="continuous", zones=[], sensitivity=100, pre=5,
                        post=2, priority=5, days=0)
        cid = request("cameras", settings)["id"]
        query = f"?camera={cid}&from={started-1000}&to={started+180000}"

        def status():
            return request("cameras")[0]

        wait(lambda: status()["recording"], 30)
        with service.client.open(f"{service.origin}/api/cameras/{cid}/live", timeout=15) as live:
            assert live.headers["X-Codec"].startswith("hvc1.")
            assert live.read(32)[24:28] == b"hvc1"
        service.stop(crash=True)
        assert len(list((data / "archive").glob("*.part"))) == 1
        service.start()
        clips = request("archive" + query)
        assert len(clips) == 1
        video = "video/" + clips[0]["id"]
        frames = verify(request(video))
        print(f"Recovered and decoded {frames} HEVC frames", flush=True)
        wait(lambda: status()["last_detection"], 15)
        assert request(f"cameras/{cid}/snapshot").startswith(b"\xff\xd8")
        for ms in [0, 550, clips[0]["end"] - clips[0]["start"] - 1]:
            assert request(f"{video}/snapshot?at={ms}").startswith(b"\xff\xd8")
        mode.write_text("still")
        request("cameras", dict(settings, id=cid, mode="motion"))
        wait(lambda: status()["last_detection"])
        time.sleep(3.2)
        assert not status()["recording"] and not status()["detector_fallback"]
        mode.write_text("live")
        wait(lambda: status()["recording"])
        mode.write_text("still")
        wait(lambda: not status()["recording"])
        events = request("events" + query)
        motion = next(e for e in events if e["kind"] == "motion" and e["video"])
        frames = verify(request("video/" + motion["video"]))
        print(f"Decoded {frames} HEVC frames from a motion recording")
        assert not list((data / "archive").glob("*.part"))


if __name__ == "__main__":
    run()
