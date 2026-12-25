#!/usr/bin/env bash
set -euo pipefail

version=${THINPACK_VERSION:?}
entry=${THINPACK_ENTRY:?}
name=${THINPACK_NAME:?}
[[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || {
  echo "::error::version must be a Thinpack release tag, such as v0.3.1"
  exit 1
}
[[ $name =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || {
  echo "::error::name must be a filename without spaces or path separators"
  exit 1
}
case "${RUNNER_OS:?}/${RUNNER_ARCH:?}" in
  Linux/X64) host_target=x86_64-unknown-linux-gnu ;;
  Linux/ARM64) host_target=aarch64-unknown-linux-gnu ;;
  macOS/X64) host_target=x86_64-apple-darwin ;;
  macOS/ARM64) host_target=aarch64-apple-darwin ;;
  Windows/X64) host_target=x86_64-pc-windows-msvc ;;
  *) echo "::error::No Thinpack release for $RUNNER_OS/$RUNNER_ARCH"; exit 1 ;;
esac

host_ext=
[[ $RUNNER_OS != Windows ]] || host_ext=.exe

input_target=${THINPACK_TARGET:-}
input_target=${input_target#"${input_target%%[![:space:]]*}"}
input_target=${input_target%"${input_target##*[![:space:]]}"}

pack_target=
if [[ -n $input_target ]]; then
  normalized_target=$(printf '%s' "$input_target" | tr '[:upper:]' '[:lower:]')
  case "$normalized_target" in
    x86_64-unknown-linux-gnu | linux-x64)
      pack_target=x86_64-unknown-linux-gnu
      binary_ext=
      ;;
    aarch64-unknown-linux-gnu | linux-arm64)
      pack_target=aarch64-unknown-linux-gnu
      binary_ext=
      ;;
    x86_64-unknown-linux-musl | linux-x64-musl)
      pack_target=x86_64-unknown-linux-musl
      binary_ext=
      ;;
    aarch64-unknown-linux-musl | linux-arm64-musl)
      pack_target=aarch64-unknown-linux-musl
      binary_ext=
      ;;
    x86_64-apple-darwin | darwin-x64 | macos-x64)
      pack_target=x86_64-apple-darwin
      binary_ext=
      ;;
    aarch64-apple-darwin | darwin-arm64 | macos-arm64)
      pack_target=aarch64-apple-darwin
      binary_ext=
      ;;
    x86_64-pc-windows-gnullvm | x86_64-pc-windows-msvc | windows-x64)
      pack_target=x86_64-pc-windows-gnullvm
      binary_ext=.exe
      ;;
    *windows*)
      pack_target=$input_target
      binary_ext=.exe
      ;;
    *)
      pack_target=$input_target
      binary_ext=
      ;;
  esac
  output_target=$pack_target
else
  binary_ext=$host_ext
  output_target=$host_target
fi

archive="thinpack-${version#v}-$host_target"
runner_temp=${RUNNER_TEMP:?}
if [[ $RUNNER_OS == Windows ]]; then
  runner_temp=$(cygpath -u "$runner_temp")
fi
temp=$(mktemp -d "$runner_temp/thinpack.XXXXXXXX")
url="https://github.com/thinpack-js/thinpack.js/releases/download/$version"
curl --fail --silent --show-error --location --retry 3 \
  --proto '=https' --proto-redir '=https' \
  "$url/SHA256SUMS" -o "$temp/SHA256SUMS"
curl --fail --silent --show-error --location --retry 3 \
  --proto '=https' --proto-redir '=https' \
  "$url/$archive.tar.gz" -o "$temp/$archive.tar.gz"
digest=$(awk -v name="$archive.tar.gz" '$2 == name {print $1}' "$temp/SHA256SUMS")
if command -v sha256sum >/dev/null; then
  actual=$(sha256sum "$temp/$archive.tar.gz")
else
  actual=$(shasum -a 256 "$temp/$archive.tar.gz")
fi
[[ $digest == "${actual%% *}" ]] || { echo "::error::Thinpack archive checksum mismatch"; exit 1; }
# Keep the extracted runtime files beside the CLI so it selects the shipped kit when present.
tar -xzf "$temp/$archive.tar.gz" -C "$temp"

binary="$temp/$name$binary_ext"
cmd=("$temp/$archive/thinpack$host_ext" pack "$entry" -o "$binary")
if [[ -n $pack_target ]]; then
  cmd+=(--target "$pack_target")
fi
while IFS= read -r arg; do
  [[ -z $arg ]] || cmd+=("$arg")
done <<< "${THINPACK_ARGS:-}"
THINPACK_CACHE="${THINPACK_CACHE:-$temp/cache}" "${cmd[@]}"
test -f "$binary"
if [[ $RUNNER_OS == Windows ]]; then
  binary=$(cygpath -am "$binary")
fi
printf 'binary=%s\ntarget=%s\n' "$binary" "$output_target" >> "${GITHUB_OUTPUT:?}"
