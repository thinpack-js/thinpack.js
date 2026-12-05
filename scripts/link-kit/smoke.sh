#!/usr/bin/env bash
set -euo pipefail

dist=$(realpath "$1")
kit="$dist/link-kit"
scratch=$(realpath -m "$2")
mkdir -p "$scratch/home" "$scratch/bin"
ln -s "$dist/thinpack" "$scratch/bin/thinpack"
cd "$scratch"

detached() {
    env -i PATH="$scratch/bin" HOME="$scratch/home" THINPACK_CACHE="$scratch/cache" "$@"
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

help=$(detached thinpack --help)
case "$help" in *--rebuild*|*--source*) exit 1 ;; esac
detached thinpack pack hello.cjs -o hello
test "$(detached "$scratch/hello")" = hello
test -d cache/link-kits
detached thinpack pack select.cjs --asset test=asset.txt --with cluster -o select
test "$(detached "$scratch/select")" = 'from bundle 42'
detached thinpack pack select.cjs --link-kit "$kit" --asset test=asset.txt --with cluster -o repeat
cmp select repeat
detached thinpack templates | grep -F '/link-kits/'
detached thinpack warm-cache "$scratch/select"
test "$(detached thinpack run hello.cjs)" = hello
detached thinpack pack hello.cjs --template "$dist/thinpack-rt" -o prebuilt
test "$(detached "$scratch/prebuilt")" = hello
test "$(wc -c < hello)" -lt "$(wc -c < prebuilt)"

reject() {
    local expected=$1
    shift
    if detached thinpack pack hello.cjs "$@" -o rejected > rejection.log 2>&1; then
        echo "expected pack to reject: $*" >&2
        exit 1
    fi
    grep -F -- "$expected" rejection.log
    test ! -e rejected
}

reject 'unknown option `--rebuild`' --rebuild
reject 'unknown option `--source`' --source checkout
reject 'cannot open link kit' --link-kit missing
grep -F -- '--template' rejection.log
reject 'link kit uses quickjs' --link-kit "$kit" --backend jsc
reject 'unknown backend `v8`' --link-kit "$kit" --backend v8
reject '--link-kit cannot be combined' --link-kit "$kit" --template "$dist/thinpack-rt"
mkdir -p incompatible
sed 's/"format": 2/"format": 99/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit format 99' --link-kit incompatible
sed 's/^  "version": "[^"]*"/  "version": "0.0.0"/' "$kit/kit.json" > incompatible/kit.json
reject 'link kit is Thinpack 0.0.0' --link-kit incompatible
sed 's/^  "template_api": "[^"]*"/  "template_api": "0"/' "$kit/kit.json" > incompatible/kit.json
reject 'template API 0' --link-kit incompatible
sed 's/glibc-2.36/unsupported-ABI/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit ABI' --link-kit incompatible
sed 's/x86_64-unknown-linux-gnu/aarch64-unknown-linux-gnu/' "$kit/kit.json" > incompatible/kit.json
reject 'unsupported link kit target' --link-kit incompatible
sed '/^    "console",/d' "$kit/kit.json" > incompatible/kit.json
reject 'link kit is missing capabilities: console' --link-kit incompatible
