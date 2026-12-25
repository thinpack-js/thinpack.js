<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Ship your Node.js or TypeScript CLI as a 2.6–5.2 MiB single executable.</b><br>Zero Rust rewrite. 7 target platforms. No Node.js, Bun, or npm needed to run it.</p>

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
    <img src="docs/assets/benchmark-v0.8.7.svg" alt="Thinpack.js v0.8.7 vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
</p>

## Real-world npm CLIs packed with Thinpack

Instead of shipping a full 104–158 MiB runtime with every CLI, Thinpack statically traces your dependency graph (`oxc`) and **links only the Node.js built-in modules your app actually uses** into a compact QuickJS-NG executable.

Measured on Linux x86_64 from the pinned fixtures in [`tests/apps/`](tests/apps/) (Thinpack: `v0.8.7` Debian 12 Size CI baseline `aefe4cea`; Bun 1.4.4 `--compile` and Node.js 26.12.0 SEA: `v0.5.0` reference in [Benchmarks](docs/benchmarks.md)). Smaller is better.

| Packed CLI | Thinpack | gzip | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA |
| --- | ---: | ---: | ---: | ---: |
| Hello World | **2.62 MiB** | 1.40 MiB | 104.07 MiB | 143.50 MiB |
| `js-yaml@5.5.0` | **3.00 MiB** | 1.67 MiB | 104.29 MiB | 143.69 MiB |
| `terser@5.51.3` | **3.31 MiB** | 1.92 MiB | 105.38 MiB | 144.88 MiB |
| `eslint@10.15.0` | **5.13 MiB** | 3.12 MiB | 107.14 MiB | 147.19 MiB |
| `tsc` (`typescript@5.9.3`) | **5.20 MiB** | 3.30 MiB | 109.56 MiB | 149.69 MiB |
| `prettier@3.10.1` | **5.75 MiB** | 3.81 MiB | 110.04 MiB | 143.50 MiB |
| `pi-coding-agent@1.8.0` | **11.13 MiB** | 7.58 MiB | 115.90 MiB | 158.32 MiB |

