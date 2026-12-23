<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Pack a Node.js program into a single tiny executable: Hello World in 2.62 MiB, TypeScript's <code>tsc</code> in 5.20 MiB — no Node.js, Bun, or npm needed to run it.</b></p>

<p align="center"><b>English</b> | <a href="README.zh-CN.md">简体中文</a> | <a href="https://thinpack.dev">Website &amp; Interactive Benchmarks</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev"><img src="https://img.shields.io/badge/website-thinpack.dev-0f172a" alt="Website"></a>
</p>

<p align="center">
  Powered by QuickJS-NG with link-time standard library tree-shaking and on-demand engines.
  Built for shipping pure-JS/TS CLIs and developer tools — <b>not</b> a drop-in Node.js replacement.
  <a href="docs/benchmarks.md">Benchmarks</a> · <a href="docs/reference.md#known-limits">Known limits</a>
</p>

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.8.6.svg" alt="Thinpack.js main (post-0.8.6) vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
</p>

## Why Thinpack

- **On-demand Node.js stdlib linking:** Static analysis (`oxc`) traces your module graph and computes the exact capability set your app uses. Using the shipped [link kit](docs/link-kit.md) and bundled `lld`, `thinpack pack` links *only* those built-in modules (`fs`, `crypto`, `http`, `tls`, `zlib`, `sqlite`, `worker_threads`, …) into a tailored runtime — no Rust or Cargo toolchain needed.
- **Zero-cost heavy engines (`WebAssembly`, SWC, `fetch`):**
  - **WebAssembly (WAMR 2.4.6):** Never linked into the base runtime. The WAMR shared library is embedded in the payload and loaded dynamically *only* when your app references `WebAssembly` (or `--with wasm`), adding 0 bytes to apps that don't use Wasm *(unsupported on static musl)*.
  - **TypeScript stripping (SWC):** `.ts`/`.mts`/`.cts` types are stripped at pack time; runtime SWC stays out of the executable unless your code uses `module.stripTypeScriptTypes`.
  - **`fetch` / `WebSocket` (undici):** Included only when referenced.
- **One host, 7 targets:** Cross-pack ELF, Mach-O, and PE executables for Linux (`x64`/`arm64`, GNU and static musl), macOS (`arm64`/`x64`), and Windows `x64` from one machine using `--target` and a target link kit — no target binary is executed ([Cross-compiling](docs/reference.md#cross-compiling)).
- **Real Node.js module semantics:** Preserves per-file ESM/CJS boundaries and `import.meta` inside a read-only `/app` virtual filesystem, runs strip-only TypeScript out of the box, and bridges Node-API (`.node`) addons (Linux runtime verified; legacy V8/NAN unsupported).

## Quick start

On macOS or Linux, run this in a new directory:

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

On Windows x64, extract the [matching release archive](https://github.com/thinpack-js/thinpack.js/releases/latest) and run this in the extracted directory:

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

Cross-pack for another platform by pointing `--target` at a downloaded target link kit:

```sh
thinpack pack app.js --target aarch64-apple-darwin --link-kit /path/to/link-kit -o app-macos
```

- **Offline linking with local caching:** Packing requires no Rust or Cargo. A cache miss for a new `(target, capability set)` can spend around a minute linking; compatible runtimes are cached locally so repeat packs skip relinking and only re-analyze and compress the app.
- **Inspecting and customizing packs:** Use `thinpack pack --list-capabilities <entry>` to see what was selected, `--with` / `--without` to override capabilities, and `--include <path>` for runtime-computed assets (paths are relative to the project or workspace root and appear under `/app`). To pack an npm package's CLI, pass `node_modules/<pkg>/bin/<cli>` directly.
- **Distribution layout & older Linux:** Keep `host/` and `link-kit/` beside `thinpack`, and distribute only the output executable. On older Linux systems below the GNU release's glibc minimum, the installer selects the static musl release automatically.

## How it compares

On Linux x86_64, `tsc` (`typescript@5.9.3`) packs to **5.20 MiB** versus **109.6 MiB** with Bun 1.4.4 `--compile` and **149.7 MiB** with Node.js 26.12.0 SEA — roughly **21×** and **29×** smaller. Thinpack sizes are from the Debian 12 Size CI baseline (`aefe4cea`, post-0.8.6); startup, memory, and `tsc` timings are from the fresh 15-workload suite at `aefe4cea` in [Benchmarks](docs/benchmarks.md) (`tests/apps/`); Bun/Node SEA sizes are the v0.5.0 reference. Lower is better; `@yao-pkg/pkg` is shown for ecosystem context and was not measured here.

| | Thinpack `main` (post-0.8.6) | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| Runtime | QuickJS-NG (interpreter) | Bun (JavaScriptCore) | Node.js (V8) | Node.js (V8; patched or stock SEA) |
| Stdlib & Wasm | On-demand link-time stdlib; WAMR embedded only on `WebAssembly` use | Full monolithic runtime | Full monolithic runtime | Full monolithic runtime |
| Hello / `tsc` size | **2.62 / 5.20 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | Full Node binary (not measured) |
| Hello wall time (cold / warm `.qbc`) | 6.9 ms / **3.4 ms** | 3.7 ms | 14.7 ms | not measured |
| Median peak RSS (15 workloads) | **8.1 MiB** | 31.4 MiB | 52.1 MiB | not measured |
| `tsc` wall time | 3.27 s | **0.43 s** | 0.45 s | not measured |
| Node.js compatibility | Broad subset; gaps documented | High; some APIs differ | Full Node.js runtime | Full Node.js (standard or SEA) |
| ESM, `import.meta`, TypeScript | Per-file boundaries preserved; strip-only `.ts`/`.mts`/`.cts` | Bundled; some CLIs need entry tweaks | Restricted in measured CJS-blob setup | ESM transformed + polyfills; SEA for modern ESM |
| Native addons | Node-API bridge (Linux verified); no legacy V8/NAN | Partial N-API | Full Node.js support | Supported |
| Cross-compiling | Yes (`--target` + target link kit) | Yes (`--target`) | Per-target build | Yes (`--targets`) |

**When to choose Thinpack:** Pure-JS/TS CLIs, linters, formatters, and code generators shipped as standalone downloads where 2–11 MiB binary size and low memory matter more than JIT throughput (across 15 workloads, Thinpack starts 2.1× faster cold — 4.3× with warm `.qbc` bytecode cache — uses 6.4× less median peak memory than Node.js 26, and hits 0.80× Node.js on the 13-workload in-process work geomean, while compute-heavy JS is slower because QuickJS has no JIT). npm CLIs that delegate to external platform binaries (such as `typescript@7.x`) cannot be packed as self-contained JS executables.

**When to choose another tool:** Pick **Bun `--compile`** or **Node.js SEA** for compute-heavy JS or the fastest possible cold start, and **`@yao-pkg/pkg`** (or Node.js SEA) when you need legacy V8/NAN addons or verified native addons outside Linux. Always verify key commands on every platform you ship.

## Documentation

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Usage, CLI flags, built-in modules, and app recipes](docs/reference.md)
- [Link kits and cross-compiling](docs/link-kit.md)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Benchmarks and methodology](docs/benchmarks.md)
- [Known limits](docs/reference.md#known-limits) and [compatibility gaps](docs/gaps.md)
- [MIT license](LICENSE)
