#!/usr/bin/env python3
"""Render the translated README previews without a recorder, network or camera.

Install Python Playwright, Chromium with H.264 playback and FFmpeg with libx264.
Set OPENNVR_DEMO_CHROMIUM to override the bundled Chromium executable.
Run "python3 scripts/demo.py" from the repository. Review the PNGs before
updating the exact hashes in check-public.py. System fonts, Chromium and
FFmpeg versions can affect the output. The installed UI stays in Russian.
"""
from datetime import datetime, timezone
from hashlib import sha256
import mimetypes
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[1]
ORIGIN = "https://demo.invalid"
NOW = datetime(2026, 9, 24, 19, 14, 56, tzinfo=timezone.utc)
MILLIS = int(NOW.timestamp() * 1000)
NAMES = ["Front Door", "Gate", "Guest House", "Garden"]
ASSETS = {"app.js", "live.js", "archive.js", "notifications.js", "style.css", "icon.svg", "index.html",
          "manifest.webmanifest"}
LABELS = {
    "Онлайн": "Live View", "Архив": "Archive", "События": "Events",
    "Уведомления": "Alerts", "Система": "System", "Непрерывно": "Continuous",
    "Эфир": "Live", "Запись": "Recording", "Кадр ": "Frame\u00a0", "Запись ": "Saved\u00a0",
    "Зоны движения": "Motion Zones", "ru-RU": "en-US",
}


def asset(name):
    """Translate only the demo responses."""
    text = (ROOT / "ui" / name).read_text(encoding="utf-8")
    if name == "index.html":
        return text.replace('lang="ru"', 'lang="en-US"')
    if name in ("app.js", "live.js"):
        for source, target in LABELS.items():
            text = text.replace(f"'{source}'", f"'{target}'")
        text = text.replace("hour:'2-digit'", "hour:'numeric'")
    return text


def illustrations(browser):
    page = browser.new_page(viewport=dict(width=1200, height=676))
    draw = Path(__file__).with_name("demo-scene.js").read_text(encoding="utf-8")
    shots = {}
    for i, _ in enumerate(NAMES):
        page.evaluate(draw, i)
        shots[str(i + 1)] = page.screenshot(type="jpeg", quality=96)
    page.close()
    # The focused camera uses the same fragmented MP4 player as the real UI.
    video = subprocess.check_output([
        "ffmpeg", "-v", "error", "-f", "mjpeg", "-framerate", "10", "-i", "pipe:0",
        "-c:v", "libx264", "-preset", "veryfast", "-threads", "2", "-crf", "15",
        "-g", "1", "-pix_fmt", "yuv420p", "-profile:v", "baseline", "-level", "3.1",
        "-movflags", "+empty_moov+frag_keyframe+default_base_moof", "-f", "mp4", "pipe:1",
    ], input=shots["1"] * 20)
    return shots, video


def capture(browser):
    shots, video = illustrations(browser)
    cameras = [
        dict(id=str(i), name=name, status="online", mode="continuous", recording=True,
             width=1200, height=676, last_saved=MILLIS - 1000, last_frame=MILLIS)
        for i, name in enumerate(NAMES, 1)
    ]
    responses = {
        "/api/session": dict(user=dict(name="Demo", admin=True), setup=False),
        "/api/cameras": cameras, "/api/notifications": [],
    }

    def serve(route):
        url = urlsplit(route.request.url)
        path = url.path
        name = path[1:] or "index.html"
        snapshot = re.fullmatch(r"/api/cameras/([1-4])/snapshot", path)
        if url.hostname != "demo.invalid" or route.request.method != "GET":
            route.abort()
        elif name in ASSETS:
            route.fulfill(content_type=mimetypes.guess_type(name)[0], body=asset(name))
        elif path in responses:
            route.fulfill(json=responses[path])
        elif snapshot:
            route.fulfill(body=shots[snapshot[1]], content_type="image/jpeg",
                          headers={"X-Time": str(MILLIS)})
        elif path == "/api/cameras/1/live":
            route.fulfill(body=video, content_type="video/mp4", headers={"X-Codec": "avc1.42C01F"})
        else:
            route.abort()

    context = browser.new_context(locale="en-US", timezone_id="UTC", service_workers="block")
    context.route("**/*", serve)
    # Keep the mock response open until the page closes, like a live feed.
    context.add_init_script("""
        // Freeze at playback start, even when thumbnail generation is slow.
        document.addEventListener('playing', e => e.target.pause(), {capture:true, once:true});
        const get = window.fetch;
        window.fetch = async (...args) => {
          const response = await get(...args);
          if (!response.url.endsWith('/live')) return response;
          const frames = new Uint8Array(await response.arrayBuffer());
          const stream = new ReadableStream({start(controller) { controller.enqueue(frames); }});
          return new Response(stream, {headers: response.headers});
        };
    """)
    page = context.new_page()
    page.clock.set_fixed_time(NOW)
    page.set_viewport_size(dict(width=1440, height=940))
    page.goto(ORIGIN)
    if not page.evaluate("""MediaSource.isTypeSupported('video/mp4; codecs="avc1.42C01F"')"""):
        raise RuntimeError("The demo needs a Chromium build with H.264 playback")
    page.wait_for_selector(".tile:nth-child(4) .shot-time:not(:empty)")
    page.wait_for_selector(".badge.good:has-text('Live')")
    # Native date controls can inherit the host OS format even in an English
    # context. Keep the calendar button and show the same date in US English.
    date = page.evaluate("new Intl.DateTimeFormat('en-US', {dateStyle:'medium'}).format(Date.now())")
    page.add_style_tag(content=f"""
        #date {{ position: relative }}
        #date::-webkit-datetime-edit {{ opacity: 0 }}
        #date::before {{ content: "{date}"; position: absolute; inset: 0 22px 0 0; line-height: 44px }}
    """)
    images = {}
    for name, width, height in [("panel", 1440, 940), ("mobile", 390, 844)]:
        page.set_viewport_size(dict(width=width, height=height))
        labels = page.locator("body").inner_text()
        if re.search("[А-Яа-яЁё]", labels) or not all(camera in labels for camera in NAMES):
            raise RuntimeError("Review untranslated labels or missing cameras")
        if page.evaluate("document.documentElement.scrollWidth > innerWidth"):
            raise RuntimeError("Preview does not fit its viewport")
        images[name] = page.screenshot(animations="disabled")
    context.close()
    return images


def main():
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.getenv("OPENNVR_DEMO_CHROMIUM"))
        try:
            images = capture(browser)
        finally:
            browser.close()
    for name, data in images.items():
        path = ROOT / "docs" / "demo" / f"{name}.png"
        path.write_bytes(data)
        print(path.name, sha256(data).hexdigest())


if __name__ == "__main__":
    main()
