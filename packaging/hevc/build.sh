#!/bin/sh
# Build the two LGPL libraries in an external directory. No programs or
# external runtime dependencies are enabled.
set -eu
case "${1:-}" in
    linux|native) target=$1 ;;
    *) echo "usage: $0 linux|native ABSOLUTE_BUILD_DIRECTORY" >&2; exit 2 ;;
esac
case "${2:-}" in /*) work=$2 ;; *) exit 2 ;; esac
tools=$(cd "$(dirname "$0")" && pwd -P)
export PATH="$tools:$PATH"
mkdir -p "$work/$target"
cd "$work"
version=8.1.4
archive=ffmpeg-$version.tar.xz
if [ ! -f "$archive" ]; then
    curl -fsSL "https://ffmpeg.org/releases/$archive" -o "$archive"
fi
printf '%s  %s\n' 8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac "$archive" | shasum -a 256 -c -
[ -d "ffmpeg-$version" ] || tar xf "$archive"
case "$target" in
    linux) set -- --enable-cross-compile --target-os=linux --arch=x86_64 \
        --cc=linux-musl-cc --ar=linux-musl-ar --ranlib=linux-musl-ranlib ;;
    native) set -- --cc=clang ;;
esac
cd "$target"
if [ ! -f ffbuild/config.mak ]; then
    "../ffmpeg-$version/configure" --prefix=/usr --disable-autodetect \
        --quiet --disable-programs --disable-doc --disable-debug --enable-pic \
        --disable-avdevice --disable-avfilter --disable-swscale --disable-swresample \
        --disable-avformat --disable-network --disable-everything \
        --enable-decoder=hevc --enable-pthreads --enable-static --disable-shared "$@"
fi
grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"' config.h
grep -q '^#define CONFIG_HEVC_DECODER 1$' config_components.h
# The host strip tool may only understand Mach-O. Cargo strips the final ELF.
make -j3 STRIP=true libavcodec/libavcodec.a libavutil/libavutil.a
make -j3 STRIP=true DESTDIR="$PWD/stage" install-headers install-libs
mkdir -p include lib
cp -R stage/usr/include/libavcodec stage/usr/include/libavutil include/
cp stage/usr/lib/libavcodec.a stage/usr/lib/libavutil.a lib/
cp "../ffmpeg-$version/COPYING.LGPLv2.1" lib/FFmpeg-LGPL-2.1.txt
