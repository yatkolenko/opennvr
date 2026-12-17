#!/usr/bin/env python3
"""Check camera connection privacy and editing with a disposable local server.

Use the same debug build and Playwright setup as tests/panel.py. The synthetic
camera stays paused and uses reserved .invalid hostnames throughout the test.
"""
from itertools import cycle
import os
from pathlib import Path
import secrets
import socket
import tempfile
import time

from playwright.sync_api import sync_playwright

from panel import fill_secret, process


def exercise(page, root, port):
    base = f"http://127.0.0.1:{port}/"
    cameras = base + "api/cameras"
    errors = []
    page.on("pageerror", lambda e: errors.append(type(e).__name__))
    page.set_default_timeout(10000)
    page.goto(base + "#system")
    fill_secret(page, "[autocomplete=one-time-code]", (root / "setup.token").read_text().strip())
    page.fill("input[name=name]", "owner")
    fill_secret(page, "input[name=password]", secrets.token_urlsafe(24))
    page.click("button[type=submit]")
    page.wait_for_selector("#tab-system")
    csrf = page.request.get(base + "api/session").json()["csrf"]
    main, secondary = "main.invalid:18554", "analysis.invalid:18555"
    name = "Synthetic"
    username, password, path, query = [secrets.token_urlsafe(20) for _ in range(4)]
    zones = [[[0.1, 0.1], [0.8, 0.1], [0.1, 0.8]]]
    config = dict(name=name, paused=True, mode="motion", zones=zones, sensitivity=50,
                  pre=5, post=90, priority=5, days=0, username=username, password=password,
                  url=f"rtsp://{main}/{path}?key={query}",
                  sub_url=f"rtsp://{secondary}/low/{path}?token={query}")
    assert page.request.post(cameras, headers={"X-CSRF": csrf}, data=config).ok
    camera, = page.request.get(cameras).json()
    assert camera["local_exposure"] is False
    assert camera["headlight_filter"] is False
    connection = cameras + "/" + camera["id"] + "/connection"
    page.reload()
    dialog = page.locator("dialog.camera-dialog")
    summary = dialog.locator(".connection-summary")
    streams = dialog.locator("input[type=url]")

    def private():
        # Include hidden controls, dynamic values, attributes and tooltips.
        dom = page.content() + page.locator("input").evaluate_all("els => els.map(el => el.value).join(' ')")
        assert not any(token in dom for token in (username, password, path, query))

    def layout():
        width = page.viewport_size["width"]
        metrics = dialog.evaluate("""box => {
            const rect = box.getBoundingClientRect();
            const save = box.querySelector('button[type=submit]').getBoundingClientRect();
            return {
                width: box.scrollWidth - box.clientWidth,
                height: box.scrollHeight - box.clientHeight,
                inside: rect.left >= 0 && rect.right <= innerWidth &&
                    document.documentElement.scrollWidth <= innerWidth,
                fits: rect.top >= 0 && rect.bottom <= innerHeight &&
                    save.height > 0 && save.top >= rect.top && save.bottom <= rect.bottom
            };
        }""")
        assert metrics["inside"] and metrics["width"] <= 0, (width, metrics)
        if width >= 1360:
            assert metrics["fits"] and metrics["height"] <= 0, (width, metrics)

    def open_camera():
        page.get_by_role("button", name="Настроить " + name, exact=True).click()
        summary.filter(has_text=main).filter(has_text=secondary).wait_for()
        text = summary.inner_text()
        assert "Без" not in text and "rtsp://" not in text
        dialog.get_by_text("Изменить подключение", exact=True).wait_for()
        assert dialog.locator("input[type=url]:visible, input[type=password]:visible").count() == 0
        private()
        layout()

    def edit():
        dialog.get_by_text("Изменить подключение", exact=True).click()
        streams.nth(1).wait_for()
        assert streams.count() == 2 and all(not item.input_value() for item in streams.all())
        private()
        layout()

    def save(**expected):
        with page.expect_response(lambda r: r.url == cameras and r.request.method == "POST") as result:
            dialog.locator("button[type=submit]").click()
        assert result.value.ok
        data = result.value.request.post_data_json
        keys = {"url", "sub_url", "username", "password"}
        assert {k: v for k, v in data.items() if k in keys} == expected
        dialog.wait_for(state="detached")
        saved, = page.request.get(cameras).json()
        assert saved["id"] == camera["id"] and saved["name"] == name and saved["paused"]
        assert page.request.get(connection).json() == dict(main=main, secondary=secondary, authenticated=True)

    for width, height in ((1360, 768), (1440, 900), (390, 844), (320, 640), (844, 390)):
        page.set_viewport_size(dict(width=width, height=height))
        open_camera()
        edit()
        dialog.get_by_label("Доступ к камере").select_option("edit")
        dialog.locator("input[type=password]").wait_for()
        private()
        layout()
        page.keyboard.press("Escape")
        dialog.wait_for(state="detached")

    page.set_viewport_size(dict(width=1360, height=768))
    open_camera()
    dialog.get_by_text("Зоны движения", exact=True).click()
    filter_light = dialog.get_by_role("checkbox", name="Фильтровать резкие перепады освещения")
    headlights = page.get_by_role("checkbox", name="Фильтровать свет фар", exact=True)
    assert not filter_light.is_checked() and not headlights.is_checked()
    filter_light.check()
    headlights.check()
    save()
    # Older clients omit the optional fields when changing unrelated settings.
    assert page.request.post(cameras, headers={"X-CSRF": csrf}, data=dict(config, id=camera["id"])).ok
    saved, = page.request.get(cameras).json()
    assert saved["local_exposure"] and saved["headlight_filter"]
    open_camera()
    dialog.get_by_text("Зоны движения", exact=True).click()
    assert filter_light.is_checked() and headlights.is_checked()
    filter_light.uncheck()
    save()
    saved, = page.request.get(cameras).json()
    assert not saved["local_exposure"] and saved["headlight_filter"]

    # The quota shortcut must preserve the zone settings. The zone shortcut
    # must allow the filter to be disabled without losing the polygon.
    page.get_by_role("button", name="Квота", exact=True).click()
    page.locator("dialog input[name=quota_mb]").fill("25")
    page.locator("dialog button[type=submit]").click()
    page.wait_for_selector("dialog", state="detached")

    # Alternate a bright band across the top third of the picture. It
    # crosses the polygon and several tiles outside it in one direction.
    frames = page.evaluate("""() => {
        const canvas = document.createElement('canvas');
        canvas.width = 160;
        canvas.height = 120;
        const g = canvas.getContext('2d');
        g.fillRect(0,0,160,120);
        return ['black','white'].map(color => {
            g.fillStyle = color;
            g.fillRect(0,0,160,40);
            return Array.from(atob(canvas.toDataURL().split(',')[1]), c => c.charCodeAt(0));
        });
    }""")
    snapshots = cycle(bytes(frame) for frame in frames)
    route = "**/api/cameras/*/snapshot"
    page.route(route, lambda r: r.fulfill(body=next(snapshots), content_type="image/png"))
    page.get_by_role("button", name="Зоны движения", exact=True).click()
    assert headlights.is_checked()
    page.get_by_role("button", name="Удалить зону", exact=True).click()
    assert headlights.is_disabled()
    page.get_by_role("button", name="Отменить шаг", exact=True).click()
    assert headlights.is_enabled() and headlights.is_checked()
    page.get_by_role("button", name="Проверить движение", exact=True).click()
    page.locator("dialog small", has_text="Нет движения").filter(has_text="учтён свет фар").wait_for()
    headlights.uncheck()
    page.locator("dialog small", has_text="Есть движение").wait_for()
    page.get_by_role("button", name="Остановить", exact=True).click()
    page.unroute(route)
    page.locator("dialog button[type=submit]").click()
    page.wait_for_selector("dialog", state="detached")
    saved, = page.request.get(cameras).json()
    assert not saved["headlight_filter"] and saved["zones"] == zones and saved["quota_mb"] == 25
    open_camera()
    name = "Renamed"
    dialog.get_by_label("Название", exact=True).fill(name)
    save()
    open_camera()
    edit()
    streams.first.fill("rtsp://discard.invalid:18560/discard")
    streams.last.fill("rtsp://discard.invalid:18561/discard")
    dialog.get_by_text("Отменить изменения подключения", exact=True).click()
    assert dialog.locator("input[type=url]:visible").count() == 0
    save()
    open_camera()
    edit()
    main = "primary.invalid:18556"
    streams.first.fill(f"rtsp://{main}/video")
    save(url=f"rtsp://{main}/video")
    open_camera()
    edit()
    secondary = "secondary.invalid:18557"
    streams.last.fill(f"rtsp://{secondary}/low")
    save(sub_url=f"rtsp://{secondary}/low")
    open_camera()
    assert not errors, errors


def main():
    binary = Path(os.environ.get("OPENNVR_TEST_BINARY", "target/debug/opennvr")).resolve()
    with tempfile.TemporaryDirectory() as temp:
        with socket.socket() as test:
            test.bind(("127.0.0.1", 0))
            port = test.getsockname()[1]
        env = dict(os.environ, OPENNVR_BIND=f"127.0.0.1:{port}",
                   OPENNVR_DATA=temp, OPENNVR_SECURE="0")
        with process([binary], env=env) as server, sync_playwright() as pw:
            browser = pw.chromium.launch(channel=os.getenv("OPENNVR_BROWSER", "chrome"))
            try:
                until = time.monotonic() + 15
                while not (Path(temp) / "setup.token").exists():
                    assert server.poll() is None and time.monotonic() < until
                    time.sleep(0.1)
                exercise(browser.new_page(), Path(temp), port)
            finally:
                browser.close()
    print("Camera dialog layout, connection privacy and explicit stream updates passed")


if __name__ == "__main__":
    main()
