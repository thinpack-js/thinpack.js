#!/usr/bin/env bash
set -euo pipefail

dist=$(realpath "$1")
kit="$(dirname "$(realpath "$dist/thinpack")")/link-kit"
scratch=$(realpath -m "$2")
mkdir -p "$scratch/home" "$scratch/bin"
ln -s "$dist/thinpack" "$scratch/bin/thinpack"
cd "$scratch"

detached() {
    env -i PATH="$scratch/bin" HOME="$scratch/home" TMPDIR="$scratch" THINPACK_CACHE="$scratch/cache" "$@"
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
case "$help" in *--rebuild*|*--source*|*--template*|*--link-kit*) exit 1 ;; esac
detached thinpack pack hello.cjs -o hello
test "$(detached "$scratch/hello")" = hello
test -d cache/link-kits
detached thinpack pack select.cjs --asset test=asset.txt --with cluster -o select
test "$(detached "$scratch/select")" = 'from bundle 42'
detached thinpack pack select.cjs --asset test=asset.txt --with cluster -o repeat
cmp select repeat
detached thinpack templates | grep -F '/link-kits/'
detached thinpack warm-cache "$scratch/select"
test "$(detached thinpack run hello.cjs)" = hello
test "$(wc -c < hello)" -lt "$(wc -c < select)"

reject() {
    local cli=$1 expected=$2
    shift 2
    if detached "$cli" pack hello.cjs "$@" -o rejected > rejection.log 2>&1; then
        echo "expected pack to reject: $*" >&2
        exit 1
    fi
    grep -F -- "$expected" rejection.log
    test ! -e rejected
}

reject thinpack "unexpected argument '--rebuild'" --rebuild
reject thinpack "unexpected argument '--source'" --source checkout
reject thinpack 'unknown backend `jsc`' --backend jsc
reject thinpack 'unknown backend `v8`' --backend v8
reject thinpack "unexpected argument '--template'" --template unused
reject thinpack "unexpected argument '--link-kit'" --link-kit unused
mkdir -p incompatible
invalid_cli="$scratch/incompatible/thinpack"
cp "$dist/thinpack" "$invalid_cli"
reject "$invalid_cli" 'cannot open link kit'
mkdir -p incompatible/link-kit
reject "$invalid_cli" 'kit.json'
sed 's/"format": 2/"format": 99/' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'unsupported link kit format 99'
sed 's/^  "version": "[^"]*"/  "version": "0.0.0"/' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'link kit is Thinpack 0.0.0'
sed 's/^  "template_api": "[^"]*"/  "template_api": "0"/' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'template API 0'
sed 's/glibc-2.36/unsupported-ABI/' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'unsupported link kit ABI'
sed 's/x86_64-unknown-linux-gnu/aarch64-unknown-linux-gnu/' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'unsupported link kit target'
sed '/^    "console",/d' "$kit/kit.json" > incompatible/link-kit/kit.json
reject "$invalid_cli" 'link kit is missing capabilities: console'
