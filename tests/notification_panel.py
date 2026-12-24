#!/usr/bin/env python3
"""Exercise push and local notifications without a provider or OS alerts."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import tempfile
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import sync_playwright

from system import TestServer, wait


def exercise(browser, origin):
    page = browser.new_page(timezone_id="UTC")
    with page.context.expect_event("serviceworker", timeout=10000) as ready:
        page.goto(origin)
    worker = ready.value
    wait(lambda: page.evaluate("!!navigator.serviceWorker.controller"))

    # Dispatch the browser's PushEvent. Synthetic events have no native
    # lifetime, so collect the promises passed to waitUntil ourselves.
    def push(payload):
        return worker.evaluate("""async raw => {
            let shown;
            self.registration.showNotification = async (title, options) => {
                shown = {title, ...options};
            };
            const event = new PushEvent('push', {data:raw});
            const tasks = [];
            event.waitUntil = task => tasks.push(task);
            self.dispatchEvent(event);
            await Promise.all(tasks);
            return shown;
        }""", payload if isinstance(payload, str) else json.dumps(payload))

    start = int(datetime(2024, 12, 17, 13, 47, 9, tzinfo=timezone.utc).timestamp()*1000)
    event = dict(camera="a"*32, kind="motion", name="Counter A", start=start)
    zone = "Europe/Helsinki"
    shown = push(dict(event, zone=zone))
    assert shown["title"] == event["name"]
    assert shown["body"] == "Движение · 17.12 · 15:47:09"
    assert shown["timestamp"] == start
    assert shown["data"] == dict(camera=event["camera"], start=start)

    target = worker.evaluate("""async data => {
        let url;
        self.clients.matchAll = async () => [];
        self.clients.openWindow = async href => { url = href; };
        const click = new Event('notificationclick');
        click.notification = {data, close() {}};
        const tasks = [];
        click.waitUntil = task => tasks.push(task);
        self.dispatchEvent(click);
        await Promise.all(tasks);
        return url;
    }""", shown["data"])
    section, query = urlsplit(target).fragment.split("?")
    assert section == "events"
    assert parse_qs(query) == {"camera": [event["camera"]], "at": [str(start)]}

    recovery = push(dict(event, kind="online", zone=zone, start=start+9*3600000))
    assert recovery["body"] == "Связь восстановлена · 18.12 · 00:47:09"
    summary = push(dict(kind="summary", count=3, latest=event, zone=zone))
    assert summary["title"] == event["name"]
    assert shown["body"] in summary["body"] and "ещё 2" in summary["body"]
    assert summary["data"] == shown["data"]
    delayed = push(dict(kind="summary", count=1, latest=event, zone=zone))
    assert delayed["body"] == shown["body"]
    summer = int(datetime(2024, 6, 8, 8, 4, 1, tzinfo=timezone.utc).timestamp()*1000)
    assert push(dict(event, start=summer, zone=zone))["body"] == "Движение · 08.06 · 11:04:01"

    # A worker update can race with messages queued by the previous recorder.
    legacy = push(dict(kind="motion", camera=event["camera"], start=start))
    assert legacy["title"] == "OpenNVR" and "Движение" in legacy["body"]
    assert legacy["data"] == shown["data"]
    assert "3" in push(dict(kind="summary", count=3))["body"]
    assert "Проверка уведомлений" in push(dict(kind="test"))["body"]
    assert push("not JSON") is None
    assert push(dict(kind="unknown")) is None
    assert push(dict(event, start=None)) is None
    assert push(dict(event, camera="invalid")) is None
    page.context.close()


def foreground(browser, server):
    server.request("cameras", dict(name="Counter B", url="rtsp://127.0.0.1:18554/stream",
                                   paused=True, mode="off", sensitivity=50, pre=5, post=90,
                                   priority=5, days=0, zones=[]))
    profile, = server.request("cameras")
    camera = profile["id"]
    page = browser.new_page(timezone_id="UTC", service_workers="block")
    assert page.request.post(server.origin+"/api/login", data=server.owner).ok
    page.add_init_script("""
        localStorage.setItem('opennvr:owner', JSON.stringify({
            zone:'Europe/Helsinki', alerts:{enabled:true}
        }));
        window.shown = [];
        window.Notification = {permission:'granted', requestPermission:async () => 'granted'};
        navigator.serviceWorker.getRegistration = async () => ({
            active:true, scope:new URL('./',location.href).href,
            showNotification:async (title, options) => shown.push({title, ...options})
        });
    """)
    # A connection restoration updates the existing row. Its end time is
    # newer than a motion event that sorts ahead of it by start time.
    end = int(datetime(2024, 12, 17, 13, 47, 9, tzinfo=timezone.utc).timestamp()*1000)
    events = [dict(id=1, camera=camera, kind="offline", start=end-60000)]
    # Keep the actual source paused. Only the dashboard sees the simulated return.
    profile.update(paused=False, status="online")
    page.route("**/api/cameras", lambda route: route.fulfill(json=[profile]))
    page.route("**/api/notifications", lambda route: route.fulfill(json=events))
    page.goto(server.origin+"/#alerts")
    page.locator(".list-row").filter(has_text="Counter B").wait_for(timeout=10000)
    assert page.evaluate("shown") == []
    events[0]["end"] = end
    events.insert(0, dict(id=2, camera=camera, kind="motion", start=end-10000))
    page.evaluate("window.dispatchEvent(new Event('online'))")
    wait(lambda: page.evaluate("shown.length"))
    notice, = page.evaluate("shown")
    assert notice["title"] == "Counter B"
    assert notice["body"] == "Связь восстановлена · 17.12 · 15:47:09 · ещё 1"
    assert notice["data"] == dict(camera=camera, start=end)
    # Closing a gap by pausing the camera must not announce recovery.
    events.insert(0, dict(id=3, camera=camera, kind="offline", start=end+10000))
    page.evaluate("window.dispatchEvent(new Event('online'))")
    wait(lambda: page.evaluate("shown.length === 2"))
    profile.update(paused=True, status="paused")
    events[0]["end"] = end+20000
    events.insert(0, dict(id=4, camera=camera, kind="motion", start=end+15000))
    page.evaluate("window.dispatchEvent(new Event('online'))")
    wait(lambda: page.evaluate("shown.length >= 3"))
    last, = page.evaluate("shown.slice(2)")
    assert last["body"] == "Движение · 17.12 · 15:47:24"
    page.context.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp, sync_playwright() as pw:
        server = TestServer(Path(temp))
        try:
            server.start()
            chrome = pw.chromium.launch(channel=os.getenv("OPENNVR_BROWSER", "chrome"))
            try:
                exercise(chrome, server.origin)
                foreground(chrome, server)
            finally:
                chrome.close()
        finally:
            server.stop()
    print("Push and local notifications, event links and legacy payloads passed")
