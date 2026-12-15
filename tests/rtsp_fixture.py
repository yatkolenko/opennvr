#!/usr/bin/env python3
"""Loopback RTSP/TCP source for isolated OpenNVR tests.

    python3 tests/rtsp_fixture.py --port 18554 --control /tmp/synthetic-mode

The first line on stdout is the bound port. Read /stream on IPv4 loopback.
Write one word to the control file to select a mode:

live        moving square with a visible two-digit frame number, 10 fps
still       identical keyframes with advancing RTP timestamps
inter       send only inter-predicted frames, never a random access point
stall       leave TCP open and answer RTSP requests without sending video
freeze      continue sending frames with a constant RTP timestamp
down        drop current and future connections until the mode changes
disconnect  close the current session once
jump        jump the RTP clock forward once
auth        reject DESCRIBE with 401

The numbered sequence repeats every ten seconds. FFmpeg needs libx264
(or libx265 with --hevc), but no fonts, camera, media files, or network access.
"""

import argparse
import asyncio
import base64
import contextlib
import json
import re
import struct
import subprocess
from pathlib import Path

WIDTH, HEIGHT, FPS = 320, 240, 10
DIGITS = ("1111110", "0110000", "1101101", "1111001", "0110011",
          "1011011", "1011111", "1110000", "1111111", "1111011")
BARS = ((4, 0, 20, 4), (24, 4, 4, 20), (24, 28, 4, 20), (4, 48, 20, 4),
        (0, 28, 4, 20), (0, 4, 4, 20), (4, 24, 20, 4))


