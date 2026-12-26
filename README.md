<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Ship your Node.js CLI as a 2.2–5.0 MiB single executable.</b><br>Zero Rust rewrite. 7 target platforms. No Node.js, Bun, or npm needed to run it.</p>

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

Measured on Linux x86_64 from the pinned fixtures in [`tests/apps/`](tests/apps/) (`Thinpack v0.8.13` Debian 12 Size CI baseline `933657d5`, recorded in [`tests/apps/baseline.toml`](tests/apps/baseline.toml)). Smaller is better.

| Packed CLI | Thinpack `v0.8.13` | gzip |
| --- | ---: | ---: |
| Hello World | **2.21 MiB** | 1.20 MiB |
| `js-yaml@5.5.0` | **2.59 MiB** | 1.46 MiB |
| `terser@5.51.3` | **2.90 MiB** | 1.71 MiB |
| `eslint@10.15.0` | **4.92 MiB** | 3.04 MiB |
| `tsc` (`typescript@5.9.3`) | **4.99 MiB** | 3.21 MiB |
| `prettier@3.10.1` | **5.67 MiB** | 3.74 MiB |
| `pi-coding-agent@1.8.0` | **11.18 MiB** | 7.56 MiB |

Cross-runtime highlights from [Benchmarks](docs/benchmarks.md):
- **Executable size (`v0.8.13` CI vs `v0.5.0` cross-runtime reference):** Thinpack `v0.8.13` (`2.21–11.18 MiB`) is **14–65× smaller** than Node.js `26.12.0` SEA (`143.50–158.32 MiB`) and **10–47× smaller** than Bun `1.4.4` `--compile` (`104.07–115.90 MiB`; `tsc`: **4.99 MiB** vs 149.69 MiB / 109.56 MiB). Bun and Node.js SEA single-file sizes are from the `v0.5.0` reference run (not re-measured in `v0.8.13`).
- **Peak memory (`v0.8.13` `933657d5`, 15-workload matched run):** **7.0× less median peak RSS** than Node.js `26.12.0` (**7.4 MiB** vs 52.3 MiB) and **4.3× less** than Bun `1.4.4` (31.8 MiB).
- **Startup (`v0.8.13` `933657d5`, matched run):** **1.9× faster cold startup** than Node.js `26.12.0` (**8.1 ms** vs 15.1 ms, zero disk writes with default `--precompile`), **4.4× faster** with opt-in warm `.qbc` bytecode cache (`--bytecode-cache`: **3.5 ms** vs Bun `1.4.4` cold 3.9 ms).
- **Compute throughput (`v0.8.13` `933657d5`, matched run):** QuickJS-NG has **no JIT**, so sustained JS compute is slower than V8/JSC (`tsc`: **4.08 s** vs **0.45 s** in Node.js `26.12.0` and **0.44 s** in Bun `1.4.4` — **9.0× slower** than Node.js).

## Quick start

**Try it immediately with `npx`** (macOS, Linux, or Windows x64 — downloads and verifies the matching release binary automatically, no Rust or Cargo required):

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

The first run downloads the release archive (~78 MiB on Linux x64) and caches the CLI, linker, and link kit (~246 MiB); only the packed executable is distributed.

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
- uses: thinpack-js/thinpack.js@98f2a2cbc2fe260c0b9353b896106413a2123192 # v0.8.13
  id: pack
  with:
    version: v0.8.13
    entry: src/cli.js
    name: my-cli
```

See the full native and cross-pack release workflows in [docs/github-actions.md](docs/github-actions.md).

> **Note:** Keep `host/` and `link-kit/` beside `thinpack` (the shell installer stores unpacked distributions under `${XDG_DATA_HOME:-~/.local/share}/thinpack` and places only a symlink in `~/.local/bin/thinpack`; distribute only the packed output executable). Precompiled link kits link a new `(target, capability set)` in milliseconds on Linux GNU (~70–90 MiB RSS, using `lld --gc-sections --icf=safe` with no pack-time LTO), and repeat packs hit the local template cache and skip relinking completely on **Linux, macOS, and Windows** (macOS caches linked Mach-O templates and injects payloads + SHA-256 ad-hoc signs in pure Rust). Packed executables embed precompiled QuickJS-NG bytecode by default (`fast`/`balanced`) and write zero files to the on-disk `.qbc` cache unless opted in (`--bytecode-cache`). `thinpack run` reuses a shared dev runtime so edit-run loops skip relinking; use `thinpack cache {info,prune,clean}` to manage cached templates, kits, launcher distributions, and opt-in `.qbc` bytecode. On Linux, the shell installer, npm launcher, and Homebrew formula prefer GNU (`glibc >= 2.36`) and fall back to static musl on older/non-glibc hosts (static musl builds support WebAssembly via statically linked `libiwasm.a`, but do not support `--target` cross-packing or `.node` native addons).

## Why Thinpack

- **Link-time Node.js stdlib tree-shaking:** `oxc` traces your JavaScript module graph and computes the exact capability set. Using the bundled precompiled [link kit](docs/link-kit.md) and `lld`, `thinpack pack` links only the built-in modules you use (`fs`, `crypto`, `http`, `tls`, `zlib`, `sqlite`, `worker_threads`, …) in milliseconds.
- **Zero-cost optional engines (`WebAssembly`, `fetch`, `WebSocket`, `Intl`, `napi`, `encoding`):**
  - **WebAssembly (WAMR 2.4.6):** Statically linked from `libiwasm.a` only when your app uses `WebAssembly` (or `--with wasm`) — dead-code eliminated to 0 bytes otherwise, with no runtime shared-library extraction (works on static musl and `noexec` mounts).
  - **Native Rust `fetch` & standalone `WebSocket`:** `fetch` (`thinpack-node-fetch`: native Rust HTTP/1.1 + rustls TLS + streaming gzip/deflate/br), standalone RFC 6455 `WebSocket` (`[modules.websocket]`), optional ECMA-402 `Intl` (`[modules.intl]`), Node-API (`[modules.napi]` — zero dynamic `napi_*` symbols exported unless native addons or `process.dlopen` are used), and legacy `encoding` (`encoding_rs`) are all capability-gated and included only when referenced.
- **Real Node.js module semantics & zero-disk-write startup:** Preserves per-file ESM/CJS boundaries, `import.meta`, and pnpm/monorepo symlink canonicalization (with VFS symlinks) inside a read-only `/__thinpack__` virtual filesystem, precompiles QuickJS-NG bytecode at pack time (`fast`/`balanced` default) for zero-disk-write warm startup, isolates packed executables from host `NODE_OPTIONS`, and bridges Node-API (`.node`) addons (Linux runtime verified).
- **Inspect, configure, and customize:** Configure defaults in `thinpack.json` or `package.json#thinpack`, use `--list-capabilities` to inspect module provenance, `--with` / `--without` to override capabilities, and `--include <path|glob>` for runtime-computed assets.

