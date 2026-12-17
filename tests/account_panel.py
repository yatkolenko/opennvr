#!/usr/bin/env python3
"""Exercise account management and simulate iOS notification prompts locally.

Use a debug build and the same Playwright setup as tests/panel.py. Both
synthetic cameras are paused. No browser contacts a real push provider.
"""
import os
from pathlib import Path
import secrets
import socket
import tempfile
import time

from playwright.sync_api import sync_playwright

from panel import fill_secret, process


def push_controls(page):
    # Reject subscriptions outside the tap handler, including after an await.
    page.add_init_script("""
        window.standalone = false;
        Object.defineProperty(navigator, 'userAgent', {value: 'Mozilla/5.0 (iPhone)'});
        Object.defineProperty(navigator, 'standalone', {get: () => window.standalone});
        let permission = 'default';
        window.Notification = {
            get permission() { return permission; },
            requestPermission() {
                if (window.event?.type !== 'click') throw Error();
                return permission = 'granted';
            }
        };
        let sub, sequence = 0;
        window.registered = null;
        window.testStatus = 200;
        window.infoStatus = 200;
        window.serverKey = 'AAAA';
        window.expired = 0;
        navigator.serviceWorker.getRegistration = async () => ({
            active: true, scope: new URL('./', location.href).href,
            pushManager: {
                getSubscription: async () => sub,
                subscribe(options) {
                    if (window.event?.type !== 'click' || permission !== 'granted') throw Error();
                    if (sub) throw Error('Stale browser subscription');
                    sub = {options, toJSON: () => ({}), unsubscribe: () => { sub = null; window.expired++; }};
                    return Promise.resolve(sub);
                }
            }
        });
        const original = window.fetch;
        window.actions = [];
        window.fetch = (url, opts) => {
            if (typeof url !== 'string' || !url.endsWith('/api/push')) return original(url, opts);
            if (!opts.body) {
                if (window.infoStatus !== 200) return Promise.resolve(new Response(null, {status:window.infoStatus}));
                const id = opts.headers?.['X-Push-Device'];
                const count = Number(Boolean(window.registered));
                return Promise.resolve(Response.json({
                    key:window.serverKey, total:count, apple:count, registered:id ? window.registered === id : null,
                }));
            }
            const {action, id} = JSON.parse(opts.body);
            actions.push(action);
            if (action === 'subscribe') window.registered = 'simulated' + (++sequence);
            if (action === 'test' && window.testStatus !== 200) {
                if (window.testStatus === 410) window.registered = null;
                return Promise.resolve(new Response(null, {status:window.testStatus}));
            }
            if (action === 'unsubscribe') {
                if (window.registered !== id) return Promise.resolve(new Response(null, {status:404}));
                window.registered = null;
            }
            return Promise.resolve(Response.json({id:window.registered}));
        };
    """)
    page.goto(page.url.split("#")[0] + "#alerts")
    page.reload()
    page.wait_for_selector('.alert-settings:has-text("На экран Домой")')
    assert page.get_by_text("Включить оповещения", exact=True).is_disabled()
    page.evaluate("window.standalone = true")
    page.click("#tab-alerts")
    page.get_by_text("Включить оповещения", exact=True).click()
    enable = page.get_by_text("Включить в фоне", exact=True)
    test = page.get_by_text("Проверить доставку", exact=True)
    enable.click()
    page.wait_for_selector('.alert-settings:has-text("через Apple — 1")')
    page.wait_for_selector('.alert-settings:has-text("подтверждена сервером")')
    page.evaluate("window.infoStatus = 503")
    page.click("#tab-alerts")
    page.wait_for_selector('.alert-settings:has-text("Фоновая подписка не подтверждена")')
    page.evaluate("window.infoStatus = 200")
    page.evaluate("window.testStatus = 502")
    test.click()
    page.wait_for_selector('.alert-settings:has-text("отклонила запрос")')
    page.evaluate("window.testStatus = 410")
    test.click()
    enable.wait_for()
    assert page.evaluate("window.expired") == 1
    assert page.evaluate("window.actions") == ["subscribe", "test", "test", "unsubscribe"]
    # Rotating the application key also requires a fresh browser subscription.
    enable.click()
    test.wait_for()
    page.evaluate("window.serverKey = 'AQID'")
    page.click("#tab-alerts")
    enable.wait_for()
    assert page.evaluate("window.expired") == 2
    enable.click()
    test.wait_for()
    # The server may revoke a registration while the web app is suspended.
    page.evaluate("window.registered = null")
    page.click("#tab-alerts")
    enable.wait_for()
    assert page.evaluate("window.expired") == 3
    enable.click()
    test.wait_for()
    page.evaluate("window.testStatus = 200")
    test.click()
    page.wait_for_selector('#toast:has-text("Служба push приняла тест")')
    page.get_by_text("Отключить оповещения", exact=True).click()
    page.wait_for_selector('.alert-settings:has-text("Оповещения выключены")')
    assert page.evaluate("window.actions.slice(-3)") == ["subscribe", "test", "unsubscribe"]


