#!/usr/bin/env bash
set -euo pipefail

cli=$(realpath "$1")
kit=$(realpath "$2")
scratch=$(realpath "$3")
mkdir -p "$scratch/home"
cd "$scratch"
export THINPACK_CACHE="$scratch/cache"

detached() {
    env -i PATH=/nonexistent HOME="$scratch/home" THINPACK_CACHE="$THINPACK_CACHE" "$@"
}

echo "console.log('hello')" > hello.cjs
echo 'from bundle' > asset.txt
cat > select.cjs <<'JS'
const { spawnSync } = require('node:child_process');
const { getAsset } = require('node:sea');
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
const { number } = db.prepare('select 42 as number').get();
const child = spawnSync('/bin/echo', [getAsset('test', 'utf8').trim(), number], { encoding: 'utf8' });
if (child.status !== 0) throw child.error || new Error(child.stderr);
console.log(child.stdout.trim());
JS

detached "$cli" pack hello.cjs --link-kit "$kit" -o hello
test "$(detached "$scratch/hello")" = hello
detached "$cli" pack select.cjs --link-kit "$kit" --asset test=asset.txt --with cluster -o select
test "$(detached "$scratch/select")" = 'from bundle 42'
detached "$cli" pack select.cjs --link-kit "$kit" --asset test=asset.txt --with cluster -o repeat
cmp select repeat

reject() {
    local expected=$1
    shift
    if detached "$cli" pack hello.cjs "$@" -o rejected > rejection.log 2>&1; then
        echo "expected pack to reject: $*" >&2
        exit 1
    fi
    grep -F -- "$expected" rejection.log
    test ! -e rejected
}

reject '--link-kit requires QuickJS' --link-kit "$kit" --backend v8
reject '--link-kit cannot be combined' --link-kit "$kit" --rebuild
mkdir -p incompatible
sed 's/"format": 1/"format": 2/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit format 2' --link-kit incompatible
sed 's/^  "version": "[^"]*"/  "version": "0.0.0"/' "$kit/kit.json" > incompatible/kit.json
reject 'link kit is Thinpack 0.0.0' --link-kit incompatible
sed 's/^  "template_api": "[^"]*"/  "template_api": "0"/' "$kit/kit.json" > incompatible/kit.json
reject 'template API 0' --link-kit incompatible
sed 's/glibc-2.36/glibc-2.44/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit ABI' --link-kit incompatible
sed 's/x86_64-unknown-linux-gnu/aarch64-unknown-linux-gnu/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit target' --link-kit incompatible
sed '/^    "console",/d' "$kit/kit.json" > incompatible/kit.json
reject 'link kit is missing capabilities: console' --link-kit incompatible
