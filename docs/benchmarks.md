# Benchmarks

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

## Runtime binary size

These figures were recorded on Linux x86_64 with stripped small-profile templates.
The gzip column reports compressed transfer size. The current size tooling
measures gzip in-process with flate2 at its maximum compression level.

| Backend | Core (no built-in modules) | All modules |
| --- | ---: | ---: |
| QuickJS | 3,011,944 B (2.87 MiB), gzip 1,464,750 B (1.40 MiB) | 11,738,552 B (11.19 MiB), gzip 5,828,083 B (5.56 MiB) |

The table covers maintainer-built runtime binaries. The Node.js sources are embedded with
Brotli compression (`thinpack_js::js!`). Use `cargo xtask size <executable>...` to
measure an existing release runtime or packed app.

The pinned app fixtures live in `tests/apps/`. The Size workflow
builds and checksums the same Debian 12 release archive as Release, unpacks it and measures
the executables written by plain `thinpack pack`. It compares both raw and gzip bytes to
`tests/apps/baseline.toml` and fails growth beyond 1%. To run it locally:

```sh
scripts/link-kit/dist.sh dist
cargo xtask apps
```

Use `cargo xtask apps --dist <unpacked-release-directory>` to measure a separately
extracted archive. [Fixture and baseline instructions](../tests/apps/README.md)

## 0.8.7 app sizes

The current Size workflow baseline (`aefe4cea`) for Linux x86_64 with the GNU QuickJS release
kit (Debian 12) and the pinned fixtures in `tests/apps/`. Sizes are MiB; full byte counts live
in [`tests/apps/baseline.toml`](../tests/apps/baseline.toml). Bun and Node.js SEA single-file
sizes were not re-measured in `v0.8.7` — see the matched `v0.5.0` cross-runtime snapshot below
for side-by-side executable sizes from a single run.

| App | Thinpack `0.8.7` (MiB) | gzip (MiB) |
| --- | ---: | ---: |
| Hello World | 2.62 | 1.40 |
| `js-yaml@5.5.0` | 3.00 | 1.67 |
| `terser@5.51.3` | 3.31 | 1.92 |
| `eslint@10.15.0` | 5.13 | 3.12 |
| `prettier@3.10.1` | 5.75 | 3.81 |
| `tsc` (`typescript@5.9.3`) | 5.20 | 3.30 |
| `pi-coding-agent@1.8.0` | 11.13 | 7.58 |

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

Thinpack artifacts were produced by `cargo xtask apps --dist <unpacked-release>` from the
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

### Runtime performance (0.8.7, `aefe4cea`)

`tests/benchmarks/run.py --bun <path>` runs the same 15 workloads against Node.js, Bun and
Thinpack: fresh processes, 9 samples and 2 warmups per runtime in rotating order, compile
and bytecode caches disabled, and validated results. Node.js (`v26.12.0`) and TypeScript
(`5.9.3`) are the pinned versions in `tests/benchmarks/baselines.json`; Bun is `1.4.4`.
The table below shows median wall time and peak resident set size (`wait4` `ru_maxrss`)
recorded at commit `aefe4cea` on Linux x86_64 (Intel Core i5-13600KF, 20 logical CPUs,
glibc 2.44) with a local `libstdc++`-free QuickJS link kit.

| Workload | Node.js `26.12.0` wall ms | Bun `1.4.4` wall ms | Thinpack `0.8.7` wall ms | Node.js `26.12.0` RSS MiB | Bun `1.4.4` RSS MiB | Thinpack `0.8.7` RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| startup | 14.68 | 3.68 | 6.90 | 46.1 | 18.8 | 5.8 |
| cjs-load | 20.88 | 6.97 | 9.02 | 49.6 | 24.6 | 5.9 |
| esm-load | 25.59 | 6.72 | 8.19 | 50.1 | 26.7 | 6.1 |
| require-cache | 27.84 | 52.57 | 20.44 | 57.1 | 42.4 | 5.8 |
| fs | 17.93 | 6.89 | 22.23 | 48.5 | 24.5 | 8.1 |
| buffer | 25.04 | 10.03 | 22.56 | 66.9 | 43.7 | 7.1 |
| json | 23.68 | 8.47 | 41.45 | 49.2 | 28.0 | 5.9 |
| compression | 24.74 | 12.25 | 22.63 | 54.6 | 35.7 | 8.3 |
| crypto | 19.26 | 9.50 | 23.01 | 49.7 | 28.2 | 8.4 |
| async | 24.02 | 6.32 | 10.14 | 51.4 | 28.1 | 6.0 |
| worker | 30.02 | 18.67 | 30.71 | 57.0 | 41.2 | 8.7 |
| http | 32.57 | 26.80 | 37.42 | 54.0 | 41.8 | 9.2 |
| bun-hkdf | 24.38 | 11.17 | 28.51 | 52.1 | 31.4 | 9.0 |
| bun-response-stream | 44.58 | 15.92 | 47.18 | 79.6 | 50.1 | 14.0 |
| tsc | 447.39 | 432.98 | 3266.96 | 218.0 | 266.4 | 196.4 |