Across the 15-workload suite in [Benchmarks](docs/benchmarks.md):
- **14–55× smaller** than Node.js SEA and **10–40× smaller** than Bun `--compile` (`tsc` is **29×** and **21×** smaller)
- **6.4× less median peak memory** than Node.js 26 (**8.1 MiB** vs 52.1 MiB) and **3.9× less** than Bun (31.4 MiB)
- **2.1× faster cold startup** than Node.js (**6.9 ms** vs 14.7 ms), **4.3× faster** with warm `.qbc` bytecode cache (**3.4 ms**, faster than Bun's 3.7 ms)

## Quick start

**Try it immediately with `npx`** (macOS, Linux, or Windows x64 — downloads and verifies the matching release binary automatically, no Rust or Cargo required):

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

The first run downloads the release archive (~105 MiB on Linux x64) and caches the CLI, linker, and link kit (~330 MiB); only the packed executable is distributed.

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

**Pack an npm CLI directly:**

```sh
thinpack pack node_modules/js-yaml/bin/js-yaml.mjs -o js-yaml
```

**Cross-pack for 7 targets from one machine** (`linux-{x64,arm64}` GNU & static musl, `darwin-{arm64,x64}`, `windows-x64`):

```sh
thinpack pack app.js --target aarch64-apple-darwin --link-kit /path/to/link-kit -o app-macos
```

Extract the target platform's [release archive](https://github.com/thinpack-js/thinpack.js/releases/latest) and pass its `link-kit` directory to `--link-kit` (see [docs/link-kit.md](docs/link-kit.md)).

**Release all platforms on every tag with GitHub Actions:**

```yaml
- uses: thinpack-js/thinpack.js@8db01383212d21b031ff94bf33462b4e3adb4c83 # v0.8.10
  id: pack
  with:
    version: v0.8.10
    entry: src/cli.js
    name: my-cli
```

See the full release workflow in [docs/github-actions.md](docs/github-actions.md).

> **Note:** Keep `host/` and `link-kit/` beside `thinpack` (distribute only the output executable). A cache miss for a new `(target, capability set)` can spend around a minute linking; repeat packs hit the local cache and skip relinking. On older Linux systems below the GNU glibc minimum, the installer selects the static musl build automatically.

## Why Thinpack

- **Link-time Node.js stdlib tree-shaking:** `oxc` traces your module graph and computes the exact capability set. Using the bundled [link kit](docs/link-kit.md) and `lld`, `thinpack pack` links only the built-in modules you use (`fs`, `crypto`, `http`, `tls`, `zlib`, `sqlite`, `worker_threads`, …).
- **Zero-cost heavy engines (`WebAssembly`, SWC, `fetch`):**
  - **WebAssembly (WAMR 2.4.6):** Never linked into the base runtime; embedded and dynamically loaded only when your app uses `WebAssembly` (or `--with wasm`), adding 0 bytes otherwise *(unsupported on static musl)*.
  - **TypeScript stripping (SWC):** `.ts`/`.mts`/`.cts` types are stripped at pack time; runtime SWC stays out unless you call `module.stripTypeScriptTypes`.
  - **`fetch` / `WebSocket` (undici):** Included only when referenced.
- **Real Node.js module semantics:** Preserves per-file ESM/CJS boundaries and `import.meta` inside a read-only `/app` virtual filesystem, runs strip-only TypeScript out of the box, and bridges Node-API (`.node`) addons (Linux runtime verified).
- **Inspect and customize:** Use `--list-capabilities <entry>` to see selected modules, `--with` / `--without` to override them, and `--include <path>` for runtime-computed assets.

## Trade-offs & when to choose another tool

Thinpack is built for shipping **pure-JS/TS CLIs, linters, formatters, and developer tools** — it is **not** a drop-in Node.js replacement.

| | Thinpack (`v0.8.7` data) | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| Runtime | QuickJS-NG (interpreter) | Bun (JavaScriptCore) | Node.js (V8) | Node.js (V8) |
| Hello / `tsc` size | **2.62 / 5.20 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | Full Node binary (not measured) |
| Hello startup (cold / warm `.qbc`) | 6.9 ms / **3.4 ms** | 3.7 ms | 14.7 ms | not measured |
| Median peak RSS (15 workloads) | **8.1 MiB** | 31.4 MiB | 52.1 MiB | not measured |
| `tsc` wall time | 3.27 s | **0.43 s** | 0.45 s | not measured |
| Node.js compatibility | Broad subset; [gaps documented](docs/gaps.md) | High; some APIs differ | Full Node.js runtime | Full Node.js |
| Native addons | Node-API bridge (Linux verified); no V8/NAN | Partial N-API | Full Node.js support | Supported |
| Cross-compiling | Yes (7 targets via link kit) | Yes (`--target`) | Per-target build | Yes (`--targets`) |

- Because QuickJS-NG has **no JIT**, compute-heavy JavaScript (like running `tsc` over a large project) is slower than V8/JSC (3.27 s vs 0.45 s / 0.43 s on the `tsc` benchmark), while the 13-workload in-process work geomean is `0.80×` Node.js.
- npm CLIs that delegate to external platform binaries (such as `typescript@7.x`) cannot be packed as self-contained JS executables.
- Pick **Bun `--compile`** or **Node.js SEA** for compute-heavy JS or the fastest raw JIT throughput, and **`@yao-pkg/pkg`** (or Node.js SEA) for legacy V8/NAN addons or verified native addons outside Linux.

## Documentation

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Usage, CLI flags, built-in modules, and app recipes](docs/reference.md)
- [Link kits and cross-compiling](docs/link-kit.md)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Benchmarks and methodology](docs/benchmarks.md)
- [Known limits](docs/reference.md#known-limits) and [compatibility gaps](docs/gaps.md)
- [Packaging & launcher templates (`npm/thinpack`, Homebrew)](npm/thinpack/README.md)
- [MIT license](LICENSE)
