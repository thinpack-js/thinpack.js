#!/usr/bin/env bash
set -euo pipefail
ulimit -c 0

direct=0
if [[ "${1:-}" == --direct-scriptc ]]; then
    direct=1
    shift
fi
if (( $# != 3 )); then
    printf 'Usage: %s [--direct-scriptc] QUICKJS_NG_0_15_1_SOURCE SCRIPTC THINPACK\n' "$0" >&2
    exit 2
fi

qjs=$(realpath "$1")
scriptc=$(realpath "$2")
thinpack=$(realpath "$3")
experiment=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"

version=$(awk '/^#define QJS_VERSION_(MAJOR|MINOR|PATCH) / { print $3 }' "$qjs/quickjs.h" | paste -sd.)
if [[ "$version" != 0.15.1 ]]; then
    printf 'Expected QuickJS-NG 0.15.1, got %s\n' "$version" >&2
    exit 2
fi

cc=${CC:-clang}
for name in quickjs dtoa libregexp libunicode; do
    "$cc" -O2 -ffunction-sections -fdata-sections -D_GNU_SOURCE -I "$qjs" -c "$qjs/$name.c" -o "$name.o"
done
"$cc" -O2 -ffunction-sections -fdata-sections -D_GNU_SOURCE -I "$qjs" -c "$experiment/bridge.c" -o bridge.o
ar crs libbridge.a bridge.o quickjs.o dtoa.o libregexp.o libunicode.o

cp "$experiment/"{ffi.json,fixture.ts,baseline.cjs} .
printf 'console.log(42);\n' > pure.ts
printf '{"ffi_format":3,"functions":[],"libraries":["./libbridge.a"]}\n' > unused.json

pack_native() {
    local entry=$1 output=$2 manifest=${3:-}
    if (( direct )); then
        local args=(build "$entry" --node-islands off --strip -o "$output")
        if [[ -n "$manifest" ]]; then args+=(--ffi "$manifest"); fi
        "$scriptc" "${args[@]}"
    else
        local args=(pack --native "$entry" -o "$output")
        if [[ -n "$manifest" ]]; then args+=(--native-ffi "$manifest"); fi
        THINPACK_SCRIPTC="$scriptc" "$thinpack" "${args[@]}"
    fi
}

mkdir isolated
pack_native pure.ts isolated/pure
pack_native pure.ts pure-unused unused.json
cmp isolated/pure pure-unused
pack_native fixture.ts isolated/hybrid ffi.json
"$thinpack" pack baseline.cjs -o isolated/quickjs

sandbox=(bwrap --unshare-pid --unshare-net --die-with-parent --dev /dev --proc /proc
    --ro-bind /usr/lib /usr/lib --ro-bind-try /lib /lib --ro-bind-try /lib64 /lib64
    --ro-bind "$work/isolated" /app --tmpfs /tmp --clearenv --setenv HOME /tmp
    --setenv PATH /nonexistent --setenv TRACE_QUICKJS_INIT 1 --chdir /app)

verify() {
    local count=$1
    shift
    node baseline.cjs "$@" > expected
    "${sandbox[@]}" /app/hybrid "$@" > actual 2> trace
    cmp expected actual
    test "$(grep -c '^quickjs:init$' trace || true)" = "$count"
    "${sandbox[@]}" /app/quickjs "$@" | cmp - expected
}

verify 0
"${sandbox[@]}" /app/pure | cmp - expected
verify 1 'return x + 1'
status=0
"${sandbox[@]}" /app/hybrid 'return ({ok: 1})' > invalid.out 2> invalid.err || status=$?
test "$status" = 1
grep -q '^native hybrid: expected numeric result$' invalid.err
wc -c isolated/{pure,hybrid,quickjs}
printf 'PASS: parity, lazy QuickJS initialization, numeric boundary, unused archive elimination\n'
