#!/usr/bin/env bash
set -euo pipefail

semver=$(realpath "${1:?path to semver 7.7.2 package}")
scriptc=$(realpath "${2:?path to scriptc}")
thinpack=$(realpath "${3:?path to Thinpack with link kit}")
test "$(node -p 'require(process.argv[1]).version' "$semver/package.json")" = 7.7.2

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
mkdir isolated

sed '/^module.exports/,$d' "$semver/internal/identifiers.js" > compare.cjs
cp compare.cjs bench.cjs
cat > cases.cjs <<'JS'
const ids = [
  0, 1, 2, 9007199254740991, '0', '00', '01', '10', '9007199254740992',
  '9007199254740993', '9'.repeat(310), '8'.repeat(310), 'alpha', 'rc',
  '1e3', '', '1\n', '猫', '😻', '\uE000'
]
for (const left of ids) {
  for (const right of ids) console.log(compareIdentifiers(left, right))
}
JS
cat cases.cjs >> compare.cjs
printf 'const { compareIdentifiers } = require(process.argv[2])\n' > original.cjs
cat cases.cjs >> original.cjs

cat >> bench.cjs <<'JS'
const corpus = ['0','1','02','10','99','alpha','beta','rc','next','10898766','147483649','a0000','0a','v8','12340001898','9999999999']
let checksum = 0
for (let i = 0; i < 2000000; i++) {
  checksum += compareIdentifiers(corpus[i & 15], corpus[((i >>> 4) + i + 3) & 15])
}
console.log(checksum)
JS

for name in compare bench; do
    THINPACK_SCRIPTC="$scriptc" "$thinpack" pack --native "$name.cjs" -o "isolated/$name-native"
    "$thinpack" pack "$name.cjs" -o "isolated/$name-quickjs"
done

sandbox=(bwrap --unshare-pid --unshare-net --die-with-parent --dev /dev --proc /proc
    --ro-bind /usr/lib /usr/lib --ro-bind-try /lib /lib --ro-bind-try /lib64 /lib64
    --ro-bind "$work/isolated" /app --tmpfs /tmp --clearenv --setenv HOME /tmp
    --setenv PATH /nonexistent --chdir /app)

node original.cjs "$semver/internal/identifiers.js" > expected
test "$(wc -l < expected)" = 400
"${sandbox[@]}" /app/compare-native | cmp - expected
"${sandbox[@]}" /app/compare-quickjs | cmp - expected
node bench.cjs > expected
"${sandbox[@]}" /app/bench-native | cmp - expected
"${sandbox[@]}" /app/bench-quickjs | cmp - expected

if [[ "${BENCHMARK:-0}" = 1 ]]; then
    python3 - <<'PY'
import statistics
import subprocess
import time
from pathlib import Path

commands = (
    ("Node", ["node", "bench.cjs"]),
    ("native", ["isolated/bench-native"]),
    ("QuickJS", ["isolated/bench-quickjs"]),
)
expected = Path("expected").read_bytes()
samples = {name: [] for name, _ in commands}
for i in range(34):
    offset = i % len(commands)
    for name, cmd in commands[offset:] + commands[:offset]:
        start = time.perf_counter()
        result = subprocess.run(cmd, env=None if name == "Node" else {"PATH": "/nonexistent"},
                                capture_output=True, check=True, timeout=10)
        elapsed = (time.perf_counter() - start) * 1000
        if (result.stdout, result.stderr) != (expected, b""):
            raise RuntimeError(f"{name} benchmark output differs from Node")
        if i >= 3:
            samples[name].append(elapsed)
for name, sample in samples.items():
    print(f"{name}: median {statistics.median(sample):.3f} ms, "
          f"min {min(sample):.3f}, max {max(sample):.3f}, n={len(sample)}")
PY
fi
wc -c isolated/bench-{native,quickjs}
printf 'PASS: 400 pairs and the benchmark checksum match original semver under Node\n'
