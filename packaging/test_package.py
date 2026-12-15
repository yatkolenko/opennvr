"""Build and exercise an isolated SPK. All filesystem fixtures are synthetic."""

import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest

import build


def unpack(data):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as archive:
        return {member.name: archive.extractfile(member).read()
                for member in archive if member.isfile()}


class Package(unittest.TestCase):
    def setUp(self):
        tree = tempfile.TemporaryDirectory()
        self.addCleanup(tree.cleanup)
        self.root = Path(tree.name).resolve()
        self.elf = self.root / "sample"
        header = bytearray(120)
        header[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", header, 16, 2, 62)
        struct.pack_into("<Q", header, 32, 64)
        struct.pack_into("<HH", header, 54, 56, 1)
        struct.pack_into("<I", header, 64, 1)
        self.elf.write_bytes(header)
        self.notice = self.root / "notices"
        self.notice.write_text("test notices")
        self.spk = build.package(self.elf, self.notice, 1)
        self.files = unpack(self.spk)
        self.volume = self.root / "volume1"
        self.var = self.volume / "@appdata/OpenNVR"
        self.var.mkdir(parents=True)
        self.instance = self.var / "instance"
        self.mounts = self.root / "mounts"
        self.mounts.write_text("")
        self.env = {
            "PATH": os.environ["PATH"],
            "SYNOPKG_PKG_STATUS": "INSTALL",
            "SYNOPKG_PKGVAR": str(self.var),
            "SYNOPKG_PKGDEST": str(self.root / "package"),
            "wizard_setup_token": secrets.token_hex(16),
        }
        for name, script in self.files.items():
            if name.startswith("scripts/"):
                path = self.root / name
                path.parent.mkdir(exist_ok=True)
                # Rebase paths only in disposable script copies. Do not mount
                # filesystems, change networking or touch host package state.
                text = script.decode().replace("/volume", str(self.root / "volume"))
                text = text.replace("/proc/self/mountinfo", str(self.mounts))
                text = text.replace("/tmp/opennvr-", str(self.root / "run-"))
                if sys.platform == "darwin":
                    # Match DSM's stat format, advisory lock and process check
                    # with host tools. Keep signal, wait and retry logic intact.
                    text = text.replace("stat -c '%u:%a'", "stat -f '%u:%Lp'")
                    text = text.replace("flock -n 9", "/usr/bin/python3 -c 'import fcntl; "
                                        "fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)'")
                    text = "\n".join(
                        '    ps -ww -p "$pid" -o command= | grep -Fq "$self supervise"'
                        if "/proc/$pid/cmdline" in line else line
                        for line in text.splitlines()
                    ) + "\n"
                path.write_text(text)
                subprocess.run(["/bin/sh", "-n", path], check=True)

    def invoke(self, name, *args, expected=0):
        script = self.root / "scripts" / name
        proc = subprocess.run(["/bin/sh", script, *args], env=self.env, capture_output=True,
                              timeout=75)
        self.assertEqual(proc.returncode, expected, name)
        self.assertEqual((len(proc.stdout), len(proc.stderr)), (0, 0))

    def mount(self):
        self.mounts.write_text(f"1 0 0:1 / {self.volume} rw - ext4 test rw\n")

    def test_artifact(self):
        self.assertEqual(self.spk, build.package(self.elf, self.notice, 1))
        payload = self.files["package.tgz"]
        checksum = hashlib.md5(payload, usedforsecurity=False).hexdigest()
        self.assertIn(f'checksum="{checksum}"', self.files["INFO"].decode())
        self.assertIn('arch="x86_64"', self.files["INFO"].decode())
        self.assertEqual(json.loads(self.files["conf/privilege"])["defaults"]["run-as"], "package")
        files = unpack(payload)
        self.assertEqual(set(files), {"bin/opennvr", "nginx/opennvr", "ui/config", "NOTICE.txt"}
                         | {f"ui/images/icon_{n}.png" for n in build.ICONS})
        self.assertNotIn(self.env["wizard_setup_token"].encode(), self.spk)
        self.assertEqual(files["NOTICE.txt"], self.notice.read_bytes())
        self.elf.write_bytes(b"not an executable")
        with self.assertRaises(ValueError):
            build.package(self.elf, self.notice, 1)

    def test_install_upgrade_and_rollback(self):
        token = self.env["wizard_setup_token"]
        self.env["wizard_setup_token"] = "short"
        self.invoke("preinst", expected=1)
        self.env["wizard_setup_token"] = token
        self.invoke("preinst")
        self.invoke("postinst", expected=1)
        self.assertFalse(self.instance.exists())
        self.mount()
        self.invoke("postinst")
        setup = self.instance / "setup.token"
        self.assertEqual(setup.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.instance.stat().st_mode & 0o777, 0o700)
        self.assertEqual(setup.read_text(), token)
        self.env["SYNOPKG_PKG_STATUS"] = "UPGRADE"
        del self.env["wizard_setup_token"]
        data = self.instance / "saved"
        data.write_bytes(b"existing data")
        for version in ("0.1.1-0002", "0.1.0-0001"):
            self.env["SYNOPKG_PKGVER"] = version
            for name in ("preupgrade", "preuninst", "postuninst", "preinst", "postinst",
                         "postupgrade"):
                self.invoke(name)
            self.assertEqual(data.read_bytes(), b"existing data")
            self.assertEqual(setup.read_text(), token)
        setup.unlink()
        self.invoke("postinst")
        self.assertFalse(setup.exists())

    def test_refuse_redirected_data(self):
        self.mount()
        self.instance.symlink_to(self.root)
        self.invoke("postinst", expected=1)
        self.assertFalse((self.root / "setup.token").exists())

    @unittest.skipUnless(os.getuid() != 0, "non-root package account required")
    def test_supervisor(self):
        self.mount()
        self.invoke("postinst")
        self.mounts.write_text("")
        daemon = Path(self.env["SYNOPKG_PKGDEST"]) / "bin/opennvr"
        daemon.parent.mkdir(parents=True)
        daemon.write_text("""#!/bin/sh
set -eu
[ -z "${wizard_setup_token:-}" ]
cd "$OPENNVR_DATA"
if [ ! -f first ]; then touch first; exit 1; fi
trap 'touch stopped; exit 0' TERM
touch restarted
while :; do sleep 1; done
""")
        daemon.chmod(0o700)
        script = "start-stop-status"
        self.invoke(script, "start")
        try:
            self.invoke(script, "status")
            self.invoke(script, "start")
            self.assertFalse((self.instance / "first").exists())
            self.mount()
            for _ in range(16):
                if (self.instance / "restarted").exists():
                    break
                time.sleep(1)
            self.assertTrue((self.instance / "restarted").exists())
        finally:
            self.invoke(script, "stop")
        self.assertTrue((self.instance / "stopped").exists())
        self.invoke(script, "status", expected=3)


if __name__ == "__main__":
    unittest.main()
