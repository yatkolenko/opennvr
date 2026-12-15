#!/usr/bin/env bash
# Build the static service for DSM with the x86-64 baseline ISA.
set -eu
cd "$(dirname "$0")/.."
export PATH="$PWD/packaging/toolchain:$PATH"
export CC_x86_64_unknown_linux_musl=musl-cc
export CXX_x86_64_unknown_linux_musl=musl-c++
export AR_x86_64_unknown_linux_musl=musl-ar
export CXXSTDLIB_x86_64_unknown_linux_musl=c++
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=musl-c++

# Cargo's unit separator keeps spaces in local checkout paths intact.
flags=("--remap-path-prefix=$HOME=/builder"
       "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
       "--remap-path-prefix=$PWD=/opennvr")
export CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f'; echo "${flags[*]}")"
exec cargo build --locked --release --target x86_64-unknown-linux-musl --bin opennvr "$@"
