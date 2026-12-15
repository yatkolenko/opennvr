#!/usr/bin/env python3
"""Collect the locked Rust, codec and target runtime notices for an offline SPK."""

import argparse
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
TARGET = "x86_64-unknown-linux-musl"
REVIEWED = {
    "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "BSL-1.0", "IJG", "LLVM-exception",
    "CDLA-Permissive-2.0", "ISC", "MIT", "Unicode-3.0", "Unlicense", "Zlib",
    "AND", "OR", "WITH",
}
# Workspace licenses omitted from these two crates.io distributions. Each
# bundled MIT text comes from the repository root at .cargo_vcs_info.json.
WORKSPACES = {
    "mp4ra-rust-0.6.0": "3fc2d3a508b7867f3aa981ca902b24260fb0223f",
    "retina-0.4.22": "2b6b7fe0a6f6a5bf69d5e9c8d4fd785ccd090873",
}


def run(*args):
    return subprocess.check_output(args, cwd=HERE.parent, text=True).strip()


def read(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Missing regular file {path.name}")
    return path.read_text(encoding="utf-8").strip()


def crate_notices(package, rust):
    folder = Path(package["manifest_path"]).parent
    name = package["name"]
    crate = f'{name}-{package["version"]}'
    license_id = package["license"] or ""
    if not license_id or set(re.findall(r"[\w.-]+", license_id)) - REVIEWED:
        raise ValueError(f"Review license expression for {crate}")
    notices = []
    for path in sorted(folder.rglob("*")):
        if path.is_file() and path.name.upper().startswith(
            ("COPYING", "LICEN", "NOTICE", "COPYRIGHT", "UNLICENSE")
        ):
            notices.append(read(path))

    if crate in WORKSPACES:
        if json.loads(read(folder / ".cargo_vcs_info.json"))["git"]["sha1"] != WORKSPACES[crate]:
            raise ValueError(f"Review upstream MIT text for {crate}")
        notices.append(read(HERE / "licenses" / f"{crate}-MIT"))
    if crate == "hex-slice-0.1.4":
        # The crate declares MIT and names its author but ships no text.
        author = package["authors"][0].split("<")[0].strip()
        notices.append(read(rust / "licenses/MIT.txt").replace("<year> <copyright holders>", author))
    if name in ("openh264", "openh264-sys2"):
        # The upstream Rust README identifies the wrapper's copyright holder.
        if license_id != "BSD-2-Clause" or not package["authors"][0].startswith("Ralf Biedert"):
            raise ValueError("Review updated OpenH264 bindings")
        text = read(rust / "licenses/BSD-2-Clause.txt")
        notices.append(text.replace("<year> <owner>", "Ralf Biedert"))
    if name == "openh264-sys2":
        upstream = folder / "upstream"
        if "Cisco Systems" not in read(upstream / "LICENSE"):
            raise ValueError("Missing OpenH264 codec license")
        holders = set()
        for path in (upstream / "codec").rglob("*"):
            if path.is_file() and not path.is_symlink():
                header = path.read_bytes()[:4096].decode("utf-8", "ignore")
                holders.update(re.findall(r"Copyright (?:\([cC]\)|©)[^\r\n]+", header))
        notices.append(read(upstream / "VERSION") + "\n" + "\n".join(sorted(holders)))
        msa = read(upstream / "codec/common/inc/msa_macros.h")
        notices.append(msa.split("*/", 1)[0] + "*/")
    if name == "jpeg-encoder":
        ijg = read(folder / "src/fdct.rs").split(" * This file contains", 1)[0]
        if "Independent JPEG Group" not in ijg:
            raise ValueError("Missing IJG notice")
        notices.append(ijg.rstrip() + "\n */")
        notices.append(read(folder / "src/avx2/fdct.rs").split("*/", 1)[0] + "*/")
    if not notices or any(not text for text in notices):
        raise ValueError(f"Review missing license text for {crate}")
    return notices


class CopyrightText(HTMLParser):
    def __init__(self):
        super().__init__()
        self.text = []

    def handle_data(self, data):
        self.text.append(data)


def generate(zig_lib, hevc_dir=None):
    rust = Path(run("rustc", "--print", "sysroot")) / "share/doc/rust"
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--filter-platform", TARGET,
                              *(["--features", "hevc"] if hevc_dir else [])))
    root = metadata["resolve"]["root"]
    lines = [
        f"OpenNVR third-party notices for {TARGET}",
        "Includes build and test dependencies from Cargo metadata.",
        "This software is based in part on the work of the Independent JPEG Group.",
        "OpenH264 was built from source. See https://www.openh264.org/faq.html",
        "",
    ]
    texts = {}

    def add(component, notices):
        refs = [texts.setdefault(text, len(texts) + 1) for text in notices]
        lines.append(component + "  " + " ".join(f"[{n}]" for n in refs))

    if hevc_dir:
        license_text = read(hevc_dir / "lib/FFmpeg-LGPL-2.1.txt")
        if "GNU LESSER GENERAL PUBLIC LICENSE" not in license_text:
            raise ValueError("Missing FFmpeg license")
        add("FFmpeg 8.1.4 libavcodec and libavutil (LGPL-2.1-or-later)", [
            "Copyright (c) the FFmpeg developers. H.264 and HEVC decoding only.\n"
            "Source: https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz\n"
            "Build and relink instructions in packaging/hevc/README.md",
            license_text,
        ])
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if package["id"] == root:
            continue
        if not (package["source"] or "").startswith("registry+"):
            raise ValueError("Review non-registry package before distribution")
        caption = f'{package["name"]} {package["version"]} ({package["license"]})'
        add(caption, crate_notices(package, rust))

    page = CopyrightText()
    page.feed(read(rust / "COPYRIGHT-library.html"))
    page.close()
    add(run("rustc", "--version"), ["".join(page.text), read(rust / "licenses/MIT.txt"),
                                    read(rust / "licenses/Apache-2.0.txt")])
    for file in ("libc/musl/COPYRIGHT", "libcxx/LICENSE.TXT",
                 "libcxxabi/LICENSE.TXT", "libunwind/LICENSE.TXT"):
        add(file, [read(zig_lib / file)])
    for text, number in texts.items():
        lines.append(f"\n[{number}]\n{text}")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--hevc-dir", type=Path, help="Path to the HEVC target libraries")
    parser.add_argument("--zig-lib", type=Path, help="Zig lib directory, defaults to zig env")
    args = parser.parse_args()
    zig_lib = args.zig_lib or Path(json.loads(run("zig", "env"))["lib_dir"])
    text = generate(zig_lib, args.hevc_dir)
    args.output.parent.mkdir(exist_ok=True, parents=True)
    args.output.write_text(text, encoding="utf-8")
    print("Review codec licensing and relinking requirements before binary distribution.", file=sys.stderr)


if __name__ == "__main__":
    main()
