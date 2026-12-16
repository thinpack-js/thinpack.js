<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center">Pack a Node.js program into a single executable. No separate Node.js, Bun, or npm install is needed to run it.</p>

<p align="center"><b>English</b> | <a href="README.zh-CN.md">简体中文</a> | <a href="https://thinpack.dev">Website &amp; Interactive Benchmarks</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev"><img src="https://img.shields.io/badge/website-thinpack.dev-0f172a" alt="Website"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.5.svg" alt="Thinpack.js v0.5 vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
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

Both print `Hello from Thinpack!`. Replace `hello.js` with your app's entry point. Pack on
the target OS and architecture, keep Thinpack beside its link kit, and distribute the
output executable.

A release includes a [link kit](docs/link-kit.md) for its target and JavaScript engine.
Plain `thinpack pack` links the built-ins your app uses. Linux GNU releases specify a
glibc minimum, and the installer selects the static QuickJS release on older Linux systems.

On a cache miss, the first pack can spend around a minute linking, even for Hello World. Compatible runtime builds are cached locally, keyed by target platform and derived built-in capability set, so apps with different capability sets link and cache separate runtimes. A cache hit avoids relinking on Linux, but Thinpack still analyzes and compresses the app. Packing with the shipped link kit does not require installing Rust or Cargo.

## Size and compatibility

With the shipped Linux x64 GNU QuickJS kit, the single-line hello fixture packs to
**2.20 MiB** (2,306,865 bytes), including the runtime. The pinned pure-JavaScript TypeScript
5.9.3 CLI (`tsc`) packs to **4.55 MiB**; npm CLIs that delegate to external platform binaries,
such as the `typescript@7.x` native wrapper, cannot be packed as self-contained JavaScript
executables. In the Linux x64 comparison, Bun 1.4.4 `--compile` packages the same
`tsc` release at **109.6 MiB** and Node.js 26.12.0 SEA at **149.7 MiB**. Across a
15-workload suite Thinpack used about 6× less median peak memory and started 2.7× faster
than Node.js 26; compute-heavy workloads are slower (`tsc` took 3.34 s versus 0.44 s, and
in-process work was 1.35× slower by geometric mean). [Benchmark fixtures and methods](docs/benchmarks.md)

Thinpack supports many Node.js APIs, but it is not a drop-in replacement for Node.js. It loads Linux Node-API addons from a host path or packed payload (see [Native addons](docs/reference.md#native-addons)); legacy V8/NAN addons and auto-discovered native libraries are not supported. Use `--include <path>` to package extra files, directories, or computed local imports; paths are relative to the project root (for example, `--include node_modules/some-package`). To pack an installed package's CLI entry, pass its bin script directly: `thinpack pack node_modules/<pkg>/bin/<cli> -o <out>`. A config file that selects a package, such as Babel's `.babelrc`, must be included too; the packed copy lives under `/app`, not in the working directory. See the [Babel example](docs/reference.md#commands). Verify important commands on every platform you ship.

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Downloads, backend options, and CLI flags](docs/reference.md)
- [Node.js compatibility limits](docs/reference.md#known-limits)
- [Benchmarks and methodology](docs/benchmarks.md)
- [MIT license](LICENSE)
