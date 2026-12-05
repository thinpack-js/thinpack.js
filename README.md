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
    <img src="docs/assets/benchmark-size.svg" alt="Standalone executable size comparison: Thinpack.js vs Bun --compile vs Node SEA on Linux x86_64" width="820">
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

Both print `Hello from Thinpack!`. Replace `hello.js` with your app's entry point. Pack for the target OS and architecture. Keep `thinpack` and its runtime template together on the build machine; ship just the output executable.

The quick start uses the prebuilt template, which carries all 43 built-ins. With the v0.3.1 QuickJS archives, `hello` is about 11.36 MiB on Linux x64 and about 9.43 MiB on macOS arm64. The 4.03 MiB result below is not what the installer produces: it comes from `--rebuild`, which compiles a runtime for only the built-ins this app uses. That needs a matching source checkout, Rust 1.99.1 (pinned by `rust-toolchain.toml`), a C toolchain and CMake. It downloads no source automatically, and the first build takes minutes:

```sh
git clone https://github.com/thinpack-js/thinpack.js.git
git -C thinpack.js checkout v0.3.1  # the version printed by thinpack --version
"$HOME/.local/bin/thinpack" pack hello.js -o hello-trimmed --rebuild --source thinpack.js
```

## Size and compatibility

A single-line `console.log("hello")` packs to **4.03 MiB** (4,230,361 bytes) on [Linux x64 CI](https://github.com/thinpack-js/thinpack.js/actions/runs/45758437086) with QuickJS and `--rebuild`. This is the standalone executable, including the runtime.

In a [Linux x64 benchmark](docs/benchmarks.md), `tsc` packed to **9.0 MiB** with Thinpack and **109.6 MiB** with Bun `--compile`. Thinpack used QuickJS with `--rebuild` to link only the needed built-ins. The prebuilt template is larger, and QuickJS can trade startup speed for size.

Thinpack supports many Node.js APIs, but it is not a drop-in replacement for Node.js. It does not load native Node addons. Use `--include <path>` to package extra files or computed local imports; paths are relative to the project root. A config file that selects a package, such as Babel's `.babelrc`, must be included too; the packed copy lives under `/app`, not in the working directory. See the [Babel example](docs/reference.md#commands). Verify important commands on every platform you ship.

- [Website, interactive benchmarks, and architecture overview](https://thinpack.dev)
- [Release your app with GitHub Actions](docs/github-actions.md)
- [Downloads, backend options, and CLI flags](docs/reference.md)
- [Node.js compatibility limits](docs/reference.md#known-limits)
- [Benchmarks and methodology](docs/benchmarks.md)
- [MIT license](LICENSE)
