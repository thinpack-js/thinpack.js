# Benchmarks

[English README](../README.md) · [简体中文 README](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

## Runtime binary size

These figures were recorded on Linux x86_64 with stripped small-profile templates.
The gzip column reports compressed transfer size. The current size tooling
measures gzip in-process with flate2 at its maximum compression level.

| Backend | Core (no built-in modules) | All modules |
| --- | ---: | ---: |
| QuickJS | 5,451,616 B (5.20 MiB), gzip 2,323,704 B (2.22 MiB) | 12,169,792 B (11.61 MiB), gzip 5,776,622 B (5.51 MiB) |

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

## 0.8.5 app sizes

The current Size workflow baseline for Linux x86_64 with the GNU QuickJS release kit and the
pinned fixtures in `tests/apps/`. Sizes are MiB with `gzip -9` in parentheses; full byte
counts live in [`tests/apps/baseline.toml`](../tests/apps/baseline.toml).

| App | Thinpack 0.8.5 | gzip |
| --- | ---: | ---: |
| Hello World | 2.48 | 1.31 |
| `js-yaml@5.5.0` | 2.86 | 1.58 |
| `terser@5.51.3` | 3.17 | 1.83 |
| `eslint@10.15.0` | 4.96 | 3.03 |
| `prettier@3.10.1` | 5.43 | 3.58 |
| `tsc` (`typescript@5.9.3`) | 5.05 | 3.21 |
| `pi-coding-agent@1.8.0` | 10.97 | 7.48 |

The v0.5 comparison below records the cross-runtime size and performance suite; its
Thinpack sizes predate this baseline. The startup, memory, and `tsc` timing figures below
remain the current runtime suite.

## v0.5 compared with Node.js and Bun

These are fresh `v0.5.0` measurements on Linux x86_64 (Intel Core i5-13600KF, 20 logical
CPUs, glibc 2.44) using the pinned fixtures in `tests/apps/`. Thinpack uses the Linux x64
GNU QuickJS release link kit. Bun 1.4.4 uses `bun build --compile`. Node.js 26.12.0 SEA
bundles each entry with esbuild 0.25.10 (`--bundle --platform=node --format=cjs`) and
injects the blob with postject 1.0.0-alpha.6. Sizes are MiB with `gzip -9` in parentheses;
lower is better.

| App | Thinpack 0.5.0 | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA |
| --- | ---: | ---: | ---: |
| Hello World | 2.20 (1.16) | 104.07 (49.24) | 143.50 (44.84) |
| `js-yaml@5.5.0` | 2.59 (1.43) | 104.29 (49.28) | 143.69 (44.88) |
| `terser@5.51.3` | 2.88 (1.67) | 105.38 (49.48) | 144.88 (45.08) |
| `eslint@10.15.0` | 4.42 (2.71) | 107.14 (49.78) | 147.19 (45.47) |
| `prettier@3.10.1` | 4.84 (3.20) | 110.04 (50.85) | 143.50 (44.84) |
| `tsc` (`typescript@5.9.3`) | 4.55 (2.92) | 109.56 (50.18) | 149.69 (45.85) |
| `pi-coding-agent@1.8.0` | 10.28 (6.95) | 115.90 (51.41) | 158.32 (47.57) |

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

### Runtime performance

`tests/benchmarks/run.py --bun <path>` runs the same 15 workloads against Node.js, Bun and
Thinpack: fresh processes, 9 samples and 2 warmups per runtime in rotating order, compile
and bytecode caches disabled, and validated results. Node.js and TypeScript are the pinned
versions in `tests/benchmarks/baselines.json`; the Bun version is recorded in the report.
The table below shows median wall time and peak resident set size (`wait4` `ru_maxrss`) on
the machine above.

| Workload | Node.js wall ms | Bun wall ms | Thinpack wall ms | Node.js RSS MiB | Bun RSS MiB | Thinpack RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| startup | 16.01 | 3.07 | 6.02 | 46.2 | 15.5 | 6.7 |
| cjs-load | 21.55 | 6.43 | 8.75 | 49.7 | 19.9 | 7.0 |
| esm-load | 23.69 | 4.44 | 6.97 | 50.4 | 22.9 | 7.0 |
| require-cache | 27.97 | 51.60 | 39.44 | 56.9 | 37.6 | 6.9 |
| fs | 16.99 | 5.38 | 18.46 | 48.6 | 20.8 | 8.8 |
| buffer | 24.83 | 8.60 | 21.39 | 67.0 | 39.1 | 7.9 |
| json | 26.00 | 7.67 | 39.95 | 49.3 | 23.6 | 6.8 |
| compression | 24.69 | 11.69 | 26.26 | 54.7 | 31.1 | 8.8 |
| crypto | 17.98 | 8.66 | 24.27 | 49.8 | 24.1 | 14.8 |
| async | 21.03 | 4.87 | 9.21 | 51.4 | 23.3 | 6.8 |
| worker | 29.22 | 16.17 | 25.63 | 56.9 | 35.4 | 8.9 |
| http | 33.39 | 25.96 | 34.01 | 53.9 | 37.3 | 9.7 |
| bun-hkdf | 25.81 | 9.32 | 23.96 | 52.5 | 26.4 | 9.4 |
| bun-response-stream | 42.64 | 15.55 | 148.64 | 79.7 | 45.9 | 19.7 |
| tsc | 444.42 | 429.66 | 3335.09 | 219.4 | 289.1 | 196.7 |

- **Startup is faster, not general compute.** Hello startup is **6.02 ms** for Thinpack
  versus 16.01 ms for Node.js (2.7× faster) and 3.07 ms for Bun. Thinpack's startup
  advantage dominates short workloads whose total wall time is only a few milliseconds.
- **Compute-heavy JavaScript is slower.** `tsc` takes **3.34 s** versus 0.44 s for
  Node.js and 0.43 s for Bun (7.5× Node.js). Across the 13 workloads that report
  in-process `work_ms` (excluding process launch), Thinpack's geometric mean is
  **1.35× Node.js** (median 1.25×) and **2.15× Bun**.
- **The equal-weight wall-time geomean is startup-dominated.** Thinpack's 15-workload
  wall geomean is 1.01× Node.js and 2.45× Bun, but summing median wall times gives
  **3,768 ms** for Thinpack versus **796 ms** for Node.js and **609 ms** for Bun (4.7×
  Node.js). Do not read the geomean as general JavaScript throughput.
- Thinpack's median peak RSS is **8.80 MiB** versus **52.48 MiB** for Node.js and
  **26.40 MiB** for Bun across the suite: 6.0× lower than Node.js and 3.0× lower than Bun.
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
[`docs/assets/benchmark-v0.8.5.svg`](assets/benchmark-v0.8.5.svg).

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
