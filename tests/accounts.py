#!/usr/bin/env python3
"""Check account handover, stale forms and competing edits on a local server."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import secrets
import tempfile
from threading import Barrier

from system import TestServer


def credentials(name):
    return dict(name=name, password=secrets.token_urlsafe(24))


def browser(server, user=None):
    client = TestServer(server.data)
    client.connect(server.origin)
    if user:
        client.request("login", user)
    return client.request


def target(request, user):
    row = next(r for r in request("users") if r["name"] == user["name"])
    assert set(row) == {"name", "admin", "cameras", "revision"}
    return dict(name=row["name"], revision=row["revision"])


def subscribe(request):
    # No event types or cameras. The local VAPID public point supplies a valid
    # synthetic client key. Never request a test delivery.
    keys = dict(p256dh=request("push")["key"], auth=secrets.token_urlsafe(16))
    sub = dict(endpoint="https://fcm.googleapis.com/fcm/send/synthetic", keys=keys)
    return request("push", dict(action="subscribe", subscription=sub, cameras=[],
                                types=[], start="", end="", zone="UTC"))["id"]


def transfer(server):
    owner = server.request
    camera = dict(name="Synthetic", mode="continuous", paused=True, zones=[], sensitivity=70,
                  pre=5, post=5, priority=1, days=0, url="rtsp://camera.invalid/stream")
    cid = owner("cameras", camera)["id"]
    successor = credentials("successor")
    owner("users", dict(successor, cameras=[cid]))
    viewer = browser(server, successor)
    assert [c["id"] for c in viewer("cameras")] == [cid]
    assert not viewer("session")["user"]["admin"]
    viewer("users", code=403)
    viewer("system", code=403)
    viewer("users", dict(successor, admin=True, cameras=[]), 403)

    # A new account form must never promote a matching existing login.
    proof = dict(current_password=server.owner["password"])
    owner("users", dict(successor, admin=True, cameras=[], **proof), 409)
    owner("users", dict(server.owner, cameras=[]), 409)
    stale = target(owner, successor)
    promote = dict(stale, password="", admin=True, cameras=[], **proof)
    owner("users/remove", dict(name=successor["name"]))
    owner("users", promote, 412)
    owner("users", dict(successor, admin=False, cameras=[cid]))
    owner("users", promote, 412)
    owner("users/remove", stale, 412)
    viewer("cameras", code=401)
    viewer("login", successor)
    device = subscribe(viewer)
    promote.update(target(owner, successor))
    owner("users", promote, 403, **{"X-CSRF": "invalid"})
    owner("users", dict(promote, current_password=successor["password"]), 403)
    owner("users", promote)
    viewer("cameras", code=401)
    assert viewer("login", successor)["user"]["admin"]
    viewer("push", dict(action="unsubscribe", id=device), 404)
    viewer("system", dict(quota_mb=90, reserve_mb=1))

    old = target(viewer, server.owner)
    viewer("users/remove", old, 403)
    viewer("users/remove", dict(old, **proof), 403)
    owner("system")
    viewer("users/remove", dict(old, current_password=successor["password"]))
    owner("cameras", code=401)
    browser(server)("login", server.owner, 403)
    # Reusing the bootstrap name grants no privileges.
    viewer("users", dict(server.owner, cameras=[cid]))
    browser(server, server.owner)("system", code=403)
    server.stop()
    server.owner = successor
    server.start()
    assert owner("session")["user"]["admin"]
    assert owner("cameras")[0]["id"] == cid


def passwords(server):
    owner = server.request
    user = credentials("second")
    create = dict(user, cameras=[], admin=True)
    owner("users", create, 403)
    owner("users", dict(create, current_password=server.owner["password"]))
    second = browser(server, user)
    device = subscribe(second)
    old = target(owner, user)
    change = dict(old, password=secrets.token_urlsafe(24), cameras=[], admin=True)
    second("users", dict(change, current_password=user["password"]), 400)
    owner("users", change, 403)
    owner("users", dict(change, current_password=user["password"]), 403)
    assert second("session")["user"]["admin"]
    owner("users", dict(change, current_password=server.owner["password"]))
    second("cameras", code=401)
    second("login", user, 403)
    user["password"] = change["password"]
    second("login", user)
    second("push", dict(action="unsubscribe", id=device), 404)
    current = target(owner, user)
    assert old != current
    second("password", dict(current_password=user["password"], new_password=secrets.token_urlsafe(24)))
    assert second("session")["user"]["admin"]
    owner("users/remove", dict(current, current_password=server.owner["password"]), 412)
    assert target(owner, user) != current


def race(*jobs):
    ready = Barrier(len(jobs))

    def submit(request, path, body, codes):
        ready.wait(timeout=10)
        return request(path, body, codes)

    with ThreadPoolExecutor(max_workers=len(jobs)) as pool:
        results = [pool.submit(submit, *job) for job in jobs]
        return [r.result() for r in results]


def last_admin(server, deleting):
    owner, user = server.request, credentials("second")
    owner("users", dict(user, cameras=[], admin=True, current_password=server.owner["password"]))
    clients = [(owner, server.owner), (browser(server, user), user)]

    def job(request, account):
        change = dict(target(request, account), current_password=account["password"])
        if not deleting:
            change.update(admin=False, cameras=[], password="")
        return request, "users/remove" if deleting else "users", change, (200, 409)

    results = race(*(job(*client) for client in clients))
    assert results.count({}) == results.count(409) == 1
    revoked, removed = clients[results.index({})]
    revoked("system", code=401)
    revoked("login", removed, 403 if deleting else 200)
    if not deleting:
        revoked("system", code=403)
    survivor, remaining = clients[results.index(409)]
    assert [u["name"] for u in survivor("users") if u["admin"]] == [remaining["name"]]
    device = subscribe(survivor)
    last = dict(target(survivor, remaining), current_password=remaining["password"])
    survivor("users/remove", last, 409)
    survivor("users", dict(last, admin=False, cameras=[], password=""), 409)
    survivor("push", dict(action="unsubscribe", id=device))
    assert survivor("session")["user"]["admin"]


def revocation(server):
    owner, user = server.request, credentials("second")
    proof = dict(current_password=server.owner["password"])
    owner("users", dict(user, admin=True, cameras=[], **proof))
    second = browser(server, user)
    device = subscribe(second)
    change = dict(target(owner, user), admin=False, cameras=[], password="", **proof)
    # A role-only edit must fail closed if the service starts with an
    # unreadable registry. Restoring it cannot revive a revoked subscription.
    registry = server.data / "secrets/webpush.bin"
    saved = registry.with_suffix(".saved")
    server.stop()
    registry.rename(saved)
    registry.write_bytes(b"damaged")
    server.start()
    owner("push", code=503)
    change.update(target(owner, user))
    owner("users", change, 503)
    server.stop()
    saved.replace(registry)
    server.start()
    change.update(target(owner, user))
    second = browser(server, user)
    # Force the registry's atomic rename to fail, then retry without a restart.
    registry.rename(saved)
    registry.mkdir()
    owner("users", change, 503)
    assert second("session")["user"]["admin"]
    registry.rmdir()
    saved.rename(registry)
    racing = browser(server)
    race((owner, "users", change, 200), (racing, "login", user, 200))
    racing("system", code=(401, 403))
    second("system", code=401)
    server.stop()
    server.start()
    viewer = browser(server, user)
    viewer("system", code=403)
    viewer("push", dict(action="unsubscribe", id=device), 404)


if __name__ == "__main__":
    for check, args in [(transfer, ()), (passwords, ()), (last_admin, (True,)),
                        (last_admin, (False,)), (revocation, ())]:
        with tempfile.TemporaryDirectory() as folder:
            instance = TestServer(Path(folder))
            try:
                instance.start()
                check(instance, *args)
            finally:
                instance.stop()
    print("Account handover, password checks, competing edits and revocation passed.")
