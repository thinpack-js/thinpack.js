# Benchmarks

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

## Runtime binary size

These figures were recorded on Linux x86_64 (`933657d5`) from the stripped Debian 12
GNU QuickJS release link kit (`--gc-sections --icf=safe --strip-all`).
The gzip column reports compressed transfer size measured in-process with `flate2` at its
maximum compression level.

| Backend | Core (no built-in modules) | All modules (50 capabilities) |
| --- | ---: | ---: |
| QuickJS | 2,173,696 B (2.07 MiB), gzip 1,142,155 B (1.09 MiB) | 9,241,496 B (8.81 MiB), gzip 5,044,089 B (4.81 MiB) |

The table covers bare linked runtime templates (0 built-in modules vs all 50 capabilities,
including statically linked WAMR `libiwasm.a` and exported Node-API symbols). The minimum
default `thinpack pack` template includes the 7 ambient modules (`2,317,816 B` / `2.21 MiB`,
gzip `1,252,894 B` / `1.19 MiB`). The Node.js sources are embedded with Brotli compression
(`thinpack_js::js!`). Use `cargo xtask size <executable>...` to measure an existing release
runtime or packed app.

The `v0.8.13` Linux x86_64 GNU release archive (`thinpack-0.8.13-x86_64-unknown-linux-gnu.tar.gz`,
built at `933657d5`) was **78.40 MiB** (`82,205,323 B`) compressed and **245.52 MiB**
(`257,446,662 B`) extracted because `host/` bundled Rust's `rust-lld` + `libLLVM.so` (`209.97 MiB`
raw, `~67 MiB` gzip) alongside CLI (`7.92 MiB`) and `link-kit/` (`27.62 MiB`). Replacing `rust-lld`
with Thinpack's standalone static, LTO-disabled LLD 23.1.8 build (`scripts/link-kit/lld.py`) cuts
Linux x86_64 `host/` from **209.97 MiB** to **~9.6 MiB** raw (**~3.5 MiB** gzip) — shrinking the
full release archive from **78.40 MiB** to **~14.8 MiB** compressed (**~45 MiB** extracted) while
keeping identical ELF/Mach-O/PE cross-linking and `--gc-sections --icf=safe` performance. The
standalone cross-packing link kit (`thinpack-link-kit-0.8.13-x86_64-unknown-linux-gnu.tar.gz`) is
**8.12 MiB** (`8,515,426 B`).

The pinned app fixtures live in `tests/apps/`. The Size workflow (`cargo xtask apps`)
builds and checksums the same Debian 12 release archive as Release, unpacks it, and measures
each fixture in **both** modes:

- **Default (`thinpack pack`):** `balanced` compression with embedded pack-time `--precompile`
  QuickJS-NG bytecode (zero disk writes on startup; recorded under `[default_apps.*]` when
  writing a baseline).
- **Size-optimized (`thinpack pack --compression max`):** solid Brotli payload with pack-time
  `--precompile` disabled (recorded under `[apps.*]` in `tests/apps/baseline.toml`).

It compares raw and gzip bytes against `tests/apps/baseline.toml` and fails growth beyond 1%.
To run it locally:

```sh
scripts/link-kit/dist.sh dist
cargo xtask apps
```

Use `cargo xtask apps --dist <unpacked-release-directory>` to measure a separately
extracted archive. [Fixture and baseline instructions](../tests/apps/README.md)

## 0.8.16 app sizes

The committed `v0.8.16` Size workflow baseline (`5eb11590`) for Linux x86_64 with the GNU QuickJS
release kit (Debian 12) and the pinned fixtures in `tests/apps/` records both
**`thinpack pack --compression max`** (solid Brotli, pack-time `--precompile` off) and **default
`thinpack pack`** (`balanced` compression + embedded `--precompile` bytecode). Sizes are MiB; full
byte counts live in [`tests/apps/baseline.toml`](../tests/apps/baseline.toml). Bun and Node.js SEA
single-file sizes were not re-measured in `v0.8.16` — see the matched `v0.5.0` cross-runtime
snapshot below for side-by-side executable sizes from a single run.

