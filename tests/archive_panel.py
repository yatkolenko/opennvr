#!/usr/bin/env python3
"""Exercise synchronized archive playback with a local recorder and Chrome.

Use the same binary and Playwright environment as tests/panel.py. The only
camera is a loopback counter. The test pauses recording, copies the resulting
OpenNVR MP4 into a separate day and lets normal startup index those files.
"""
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
import os
from pathlib import Path
import shutil
import sqlite3
import tempfile
import time
from uuid import uuid4

from playwright.sync_api import sync_playwright

from isolation import source
from system import TestServer, wait


def seed(context, root, *, motion_jumps=False):
    port = source(context, root / "mode")
    path = root / "data"
    path.mkdir(mode=0o700)
    service = TestServer(path)
    context.callback(service.stop)
    service.start()
    call = service.request
    call("system", {"quota_mb": 100, "reserve_mb": 1})
    settings = dict(mode="continuous", zones=[], sensitivity=90, pre=5,
                    post=2, priority=5, days=0, url=f"rtsp://127.0.0.1:{port}/stream")
    ids = [call("cameras", dict(settings, name=f"Counter {i}", paused=i > 0))["id"]
           for i in range(10)]
    wait(lambda: call("cameras")[0]["recording"], 30)
    # Allow several real seek-and-decode cycles even at 30x.
    time.sleep(10)
    call("cameras", dict(settings, id=ids[0], name="Counter 0", paused=True))
    service.stop()
    archive = path / "archive"
    original, = archive.glob("*.mp4")
    noon = (datetime.now(timezone.utc)-timedelta(days=2)).replace(
        hour=12, minute=0, second=0, microsecond=0)
    base = int(noon.timestamp()*1000)
    with sqlite3.connect(path / "index.sqlite") as db:
        duration, = db.execute("SELECT end-start FROM clips").fetchone()
        assert 9000 < duration < 30000
        for kind in ("restart", "stalled", "motion"):
            db.execute("INSERT INTO events(camera,start,end,kind) VALUES(?,?,?,?)",
                       (ids[0], base+500, base+(1500 if kind == "motion" else 500), kind))
        if motion_jumps:
            # Two distinct motion starts share the first clip. The third is in
            # a gap on camera 0, while camera 1 has footage and its own markers.
            # A motion that began before midnight overlaps the day but has
            # no selectable start on this timeline.
            for camera, offset, kind in [(0, -43200250, "motion"), (0, 2200, "restart"), (0, 4123, "motion"),
                                         (0, duration+1300, "motion"), (1, duration+2400, "motion"),
                                         (1, 4*duration+1200, "motion")]:
                db.execute("INSERT INTO events(camera,start,end,kind) VALUES(?,?,?,?)",
                           (ids[camera], base+offset, base+offset+500, kind))
        db.execute("INSERT INTO events(camera,start,end,kind) VALUES(?,?,?,?)",
                   (ids[0], base+duration*2, base+duration*3, "detector_fallback"))
    # Camera 0 lacks the middle clip. Camera 1 covers it. Both have a gap
    # before the last clip. Camera 2 starts later. Cameras 3–8 are empty.
    # Camera 9 is alone on the second page of the ten-camera selection.
    for index, offsets in {0: (0, 2, 4), 1: (0, 1, 2, 4), 2: (1,), 9: (0, 2)}.items():
        cam = ids[index]
        for offset in offsets:
            shutil.copyfile(original, archive / f"{cam}_{base+duration*offset}_{uuid4().hex}.mp4")
    service.start()
    return service, ids, base, duration, noon.date().isoformat()