def picture(index):
    luma = bytearray([40]) * (WIDTH * HEIGHT)

    def box(x, y, width, height):
        line = bytes([220]) * width
        for row in range(y, y + height):
            start = row * WIDTH + x
            luma[start:start + width] = line

    for column, digit in enumerate(f"{index:02}"):
        for lit, (x, y, width, height) in zip(DIGITS[int(digit)], BARS):
            if lit == "1":
                box(16 + column * 36 + x, 12 + y, width, height)
    box(140 + 2 * abs(50 - index), 100 + abs(50 - index), 68, 68)
    return luma + bytes([128]) * (WIDTH * HEIGHT // 2)


def encode(ffmpeg, hevc=False, gop=FPS):
    codec = "libx265" if hevc else "libx264"
    options = "pools=none:frame-threads=1:log-level=error:open-gop=0" if hevc else "threads=1"
    frames = b"".join(picture(i) for i in range(100))
    bitstream = subprocess.run([
        ffmpeg, "-v", "error", "-f", "rawvideo", "-pix_fmt", "yuv420p",
        "-s", f"{WIDTH}x{HEIGHT}", "-r", str(FPS), "-i", "pipe:0",
        "-an", "-c:v", codec, "-preset", "ultrafast", "-tune", "zerolatency",
        "-x265-params" if hevc else "-x264-params",
        f"{options}:aud=1:repeat-headers=1:keyint={gop}:scenecut=0",
        "-f", "hevc" if hevc else "h264", "pipe:1",
    ], input=frames, stdout=subprocess.PIPE, check=True).stdout
    units = []
    for nal in re.split(b"\x00\x00+\x01", bitstream):
        if not nal:
            continue
        delimiter = (nal[0] >> 1) & 63 == 35 if hevc else nal[0] & 31 == 9
        if delimiter:
            units.append([])
        else:
            units[-1].append(nal)
    assert len(units) == 100
    return units


def packets(unit, hevc=False):
    """RFC 6184 and RFC 7798 single NAL units and fragmentation units."""
    header = 2 if hevc else 1
    step = 1200 - header - 1
    for nal in unit:
        if len(nal) <= 1200:
            yield nal
            continue
        for start in range(header, len(nal), step):
            end = min(start + step, len(nal))
            flags = (128 if start == header else 0) | (64 if end == len(nal) else 0)
            if hevc:
                yield bytes([(nal[0] & 129) | (49 << 1), nal[1],
                             flags | ((nal[0] >> 1) & 63)]) + nal[start:end]
            else:
                yield bytes([(nal[0] & 224) | 28, flags | (nal[0] & 31)]) + nal[start:end]


class Fixture:
    def __init__(self, args):
        self.control = args.control
        self.stats = args.stats
        self.counts = dict(attempts=0, plays=0, active=0, peak=0)
        self.once = None
        self.gop = getattr(args, "gop", FPS)
        units = encode(args.ffmpeg, args.hevc, self.gop)
        self.frames = [list(packets(unit, args.hevc)) for unit in units]
        codec = "H265" if args.hevc else "H264"
        if args.hevc:
            names = {32: "vps", 33: "sps", 34: "pps"}
            params = ";".join("sprop-" + names[(nal[0] >> 1) & 63] + "="
                              + base64.b64encode(nal).decode("ascii") for nal in units[0]
                              if (nal[0] >> 1) & 63 in names)
        else:
            params = "packetization-mode=1;sprop-parameter-sets=" + ",".join(
                base64.b64encode(nal).decode("ascii") for nal in units[0]
                if nal[0] & 31 in (7, 8))
        self.sdp = (
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=Synthetic\r\n"
            "c=IN IP4 127.0.0.1\r\nt=0 0\r\na=control:*\r\n"
            f"m=video 0 RTP/AVP 96\r\na=rtpmap:96 {codec}/90000\r\n"
            f"a=fmtp:96 {params}\r\na=control:trackID=0\r\n"
        ).encode("ascii")

    def mode(self):
        if self.control is None:
            return "live"
        try:
            mode = self.control.read_text().strip() or "live"
        except FileNotFoundError:
            return "live"
        if mode in ("disconnect", "jump"):
            key = self.control.stat().st_mtime_ns
            if key == self.once:
                return "live"
            self.once = key
        return mode

    def report(self):
        if self.stats:
            tmp = self.stats.with_suffix(".tmp")
            tmp.write_text(json.dumps(self.counts))
            tmp.replace(self.stats)

    async def stream(self, writer):
        seq, stamp, index = 1, 90000, 0
        while not writer.is_closing():
            mode = self.mode()
            if mode in ("disconnect", "down"):
                writer.close()
                return
            if mode != "stall":
                if mode == "jump":
                    stamp += 900000
                if mode != "freeze":
                    stamp += 90000 // FPS
                # The moving scene must continue from the IDR we actually
                # emitted, never from an unsent reference in the old GOP.
                if mode == "still":
                    index = 0
                group = self.frames[index % len(self.frames)]
                if mode == "inter":
                    group = self.frames[1 + index % (self.gop - 1)]
                for n, data in enumerate(group):
                    payload = 96 | (128 if n + 1 == len(group) else 0)
                    writer.write(struct.pack("!BBHBBHII", 36, 0, len(data) + 12, 128,
                                             payload, seq & 65535, stamp & 0xFFFFFFFF, 1)
                                 + data)
                    seq += 1
                await writer.drain()
                index += 1
            await asyncio.sleep(1 / FPS)

    async def handle(self, reader, writer):
        pump = None
        self.counts["attempts"] += 1
        self.report()
        try:
            while not writer.is_closing():
                first = await reader.readexactly(1)
                if first == b"$":  # An RTCP receiver report.
                    _, size = struct.unpack("!BH", await reader.readexactly(3))
                    await reader.readexactly(size)
                    continue
                request = first + await reader.readuntil(b"\r\n\r\n")
                lines = request.decode("ascii").strip().split("\r\n")
                method = lines[0].split()[0]
                headers = dict((k.lower(), v.strip()) for k, v in
                               (line.split(":", 1) for line in lines[1:]))
                await reader.readexactly(int(headers.get("content-length", "0")))
                code, extra, body = "200 OK", "", b""
                if method == "DESCRIBE":
                    mode = self.mode()
                    if mode == "down":
                        return
                    if mode == "auth":
                        code = "401 Unauthorized"
                        extra = 'WWW-Authenticate: Basic realm="synthetic"\r\n'
                    else:
                        body = self.sdp
                        extra = "Content-Type: application/sdp\r\n"
                elif method == "SETUP":
                    extra = ("Session: 1;timeout=60\r\nTransport: RTP/AVP/TCP;"
                             "unicast;interleaved=0-1;ssrc=00000001\r\n")
                elif method == "OPTIONS":
                    extra = "Public: DESCRIBE, SETUP, PLAY, TEARDOWN, OPTIONS\r\n"
                else:
                    extra = "Session: 1\r\n"
                reply = (f"RTSP/1.0 {code}\r\nCSeq: {headers['cseq']}\r\n"
                         f"{extra}Content-Length: {len(body)}\r\n\r\n")
                writer.write(reply.encode("ascii") + body)
                await writer.drain()
                if method == "TEARDOWN":
                    return
                if method == "PLAY" and pump is None:
                    self.counts["plays"] += 1
                    self.counts["active"] += 1
                    self.counts["peak"] = max(self.counts["peak"], self.counts["active"])
                    self.report()
                    pump = asyncio.create_task(self.stream(writer))
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            if pump is not None:
                self.counts["active"] -= 1
                self.report()
                pump.cancel()
                with contextlib.suppress(asyncio.CancelledError, ConnectionError):
                    await pump
            writer.close()


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hevc", action="store_true")
    parser.add_argument("--gop", type=int, default=FPS, metavar="FRAMES",
                        help="keyframe interval in the 100-frame loop (default: 10)")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--port", type=int, default=18554)
    parser.add_argument("--control", type=Path)
    parser.add_argument("--stats", type=Path)
    args = parser.parse_args()
    if not 2 <= args.gop <= 100:
        parser.error("--gop must be between 2 and 100 frames")
    fixture = Fixture(args)
    server = await asyncio.start_server(fixture.handle, "127.0.0.1", args.port)
    print(server.sockets[0].getsockname()[1], flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
