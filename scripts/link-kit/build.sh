#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "Usage: scripts/link-kit/build.sh <release-staging-directory>" >&2
    exit 2
fi

cd "$(dirname "$0")/../.."
target=x86_64-unknown-linux-gnu
toolchain=1.99.1
if [[ $(getconf GNU_LIBC_VERSION) != "glibc 2.36" ||
      $(rustc +"$toolchain" -vV) != *"host: $target"* ||
      $(rustc +"$toolchain" -vV) != *"LLVM version: 23.1.1"* ]]; then
    echo "Build the Linux x64 GNU QuickJS distribution with scripts/link-kit/dist.sh" >&2
    exit 1
fi

output=$(realpath "$1")
export THINPACK_KIT_SYSROOT
THINPACK_KIT_SYSROOT=$(rustc +"$toolchain" --print sysroot)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/link-kit"
export CFLAGS="-Os -fno-asynchronous-unwind-tables -fno-unwind-tables"
export CFLAGS_x86_64_unknown_linux_gnu="$CFLAGS"

# A fresh linker argument regenerates the kit while reusing Cargo's dependency builds.
stage=$(mktemp -d "$output/.build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
export THINPACK_KIT_STAGE="$stage"
export RUSTFLAGS="-C linker-plugin-lto -C embed-bitcode=yes -C force-unwind-tables=no"
CARGO_PROFILE_RELEASE_LTO=off cargo +"$toolchain" rustc --locked -j4 --release \
    --target "$target" -p thinpack-rt --no-default-features --features link-kit -- \
    -C linker-flavor=ld.lld -C linker="$PWD/scripts/link-kit/link.py" \
    -C link-arg="--thinpack-kit-stage=$stage"

(cd "$stage/kit" && sha256sum --check SHA256SUMS)
mv "$stage/kit" "$output/link-kit"
