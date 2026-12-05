#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "Usage: scripts/link-kit/build.sh <output-directory>" >&2
    exit 2
fi

cd "$(dirname "$0")/../.."
target=x86_64-unknown-linux-gnu
toolchain=1.99.1
if [[ $(getconf GNU_LIBC_VERSION) != "glibc 2.36" ||
      $(rustc +"$toolchain" -vV) != *"host: $target"* ||
      $(rustc +"$toolchain" -vV) != *"LLVM version: 23.1.1"* ]]; then
    echo "Use the Debian 12 link kit build image with Rust $toolchain / LLVM 23.1.1" >&2
    exit 1
fi

output=$(realpath -m "$1")
mkdir -p "$output"
export THINPACK_KIT_SYSROOT
THINPACK_KIT_SYSROOT=$(rustc +"$toolchain" --print sysroot)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/link-kit}"
export CFLAGS="-Os -fno-asynchronous-unwind-tables -fno-unwind-tables"
export CFLAGS_x86_64_unknown_linux_gnu="$CFLAGS"

cargo +"$toolchain" build --locked -j4 --release --target "$target" -p thinpack-cli
cp "$CARGO_TARGET_DIR/$target/release/thinpack" "$output/thinpack"

# Cargo invokes the linker only when this target needs relinking. The staging
# directory's unique name also makes identical repeated builds regenerate the kit.
stage=$(mktemp -d "$output/.build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
export THINPACK_KIT_STAGE="$stage"
export RUSTFLAGS="-C linker-plugin-lto -C embed-bitcode=yes -C force-unwind-tables=no"
CARGO_PROFILE_RELEASE_LTO=off cargo +"$toolchain" rustc --locked -j4 --release \
    --target "$target" -p thinpack-rt --no-default-features --features link-kit -- \
    -C linker-flavor=ld.lld -C linker="$PWD/scripts/link-kit/link.py" \
    -C link-arg="--thinpack-kit-stage=$stage"

archive="$output/thinpack-link-kit-x86_64-linux-gnu-quickjs.tar.gz"
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$stage" -cf - kit |
    gzip -n > "$stage/kit.tar.gz"
mv "$stage/kit.tar.gz" "$archive"
(cd "$output" && sha256sum "${archive##*/}" > "${archive##*/}.sha256")
echo "Built $archive"
