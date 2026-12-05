#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
cargo_home=${CARGO_HOME:-$HOME/.cargo}
target_dir=${CARGO_TARGET_DIR:-$PWD/target}
out=${1:-dist}
mkdir -p "$cargo_home" "$target_dir" "$out"

image=thinpack-dist-bookworm
docker build --platform linux/amd64 -t "$image" scripts/link-kit
docker run --rm --platform linux/amd64 --user "$(id -u):$(id -g)" \
    -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=4 \
    -e RUSTUP_TOOLCHAIN=1.99.1 -e HOME=/tmp \
    -v "$PWD:/work:ro" -v "$(realpath "$cargo_home"):/cargo" \
    -v "$(realpath "$target_dir"):/target" -v "$(realpath "$out"):/out" \
    "$image" cargo xtask dist --target x86_64-unknown-linux-gnu --out /out
