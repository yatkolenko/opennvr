#!/usr/bin/env python3
"""Exercise the phone UI with a synthetic archive and a fake share sheet."""
from contextlib import ExitStack
from pathlib import Path
import os
import tempfile
import time

from playwright.sync_api import sync_playwright

from archive_panel import seed
from panel import fill_secret


def login(page, service):
    page.goto(service.origin)
    remember = page.locator("input[name=remember]")
    remember.wait_for()
    assert not remember.is_checked()
    page.fill("input[name=name]", service.owner["name"])
    fill_secret(page, "input[name=password]", service.owner["password"])
    remember.check()
    page.click("button[type=submit]")
    page.wait_for_selector("#tab-archive")
    cookies = [c for c in page.context.cookies() if c["name"] == "opennvr_sid"]
    assert len(cookies) == 1 and cookies[0]["httpOnly"]
    assert abs(cookies[0]["expires"] - time.time() - 30*86400) < 120
    assert page.evaluate("!Object.values(localStorage).some(s => s.includes('opennvr_sid'))")


def exercise(browser, service, ids, base, duration, day):
    context = browser.new_context(timezone_id="UTC", service_workers="block", has_touch=True,
                                  is_mobile=True, viewport=dict(width=390, height=844))
    try:
        page = context.new_page()
        page.set_default_timeout(18000)
        errors = []
        page.on("pageerror", lambda e: errors.append(type(e).__name__))
        # Only the OS integration is simulated. The MP4 comes from the actual
        # HTTP endpoint. Reject share calls outside the synchronous tap handler.
        page.add_init_script("""
          Object.defineProperty(navigator,'standalone',{value:true});
          Object.defineProperty(document,'fullscreenEnabled',{value:false});
          window.shared = [];
          navigator.canShare = ({files}) => files.length === 1 && files[0].type === 'video/mp4';
          Object.defineProperty(navigator,'share',{value:async data => {
            const file = data.files[0];
            const clicked = window.event?.type === 'click';
            const header = await file.slice(4,8).text();
            window.shared.push([clicked,file.name,file.size,header,Object.keys(data).length]);
            if (window.shared.length === 1) throw new DOMException('Cancel','AbortError');
          }});
        """)
        login(page, service)
        page.reload()
        page.wait_for_selector("#tab-archive")
        page.goto(f"{service.origin}/#archive?day={day}&camera={ids[0]}")
        save = page.get_by_role("button", name="Сохранить MP4", exact=True)
        save.wait_for()
        assert page.locator("a[download]").count() == 0
        origin = page.url
        for w, h in [(320,640), (844,390), (390,844)]:
            page.set_viewport_size(dict(width=w, height=h))
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth+1")
            assert save.evaluate("s => s.getBoundingClientRect().right <= innerWidth+1")
        page.get_by_role("button", name="На весь экран", exact=True).click()
        page.set_viewport_size(dict(width=844, height=390))
        page.wait_for_selector(".archive-videos.is-full")
        page.get_by_role("button", name="Выйти из полного экрана").click()
        page.set_viewport_size(dict(width=390, height=844))
        save.click()
        share = page.get_by_role("button", name="Открыть меню сохранения")
        share.click()
        page.locator("dialog button.primary:enabled").wait_for()
        assert page.url == origin and page.locator("dialog[open]").count() == 1
        share.click()
        page.wait_for_selector("dialog", state="detached")
        saved = page.evaluate("window.shared")
        assert len(saved) == 2 and saved[0] == saved[1]
        tap, name, size, header, fields = saved[0]
        assert tap and name.startswith("OpenNVR_Counter_0_"+day) and name.endswith(".mp4")
        assert size > 100 and header == "ftyp" and fields == 1
        assert page.url == origin and page.locator("#tab-archive").is_visible()
        page.evaluate("navigator.canShare = () => false")
        save.click()
        link = page.get_by_label("Ссылка на запись")
        assert link.input_value().startswith(service.origin+"/#archive?")
        assert "/api/" not in link.input_value()
        page.get_by_role("button", name="Закрыть", exact=True).click()
        page.wait_for_selector("dialog", state="detached")
        assert page.url == origin
        page.route("**/api/video/*", lambda route: route.fulfill(
            status=200, body=b"truncated", content_type="video/mp4"))
        save.click()
        page.locator("dialog").get_by_text("Не удалось загрузить ролик целиком.").wait_for()
        page.get_by_role("button", name="Закрыть", exact=True).click()
        assert page.url == origin and not errors, errors
    finally:
        context.close()

    desktop = browser.new_context(timezone_id="UTC", service_workers="block")
    try:
        assert desktop.request.post(service.origin+"/api/login", data=service.owner).ok
        page = desktop.new_page()
        page.goto(origin)
        with page.expect_download() as downloaded:
            page.locator("a[download]").click()
        clip = downloaded.value
        assert clip.suggested_filename == name and clip.path().stat().st_size == size
        assert page.url == origin
    finally:
        desktop.close()


def main():
    with tempfile.TemporaryDirectory() as temp, ExitStack() as context:
        args = seed(context, Path(temp))
        with sync_playwright() as pw:
            channel = os.getenv("OPENNVR_BROWSER", "chrome")
            browser = pw.webkit.launch() if channel == "webkit" else pw.chromium.launch(channel=channel)
            try:
                exercise(browser, *args)
            finally:
                browser.close()
    print("Remembered sign-in, phone save, cancellation, fallback and desktop download passed")


if __name__ == "__main__":
    main()
