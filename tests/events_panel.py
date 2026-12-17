#!/usr/bin/env python3
"""Verify the combined event list against synthetic recordings and a real API."""
from contextlib import ExitStack
from datetime import date, timedelta
import os
from pathlib import Path
import secrets
import sqlite3
import tempfile
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect, sync_playwright

from archive_panel import seed


def camera_id(request):
    return parse_qs(urlsplit(request.url).query)["camera"][0]


def exercise(browser, service, ids, base, duration, day):
    service.stop()
    # Camera 9 is on the second archive page. Camera 2 has no video at
    # its event time. The newest page of results contains no motion.
    linked = base + 2 * duration + 900
    with sqlite3.connect(service.data / "index.sqlite") as db:
        db.executemany("INSERT INTO events(camera,start,end,kind) VALUES(?,?,?,?)", [
            (ids[1], linked-500, linked-100, "motion"),
            (ids[9], linked, linked+500, "motion"),
            (ids[2], base+7*duration, base+7*duration+500, "motion"),
            *((ids[0], base+8*duration+i, base+8*duration+i+500, "offline")
              for i in range(0, 42000, 1000)),
        ])
    service.start()
    viewer = dict(name="reader", password=secrets.token_urlsafe(24))
    service.request("users", dict(viewer, cameras=[ids[1], ids[9]]))
    # Startup can add restart markers for cameras with recovered recordings.
    bounds = f"&from={base-43200000}&to={base+43200000}"
    total = sum(len(service.request(f"events?camera={cid}{bounds}")) for cid in ids)
    errors = []

    def open_session(user):
        context = browser.new_context(timezone_id="UTC", service_workers="block")
        assert context.request.post(service.origin+"/api/login", data=user).ok
        page = context.new_page()
        page.on("pageerror", lambda e: errors.append(type(e).__name__))
        page.set_default_timeout(10000)
        return page

    page = open_session(service.owner)
    camera = page.locator("#camera")
    kind = page.get_by_label("Тип события", exact=True)
    rows = page.locator(".event")
    names = rows.locator(".event-camera")

    def click(label):
        page.get_by_role("button", name=label, exact=True).click()

    try:
        page.goto(f"{service.origin}/#archive?day={day}&camera={ids[0]}")
        click("Все камеры")
        expect(page.locator(".archive-tile")).to_have_count(9)
        page.click("#tab-events")
        expect(camera).to_have_value("all")
        expect(camera.locator("option:checked")).to_have_text("Все камеры")
        expect(rows).to_have_count(40)
        expect(rows.first.locator("strong")).to_have_text("Нет связи")
        click("Показать ещё")
        expect(rows).to_have_count(total)
        expect(names).to_have_count(total)
        page.locator(".event-help summary").click()
        expect(page.locator(".event-help p")).to_have_count(3)
        page.locator(".event-help summary").click()

        kind.select_option("motion")
        ordered = ["Counter 2", "Counter 9", "Counter 1", "Counter 0"]
        expect(names).to_have_text(ordered)
        expect(rows.first).to_contain_text("Нет записи")
        for width, height in [(320, 640), (390, 844), (844, 390), (1360, 820)]:
            page.set_viewport_size(dict(width=width, height=height))
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            assert page.locator(".scroll-list").evaluate("el => el.scrollWidth <= el.clientWidth")
        click("Обновить")
        expect(names).to_have_text(ordered)
        camera.select_option(ids[1])
        expect(rows).to_have_count(1)
        expect(names).to_have_count(0)
        expect(kind).to_have_value("motion")
        camera.select_option("all")
        expect(names).to_have_text(ordered)
        previous = date.fromisoformat(day) - timedelta(days=1)
        page.fill("#date", previous.isoformat())
        expect(page.locator("#view")).to_contain_text("За этот день нет событий")
        page.fill("#date", day)
        expect(names).to_have_text(ordered)

        # A partial failure must neither hide valid results nor imply that a
        # failed camera was quiet. Retry with the same day and filter.
        def partial(route):
            if camera_id(route.request) == ids[9]:
                route.fulfill(status=503)
            else:
                route.continue_()

        route = "**/api/events?*"
        page.route(route, partial)
        click("Обновить")
        expect(page.locator("#view [role=alert]")).to_contain_text("Counter 9")
        expect(names).to_have_text(["Counter 2", "Counter 1", "Counter 0"])
        page.unroute(route, partial)
        click("Обновить")
        expect(names).to_have_text(ordered)
        rows.nth(1).get_by_role("button", name="Открыть").click()
        expect(camera).to_have_value(ids[9])
        expect(camera.locator("option[value=all]")).to_have_count(0)
        expect(page.locator(".archive-grid.one video")).to_have_attribute("aria-label", "Counter 9")
        expect(page.locator("video")).to_be_visible()
        assert int(page.locator(".archive-time").get_attribute("data-time")) >= linked

        page.click("#tab-events")
        expect(names).to_have_text(ordered)
        kind.select_option("offline")
        page.goto(f"{service.origin}/#events?camera={ids[9]}&at={linked}")
        expect(camera).to_have_value(ids[9])
        expect(kind).to_have_value("all")
        expect(page.locator(".event.highlight")).to_have_count(1)
    finally:
        page.context.close()

    page = open_session(viewer)
    fetched = []
    try:
        page.on("request", lambda r: fetched.append(camera_id(r)) if "/api/events?" in r.url else None)
        page.goto(f"{service.origin}/#events?day={day}")
        page.get_by_label("Тип события", exact=True).select_option("motion")
        expect(page.locator(".event-camera")).to_have_text(["Counter 9", "Counter 1"])
        assert set(fetched) == {ids[1], ids[9]}
        expect(page.locator("#camera option")).to_have_count(3)
        assert not errors, errors
    finally:
        page.context.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp, ExitStack() as context:
        data = seed(context, Path(temp))
        with sync_playwright() as pw:
            chrome = pw.chromium.launch(channel=os.getenv("OPENNVR_BROWSER", "chrome"))
            try:
                exercise(chrome, *data)
            finally:
                chrome.close()
    print("Combined events, filters, partial failure, playback and viewer scope passed")
