#!/usr/bin/env python3
"""Build a deterministic, unsigned DSM 7 SPK from an explicit file list."""

import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import struct
import tarfile

import resvg_py

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
ICONS = (16, 24, 32, 48, 64, 72, 256)


def source(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular file for {path.name}")
    return path.read_bytes()


def binary(path):
    """Reject dynamic executables and cross-builds targeting the wrong CPU."""
    data = source(path)
    if (len(data) < 64 or data[:6] != b"\x7fELF\x02\x01"
            or struct.unpack_from("<H", data, 16)[0] not in (2, 3)
            or struct.unpack_from("<H", data, 18)[0] != 62):
        raise ValueError("Expected an x86-64 Linux ELF executable")
    offset, = struct.unpack_from("<Q", data, 32)
    stride, count = struct.unpack_from("<HH", data, 54)
    if stride != 56 or not count or offset + stride * count > len(data):
        raise ValueError("Malformed ELF program headers")
    for pos in range(offset, offset + stride * count, stride):
        kind, = struct.unpack_from("<I", data, pos)
        if kind == 3:  # PT_INTERP
            raise ValueError("Build a static executable for x86_64-unknown-linux-musl")
        if kind == 2:  # PT_DYNAMIC can appear in static PIEs.
            start, = struct.unpack_from("<Q", data, pos + 8)
            size, = struct.unpack_from("<Q", data, pos + 32)
            if start + size > len(data) or size % 16:
                raise ValueError("Malformed ELF dynamic segment")
            for tag, _ in struct.iter_unpack("<QQ", data[start:start + size]):
                if tag == 1:  # DT_NEEDED
                    raise ValueError("Executable requires shared libraries")
    return data


def icon(size):
    svg = source(ROOT / "ui/icon.svg").decode("utf-8")
    svg = svg.replace("<svg ", f'<svg width="{size}" height="{size}" ', 1)
    png = resvg_py.svg_to_bytes(svg_string=svg, skip_system_fonts=True)
    if struct.unpack_from(">II", png, 16) != (size, size):
        raise ValueError("Unexpected icon dimensions")
    return png


def archive(files):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        directories = set()
        for name, data in files.items():
            for parent in reversed(Path(name).parents):
                if parent != Path(".") and parent not in directories:
                    directory = tarfile.TarInfo(str(parent))
                    directory.type = tarfile.DIRTYPE
                    directory.mode = 0o755
                    tar.addfile(directory)
                    directories.add(parent)
            entry = tarfile.TarInfo(name)
            entry.mode = 0o755 if name.startswith(("scripts/", "bin/")) else 0o644
            entry.size = len(data)
            tar.addfile(entry, io.BytesIO(data))
    return stream.getvalue()


def version(build_number):
    manifest = source(ROOT / "Cargo.toml").decode("utf-8")
    match = re.search(r'^version\s*=\s*"(\d+\.\d+\.\d+)"$', manifest, re.MULTILINE)
    if not match or not 1 <= build_number <= 65535:
        raise ValueError("Invalid version or build number")
    return f"{match[1]}-{build_number:04d}"


def package(executable, notices, build_number):
    icons = {size: icon(size) for size in ICONS}
    licenses = source(notices)
    if not licenses.decode("utf-8").strip():
        raise ValueError("License notices cannot be empty")
    payload = {
        "bin/opennvr": binary(executable),
        "nginx/opennvr": source(HERE / "nginx"),
        "ui/config": source(HERE / "ui/config"),
        "NOTICE.txt": licenses,
    }
    json.loads(payload["ui/config"])
    for size, data in icons.items():
        payload[f"ui/images/icon_{size}.png"] = data
    tgz = io.BytesIO()
    with gzip.GzipFile(fileobj=tgz, mode="wb", mtime=0) as compressed:
        compressed.write(archive(payload))
    data = tgz.getvalue()
    # DSM's INFO checksum is a legacy integrity field, not a signature.
    md5 = hashlib.md5(data, usedforsecurity=False).hexdigest()
    info = source(HERE / "INFO").decode("utf-8")
    info = info.replace("@CHECKSUM@", md5).replace("@VERSION@", version(build_number))
    files = {
        "INFO": info.encode("utf-8"),
        "package.tgz": data,
        "PACKAGE_ICON.PNG": icons[64],
        "PACKAGE_ICON_256.PNG": icons[256],
    }
    for name in ("conf/privilege", "conf/resource", "WIZARD_UIFILES/install_uifile"):
        files[name] = source(HERE / name)
        json.loads(files[name])
    # The supervisor must still load before the volume containing package.tgz.
    check = source(HERE / "scripts/volume.sh")
    for name in ("preinst", "postinst", "preupgrade", "start-stop-status"):
        script = source(HERE / "scripts" / name)
        files[f"scripts/{name}"] = script.replace(b"# @VOLUME_CHECK@", check)
    for name in ("preuninst", "postuninst", "postupgrade"):
        files[f"scripts/{name}"] = b"#!/bin/sh\nexit 0\n"
    return archive(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--notices", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--build-number", type=int, default=1)
    args = parser.parse_args()
    if args.output.suffix != ".spk" or args.output.is_symlink():
        parser.error("--output must be a regular .spk file")
    data = package(args.binary, args.notices, args.build_number)
    args.output.parent.mkdir(exist_ok=True, parents=True)
    args.output.write_bytes(data)
    print(f"{hashlib.sha256(data).hexdigest()}  {args.output.name}")


if __name__ == "__main__":
    main()
