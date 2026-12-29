<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Ship your Node.js CLI as a 2.4–5.5 MiB single executable.</b><br>Zero Rust rewrite. 7 target platforms. No Node.js, Bun, or npm needed to run it.</p>

<p align="center"><b>English</b> | <a href="README.zh-CN.md">简体中文</a> | <a href="https://thinpack.dev">Website &amp; Interactive Benchmarks</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="https://www.npmjs.com/package/thinpack"><img src="https://img.shields.io/npm/v/thinpack?color=cb3837" alt="npm"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev"><img src="https://img.shields.io/badge/website-thinpack.dev-0f172a" alt="Website"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.8.13.svg" alt="Thinpack.js v0.8.13 vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
</p>

## Real-world npm CLIs packed with Thinpack

Instead of shipping a full 104–158 MiB runtime with every CLI, Thinpack statically traces your JavaScript dependency graph (`oxc`) and **links only the Node.js built-in modules your app actually uses** into a compact QuickJS-NG executable.

Measured on Linux x86_64 from the pinned fixtures in [`tests/apps/`](tests/apps/) using `thinpack pack --compression max` (solid Brotli, pack-time `--precompile` off; `Thinpack v0.8.17` Debian 12 Size CI baseline `6c570e46`, recorded in [`tests/apps/baseline.toml`](tests/apps/baseline.toml)). Smaller is better.

| Packed CLI | Thinpack `v0.8.17` (`--compression max`) | gzip | Default (`balanced` + `--precompile`) |
| --- | ---: | ---: | ---: |
| Hello World | **2.44 MiB** | 1.39 MiB | 2.44 MiB |
| `js-yaml@5.5.0` | **2.98 MiB** | 1.82 MiB | 3.14 MiB |
| `terser@5.51.3` | **3.31 MiB** | 2.08 MiB | 4.40 MiB |
| `eslint@10.15.0` | **5.40 MiB** | 3.48 MiB | 7.18 MiB |
| `tsc` (`typescript@5.9.3`) | **5.45 MiB** | 3.62 MiB | 9.69 MiB |
| `prettier@3.10.1` | **6.15 MiB** | 4.17 MiB | 10.63 MiB |
| `pi-coding-agent@1.8.0` | **11.68 MiB** | 8.01 MiB | 19.32 MiB |

Default `thinpack pack` (`--compression balanced` with embedded `--precompile` bytecode for zero-disk-write startup) keeps small CLIs virtually unchanged (Hello World: **2.44 MiB**) and increases large JS bundles (`tsc`: **9.69 MiB** vs **5.45 MiB** with `--compression max`). Each metric below notes the exact pack mode and measurement commit used — see [Benchmarks](docs/benchmarks.md):
- **Executable size (`--compression max` in `v0.8.17` CI vs `v0.5.0` cross-runtime reference):** Thinpack `v0.8.17 --compression max` (`2.44–11.68 MiB`) is **14–59× smaller** than Node.js `26.12.0` SEA (`143.50–158.32 MiB`) and **10–43× smaller** than Bun `1.4.4` `--compile` (`104.07–115.90 MiB`; `tsc`: **5.45 MiB** with `--compression max` / **9.69 MiB** with default `--precompile` vs 149.69 MiB / 109.56 MiB). Bun and Node.js SEA single-file sizes are from the `v0.5.0` reference run (not re-measured in `v0.8.17`); the comparison chart above shows the `v0.8.13` matched run.
- **Peak memory (default `thinpack pack`, `v0.8.13` `933657d5`, 15-workload matched run):** **7.0× less median peak RSS** than Node.js `26.12.0` (**7.4 MiB** vs 52.3 MiB) and **4.3× less** than Bun `1.4.4` (31.8 MiB).
- **Startup (`v0.8.13` `933657d5`, matched run):** With **default `thinpack pack`** (`balanced` + `--precompile`, zero disk writes, caches disabled), cold startup is **1.9× faster** than Node.js `26.12.0` (**8.1 ms** vs 15.1 ms; Bun `1.4.4` cold is 3.9 ms). In a separate build opting into **`--bytecode-cache`**, warm on-disk `.qbc` startup reaches **3.5 ms** (**4.4× faster** than Node.js).
- **Compute throughput (default `thinpack pack`, `v0.8.13` `933657d5`, matched run):** QuickJS-NG has **no JIT**, so sustained JS compute is slower than V8/JSC (`tsc`: **4.08 s** vs **0.45 s** in Node.js `26.12.0` and **0.44 s** in Bun `1.4.4` — **9.0× slower** than Node.js).

