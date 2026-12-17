#!/usr/bin/env python3
"""Run the browser against a new OpenNVR instance and a synthetic RTSP counter.

Build the binary and install the Python Playwright package first. A local Chrome
installation is used with a temporary profile. Set OPENNVR_BROWSER=chromium
for Playwright's own browser. FFmpeg with libx264 must be on PATH.
"""
from contextlib import contextmanager
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from playwright.sync_api import Error as BrowserError, sync_playwright


@contextmanager
def process(args, **kwargs):
    child = subprocess.Popen(args, **kwargs)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=15)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise


def fill_secret(page, selector, value):
    # Playwright's failure diagnostics for fill() can include the value.
    try:
        page.fill(selector, value)
    except BrowserError:
        raise AssertionError(f"Unable to fill {selector}") from None


def change_password(page, port, password):
    """Use a separate cookie jar for the owner's second session."""
    base = f"http://127.0.0.1:{port}/api/"
    other = page.context.browser.new_context()
    try:
        assert other.request.post(base + "login", data={"name": "owner", "password": password}).ok
        new_password = secrets.token_urlsafe(24)
        page.click('button:has-text("Сменить пароль")')
        fill_secret(page, 'dialog input[name=current_password]', secrets.token_urlsafe(24))
        fill_secret(page, 'dialog input[name=new_password]', new_password)
        fill_secret(page, 'dialog input[name=confirm_password]', secrets.token_urlsafe(24))
        page.click("dialog button[type=submit]")
        page.wait_for_selector('dialog [role=alert]:has-text("Пароли не совпадают")')

        fill_secret(page, 'dialog input[name=confirm_password]', new_password)
        with page.expect_response(base + "password") as failed:
            page.click("dialog button[type=submit]")
        assert failed.value.status == 403
        page.wait_for_selector('dialog [role=alert]:has-text("Неверный текущий пароль")')
        assert page.request.get(base + "system").ok and other.request.get(base + "system").ok

        fill_secret(page, 'dialog input[name=current_password]', password)
        with page.expect_response(base + "password") as changed:
            page.click("dialog button[type=submit]")
        assert changed.value.ok
        page.wait_for_selector("dialog", state="detached")
        assert page.request.get(base + "system").ok
        assert other.request.get(base + "system").status == 401
        assert other.request.post(base + "login", data={"name": "owner", "password": password}).status == 403
        return new_password
    finally:
        other.close()


