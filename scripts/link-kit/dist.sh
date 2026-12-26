#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
toolchain=$(sed -nE 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' rust-toolchain.toml)
: "${toolchain:?rust-toolchain.toml must set a channel}"
cargo_home=${CARGO_HOME:-$HOME/.cargo}
target_dir=${CARGO_TARGET_DIR:-$PWD/target}
lld_cache=${THINPACK_LLD_CACHE:-$HOME/.cache/thinpack-lld}
out=${1:-dist}
target=${2:-x86_64-unknown-linux-gnu}
backend=${3:-quickjs}
verify_args=()
if [[ $# -gt 4 ]]; then
    echo "Usage: scripts/link-kit/dist.sh [out] [target] [backend] [--skip-verify]" >&2
    exit 2
elif [[ ${4:-} == --skip-verify ]]; then
    verify_args+=(--skip-verify)
elif [[ -n ${4:-} ]]; then
    echo "Unknown option: $4" >&2
    exit 2
fi
if [[ $backend != quickjs ]]; then
    echo "Expected the quickjs backend for $target, got $backend" >&2
    exit 2
fi
case "$target" in
    x86_64-unknown-linux-gnu) platform=linux/amd64 ;;
    aarch64-unknown-linux-gnu) platform=linux/arm64 ;;
    *) echo "Expected a Linux GNU release target, got $target" >&2; exit 2 ;;
esac
mkdir -p "$cargo_home" "$target_dir" "$lld_cache" "$out"

image="thinpack-dist-bookworm-${platform#linux/}"
docker build --platform "$platform" --build-arg "RUST_TOOLCHAIN=$toolchain" -t "$image" scripts/link-kit
docker run --rm --platform "$platform" --user "$(id -u):$(id -g)" \
    -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=4 \
    -e THINPACK_LLD_CACHE=/lld-cache \
    -e "RUSTUP_TOOLCHAIN=$toolchain" -e HOME=/tmp \
    -v "$PWD:/work:ro" -v "$(realpath "$cargo_home"):/cargo" \
    -v "$(realpath "$target_dir"):/target" -v "$(realpath "$lld_cache"):/lld-cache" \
    -v "$(realpath "$out"):/out" \
    "$image" cargo xtask dist --target "$target" --backend "$backend" --out /out "${verify_args[@]}"