## Quick start

**Try it immediately with `npx`** (macOS, Linux, or Windows x64 — downloads and verifies the matching release binary automatically, no Rust or Cargo required):

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

The first run downloads and caches the matching platform release archive (CLI, linker, and link kit); only the packed executable is distributed.

Or install globally:

```sh
npm install -g thinpack
# or via Homebrew (macOS & Linux)
brew install thinpack-js/tap/thinpack
```

<details>
<summary>Install without npm (shell script / Windows archive)</summary>

**macOS or Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

**Windows x64** — extract the [latest release archive](https://github.com/thinpack-js/thinpack.js/releases/latest) and run:

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

</details>

**Pack a project or npm CLI directly:**

```sh
# Pack the current package (reads thinpack.json, package.json#thinpack, bin, or main):
thinpack pack .

# Or pack an installed npm CLI directly:
thinpack pack node_modules/js-yaml/bin/js-yaml.mjs -o js-yaml
```

**Cross-pack for 7 targets from one machine** (`linux-{x64,arm64}` GNU & static musl, `darwin-{arm64,x64}`, `windows-x64`):

```sh
thinpack pack app.js --target darwin-arm64 -o app-macos
```

Missing standalone link kits download and SHA-256 verify into your local cache automatically; manage them with `thinpack target {list,add,remove}`, or pass `--link-kit <dir> --offline` for air-gapped builds (see [docs/link-kit.md](docs/link-kit.md)).

**Release all platforms on every tag with GitHub Actions** (native runners or single-runner cross-packing via `target:`):

```yaml
- uses: thinpack-js/thinpack.js@a11bb1e56928d4a4e4370573d10ce7fe6733bfce # v0.8.17
  id: pack
  with:
    version: v0.8.17
    entry: src/cli.js
    name: my-cli
```

See the full native and cross-pack release workflows in [docs/github-actions.md](docs/github-actions.md).

> **Note:** Keep `host/` and `link-kit/` beside `thinpack` (the shell installer stores unpacked distributions under `${XDG_DATA_HOME:-~/.local/share}/thinpack` and places only a symlink in `~/.local/bin/thinpack`; distribute only the packed output executable). Precompiled link kits link a new `(target, capability set)` in milliseconds on Linux GNU (~70–90 MiB RSS, using `lld --gc-sections --icf=safe` with no pack-time LTO), and repeat packs hit the local template cache (automatically LRU-capped at 16 templates / 128 MiB by default) and skip relinking completely on **Linux, macOS, and Windows** (macOS caches linked Mach-O templates and injects payloads + SHA-256 ad-hoc signs in pure Rust). Pass `--full` to `thinpack pack` to link all kit-supported capabilities (~9.4 MiB runtime, sharing the cached `thinpack run` template) when you want zero `run`/`pack` divergence. Packed executables embed precompiled QuickJS-NG bytecode by default (`fast`/`balanced`) and write zero files to the on-disk `.qbc` cache unless opted in (`--bytecode-cache`). `thinpack run` reuses a shared dev runtime so edit-run loops skip relinking; use `thinpack cache {info,prune,clean}` to manage cached templates, kits, launcher distributions, and opt-in `.qbc` bytecode. On Linux, the shell installer, npm launcher, and Homebrew formula prefer GNU (`glibc >= 2.36`) and fall back to static musl on older/non-glibc hosts (static musl builds support WebAssembly via statically linked `libiwasm.a`, but do not support `--target` cross-packing or `.node` native addons).

## Why Thinpack

- **Link-time Node.js stdlib tree-shaking:** `oxc` traces your JavaScript/strip-only TypeScript module graph and computes the exact capability set. Using the bundled precompiled [link kit](docs/link-kit.md) and `lld`, `thinpack pack` links only the built-in modules you use (`fs`, `crypto`, `http`, `tls`, `zlib`, `sqlite`, `worker_threads`, …) in milliseconds — or pass `--full` for the full-capability runtime with zero `run`/`pack` divergence.
- **Zero-cost optional engines (`WebAssembly`, `fetch`, `WebSocket`, `Intl`, `napi`, `encoding`):**
  - **WebAssembly (WAMR 2.4.6):** Statically linked from `libiwasm.a` only when your app uses `WebAssembly` (or `--with wasm`) — dead-code eliminated to 0 bytes otherwise, with no runtime shared-library extraction (works on static musl and `noexec` mounts).
  - **Native Rust `fetch` & standalone `WebSocket`:** `fetch` (`thinpack-node-fetch`: native Rust HTTP/1.1 + rustls TLS + streaming gzip/deflate/br), standalone RFC 6455 `WebSocket` (`[modules.websocket]`), optional ECMA-402 `Intl` (`[modules.intl]`), Node-API (`[modules.napi]` — zero dynamic `napi_*` symbols exported unless native addons or `process.dlopen` are used), and legacy `encoding` (`encoding_rs`) are all capability-gated and included only when referenced.
- **Real Node.js module semantics & zero-disk-write startup:** Preserves per-file ESM/CJS boundaries, `import.meta`, and pnpm/monorepo symlink canonicalization (with VFS symlinks) inside a read-only `/__thinpack__` virtual filesystem, precompiles QuickJS-NG bytecode at pack time (`fast`/`balanced` default) for zero-disk-write warm startup, isolates packed executables from host `NODE_OPTIONS`, and bridges Node-API (`.node`) addons (Linux runtime verified).
- **Inspect, trace, and verify parity:** Configure defaults in `thinpack.json` or `package.json#thinpack` (including dependency-declared runtime assets/capabilities), inspect provenance with `--list-capabilities`, `--list-files`, and `--explain <query>`, capture dynamic modules/assets/capabilities deterministically with `thinpack trace` + `--trace-file`, verify dev/pack parity with `thinpack run --check-pack`, or use `--full`, `--with`/`--without`, and `--include <path|glob>`.

## Trade-offs & when to choose another tool

Thinpack is built for shipping **JavaScript (`.js`/`.mjs`/`.cjs`) and strip-only TypeScript (`.ts`/`.mts`/`.cts`) CLIs, linters, formatters, and developer tools** — it is **not** a drop-in Node.js replacement.

| | Thinpack | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| Runtime | QuickJS-NG (interpreter, no JIT) | Bun (JavaScriptCore + JIT) | Node.js (V8 + JIT) | Node.js (V8 + JIT) |
| Hello / `tsc` size (`v0.8.16`, `--compression max`) | **~2.42 / 5.42 MiB** | not re-measured in `v0.8.16` | not re-measured in `v0.8.16` | not measured |
| Hello / `tsc` size (`v0.8.16`, default `--precompile`) | **~2.42 / 9.66 MiB** | not re-measured in `v0.8.16` | not re-measured in `v0.8.16` | not measured |
| Hello / `tsc` size (`v0.5.0` matched run, `--compression max`) | **2.20 / 4.55 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | Full Node binary (not measured) |
| Hello startup (`v0.8.13`, default cold / opt-in `--bytecode-cache` warm) | 8.1 ms / **3.5 ms** | 3.9 ms (cold) | 15.1 ms (cold) | not measured |
| Median peak RSS, 15 workloads (`v0.8.13`, default pack) | **7.4 MiB** | 31.8 MiB | 52.3 MiB | not measured |
| `tsc` wall time (`v0.8.13`, default pack) | 4.08 s | **0.44 s** | 0.45 s | not measured |
| TypeScript | **Strip-only** (`.ts`/`.mts`/`.cts`, erasable syntax) | Built-in (full) | Strip-only by default | Compile to JS first |
| Node.js compatibility | Broad subset; [gaps documented](docs/gaps.md) | High; some APIs differ | Full Node.js runtime | Full Node.js |
| Native addons | Node-API bridge (Linux verified); no V8/NAN | Partial N-API | Full Node.js support | Supported |
| Cross-compiling | Yes (7 targets via auto-fetched link kits) | Yes (`--target`) | Per-target build | Yes (`--targets`) |

- **Strip-only TypeScript (not a full TS compiler):** Both `thinpack run` and `thinpack pack` support Node.js-style strip-only TypeScript (`.ts`, `.mts`, `.cts`) via OXC (`thinpack-ts-strip`), erasing type annotations in place while preserving line breaks (packed `.ts` modules are stripped into JavaScript at pack time). Like Node.js, only erasable syntax is accepted: `enum`, runtime `namespace`, constructor parameter properties, decorators, `.tsx`/`.jsx`, `tsconfig.json` `paths`/`baseUrl`, `NodeNext` `.js` → `.ts` extension remapping, extensionless `.ts` imports, and TypeScript under `node_modules` are rejected. Use explicit `.ts`/`.mts`/`.cts` import extensions, or pre-compile with `tsc`, `esbuild`, or `tsdown` and pack the emitted JS (`thinpack pack dist/cli.js -o my-cli`).
- **No-JIT interpreter & regex throughput trade-offs:** Because QuickJS-NG has **no JIT** and uses a backtracking regex engine, sustained CPU-bound JavaScript (`tsc`: `4.08 s` vs `0.45 s` in Node.js `26.12.0` / `0.44 s` in Bun `1.4.4` — **9.0× slower** than Node.js) and regex/parser-heavy hot loops (such as Markdown/AST parsers like `marked.parse()`) run substantially slower than V8/JSC (often 7–75× in tight compute/regex loops). Thinpack excels at short-lived CLIs and native-op-bound workloads (crypto, compression, module loading) where binary size, peak RSS, and startup latency dominate.
- **Non-English `Intl` limitations:** QuickJS-NG ships without full ICU data or `Temporal`, and `Intl` is an optional capability (`[modules.intl]`, included only when referenced or when locale-sensitive prototype methods such as `toLocaleString`/`localeCompare` are called with arguments) with honest ECMA-402 locale resolution (`supportedLocalesOf` and `resolvedOptions().locale`) and lazy ECMA-402 prototype wiring (`Number`, `BigInt`, `Date`, `String`, `Array`, and `TypedArray`). `Intl.DateTimeFormat`, `Intl.NumberFormat`, `Intl.PluralRules`, `Intl.RelativeTimeFormat`, and `Intl.ListFormat` embed compact CLDR 48.0 data for their bundled major locales (including `en`, `zh`/`zh-TW`/`zh-HK`, `ja`, `ko`, `de`, `fr`, `es`, `pt`, `it`, `ru` for `DateTimeFormat`/`NumberFormat`/`ListFormat`) and fall back to `"en-US"` for unbundled locales; calendars and numbering systems stay Gregorian/Latin (`gregory`/`latn`). `Intl.DisplayNames` embeds English-only CLDR 48.0 data; `Intl.Segmenter` uses UAX #29 rules with per-ideograph Han word breaks rather than a multi-MB CJK dictionary; `Intl.Collator` implements DUCET/UCA-aligned English/Latin collation weights without non-English ICU tailorings; `Locale`/`DurationFormat` remain deterministic English approximations. See [Internationalization gaps](docs/gaps.md#internationalization).
- **Pre-bundle large multi-file CLIs:** Headline startup numbers (`8.1 ms` cold / `3.5 ms` opt-in warm `.qbc`) reflect compact bundles. Pack-time bytecode precompilation (`--precompile`, enabled by default for `fast`/`balanced` and off for `--compression max`) avoids JS parse time on cold start without touching disk while preserving `Function.prototype.toString()` source text and exact stack line/column locations. Pre-bundling large 100+ file CLIs with `esbuild`, `rolldown`, or `tsdown` before `thinpack pack` further reduces per-file module resolution overhead and keeps payloads small.
- npm CLIs that delegate to external platform binaries (such as `typescript@7.x`) cannot be packed as self-contained JS executables.
- Pick **Bun `--compile`** or **Node.js SEA** for compute- or regex-heavy JS requiring JIT throughput or full ICU `Intl`, and **`@yao-pkg/pkg`** (or Node.js SEA) for legacy V8/NAN addons or verified native addons outside Linux.

## Documentation

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Usage, CLI flags, built-in modules, and app recipes](docs/reference.md)
- [Link kits and cross-compiling](docs/link-kit.md)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Benchmarks and methodology](docs/benchmarks.md)
- [Known limits](docs/reference.md#known-limits) and [compatibility gaps](docs/gaps.md)
- [Packaging & launcher templates (`npm/thinpack`, Homebrew)](npm/thinpack/README.md)
- [MIT license](LICENSE)
