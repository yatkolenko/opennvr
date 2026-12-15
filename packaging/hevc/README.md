# H.264 and H.265 decoding in OpenNVR

By default, OpenNVR accepts H.264 and uses OpenH264 for motion detection
and JPEG previews. The `hevc` Cargo feature adds H.265 input and uses
FFmpeg decoders for both formats. OpenNVR archives the original frames
without transcoding.

The decoder uses one CPU thread per video stream. It must decode
intermediate frames for prediction. The motion detector compares frames whose
presentation timestamps are at least 0.5 seconds apart, even in streams
with B-frames. Previews support planar YUV 4:2:0 at 8, 10 or 12 bits per sample.
The decoder accepts frames up to 4096 × 2304 pixels. The longer side of a
preview is at most 640 pixels. For continuous analysis, choose a
lower-resolution camera substream.

## Build outside the working tree

Run the commands from the repository root. You need GNU Make, NASM, Clang,
`curl`, `shasum`, `tar` with xz support and the tools listed in the
[package build instructions](../README.md). Builds for DSM x86_64 use
Zig 0.14.1 and the `x86_64-unknown-linux-musl` Rust target. NASM 2.16.03
works on x86_64. Use an absolute path without spaces for the build
directory. Restrict access to your account and start each release
in a fresh directory.

```sh
work=$(mktemp -d)
packaging/hevc/build.sh linux "$work"
export OPENNVR_HEVC_DIR="$work/linux"
packaging/cross.sh --features hevc
python3 packaging/notices.py --hevc-dir "$OPENNVR_HEVC_DIR" --output dist/NOTICE.txt
```

For an offline build, download the Cargo dependencies in advance and place
the [FFmpeg 8.1.4](https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz) source
archive in `$work` as `ffmpeg-8.1.4.tar.xz`. If the archive is missing,
the script downloads it. In either case, it verifies the SHA-256 checksum
`8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac`.
See [build.sh](build.sh) for the exact `configure` options.

The build includes static `libavcodec` and `libavutil` libraries with the
H.264 and HEVC decoders enabled. It disables FFmpeg programs, network
protocols and external encoders. The NAS runs the resulting executable
without the FFmpeg CLI or Docker.

If you previously built the libraries with only the HEVC decoder, rebuild
them for each target platform. The script updates the configuration.

## Test locally

The synthetic video test requires `ffprobe` and `ffmpeg` with the `libx264`
and `libx265` encoders and support for 8-bit and 10-bit video. You only
need these tools on the development machine. Set the native build
directory before running the tests.

```sh
packaging/hevc/build.sh native "$work"
export OPENNVR_HEVC_DIR="$work/native"
cargo build --locked --features hevc
cargo test --locked --features hevc -- --include-ignored
python3 tests/hevc.py
```

The unit test creates an MP4 file in a temporary directory and checks
frame presentation order, motion zones and single-keyframe extraction.
With a 2592 × 1944 H.264 stream containing just one keyframe, the test
verifies that the detector keeps producing JPEG previews from intermediate
frames. After testing, switch back to the Linux libraries before building
the package. Run `export OPENNVR_HEVC_DIR="$work/linux"`.

## Licensing and relinking

Builds with `hevc` use code from [FFmpeg](https://ffmpeg.org/legal.html)
under the GNU LGPL version 2.1 or later. The script checks the license
string in `config.h` and copies the original `COPYING.LGPLv2.1` file to
`$OPENNVR_HEVC_DIR/lib/FFmpeg-LGPL-2.1.txt`. Pass the library directory
to `packaging/notices.py` with `--hevc-dir` as shown above.

When distributing a static build, include a notice that it uses FFmpeg,
the license text and the materials needed for relinking under
[Section 6 of the LGPL 2.1](https://spdx.org/licenses/LGPL-2.1-only.html).
Supply the binary with the corresponding FFmpeg source archive, including
all changes, the application’s source or object code, its dependencies
and instructions to reproduce the build. Recipients must be able to modify
the program for their own use and reverse engineer it to debug those
modifications. Review codec patent issues separately before distribution.

To replace the library after the initial build, edit the sources in
`$work/ffmpeg-8.1.4` and rerun `packaging/hevc/build.sh linux "$work"`
and `packaging/cross.sh --features hevc` with the same `OPENNVR_HEVC_DIR`.
Alternatively, set it to the absolute path of another directory containing
compatible headers under `include/` and the archives `lib/libavcodec.a`
and `lib/libavutil.a`. Cargo tracks the directory, headers and both archives.
Verify the resulting executable, then regenerate the license notices and
rebuild the SPK as described above.