| App | Thinpack `0.8.16` (`--compression max`, MiB) | max gzip (MiB) | Thinpack `0.8.16` (default `--precompile`, MiB) | default gzip (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Hello World | ~2.42 | — | ~2.42 | — |
| `js-yaml@5.5.0` | 2.96 | 1.80 | 3.11 | 1.96 |
| `terser@5.51.3` | 3.27 | 2.06 | 4.36 | 3.15 |
| `eslint@10.15.0` | 5.36 | 3.46 | 7.14 | 5.20 |
| `prettier@3.10.1` | 6.12 | 4.15 | 10.60 | 8.63 |
| `tsc` (`typescript@5.9.3`) | 5.42 | 3.61 | 9.66 | 7.85 |
| `pi-coding-agent@1.8.0` | 11.64 | 7.99 | 19.28 | 15.49 |

**Default `thinpack pack` (`balanced` + `--precompile`) vs `--compression max`:** Embedding
precompiled QuickJS-NG bytecode trades payload size for zero-disk-write cold startup. Small CLIs
are essentially identical (`hello`: **~2.42 MiB** default vs **~2.42 MiB** with `--compression max`;
`js-yaml`: **3.11 MiB** vs **2.96 MiB**), whereas large JS bundles grow substantially (`tsc`:
**9.66 MiB** / `10,131,961 B` with default `balanced` + `--precompile` vs **5.42 MiB** /
`5,678,641 B` with `--compression max`). `cargo xtask apps` checks both default (`[default_apps.*]`)
and `--compression max` (`[apps.*]`) tables against `tests/apps/baseline.toml` on every CI run.
(Full-capability `--full` runtime templates are ~9.4 MiB on `v0.8.16`; bare `v0.8.13` template
breakdowns remain recorded in the section above.)

With `--compression max`, compared against the `v0.5.0` Bun/Node SEA reference sizes below,
Thinpack `0.8.16` packs the pinned apps **14–59× smaller than Node.js `26.12.0` SEA** and
**10–43× smaller than Bun `1.4.4` `--compile`** (`tsc` is **28×** smaller than Node.js SEA and
**20×** smaller than Bun `--compile`; with default `balanced` + `--precompile`, `tsc` at
9.66 MiB is **15×** smaller than Node.js SEA and **11×** smaller than Bun `--compile`).

## v0.5.0 cross-runtime size reference

These are matched `v0.5.0` measurements on Linux x86_64 (Intel Core i5-13600KF, 20 logical
CPUs, glibc 2.44) using the pinned fixtures in `tests/apps/`. Thinpack `0.5.0` uses the Linux
x64 GNU QuickJS release link kit. Bun `1.4.4` uses `bun build --compile`. Node.js `26.12.0`
SEA bundles each entry with esbuild `0.25.10` (`--bundle --platform=node --format=cjs`) and
injects the blob with postject `1.0.0-alpha.6`. Sizes are MiB with `gzip -9` in parentheses;
lower is better.

| App | Thinpack `0.5.0` | Bun `1.4.4` `--compile` | Node.js `26.12.0` SEA |
| --- | ---: | ---: | ---: |
| Hello World | 2.20 (1.16) | 104.07 (49.24) | 143.50 (44.84) |
| `js-yaml@5.5.0` | 2.59 (1.43) | 104.29 (49.28) | 143.69 (44.88) |
| `terser@5.51.3` | 2.88 (1.67) | 105.38 (49.48) | 144.88 (45.08) |
| `eslint@10.15.0` | 4.42 (2.71) | 107.14 (49.78) | 147.19 (45.47) |
| `prettier@3.10.1` | 4.84 (3.20) | 110.04 (50.85) | 143.50 (44.84) |
| `tsc` (`typescript@5.9.3`) | 4.55 (2.92) | 109.56 (50.18) | 149.69 (45.85) |
| `pi-coding-agent@1.8.0` | 10.28 (6.95) | 115.90 (51.41) | 158.32 (47.57) |

In this matched `v0.5.0` run, Thinpack `0.5.0` artifacts were **15–65× smaller than Node.js
`26.12.0` SEA** and **11–47× smaller than Bun `1.4.4` `--compile`** (`tsc` was **33×** smaller
than Node.js SEA and **24×** smaller than Bun `--compile`).

Thinpack `v0.5.0` artifacts were produced by `cargo xtask apps --dist <unpacked-release>`
(which ran `thinpack pack --compression max`) from the
same fixtures; the packed hello executable is 2,306,865 bytes. The other two tools need
small entry adaptations to produce comparable single-file artifacts: `tsc` and `terser`
have extensionless `bin` files copied to `.js` for Bun and esbuild, `prettier` needs a
wrapper that imports `internal/legacy-cli.mjs` for Bun, and `eslint` uses `--external jiti`
(or `--external:jiti` for esbuild). `pi` compares the package's statically linked
`dist/cli.js`, which is also the entry Thinpack packs. Node SEA is a size reference for
most rows: only `terser` runs its full workload; `tsc` and `eslint` start and print
`--version`; `prettier`, `js-yaml` and `pi` fail while loading because the blob has no
`import.meta` and resolves dynamic imports against built-ins only. Bun starts
`--version` for every row; `js-yaml` fails opening its `package.json` URL as an embedded
asset, and `pi` prints `0.0.0`.

### Runtime performance (0.8.13, `933657d5`)

`tests/benchmarks/run.py --bun <path>` runs the same 15 workloads against Node.js, Bun and
Thinpack: fresh processes, 9 samples and 2 warmups per runtime in rotating order, compile
and on-disk bytecode caches disabled (`THINPACK_NO_BC_CACHE=1`,
`NODE_DISABLE_COMPILE_CACHE=1`), and validated results. `run.py` invokes **default**
`thinpack pack <entry> -o <out>` (`--compression balanced` + embedded `--precompile` bytecode,
on-disk `--bytecode-cache` off) — not `--compression max`. Node.js (`v26.12.0`) and TypeScript
(`5.9.3`) are the pinned versions in `tests/benchmarks/baselines.json`; Bun is `1.4.4`.
The table below shows median wall time and peak resident set size (`wait4` `ru_maxrss`)
recorded at commit `933657d5` on Linux x86_64 (Intel Core i5-13600KF, 20 logical CPUs,
glibc 2.44) with the Debian 12 GNU QuickJS release link kit.

| Workload | Node.js `26.12.0` wall ms | Bun `1.4.4` wall ms | Thinpack `0.8.13` wall ms | Node.js `26.12.0` RSS MiB | Bun `1.4.4` RSS MiB | Thinpack `0.8.13` RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| startup | 15.14 | 3.91 | 8.14 | 46.1 | 18.8 | 5.3 |
| cjs-load | 22.73 | 6.64 | 9.89 | 49.6 | 24.9 | 5.5 |
| esm-load | 26.03 | 7.01 | 9.89 | 50.2 | 27.3 | 5.4 |
| require-cache | 28.78 | 52.86 | 31.95 | 56.9 | 42.7 | 5.3 |
| fs | 22.86 | 8.35 | 25.94 | 48.4 | 24.8 | 7.4 |
| buffer | 24.42 | 10.47 | 26.91 | 66.8 | 44.2 | 6.6 |
| json | 24.22 | 8.13 | 55.40 | 49.4 | 28.2 | 5.5 |
| compression | 26.58 | 12.38 | 25.83 | 54.5 | 36.0 | 7.9 |
| crypto | 18.96 | 9.47 | 27.25 | 49.7 | 28.6 | 8.2 |
| async | 22.24 | 5.90 | 12.58 | 51.3 | 28.8 | 5.4 |
| worker | 29.12 | 17.49 | 36.70 | 56.8 | 42.0 | 8.1 |
| http | 32.94 | 27.64 | 40.78 | 53.9 | 42.8 | 8.5 |
| bun-hkdf | 26.11 | 10.45 | 31.17 | 52.3 | 31.8 | 8.6 |
| bun-response-stream | 42.95 | 15.74 | 51.06 | 79.6 | 50.8 | 12.0 |
| tsc | 451.98 | 438.99 | 4075.60 | 223.1 | 260.6 | 194.4 |

- **Startup across the three pack modes (do not conflate them):**
  - **Default `thinpack pack` (`balanced` + `--precompile`, zero disk writes — table above):**
    With on-disk caches disabled (`THINPACK_NO_BC_CACHE=1`), `startup` takes **8.14 ms** for
    Thinpack versus 15.14 ms for Node.js `26.12.0` (**1.9× faster**) and 3.91 ms for Bun `1.4.4`.
    Packed executables embed precompiled QuickJS-NG bytecode by default (`--precompile`) and write
    zero `.qbc` files to disk.
  - **Opt-in `--bytecode-cache` (separate build, warm on-disk `.qbc` cache):** Opting into the
    on-disk `.qbc` bytecode cache (`thinpack pack --bytecode-cache`) reduces warm packed `startup`
    to **3.45 ms** (`console.log('hello')`: **3.44 ms** — **4.4× faster** than Node.js and faster
    than Bun's cold 3.91 ms), at the cost of writing `.qbc` cache files to disk.
  - **Size-optimized `--compression max` (solid Brotli, `--precompile` off — Size CI table above):**
    Produces the smallest binaries (`tsc`: **5.42 MiB** vs 9.66 MiB default in `v0.8.16`; **4.99 MiB** vs 9.24 MiB in `v0.8.13`), but parses JS from
    source on cold start unless paired with `--bytecode-cache` (or explicit `--precompile`).
- **Peak resident memory dropped further.** Thinpack's median peak RSS is **7.43 MiB**
  versus **52.27 MiB** for Node.js `26.12.0` and **31.77 MiB** for Bun `1.4.4` across the
  15 workloads: **7.0× lower than Node.js** and **4.3× lower than Bun** (`startup` is
  **5.3 MiB**; `bun-response-stream` dropped to **12.0 MiB**).
- **In-process native and module-loading work stays faster than Node.js.** Across the 13
  workloads that report in-process `work_ms` (excluding process launch), Thinpack's
  geometric mean is **0.82× Node.js** (median **0.86×**) and **1.31× Bun** (median
  **1.22×**). Notable in-process wins: `cjs-load` (**0.64 ms** vs 2.66 ms Node / 1.94 ms
  Bun), `esm-load` (**0.48 ms** vs 7.38 ms / 1.51 ms), `compression` (**3.16 ms** vs
  7.71 ms Node), `crypto` (**1.16 ms** vs 1.35 ms Node), `http` (**9.33 ms** vs 12.36 ms
  Node / 10.64 ms Bun, backed by the streaming Rust `httparse` parser), and
  `bun-response-stream` (**20.65 ms** vs 21.34 ms Node).
- **Compute-heavy and regex-heavy JavaScript is substantially slower (no JIT, plus `-Os`
  precompiled link-kit trade-off).** Because QuickJS-NG is an interpreter with no JIT and a
  backtracking regex engine — and `v0.8.13` compiles the precompiled native-object Linux
  GNU link kit with size-oriented flags (`-Os`, `-inline-threshold=12`, `--gc-sections
  --icf=safe`) instead of pack-time fat LTO to achieve ~30 ms cold links and smaller
  binaries — sustained JS compute lags V8 and JSC significantly: `tsc` takes **4.08 s**
  versus 0.45 s for Node.js `26.12.0` (**9.0× slower**) and 0.44 s for Bun `1.4.4`
  (**9.3× slower**), and tight JSON/regex/parser loops lag similarly (`json`: 55.40 ms vs
  24.22 ms Node). Do not read the 13-workload in-process `work_ms` geomean (dominated by
  short native-op and module-loading workloads) as general JS compute throughput.
- **The equal-weight wall-time geomean:** Thinpack's 15-workload wall geomean is
  **1.10× Node.js** and **2.40× Bun**, while summing median wall times gives **4,469 ms**
  for Thinpack versus **815 ms** for Node.js (**5.5×**) and **635 ms** for Bun. Do not
  read the geomean as general JavaScript throughput.
- For a fair performance picture, pair size and memory with startup latency; expect
  browser/Node-style JIT workloads to favor Node.js and Bun.
- Reproduce the three-way run with:

```sh
python3 tests/benchmarks/run.py \
  --thinpack /path/to/release/thinpack \
  --bun /path/to/bun \
  --downloads /path/to/archives \
  --output /tmp/thinpack-perf
```

The generated `results.json` keeps every sample, runtime hash, and environment field;
`results.md` is the table above. The rendered comparison graphic with the current size
baseline and this runtime suite is
[`docs/assets/benchmark-v0.8.13.svg`](assets/benchmark-v0.8.13.svg).

## Pack latency and analyzer fast-path measurements

### Precompiled link-kit pack latency (`0.8.13`, `933657d5`)

Replacing pack-time LLVM bitcode LTO with precompiled native objects (`lld --gc-sections
--icf=safe`) cut cold pack latency for small CLIs from seconds to ~30 ms at ~70 MiB peak
RSS on Linux x86_64 (Intel Core i5-13600KF, fresh `THINPACK_CACHE` for cold packs, reused
template cache for warm repeats, default `balanced` compression with `--precompile`):

| Workload | Cold pack (median) | Cold pack peak RSS | Warm pack (median) | Packed artifact |
| --- | ---: | ---: | ---: | --- |
| `hello.js` (`console.log('hello')`) | 31.8 ms | 70.4 MiB | 3.5 ms | 2,318,290 B (2.21 MiB) |
| `startup.cjs` (`run.py` fixture) | 28.4 ms | 71.1 MiB | 4.6 ms | 2,318,408 B (2.21 MiB) |
| `cjs-load` (63 CJS modules) | 42.1 ms | 70.8 MiB | 17.7 ms | 2,328,096 B (2.22 MiB) |
| `tsc` (`typescript@5.9.3`, default `--precompile`) | 1,822.3 ms | 252.5 MiB | 1,938.5 ms | 9,689,108 B (9.24 MiB) |

For small CLIs, a first-time link takes ~30 ms and repeat packs hit the local template
cache in a few milliseconds. For large packages like `tsc`, default `balanced` packing is
dominated by pack-time QuickJS bytecode precompilation (`--precompile`) and compression;
`--compression max` skips `--precompile` and uses solid Brotli (`5,235,252 B` / `4.99 MiB`
in the CI size baseline above).

### Historical `v0.5` LTO cold pack and analyzer fast-path measurements

For comparison, the same workloads under `v0.5`'s pack-time LTO pipeline (Linux x86_64,
QuickJS, all built-in modules) took 8.5–9.6 s on a cold cache:

| Workload (`v0.5` LTO) | Analysis (`--list-capabilities`) | Cold pack | Warm pack | Artifact |
| --- | ---: | ---: | ---: | --- |
| Hello World (`console.log`) | 0.001 s | 8.517 s | 0.002 s | 267 B payload, 2,265,099 B total |
| js-yaml 5.5.0 CLI | 0.003–0.004 s | 9.635 s | 0.010–0.012 s | 64,802 B payload, 2,682,434 B total |

During `v0.5` development, the analyzer fast path was compared on two otherwise identical 4000-function
modules (396,404 and 396,400 source bytes) with only a leading comment different: the
plain comment used neutral text, while the second contained inert words (`Worker`, `eval`,
`MessageChannel`, `Function`, `import.meta`, `createRequire`, `.resolve`) that select the
full AST-node semantic path. Seven analysis-only runs gave a median of 0.004 s for the
plain file and 0.007 s for the marked file; full packs took 0.012 s and 0.013 s, artifact
sizes were 2,295,288 B and 2,295,350 B, and both packed programs printed the identical
`sum 31980006` output. The marker false positive costs a few milliseconds in this fixture
and does not change behavior or payload reachability; no analyzer change was made for it.