- **Startup is faster than Node.js (and faster than Bun with warm `.qbc` cache).** With
  caches disabled, hello startup is **6.90 ms** for Thinpack versus 14.68 ms for Node.js
  (2.1× faster) and 3.68 ms for Bun. Separate from the caches-disabled table above, built-in
  and bootstrap `.qbc` bytecode caching reduces packed hello startup from 6.58 ms to
  **3.40 ms** (4.3× faster than Node.js; faster than Bun's cold 3.68 ms).
- **In-process work improved substantially.** Across the 13 workloads that report
  in-process `work_ms` (excluding process launch), Thinpack's geometric mean dropped from
  1.35× to **0.80× Node.js** (median 0.95×) and from 2.15× to **1.24× Bun** (median 1.17×).
  Notable wins vs v0.5: `bun-response-stream` dropped **148.64 → 47.18 ms** (3.15× faster),
  `require-cache` dropped **39.44 → 20.44 ms** (beating both Node.js 27.84 ms and Bun
  52.57 ms), `crypto` RSS dropped **14.8 → 8.4 MiB** (work 1.08 ms vs Node.js 1.34 ms), and
  `compression` dropped **26.26 → 22.63 ms** (work 3.35 ms vs Node.js 7.64 ms).
- **Compute-heavy and regex-heavy JavaScript is substantially slower (no JIT).** Because
  QuickJS-NG is an interpreter with no JIT and a backtracking regex engine, sustained JS
  compute lags V8 and JSC significantly: `tsc` takes **3.27 s** versus 0.45 s for Node.js
  `26.12.0` (**7.3× slower**) and 0.43 s for Bun `1.4.4` (**7.5× slower**), and tight
  regex/parser loops can be even slower relative to JIT engines. Do not read the 13-workload
  in-process `work_ms` geomean (dominated by short native-op and module-loading workloads) as
  general JS compute throughput.
- **The equal-weight wall-time geomean is startup-dominated.** Thinpack's 15-workload
  wall geomean is **0.95× Node.js** and **2.02× Bun**, while summing median wall times gives
  **3,597 ms** for Thinpack versus **803 ms** for Node.js and **629 ms** for Bun (4.5×
  Node.js). Do not read the geomean as general JavaScript throughput.
- Thinpack's median peak RSS is **8.11 MiB** versus **52.14 MiB** for Node.js and
  **31.42 MiB** for Bun across the suite: **6.4× lower than Node.js** and **3.9× lower than
  Bun**.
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
[`docs/assets/benchmark-v0.8.7.svg`](assets/benchmark-v0.8.7.svg).

## Analyzer fast-path and cold pack measurements

These measurements were recorded during v0.5 development on Linux x86_64 with QuickJS and
all built-in modules, using a fresh `THINPACK_CACHE` for cold packs and the same cache
for warm repeats. Times are wall-clock seconds from the CLI invocation.

| Workload | Analysis (`--list-capabilities`) | Cold pack | Warm pack | Artifact |
| --- | ---: | ---: | ---: | --- |
| Hello World (`console.log`) | 0.001 s | 8.517 s | 0.002 s | 267 B payload, 2,265,099 B total |
| js-yaml 5.5.0 CLI | 0.003–0.004 s | 9.635 s | 0.010–0.012 s | 64,802 B payload, 2,682,434 B total |

Cold pack time is dominated by linking the first runtime for the capability set; once
that runtime is cached, analysis and payload compression are both milliseconds even for
a small CLI. The analyzer fast path was compared on two otherwise identical 4000-function
modules (396,404 and 396,400 source bytes) with only a leading comment different: the
plain comment used neutral text, while the second contained inert words (`Worker`, `eval`,
`MessageChannel`, `Function`, `import.meta`, `createRequire`, `.resolve`) that select the
full AST-node semantic path. Seven analysis-only runs gave a median of 0.004 s for the
plain file and 0.007 s for the marked file; full packs took 0.012 s and 0.013 s, artifact
sizes were 2,295,288 B and 2,295,350 B, and both packed programs printed the identical
`sum 31980006` output. The marker false positive costs a few milliseconds in this fixture
and does not change behavior or payload reachability; no analyzer change was made for it.