## Trade-offs & when to choose another tool

Thinpack is built for shipping **JavaScript (`.js`/`.mjs`/`.cjs`) CLIs, linters, formatters, and developer tools** — it is **not** a drop-in Node.js replacement.

| | Thinpack | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| Runtime | QuickJS-NG (interpreter, no JIT) | Bun (JavaScriptCore + JIT) | Node.js (V8 + JIT) | Node.js (V8 + JIT) |
| Hello / `tsc` size (`v0.8.13` baseline) | **2.21 / 4.99 MiB** (`v0.8.13`) | not re-measured in `v0.8.13` | not re-measured in `v0.8.13` | not measured |
| Hello / `tsc` size (`v0.5.0` matched run) | **2.20 / 4.55 MiB** (`v0.5.0`) | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | Full Node binary (not measured) |
| Hello startup, cold / warm `.qbc` (`v0.8.13`) | 8.1 ms / **3.5 ms** | 3.9 ms (cold) | 15.1 ms (cold) | not measured |
| Median peak RSS, 15 workloads (`v0.8.13`) | **7.4 MiB** | 31.8 MiB | 52.3 MiB | not measured |
| `tsc` wall time (`v0.8.13`) | 4.08 s | **0.44 s** | 0.45 s | not measured |
| TypeScript | **Not supported directly** (compile to JS first) | Built-in | Strip-only by default | Compile to JS first |
| Node.js compatibility | Broad subset; [gaps documented](docs/gaps.md) | High; some APIs differ | Full Node.js runtime | Full Node.js |
| Native addons | Node-API bridge (Linux verified); no V8/NAN | Partial N-API | Full Node.js support | Supported |
| Cross-compiling | Yes (7 targets via auto-fetched link kits) | Yes (`--target`) | Per-target build | Yes (`--targets`) |

- **JavaScript only (no TypeScript support):** Thinpack targets JavaScript (`.js`, `.mjs`, `.cjs`) and does **not** support TypeScript directly. Compile TypeScript to JavaScript first with `tsc`, `esbuild`, or `tsdown`, then pack the emitted JavaScript entry (`thinpack pack dist/cli.js -o my-cli`).
- **No-JIT interpreter & regex throughput trade-offs:** Because QuickJS-NG has **no JIT** and uses a backtracking regex engine, sustained CPU-bound JavaScript (`tsc`: `4.08 s` vs `0.45 s` in Node.js `26.12.0` / `0.44 s` in Bun `1.4.4` — **9.0× slower** than Node.js) and regex/parser-heavy hot loops (such as Markdown/AST parsers like `marked.parse()`) run substantially slower than V8/JSC (often 7–75× in tight compute/regex loops). Thinpack excels at short-lived CLIs and native-op-bound workloads (crypto, compression, module loading) where binary size, peak RSS, and startup latency dominate.
- **Non-English `Intl` limitations:** QuickJS-NG ships without full ICU data or `Temporal`, and `Intl` is an optional capability (`[modules.intl]`, included only when referenced) with honest ECMA-402 locale resolution (`supportedLocalesOf` and `resolvedOptions().locale`). `Intl.DateTimeFormat` and `Intl.DisplayNames` embed **English-only** CLDR 48.0 data and report English (`"en"` / `"en-US"`) rather than echoing unsupported non-English locale tags; calendars and numbering systems stay Gregorian/Latin (`gregory`/`latn`); `Intl.NumberFormat`/`PluralRules`/`RelativeTimeFormat`/`ListFormat` report and format their bundled CLDR locale subsets and fall back to `"en-US"` for unbundled locales; `Intl.Collator`/`Locale`/`DurationFormat` are deterministic English approximations without ICU collation tables. See [Internationalization gaps](docs/gaps.md#internationalization).
- **Pre-bundle large multi-file CLIs:** Headline startup numbers (`8.1 ms` cold / `3.5 ms` opt-in warm `.qbc`) reflect compact bundles. Pack-time bytecode precompilation (`--precompile`, enabled by default for `fast`/`balanced` and off for `--compression max`) avoids JS parse time on cold start without touching disk, while pre-bundling large 100+ file CLIs with `esbuild`, `rolldown`, or `tsdown` before `thinpack pack` further reduces per-file module resolution overhead and keeps payloads small.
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
