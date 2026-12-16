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

## Compared with other single-file approaches

These are comparisons for the versions printed below, not a live view of the current
release fixtures. In v0.4.0, the Size gate used Terser 5.51.3 and Pi 1.8.0; the tables
retain the earlier versions used in the side-by-side comparisons. Use the lockfiles and
`tests/apps/baseline.toml` in the release tag to reproduce its Size gate.

Same app (`@earendil-works/pi-coding-agent@1.5.0`) on Linux x86_64. Thinpack sizes use
the shipped QuickJS kit. Bun and Node SEA sizes and all peak RSS and startup measurements
are from the prior comparison.

| Approach | Artifact | gzip | Peak RSS | Runs |
| --- | ---: | ---: | ---: | --- |
| thinpack (QuickJS, 35 capabilities) | 12.09 MiB | 7.75 MiB | 104 | yes |
| bun 1.4.4 `build --compile` | 115.24 MiB | 51.30 MiB | 84–91 | yes |
| Node 26.8.1 SEA (esbuild CJS blob) | 157.75 MiB | 46.94 MiB | — | no |

The earlier comparison measured 102 MiB of engine in Bun and 143.5 MiB in Node SEA.
The current Thinpack executable contains 3.05 MiB of compressed app payload. In the
earlier `pi --help` test, QuickJS took 777 ms and Bun took 192 ms. SEA failed in
`fileURLToPath(import.meta.url)` before reaching `main`.

### Other CLIs

Thinpack links each app's capabilities from the package's `bin` entry. For `pi`, the entry
is the ES module bundle at `dist/cli.js`. Bun uses the `bin` entry, and SEA uses an esbuild
`--bundle --format=cjs` blob injected with postject. Sizes are in MiB with gzip size in
parentheses. The historical startup figures are cold/warm medians of seven `--version` runs.

| Program | thinpack | bun | Node SEA | thinpack startup | SEA startup |
| --- | ---: | ---: | ---: | ---: | ---: |
| `typescript@5.9.3` (`tsc`) | 6.22 (3.79) | 109.63 (50.19) | 149.82 (45.35) | 578 / 347 ms | 77 ms |
| `prettier@3.10.1` | 6.52 (4.08) | 110.04 (50.85) | 143.57 (44.32) | 235 / 155 ms | — |
| `eslint@10.15.0` | 6.10 (3.58) | 107.15 (49.78) | 147.25 (44.96) | 288 / 186 ms | 64 ms |
| `terser@5.51.2` | 4.67 (2.61) | 105.38 (49.48) | 144.94 (44.57) | 226 / 145 ms | 35 ms |
| `js-yaml@5.5.0` | 4.38 (2.37) | 104.29 (49.28) | 143.75 (44.37) | 150 / 100 ms | — |
| `pi-coding-agent@1.5.0` | 12.09 (7.75) | 115.24 (51.30) | 157.75 (46.94) | 983 / 702 ms | — |

In the prior timing comparison, the SEA binaries that started did so 4–8× faster.
Thinpack's fixtures include Prettier's internal files with `--include`. The compiler fixture
also checks that `tsc` can read its standard library and emit JavaScript. Bun needs a copy of
`bin/tsc` and `bin/terser` named `*.js`, `--external jiti` for `eslint` and a wrapper for
`prettier`, but `bun <entry>` runs all six unchanged — the limit is `--compile`'s static
analysis. The SEA blob has no `import.meta` and resolves `import()` against built-ins only, so
only `terser` works; `tsc` and `eslint` print `--version` but cannot do their job, and
`prettier`, `js-yaml` and `pi` fail while loading.

## Analyzer fast-path and cold pack measurements

These measurements were recorded on Linux x86_64 with the current QuickJS build and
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
