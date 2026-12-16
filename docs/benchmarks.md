# Benchmarks

[English quick start](../README.md) · [简体中文](../README.zh-CN.md) · [Usage and runtime reference](reference.md)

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
same fixtures; the packed hello executable is 2,306,705 bytes. The other two tools need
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
| startup | 14.78 | 2.76 | 6.25 | 46.2 | 15.5 | 6.9 |
| cjs-load | 22.43 | 8.22 | 8.29 | 49.7 | 19.9 | 6.9 |
| esm-load | 22.61 | 5.99 | 7.20 | 50.2 | 22.9 | 7.0 |
| require-cache | 29.62 | 53.02 | 40.46 | 57.2 | 37.8 | 6.8 |
| fs | 17.64 | 5.30 | 18.99 | 48.5 | 20.5 | 8.8 |
| buffer | 24.61 | 8.05 | 21.92 | 67.2 | 39.0 | 8.0 |
| json | 23.46 | 7.61 | 39.40 | 49.3 | 23.6 | 6.9 |
| compression | 24.98 | 12.04 | 26.24 | 54.6 | 31.0 | 8.8 |
| crypto | 19.60 | 8.30 | 25.50 | 49.8 | 24.0 | 14.9 |
| async | 20.69 | 5.36 | 9.28 | 51.3 | 23.3 | 6.8 |
| worker | 26.92 | 15.94 | 24.46 | 56.8 | 35.6 | 8.9 |
| http | 32.04 | 26.60 | 34.78 | 54.1 | 37.1 | 9.7 |
| bun-hkdf | 24.74 | 8.77 | 25.47 | 52.3 | 26.3 | 9.3 |
| bun-response-stream | 43.20 | 15.70 | 148.44 | 79.4 | 46.0 | 19.7 |
| tsc | 437.50 | 420.94 | 3,320.40 | 217.2 | 284.3 | 196.9 |

- Across all 15 workloads, Thinpack's geometric-mean wall time is **1.04× Node.js** and
  **2.41× Bun** (Bun is 0.43× Node.js). Thinpack is faster than Node.js for process
  startup, CJS/ESM loading and async turns, and slower on JSON, Buffer, crypto, stream
  and TypeScript work; `tsc` takes 3.32 s versus 0.44 s for Node.js and 0.42 s for Bun.
- Thinpack's median peak RSS is **8.77 MiB** versus **52.34 MiB** for Node.js and
  **26.32 MiB** for Bun across the suite: 6.0× lower than Node.js and 3.0× lower than Bun.
- Startup of the hello fixture is **6.25 ms** for Thinpack versus 14.78 ms for Node.js
  (2.4× faster) and 2.76 ms for Bun.
- Reproduce the three-way run with:

```sh
python3 tests/benchmarks/run.py \
  --thinpack /path/to/release/thinpack \
  --bun /path/to/bun \
  --downloads /path/to/archives \
  --output /tmp/thinpack-perf
```

The generated `results.json` keeps every sample, runtime hash, and environment field;
`results.md` is the table above. The rendered comparison graphic is
[`docs/assets/benchmark-v0.5.svg`](assets/benchmark-v0.5.svg).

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
