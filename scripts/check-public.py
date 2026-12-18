#!/usr/bin/env python3
"""Reject deployment data in the index, commits or release text. Never print matches."""
import argparse
import hashlib
import os
import pathlib
import re
import subprocess
import sys

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--history", action="store_true")
parser.add_argument("--file", type=pathlib.Path, action="append", default=[])
args = parser.parse_args()
patterns = [
    rb"(?<![.\d])(?:10\.\d{1,3}|192\.168|172\.(?:1[6-9]|2\d|3[01])|169\.254)\.\d{1,3}\.\d{1,3}(?![.\d])",
    rb"\b[a-z0-9-]+\.(?:synology\.me|quickconnect\.to|local|lan)\b",
    rb"rtsp[s]?://(?!127\.0\.0\.1[:/]|localhost[:/]|\[::1\]|example\.(?:org|com)|[\w.-]+\.invalid)[^\s\"'{}<>]+",
    rb"-----BEGIN (?:\w+ )?PRIVATE KEY-----",
    rb"/(?-i:Users|home)/[a-z][\w-]+/|/(?:private/tmp|var/folders)/[\w.-]+/",
    rb"(?i)\.(?:vhenc|sqlite3?|pem|der|key|mp4|spk|pcap|jpe?g|png)$",
]
blocked = [re.compile(p, re.I) for p in patterns]
# Only the current, manually reviewed synthetic captures may enter the index.
demo = {
    "panel.png": "820983a510f4d5970c7ba93de83fa62cc736776eb0e38086998b94cca207cb66",
    "mobile.png": "59948ccfbcd58201434fc775dd254fc47a9c95dd75e6303ad1b7c9b3c6e467db",
}
# The original Russian previews remain in older commits.
previous_demo = {
    "panel.png": "a50eaa49b5d32aa1d6e58b58322d855c33f4a8d23f9c49635ee4069d24695762",
    "mobile.png": "78c7dfd046dc9dabc1599bf1ded67e46a3ceb68d1117aac71186d07d0d95e062",
}
errors = 0


def check(label, content, filename=False):
    global errors
    if filename and content.rsplit(b"/", 1)[-1].lower() == b"agents.md":
        sys.exit(f"{label}: local agent instructions cannot be published")
    for i, pattern in enumerate(blocked if filename else blocked[:-1]):
        if pattern.search(content):
            errors += 1
            print(f"{label}: possible private data (rule {i + 1})", file=sys.stderr)


def git(*cmd):
    return subprocess.check_output(["git", *cmd])


def github_test_merge():
    # GitHub assigns the author of its temporary PR merge. That address can
    # differ from the contributor's. Both parents still need the full audit.
    if (os.getenv("GITHUB_ACTIONS") == "true"
            and os.getenv("GITHUB_EVENT_NAME") == "pull_request"
            and re.fullmatch(r"refs/pull/[0-9]+/merge", os.getenv("GITHUB_REF", ""))):
        head = git("rev-parse", "HEAD").strip()
        if (head.decode() == os.getenv("GITHUB_SHA")
                and len(git("show", "-s", "--format=%P", "HEAD").split()) == 2):
            return head
    return None


if args.history:
    test_merge = github_test_merge()
    for sha in git("rev-list", "--all").splitlines():
        content = git("show", "-s", "--format=%an %ae %cn %ce %B", sha)
        check("metadata", content)
        if sha == test_merge:
            continue
        for email in git("show", "-s", "--format=%ae %ce", sha).split():
            if email.lower() != b"dmitry.yatkolenko.work@gmail.com" and not email.endswith(
                (b"@users.noreply.github.com", b"@github.com")
            ):
                sys.exit("Review commit email privacy before publishing")
    refs = {line.split(b" ", 1)[0] for line in git("rev-list", "--objects", "--all").splitlines()}
    for sha in refs:
        if git("cat-file", "-t", sha).strip() == b"blob":
            check(sha[:8].decode(), git("cat-file", "blob", sha))
        else:
            if git("cat-file", "-t", sha).strip() == b"tree":
                for path in git("ls-tree", "-z", "--name-only", sha).split(b"\0"):
                    name = path.decode()
                    if name in demo:
                        digest = hashlib.sha256(git("show", sha + b":" + path)).hexdigest()
                        if digest not in (demo[name], previous_demo[name]):
                            sys.exit("Unreviewed screenshot in history")
                    else:
                        check("history path", path, True)
for path in git("ls-files", "-z").split(b"\0"):
    if path:
        item = pathlib.PurePosixPath(path.decode())
        if item.parent == pathlib.PurePosixPath("docs/demo") and item.name in demo:
            if hashlib.sha256(git("show", b":" + path)).hexdigest() != demo[item.name]:
                sys.exit("Unreviewed screenshot")
        else:
            check("index path", path, True)
        check("index " + path.decode(), git("show", b":" + path))
for item in args.file:
    check("external artifact", item.read_bytes())
sys.exit(bool(errors))
