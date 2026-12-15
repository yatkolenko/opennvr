#!/bin/sh
# Build the two LGPL libraries in an external directory. No programs or
# external runtime dependencies are enabled.
set -eu
case "${1:-}" in
    linux|native) target=$1 ;;
    *) echo "usage: $0 linux|native ABSOLUTE_BUILD_DIRECTORY" >&2; exit 2 ;;
esac
case "${2:-}" in
    *[[:space:]]*) echo "Choose a directory without spaces for GNU Make" >&2; exit 2 ;;
    /*) work=$2 ;;
    *) echo "Choose an absolute build directory" >&2; exit 2 ;;
esac
tools=$(cd "$(dirname "$0")" && pwd -P)
export PATH="$tools:$PATH"
mkdir -p "$work/$target"
cd -P "$work"
version=8.1.4
archive=ffmpeg-$version.tar.xz
digest=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
verify() {
    printf '%s  %s\n' "$digest" "$1" | shasum -a 256 -c -
}
# An interrupted download or extraction must not poison the next build.
if [ ! -f "$archive" ]; then
    curl -fsSL "https://ffmpeg.org/releases/$archive" -o "$archive.part"
    verify "$archive.part"
    mv "$archive.part" "$archive"
else
    verify "$archive"
fi
if [ ! -d "ffmpeg-$version" ]; then
    unpack=$(mktemp -d ./unpack.XXXXXXXX)
    tar xf "$archive" -C "$unpack"
    mv "$unpack/ffmpeg-$version" .
    rmdir "$unpack"
fi
case "$target" in
    linux) set -- --enable-cross-compile --target-os=linux --arch=x86_64 \
        --cc=linux-musl-cc --ar=linux-musl-ar --ranlib=linux-musl-ranlib ;;
    native)
        # Apple ranlib otherwise timestamps the symbol table at every install.
        export ZERO_AR_DATE=1
        set -- --cc=clang ;;
esac
cd -P "$target"
decoders_ready() {
    [ -f config_components.h ] &&
        grep -q '^#define CONFIG_H264_DECODER 1$' config_components.h &&
        grep -q '^#define CONFIG_HEVC_DECODER 1$' config_components.h &&
        [ "$(grep -c '^#define CONFIG_.*_DECODER 1$' config_components.h)" = 2 ]
}
if [ ! -f ffbuild/config.mak ] || [ ! -f config.h ] || ! decoders_ready; then
    "../ffmpeg-$version/configure" --prefix=/usr --disable-autodetect \
        --quiet --disable-programs --disable-doc --disable-debug --enable-pic \
        --disable-avdevice --disable-avfilter --disable-swscale --disable-swresample \
        --disable-avformat --disable-network --disable-everything \
        --enable-decoder=h264,hevc --enable-pthreads --enable-static --disable-shared "$@"
fi
grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"' config.h
decoders_ready
# The host strip tool may only understand Mach-O. Cargo strips the final ELF.
make -j3 STRIP=true libavcodec/libavcodec.a libavutil/libavutil.a
make -j3 STRIP=true DESTDIR="$PWD/stage" install-headers install-libs
mkdir -p include lib
cp -R stage/usr/include/libavcodec stage/usr/include/libavutil include/
cp stage/usr/lib/libavcodec.a stage/usr/lib/libavutil.a lib/
cp "../ffmpeg-$version/COPYING.LGPLv2.1" lib/FFmpeg-LGPL-2.1.txt