def exercise(browser, service, ids, base, duration, day):
    context = browser.new_context(timezone_id="UTC", service_workers="block",
                                  viewport=dict(width=1360, height=820), has_touch=True)
    try:
        assert context.request.post(service.origin+"/api/login", data=service.owner).ok
        page = context.new_page()
        errors, snapshots = [], []
        page.on("pageerror", lambda e: errors.append(str(e)))
        page.on("console", lambda m: errors.append(m.text) if
                m.type == "error" and "playbackrate" in m.text.lower() else None)
        page.on("response", lambda r: snapshots.append(r.status) if "/snapshot?at=" in r.url else None)
        page.set_default_timeout(10000)
        page.goto(f"{service.origin}/#archive?day={day}&camera={ids[0]}")

        def check(expr, timeout=12):
            # The panel CSP intentionally disallows eval in wait_for_function.
            until = time.monotonic()+timeout
            while not page.evaluate(expr):
                assert time.monotonic() < until, expr
                page.wait_for_timeout(70)

        def layout(width, height):
            page.set_viewport_size(dict(width=width, height=height))
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            assert page.evaluate("""[...document.querySelectorAll(
              '.transport-bar button,.transport-bar select,.scale-tools button,.archive-bar .square'
            )].every(b => {
                const r = b.getBoundingClientRect();
                return b.closest('[hidden]') || (r.width >= 44 && r.height >= 44 && r.left >= 0 && r.right <= innerWidth);
            })"""), width

        def action(label):
            page.get_by_role("button", name=label, exact=True).click()

        def clock():
            return int(page.locator(".archive-time").get_attribute("data-time"))

        def seek(at):
            page.locator(".scrub").evaluate("""(s,v) => {
              s.value=v; s.dispatchEvent(new Event('input'));
            }""", at-(base-43200000))

        def high_speed(rate):
            speed.select_option(str(rate))
            seek(base+100)
            check("""[...document.querySelectorAll('video')].every(v =>
              !v.hidden && !v.seeking && v.readyState >= 2 && v.currentTime < .3)""")
            # Inspect decoded frames during playback, before pause forces a
            # final seek. A moving UTC label alone cannot pass this check.
            elapsed, moved, frame = page.evaluate("""limit => new Promise(resolve => {
              const video = document.querySelector('video');
              const play = document.querySelector('.transport-bar .transport');
              const now = () => +document.querySelector('.archive-time').dataset.time;
              const initial = now(), start = performance.now();
              let frame = 0;
              const timer = setInterval(() => {
                const elapsed = performance.now()-start, moved = now()-initial;
                if (!video.hidden && !video.seeking && video.readyState >= 2)
                  frame = Math.max(frame, video.currentTime);
                if (moved < limit && elapsed < 2500) return;
                clearInterval(timer);
                play.click();
                resolve([elapsed, moved, frame]);
              }, 10);
              play.click();
            })""", duration*0.7)
            assert .55*rate <= moved/elapsed <= rate*1.25, (rate, moved, elapsed)
            assert frame > 1, (rate, frame)
            offset = (clock()-base)/1000
            check(f"""[...document.querySelectorAll('video')].every(v => v.paused &&
              !v.hidden && !v.seeking && Math.abs(v.currentTime-{offset}) < .25)""")
            assert not errors, errors

        def cross_gap(end):
            seek(end-250)
            action("Воспроизвести")
            check(f"+document.querySelector('.archive-time').dataset.time > {end+100}", 4)
            assert end < clock() < end+duration

        page.wait_for_selector(".archive-time")
        assert clock() == base+duration*4
        skip = page.get_by_role("button", name="Пропускать паузы", exact=True)
        previous_motion = page.get_by_role("button", name="Предыдущее движение", exact=True)
        next_motion = page.get_by_role("button", name="Следующее движение", exact=True)
        speed = page.get_by_label("Скорость", exact=True)
        assert skip.get_attribute("aria-pressed") == "false" and speed.input_value() == "1"
        for size in [(390, 844), (844, 390), (320, 640)]:
            layout(*size)

        # A manual jump visits an exact marker even with automatic gap
        # skipping enabled. Paused navigation never starts playback.
        scale = page.get_by_label("Масштаб шкалы", exact=True)
        scale.select_option("minute")
        check("document.querySelector('.scrub').max === '59999'")
        assert next_motion.is_disabled()
        skip.tap()
        previous_motion.tap()
        assert clock() == base+duration+1300 and next_motion.is_disabled()
        assert "Нет записи" in page.locator(".archive-tile").inner_text()
        previous_motion.tap()
        assert clock() == base+4123
        previous_motion.tap()
        assert clock() == base+500 and previous_motion.is_disabled()
        assert page.locator(".track-box .cursor").is_visible() and scale.input_value() == "minute"
        scale.select_option("day")
        check("document.querySelector('.scrub').max === '86399999'")
        next_motion.tap()
        assert clock() == base+4123
        check("""(() => {
          const v = document.querySelector('video');
          return v.paused && !v.hidden && !v.seeking && Math.abs(v.currentTime-4.123) < .15;
        })()""")
        previous_motion.tap()
        action("Воспроизвести")
        next_motion.tap()
        assert base+4123 <= clock() < base+duration
        assert page.get_by_role("button", name="Пауза", exact=True).is_visible()
        next_motion.tap()
        assert clock() == base+duration+1300
        assert page.get_by_role("button", name="Воспроизвести", exact=True).is_visible()
        assert skip.get_attribute("aria-pressed") == "true"
        skip.tap()
        seek(base+duration*4)

        # A standalone phone may not expose the Fullscreen API. Keep the
        # original decoder, timeline and controls through both rotations.
        page.evaluate("""() => Object.defineProperty(document, 'fullscreenEnabled',
                                                      {value:false, configurable:true})""")
        at = clock()
        page.get_by_role("button", name="На весь экран").tap()
        check("!!document.querySelector('.archive-videos.is-full') && !document.fullscreenElement")
        for width, height in [(320, 640), (844, 390), (390, 844)]:
            page.set_viewport_size(dict(width=width, height=height))
            check("""(() => {
              const v = document.querySelector('.archive-videos.is-full video');
              return v && v.clientWidth === innerWidth && v.clientHeight === innerHeight &&
                [...document.querySelectorAll('.is-full :is(button,select,input)')].every(b => {
                  const r = b.getBoundingClientRect();
                  return !r.width || (r.width >= 44 && r.height >= 44 && r.left >= 0 &&
                                      r.top >= 0 && r.bottom <= innerHeight && r.right <= innerWidth);
                });
            })()""")
        page.locator(".archive-time").tap()
        page.wait_for_selector(".is-full dialog[open]")
        page.keyboard.press("Escape")
        page.wait_for_selector("dialog", state="detached")
        page.get_by_role("button", name="Выйти из полного экрана").tap()
        assert clock() == at and not page.locator(".is-full,[inert]").count()
        page.evaluate("delete document.fullscreenEnabled")
        skip.tap()
        assert skip.get_attribute("aria-pressed") == "true"
        skip.tap()
        assert skip.get_attribute("aria-pressed") == "false"
        layout(1360, 820)
        for rate in (16, 20, 30):
            high_speed(rate)
        speed.select_option("1")
        # Simulate a browser that rejects even 16x, regardless of the native
        # limits of the installed Chrome version. Keep MP4 decoding intact.
        page.evaluate("""() => {
          const proto = HTMLMediaElement.prototype;
          const property = Object.getOwnPropertyDescriptor(proto,'playbackRate');
          window.restoreRate = () => Object.defineProperty(proto,'playbackRate',property);
          Object.defineProperty(proto,'playbackRate',{...property, set(value) {
            if (value > 10) {
              window.rateRejected = true;
              throw new DOMException('Rate limit','NotSupportedError');
            }
            property.set.call(this,value);
          }});
        }""")
        high_speed(16)
        assert page.evaluate("window.rateRejected")
        page.evaluate("() => { window.restoreRate(); }")
        speed.select_option("1")

        # Toggling while paused must not change a precise time selection.
        # Starting playback with skip on can jump to the first recording.
        seek(base-10000)
        skip.click()
        assert clock() == base-10000
        action("Воспроизвести")
        check(f"+document.querySelector('.archive-time').dataset.time >= {base}", 3)
        action("Пауза")
        assert base <= clock() < base+duration
        skip.click()

        # At normal speed the first gap consumes real time. Switching skip
        # on while playing the gap should take effect immediately.
        cross_gap(base+duration)
        assert "Нет записи" in page.locator(".archive-tile").inner_text()
        skip.click()
        check(f"+document.querySelector('.archive-time').dataset.time >= {base+2*duration}", 3)
        action("Пауза")
        assert base+2*duration <= clock() < base+3*duration
        assert "Переход" in page.locator(".transition").inner_text()
        seek(base+duration+300)
        assert clock() == base+2*duration
        seek(base+duration-250)
        action("Воспроизвести")
        check(f"+document.querySelector('.archive-time').dataset.time >= {base+2*duration}", 3)
        action("Пауза")
        seek(base+5*duration-300)
        action("Воспроизвести")
        check(f"+document.querySelector('.archive-time').dataset.time === {base+5*duration-1}", 4)
        assert page.get_by_role("button", name="Воспроизвести", exact=True).is_visible()

        page.locator(".clips .list-row").last.click()
        check("document.querySelector('video').currentTime > .1")
        action("Пауза")
        action("Защитить")
        page.wait_for_selector('button:has-text("Снять защиту")')
        protected = page.locator("a[download]").get_attribute("href")
        at = clock()
        action("Все камеры")
        check("document.querySelectorAll('.archive-tile').length === 9")
        # A rejected native request also leaves a usable player and exit.
        page.locator(".archive-videos").evaluate("""el => {
            el.requestFullscreen = () => Promise.reject(new Error('Unavailable'));
        }""")
        action("На весь экран")
        page.set_viewport_size(dict(width=844, height=390))
        check("""document.querySelectorAll('.is-full .archive-tile').length === 9 &&
                 [...document.querySelectorAll('.archive-tile')].every(tile => {
                    const r = tile.getBoundingClientRect();
                    return r.height >= 100 && r.bottom <= innerHeight && r.right <= innerWidth;
                 })""")
        page.keyboard.press("Escape")
        assert clock() == at and not page.locator(".is-full,[inert]").count()
        layout(1360, 820)
        action("Следующие камеры")
        check("document.querySelectorAll('.archive-tile').length === 1")
        assert skip.count() == 0 and clock() == at
        seek(base+duration+300)
        assert clock() == base+duration+300
        seek(at)
        action("Предыдущие камеры")
        check("document.querySelectorAll('.archive-tile').length === 9")
        action("Четыре камеры")
        page.wait_for_selector(".archive-grid.four")
        assert skip.count() == 0
        assert page.locator(".archive-tile").count() == 4 and clock() == at
        assert page.locator(".lane-names button").count() == 4
        legend = page.locator(".archive-chart .legend").inner_text()
        assert all(text in legend for text in ("Перезапуск", "Движение", "Нет потока", "Сбой анализа"))
        tags = page.get_by_label("Метки", exact=True)
        tags.select_option("detector_fallback")
        marked = page.locator(".clips .list-row")
        assert marked.count() == 1 and "Запись при сбое анализа" in marked.inner_text()
        tags.select_option("motion")
        assert marked.count() == 1 and "Движение" in marked.inner_text()
        tags.select_option("all")
        for size in [(320, 640), (390, 844), (844, 390), (1360, 820)]:
            layout(*size)

        # The saved single-camera preference must never move a multi-camera
        # cursor, even when every selected camera has a gap.
        seek(base+duration+800)
        tiles = page.locator(".archive-tile")
        assert "Нет записи" in tiles.nth(0).inner_text()
        assert "Нет записи" in tiles.nth(3).inner_text()
        assert clock() == base+duration+800
        check("""[...document.querySelectorAll('video')].slice(1,3).every(
              v => !v.hidden && !v.seeking && Math.abs(v.currentTime-.8) < .15)""")
        assert page.locator("a[download]").is_hidden()
        tiles.nth(1).click()
        assert clock() == base+duration+800
        assert page.locator("#camera").input_value() == ids[1]
        assert page.locator("a[download]").get_attribute("href") != protected
        # Only the selected track supplies motion targets. A single jump
        # advances the common clock and both decoders past the shared gap.
        assert previous_motion.is_disabled()
        next_motion.click()
        assert clock() == base+duration+2400
        next_motion.click()
        assert clock() == base+4*duration+1200 and next_motion.is_disabled()
        check("""[...document.querySelectorAll('video')].slice(0,2).every(
              v => !v.hidden && !v.seeking && Math.abs(v.currentTime-1.2) < .15)""")
        previous_motion.click()
        assert clock() == base+duration+2400
        tiles.nth(2).click()
        assert previous_motion.is_disabled() and next_motion.is_disabled()
        seek(base+duration+800)
        page.select_option("#camera", ids[0])
        assert clock() == base+duration+800
        assert previous_motion.is_enabled() and next_motion.is_enabled()
        seek(base+2*duration-500)
        action("Воспроизвести")
        check(f"+document.querySelector('.archive-time').dataset.time > {base+2*duration+100}")
        check("""[...document.querySelectorAll('video')].slice(0,2).every(
              v => !v.hidden && !v.paused && v.readyState >= 2 && !v.seeking)""")
        action("Пауза")
        times = page.locator("video").evaluate_all("vs => vs.slice(0,2).map(v => v.currentTime)")
        assert abs(times[0]-times[1]) < .35
        cross_gap(base+3*duration)
        action("Пауза")
        seek(base+3*duration+500)
        assert clock() == base+3*duration+500
        assert all("Нет записи" in tiles.nth(i).inner_text() for i in range(4))
        seek(base+500)
        check("document.querySelector('video').readyState >= 2")
        assert page.locator("a[download]").get_attribute("href") == protected

        page.locator(".archive-picker summary").click()
        page.locator(".archive-checks input").nth(2).uncheck()
        page.locator(".archive-checks input").nth(3).uncheck()
        action("Применить")
        check("document.querySelectorAll('.archive-tile').length === 2")
        assert skip.count() == 0
        assert clock() == base+500
        page.select_option('[aria-label="Скорость"]', "5")
        check("[...document.querySelectorAll('video')].every(v => v.playbackRate===5)")
        page.select_option('[aria-label="Масштаб шкалы"]', "detail")
        check("document.querySelector('.scrub').max === '599999'")
        action("Увеличить масштаб")
        check("document.querySelector('.scrub').max === '299999'")
        action("Уменьшить масштаб")
        check("document.querySelector('.scrub').max === '599999'")
        page.locator(".track-box").hover()
        page.mouse.wheel(0, -180)
        check("+document.querySelector('.scrub').max < 599999")
        span = int(page.locator(".scrub").get_attribute("max"))
        box = page.locator(".track-box").bounding_box()
        x, y = box["x"]+box["width"]/2, box["y"]+20
        touch = context.new_cdp_session(page)
        for kind, delta in [("touchStart", 35), ("touchMove", 80), ("touchEnd", 0)]:
            points = [dict(x=x+i*delta, y=y, id=i+1) for i in (-1, 1)] if delta else []
            touch.send("Input.dispatchTouchEvent", dict(type=kind, touchPoints=points))
        check(f"+document.querySelector('.scrub').max < {span}")
        assert clock() == base+500
        # Dragging the ruler pans without changing playback time. Dragging
        # the tracks changes the common position only on release.
        ruler = page.locator(".archive-ruler")
        before = page.locator(".scrub").input_value()
        ruler.hover()
        mouse = page.mouse
        point = ruler.bounding_box()
        mouse.down()
        mouse.move(point["x"]+point["width"]*.7, point["y"]+14, steps=4)
        mouse.up()
        assert clock() == base+500
        assert page.locator(".scrub").input_value() != before
        action("К курсору")
        check("""[...document.querySelectorAll('.scrub')].every(
          s => Math.abs(+s.value-(+s.max+1)/2) < 2)""")
        assert clock() == base+500
        track = page.locator(".track-box")
        track.hover()
        mouse.down()
        mouse.move(x+box["width"]*.3, y, steps=5)
        mouse.up()
        assert clock() > base+500
        page.click(".archive-time")
        page.fill('dialog input[type="time"]', "12:00:01")
        action("Перейти")
        assert clock() == base+1000
        page.locator(".scrub").focus()
        page.keyboard.press("ArrowRight")
        assert clock() == base+2000
        assert not snapshots

        # A browser without an MP4 decoder must use the real JPEG endpoint.
        # Fail only the first tile, leaving native playback on the second.
        page.evaluate("""() => {
          const proto = HTMLMediaElement.prototype;
          const src = Object.getOwnPropertyDescriptor(proto, 'src');
          const invalid = URL.createObjectURL(new Blob(['bad media'], {type:'video/mp4'}));
          Object.defineProperty(proto,'src',{...src, set(value) {
            src.set.call(this, this.getAttribute('aria-label')==='Counter 0' ? invalid : value);
          }});
        }""")
        action("Обновить")
        page.wait_for_selector(".screen canvas:not([hidden])")
        assert snapshots == [200]
        check("document.querySelectorAll('video')[1].readyState >= 2")
        at = clock()
        page.click('.review button:has-text("+0,5")')
        page.wait_for_selector(".screen canvas:not([hidden])")
        assert clock() == at+500
        assert snapshots == [200, 200]
        page.click("#tab-events")
        page.wait_for_selector(".event")
        assert page.locator(".archive-tile").count() == 0
        assert not errors, errors
    finally:
        context.close()


def main():
    with tempfile.TemporaryDirectory() as temp, ExitStack() as context:
        args = seed(context, Path(temp), motion_jumps=True)
        with sync_playwright() as pw:
            browser = pw.chromium.launch(channel=os.getenv("OPENNVR_BROWSER", "chrome"))
            try:
                exercise(browser, *args)
            finally:
                browser.close()
    print("Playback up to 30x, rate fallback, motion jumps, single and multi-camera gaps, "
          "zoom, touch, protection and previews passed")


if __name__ == "__main__":
    main()
