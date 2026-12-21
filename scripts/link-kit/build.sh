#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 3 ]]; then
    echo "Usage: scripts/link-kit/build.sh <release-staging-directory> <target> <backend>" >&2
    exit 2
fi

cd "$(dirname "$0")/../.."
output=$(realpath "$1")
export THINPACK_KIT_TARGET=$2 THINPACK_KIT_BACKEND=$3
target=$2
backend=$3
toolchain=$(sed -nE 's/^[[:space:]]*channel[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' rust-toolchain.toml)
: "${toolchain:?rust-toolchain.toml must set a channel}"

if [[ $backend != quickjs ]]; then
    echo "Expected the quickjs backend for $target, got $backend" >&2
    exit 2
fi

case "$target" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu)
        if [[ $(getconf GNU_LIBC_VERSION) != "glibc 2.36" ||
              $(rustc +"$toolchain" -vV) != *"host: $target"* ||
              $(rustc +"$toolchain" -vV) != *"LLVM version: 23.1.1"* ]]; then
            echo "Build the GNU distribution with scripts/link-kit/dist.sh on the native architecture" >&2
            exit 1
        fi
        export RUSTFLAGS="-C linker-plugin-lto -C embed-bitcode=yes -C force-unwind-tables=no"
        export CARGO_PROFILE_RELEASE_LTO=off
        ;;
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl)
        : "${CC:?set CC to the matching musl C compiler}"
        export RUSTFLAGS="-C force-unwind-tables=no"
        ;;
    *)
        echo "No release kit builder is available for $target/$backend" >&2
        exit 1
        ;;
esac

: "${THINPACK_KIT_XTASK:?invoke the release through cargo xtask dist}"
export THINPACK_KIT_SYSROOT
THINPACK_KIT_SYSROOT=$(rustc +"$toolchain" --print sysroot)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/link-kit"
# -g0 overrides ring's -g3: debug info in the merged LTO module forces LLVM to
# emit CFI for every function. The C++ lexer does not use exceptions.
export CFLAGS="-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables"
export CXXFLAGS="$CFLAGS -fno-exceptions"
if [[ $target == x86_64-unknown-linux-gnu ]]; then
    # CFLAGS already supplies -Os. Suppress the Cargo config default for this build.
    export CFLAGS_x86_64_unknown_linux_gnu=""
elif [[ $target == aarch64-unknown-linux-gnu ]]; then
    # Inline C atomics so libffi does not require static libgcc in the kit.
    CFLAGS+=" -mno-outline-atomics"
    # libffi-sys does not tell Cargo to rebuild when CFLAGS changes.
    CARGO_TARGET_DIR+="/inline-atomics"
fi

stage=$(mktemp -d "$output/.build.XXXXXX")
trap 'rm -rf "$stage"' EXIT
export THINPACK_KIT_STAGE="$stage"
link_args=(-C linker-flavor=ld.lld -C linker="$PWD/scripts/link-kit/link.py"
    -C link-arg="--thinpack-kit-stage=$stage")
if [[ $target == *-linux-musl ]]; then
    link_args+=(-C link-arg=-lgcc)
fi
rustup run "$toolchain" cargo rustc --locked -j4 --release --target "$target" -p thinpack-rt \
    --no-default-features --features "link-kit,backend-$backend" -- "${link_args[@]}"

(cd "$stage/kit" && sha256sum --check SHA256SUMS)
mv "$stage/kit" "$output/link-kit"
mv "$stage/host" "$output/host"
