<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Pack a Node.js program into a single executable: Hello World in 2.22 MiB, TypeScript's <code>tsc</code> in 4.62 MiB — with no Node.js, Bun, or npm install needed to run it.</b></p>

<p align="center"><b>English</b> | <a href="README.zh-CN.md">简体中文</a> | <a href="https://thinpack.dev">Website &amp; Interactive Benchmarks</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev"><img src="https://img.shields.io/badge/website-thinpack.dev-0f172a" alt="Website"></a>
</p>

<p align="center">
  On Linux x86_64, <code>tsc</code> packs to 4.62 MiB versus 109.6 MiB with Bun 1.4.4 <code>--compile</code>
  and 149.7 MiB with Node.js 26.12.0 SEA — about 24× and 32× smaller — while preserving per-file
  ESM/CJS and <code>import.meta</code> semantics. Startup and memory are lower than Node.js;
  compute-heavy JavaScript is slower (QuickJS, no JIT). Thinpack ships pure-JS/TS CLIs and developer
  tools; it is <b>not</b> a drop-in Node.js replacement.
  <a href="docs/benchmarks.md">Benchmarks</a> · <a href="docs/reference.md#known-limits">Known limits</a>
</p>

## Quick start

On macOS or Linux, run this in a new directory:

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

On Windows x64, extract the [matching release archive](https://github.com/thinpack-js/thinpack.js/releases/latest), then run this in the extracted directory:

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

Both print `Hello from Thinpack!`. Replace `hello.js` with your app's entry point. By default
Thinpack packs for the host; pass `--target <triple>` with a target link kit to cross-pack for
another supported platform (see [Cross-compiling](docs/reference.md#cross-compiling)). Keep
Thinpack beside its host linker tool and link kit, and distribute the output executable.

A release includes a [link kit](docs/link-kit.md) for its target and JavaScript engine.
Plain `thinpack pack` links the built-ins your app uses. Linux GNU releases specify a
glibc minimum, and the installer selects the static QuickJS release on older Linux systems.

On a cache miss, the first pack can spend around a minute linking, even for Hello World. Compatible runtime builds are cached locally, keyed by target platform and derived built-in capability set, so apps with different capability sets link and cache separate runtimes. A cache hit avoids relinking on Linux, but Thinpack still analyzes and compresses the app. Packing with the shipped link kit does not require installing Rust or Cargo.

## How it compares

Thinpack sizes are from the current size baseline; Bun/Node SEA sizes and all startup,
memory, and `tsc` timings are from the v0.5 15-workload suite in
[Benchmarks](docs/benchmarks.md). All were measured on Linux x86_64 with the pinned fixtures
in [`tests/apps/`](tests/apps). Lower is better for size, startup, memory, and `tsc` time.
`@yao-pkg/pkg` is included for ecosystem context and was not measured in this repository.

| | Thinpack 0.8.1 | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| Runtime | QuickJS-NG (interpreter) | Bun (JavaScriptCore) | Node.js (V8) | Node.js (V8; patched or stock SEA) |
| Hello / `tsc` size | **2.45 / 4.92 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | Full Node binary (not measured here) |
| Hello wall time | 6.0 ms | 3.1 ms | 16.0 ms | not measured |
| Median peak RSS (15 workloads) | **8.8 MiB** | 26.4 MiB | 52.5 MiB | not measured |
| `tsc` wall time | 3.34 s | 0.43 s | 0.44 s | not measured |
| Node.js compatibility | Broad subset; gaps documented | High; some APIs differ | Full Node.js runtime | Full Node.js (standard or SEA mode) |
| ESM, `import.meta`, TypeScript | Per-file boundaries preserved; strip-only `.ts`/`.mts`/`.cts` | Bundled; some CLIs need entry tweaks | Restricted in the measured CJS-blob setup | ESM transformed with `import.meta` polyfills; SEA mode for modern ESM |
| Native addons | Node-API bridge (Linux verified); no legacy V8/NAN | Partial N-API | Node.js runtime support | Supported |
| Cross-compiling | Yes with `--target` and a target link kit (LLD kits; musl native-only) | Yes (`--target`) | Per-target build | Yes (`--targets`) |

Choose Thinpack for pure-JS/TS CLIs, linters, formatters, and code generators distributed
as downloads where 2–10 MiB matters more than JIT speed. Choose another tool when your app
needs legacy V8/NAN addons or native addons outside Linux (`@yao-pkg/pkg`), compute-heavy
JavaScript or the fastest possible cold start (Bun `--compile` or Node.js SEA), or
cross-compilation to static musl from a non-musl host (Bun `--compile` or `@yao-pkg/pkg`).

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.8.1.svg" alt="Thinpack.js v0.8.1 vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
</p>

## Size and compatibility

With the shipped Linux x64 GNU QuickJS kit, the single-line hello fixture packs to
**2.45 MiB** (2,572,993 bytes), including the runtime. The pinned pure-JavaScript TypeScript
5.9.3 CLI (`tsc`) packs to **4.92 MiB**; npm CLIs that delegate to external platform binaries,
such as the `typescript@7.x` native wrapper, cannot be packed as self-contained JavaScript
executables. Across a 15-workload suite Thinpack used about 6× less median peak memory and
started 2.7× faster than Node.js 26; compute-heavy workloads are slower (`tsc` took 3.34 s
versus 0.44 s, and in-process work was 1.35× slower by geometric mean).
[Benchmark fixtures and methods](docs/benchmarks.md)

Thinpack supports many Node.js APIs, but it is not a drop-in replacement for Node.js. It loads Node-API addons from a host path or packed payload (see [Native addons](docs/reference.md#native-addons)); Linux runtime loading is verified and macOS/Windows link kits export the bridge symbols, while legacy V8/NAN addons and auto-discovered native libraries are not supported. Use `--include <path>` to package extra files, directories, or computed local imports; paths are relative to the project root (for example, `--include node_modules/some-package`). In a workspace the project root is the workspace root, so hoisted dependencies pack; use `--root <path>` to choose a root explicitly. To pack an installed package's CLI entry, pass its bin script directly: `thinpack pack node_modules/<pkg>/bin/<cli> -o <out>`; without an enclosing project `package.json` or workspace declaration, the package's own directory is the project root. A config file that selects a package, such as Babel's `.babelrc`, must be included too; the packed copy lives under `/app`, not in the working directory. See the [Babel example](docs/reference.md#commands). Verify important commands on every platform you ship.

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Downloads, backend options, and CLI flags](docs/reference.md)
- [Node.js compatibility limits](docs/reference.md#known-limits)
- [Benchmarks and methodology](docs/benchmarks.md)
- [MIT license](LICENSE)