def exercise(browser, root, port):
    base = f"http://127.0.0.1:{port}/"
    owner, viewer, replacement = [secrets.token_urlsafe(24) for _ in range(3)]
    page = browser.new_page(viewport={"width": 320, "height": 640})
    other = browser.new_page(viewport={"width": 390, "height": 844})
    errors = []
    for tab in (page, other):
        tab.on("pageerror", lambda e: errors.append(type(e).__name__))
        tab.set_default_timeout(10000)

    def layout(tab):
        assert tab.evaluate("""[document.documentElement, ...document.querySelectorAll('dialog')]
            .every(el => el.scrollWidth <= el.clientWidth)""")
        assert tab.evaluate("""[...document.querySelectorAll('select')].every(el => {
            const css = getComputedStyle(el);
            return parseInt(css.paddingRight) >= 30 && css.backgroundImage !== 'none';
        })""")

    def sign_in(tab, name, password):
        tab.fill("input[name=name]", name)
        fill_secret(tab, "input[name=password]", password)
        tab.click("button[type=submit]")
        tab.wait_for_selector("#tab-system")

    def row(name):
        return page.locator(".account-row").filter(has_text=name)

    def create(name, password, role):
        page.click('.user-settings button:has-text("Добавить")')
        page.fill('dialog input[name=account]', name)
        new_password(page, password)
        page.select_option('dialog select', role)
        layout(page)

    def new_password(tab, value):
        for field in ("new_password", "confirm_password"):
            fill_secret(tab, f"dialog input[name={field}]", value)

    def submit(tab, current=None, error=None):
        if current:
            fill_secret(tab, "dialog input[name=current_password]", current)
        tab.click("dialog button[type=submit]")
        if error:
            tab.locator("dialog [role=alert]").filter(has_text=error).wait_for()
        else:
            tab.wait_for_selector("dialog", state="detached")

    def users():
        return {u["name"]: u for u in page.request.get(base + "api/users").json()}

    page.goto(base + "#system")
    fill_secret(page, "[autocomplete=one-time-code]", (root / "setup.token").read_text().strip())
    sign_in(page, "primary", owner)
    csrf = page.request.get(base + "api/session").json()["csrf"]
    for camera in ("Example A", "Example B"):
        config = dict(name=camera, url="rtsp://127.0.0.1:18554/stream", paused=True,
                      mode="off", sensitivity=50, pre=5, post=90, priority=5, days=0, zones=[])
        assert page.request.post(base + "api/cameras", headers={"X-CSRF": csrf}, data=config).ok
    page.reload()
    assert row("primary").get_by_role("button", name="Удалить", exact=True).is_disabled()
    assert row("primary").get_by_role("button", name="Права", exact=True).is_disabled()
    create("secondary", viewer, "selected")
    page.locator("dialog input[type=checkbox]").first.check()
    submit(page)
    assert len(users()["secondary"]["cameras"]) == 1
    row("secondary").wait_for()
    other.goto(base + "#system")
    sign_in(other, "secondary", viewer)
    other.click('.profile button:has-text("Сменить пароль")')
    assert other.locator(".user-settings").count() == 0
    new_password(other, replacement)
    submit(other, viewer)

    row("secondary").get_by_role("button", name="Права", exact=True).click()
    page.select_option("dialog select", "all")
    # The viewer changed its password after the list loaded.
    submit(page, error="изменились")
    page.click('dialog button:has-text("Обновить список")')
    row("secondary").get_by_role("button", name="Права", exact=True).click()
    page.select_option("dialog select", "all")
    submit(page)
    person = users()["secondary"]
    assert not person["admin"] and len(person["cameras"]) == 2
    assert other.request.get(base + "api/cameras").status == 401

    row("secondary").get_by_role("button", name="Права", exact=True).click()
    page.select_option("dialog select", "owner")
    submit(page, viewer, "Неверный пароль")
    submit(page, owner)
    assert users()["secondary"]["admin"]
    row("secondary").get_by_role("button", name="Пароль", exact=True).click()
    new_password(page, viewer)
    submit(page, owner)
    other.goto(base + "#system")
    sign_in(other, "secondary", viewer)

    page.set_viewport_size(dict(width=1360, height=820))
    create("temporary", replacement, "owner")
    submit(page, owner)
    row("temporary").get_by_role("button", name="Удалить", exact=True).click()
    submit(page, owner)
    assert "temporary" not in users()
    page.set_viewport_size(dict(width=320, height=640))
    row("primary").get_by_role("button", name="Удалить", exact=True).click()
    layout(page)
    submit(page, owner)
    page.wait_for_selector('p:has-text("Ваш аккаунт удалён")')
    assert page.request.get(base + "api/users").status == 401
    other.reload()
    assert other.locator(".account-row").get_by_role("button", name="Удалить", exact=True).is_disabled()
    layout(other)
    push_controls(other)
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
                exercise(browser, Path(temp), port)
            finally:
                browser.close()
    print("Account roles, password changes, removal and simulated push controls passed")


if __name__ == "__main__":
    main()