def exercise(page, root, port, source):
    def wait(expression, timeout=30):
        # wait_for_function uses eval, which the panel's CSP disallows.
        until = time.monotonic() + timeout
        while not page.evaluate(expression):
            assert time.monotonic() < until, expression
            page.wait_for_timeout(200)

    def layout(width, height):
        page.set_viewport_size(dict(width=width, height=height))
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        assert page.evaluate("""[...document.querySelectorAll('nav button')].every(button =>
            button.clientWidth >= 44 && button.clientHeight >= 44)""")

    errors, snapshots = [], []
    page.on("response", lambda r: snapshots.append(r) if "/snapshot?at=" in r.url else None)
    page.on("pageerror", lambda e: errors.append(type(e).__name__))
    page.goto(f"http://127.0.0.1:{port}/")
    fill_secret(page, "[autocomplete=one-time-code]", (root / "setup.token").read_text().strip())
    page.fill("input[name=name]", "owner")
    password = secrets.token_urlsafe(24)
    fill_secret(page, "input[name=password]", password)
    page.click("button[type=submit]")
    page.click('button:has-text("Добавить камеру")')
    assert page.locator("dialog input[type=password]").count() == 0
    camera_login = page.locator('dialog select[aria-label="Доступ к камере"]')
    camera_login.select_option("edit")
    assert page.locator('dialog input[type=password]').input_value() == ""
    camera_login.select_option("keep")
    assert page.locator("dialog input[type=password]").count() == 0
    page.locator("dialog input[type=text]").first.fill("Test stream")
    page.locator("dialog input[type=url]").first.fill(f"rtsp://127.0.0.1:{source}/stream")
    page.select_option("dialog select", "continuous")
    page.click("dialog button[type=submit]")
    page.wait_for_selector("video")
    wait('document.querySelector("video")?.currentTime > 2')
    wait('document.querySelector(".badge")?.innerText === "Эфир"')
    assert "Загрузка камер" not in page.locator("body").inner_text()
    for dimensions in [(320, 640), (390, 844), (844, 390), (1360, 820)]:
        layout(*dimensions)
    fullscreen = page.get_by_role("button", name="Полный экран", exact=True)
    exit_full = page.get_by_role("button", name="Выйти из полного экрана", exact=True)
    # Some headless browsers advertise fullscreen support but reject even
    # a real click. In that case the same full-viewport player must work.
    page.evaluate("""() => document.addEventListener('fullscreenerror',
                  () => { window.fullscreenDenied = true; }, {once:true})""")
    fullscreen.click()
    wait("""!!document.querySelector('.screen.is-full') &&
         (!document.fullscreenEnabled || window.fullscreenDenied ||
          document.fullscreenElement === document.querySelector('.screen.is-full'))""")
    wait("""document.querySelector('.is-full video').clientHeight === innerHeight &&
         document.querySelector('.is-full video').clientWidth === innerWidth""")
    exit_full.click()
    wait("!document.fullscreenElement && !document.querySelector('.is-full,[inert]')")
    assert page.evaluate("document.querySelector('video').currentTime > 1")

    (root / "mode").write_text("down")
    wait('document.querySelector(".badge")?.innerText === "Нет связи с камерой"')
    (root / "mode").write_text("live")
    wait('document.querySelector(".badge")?.innerText === "Эфир"', timeout=60)
    wait('document.querySelector("video")?.currentTime > 1')
    page.click("#tab-archive")
    page.locator(".clips .list-row").first.click()
    wait('document.querySelector("video").currentTime > 0.4')
    page.select_option('select[aria-label="Скорость"]', "10")
    wait('document.querySelector("video").playbackRate === 10')
    page.click('button:has-text("Защитить")')
    page.wait_for_selector('button:has-text("Снять защиту")')
    protected = page.locator("a[download]").get_attribute("href")
    page.select_option('select[aria-label="Масштаб шкалы"]', "detail")
    layout(390, 844)
    layout(1360, 820)

    def camera():
        result = page.request.get(f"http://127.0.0.1:{port}/api/cameras")
        assert result.ok
        return result.json()[0]

    page.click("#tab-system")
    page.wait_for_selector(".total-storage progress")
    assert camera()["quota_mb"] == 0
    assert camera()["used_mb"] > 0
    page.wait_for_selector('[data-usage]:has-text("общий лимит")')
    layout(320, 640)
    page.click('.camera-tools button:has-text("Квота")')
    quota = page.locator('dialog input[name="quota_mb"]')
    assert quota.input_value() == "0"
    quota.fill("25")
    page.click("dialog button[type=submit]")
    page.wait_for_selector('[data-usage]:has-text("из 25 МБ")')
    assert camera()["quota_mb"] == 25
    layout(1360, 820)
    page.click('button[title^="Настроить"]')
    page.click('summary:has-text("Зоны")')
    page.wait_for_selector('dialog small:text-matches("^Кадр [0-9]")')
    for x, y in [(15, 10), (250, 45), (35, 195)]:
        page.locator("canvas.zone").click(position=dict(x=x, y=y))
    page.click('button:has-text("Завершить зону")')
    page.click('button:has-text("Проверить движение")')
    page.wait_for_selector('small:has-text("изменилось")')
    page.click("dialog button[type=submit]")
    page.wait_for_selector("dialog", state="detached")
    initial = camera()
    assert initial["quota_mb"] == 25 and len(initial["zones"]) == 1
    page.click('.camera-tools button:has-text("Зоны движения")')
    page.wait_for_selector('dialog small:text-matches("^Кадр [0-9]")')
    rect = page.locator("canvas.zone").bounding_box()
    x, y = initial["zones"][0][1]
    page.mouse.move(rect["x"] + x*rect["width"], rect["y"] + y*rect["height"])
    page.mouse.down()
    page.mouse.move(rect["x"] + 0.75*rect["width"], rect["y"] + 0.2*rect["height"], steps=8)
    page.mouse.up()
    page.click("dialog button[type=submit]")
    page.wait_for_selector("dialog", state="detached")
    updated = camera()
    assert abs(updated["zones"][0][1][0] - 0.75) < 0.01
    assert updated["quota_mb"] == 25
    page.click('.camera-tools button:has-text("Квота")')
    quota.fill("0")
    page.click("dialog button[type=submit]")
    page.wait_for_selector('[data-usage]:has-text("общий лимит")')
    assert camera()["zones"] == updated["zones"]
    assert camera()["quota_mb"] == 0
    page.click("#tab-live")
    page.click('button:has-text("Зоны движения")')
    layout(390, 844)
    page.wait_for_selector('dialog small:text-matches("^Кадр [0-9]")')
    page.click('button:has-text("Удалить зону")')
    page.click('button:has-text("Отменить шаг")')
    page.wait_for_selector("dialog select[aria-label='Зона движения']")
    page.keyboard.press("Escape")
    assert camera()["zones"] == updated["zones"]
    layout(1360, 820)
    page.click("#tab-system")
    layout(320, 640)
    password = change_password(page, port, password)
    layout(1360, 820)
    page.click('button:has-text("Выйти")')
    page.wait_for_selector("input[name=name]")
    page.fill("input[name=name]", "owner")
    fill_secret(page, "input[name=password]", password)
    page.click("button[type=submit]")
    page.wait_for_selector("#tab-live")
    page.click("#tab-live")
    wait('document.querySelector("video")?.currentTime > 0.5')
    wait("!!navigator.serviceWorker.controller")
    # Only the disposable Playwright context loses connectivity.
    page.context.set_offline(True)
    page.reload()
    page.wait_for_selector('h2:has-text("Сервер недоступен")')
    page.context.set_offline(False)
    page.wait_for_selector("video")
    wait('document.querySelector("video")?.currentTime > 0.5')
    assert not snapshots, "A working native player must not request archive previews"

    # Emulate a browser with no decoder while keeping the real RTSP source,
    # recording and JPEG endpoint. Only native MP4 playback is intercepted.
    page.add_init_script("MediaSource.isTypeSupported = () => false")
    page.route("**/api/video/*", lambda route: route.fulfill(
        status=200, content_type="video/mp4", body=b"unsupported"))
    page.reload()
    page.wait_for_selector('.frame-info:has-text("Снимок")')
    wait('document.querySelector(".badge")?.innerText === "Снимки"')
    layout(320, 640)
    page.evaluate("Object.defineProperty(document,'fullscreenEnabled',{value:false})")
    fullscreen.click()
    page.set_viewport_size(dict(width=844, height=390))
    wait("""[...document.querySelectorAll('.is-full canvas')].some(c =>
             c.width && !c.hidden && c.clientWidth === innerWidth && c.clientHeight === innerHeight)""")
    exit_full.click()
    page.get_by_role("button", name="Все камеры", exact=True).click()
    fullscreen.click()
    wait("!!document.querySelector('.is-full .tile')")
    page.keyboard.press("Escape")
    assert not page.locator(".is-full,[inert]").count()
    layout(320, 640)
    page.click("#tab-archive")
    page.wait_for_selector(".review:not([hidden])")
    page.wait_for_selector(".screen canvas:not([hidden])")
    # A settings change may have closed a fragment shorter than 500 ms.
    # Review the protected clip recorded before changing any settings.
    if page.locator("a[download]").get_attribute("href") != protected:
        snapshots.clear()
        page.locator('.clips .list-row:has-text("Защищён")').first.click()
        page.wait_for_selector(".review:not([hidden])")
        page.wait_for_selector(".screen canvas:not([hidden])")
    assert page.locator("a[download]").get_attribute("href") == protected
    assert len(snapshots) == 1 and snapshots[0].status == 200
    start = int(snapshots[0].headers["x-time"])
    page.click('.review button:has-text("+0,5")')
    page.wait_for_selector(".screen canvas:not([hidden])")
    assert len(snapshots) == 2 and snapshots[1].url.endswith("?at=500")
    assert int(snapshots[1].headers["x-time"]) > start
    layout(390, 844)
    layout(1360, 820)
    assert not errors, errors


def main():
    binary = Path(os.environ.get("OPENNVR_TEST_BINARY", "target/debug/opennvr")).resolve()
    fixture = Path(__file__).with_name("rtsp_fixture.py")
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        with socket.socket() as test:
            test.bind(("127.0.0.1", 0))
            port = test.getsockname()[1]
        env = dict(os.environ, OPENNVR_BIND=f"127.0.0.1:{port}",
                   OPENNVR_DATA=temp, OPENNVR_SECURE="0")
        args = [sys.executable, fixture, "--port", "0", "--control", root / "mode"]
        with process(args, stdout=subprocess.PIPE) as stream:
            source = int(stream.stdout.readline())
            with process([binary], env=env) as server, sync_playwright() as pw:
                browser = pw.chromium.launch(channel=os.getenv("OPENNVR_BROWSER", "chrome"))
                try:
                    until = time.monotonic() + 15
                    while not (root / "setup.token").exists():
                        assert server.poll() is None and time.monotonic() < until
                        time.sleep(0.1)
                    exercise(browser.new_page(), root, port, source)
                finally:
                    browser.close()
    print("Panel, live recovery, archive, quotas, zones, password change, login, offline shell and frame fallback passed")


if __name__ == "__main__":
    main()
