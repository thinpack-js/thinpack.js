<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>Ship your Node.js CLI as a 2.4–5.5 MiB single executable.</b><br>No Rust rewrite. 7 target platforms. No Node.js, Bun, or npm needed to run it.</p>

<p align="center"><b>English</b> | <a href="README.zh-CN.md">简体中文</a> | <a href="https://thinpack.dev">Website &amp; Benchmarks</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="https://www.npmjs.com/package/thinpack"><img src="https://img.shields.io/npm/v/thinpack?color=cb3837" alt="npm"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.8.13.svg" alt="Thinpack.js v0.8.13 vs Node.js and Bun: executable size and runtime performance on Linux x86_64" width="900">
  </a>
</p>

Thinpack traces your JavaScript dependency graph and links **only the Node.js built-ins your app uses** into a compact QuickJS-NG executable.

| Packed CLI (Linux x86_64, `--compression max`) | Thinpack `v0.8.17` | Node.js SEA | Bun `--compile` |
| --- | ---: | ---: | ---: |
| Hello World | **2.44 MiB** | 143.5 MiB | 104.1 MiB |
| `eslint@10.15.0` | **5.40 MiB** | — | — |
| `tsc` (`typescript@5.9.3`) | **5.45 MiB** | 149.7 MiB | 109.6 MiB |
| `prettier@3.10.1` | **6.15 MiB** | — | — |

Median peak RSS is **7.4 MiB** (Node.js: 52.3 MiB) and cold start is **8.1 ms** (Node.js: 15.1 ms). Node.js SEA and Bun sizes come from the `v0.5.0` reference run. See [Benchmarks](docs/benchmarks.md) for methodology and the full table.

## Quick start

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

Install with `npm install -g thinpack`, `brew install thinpack-js/tap/thinpack`, or:

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
```

On Windows, extract the [latest release](https://github.com/thinpack-js/thinpack.js/releases/latest) and run `thinpack.exe`.

## Usage

```sh
thinpack pack .                                      # the current package (thinpack.json, bin, or main)
thinpack pack node_modules/js-yaml/bin/js-yaml.mjs   # an installed npm CLI
thinpack pack app.js --target darwin-arm64 -o app    # cross-pack: linux-{x64,arm64}[-musl], darwin-{arm64,x64}, windows-x64
thinpack trace app.js -- --some-flag                 # record dynamically loaded modules, assets, and built-ins
thinpack pack app.js --trace-file thinpack.trace.json
```

Release every platform from GitHub Actions:

```yaml
- uses: thinpack-js/thinpack.js@a11bb1e56928d4a4e4370573d10ce7fe6733bfce # v0.8.17
  with:
    version: v0.8.17
    entry: src/cli.js
    name: my-cli
```

## Highlights

- **Link-time tree-shaking of the Node.js stdlib.** `oxc` finds the built-ins you use (`fs`, `crypto`, `http`, `zlib`, `sqlite`, …), and `lld` links just those in milliseconds. `--full` links everything.
- **Optional engines cost zero bytes unless used:** WebAssembly (WAMR), native `fetch`, `WebSocket`, `Intl`, Node-API addons.
- **Real Node.js module semantics:** per-file ESM/CJS, `import.meta`, and pnpm/monorepo symlinks inside a read-only `/__thinpack__` filesystem. Bytecode is precompiled, so startup writes nothing to disk.
- **Inspectable:** `--list-files`, `--list-capabilities`, `--explain <query>`, `thinpack trace`, and `thinpack run --check-pack`.

## Trade-offs

- **QuickJS-NG has no JIT.** CPU-bound work is much slower than in V8 (`tsc` runs about 9× slower). Thinpack suits short-lived CLIs and developer tools.
- **TypeScript is strip-only** (`.ts`/`.mts`/`.cts`, erasable syntax). Compile anything else to JS first.
- **Node.js compatibility is broad but not complete.** See the [gaps](docs/gaps.md). `Intl` ships compact CLDR data for major locales only.
- **Native addons** work through Node-API (verified on Linux). V8/NAN addons are not supported.

If you need JIT throughput, full ICU, or V8 addons, use Bun `--compile` or Node.js SEA.

## Documentation

[Reference](docs/reference.md) · [Link kits & cross-compiling](docs/link-kit.md) · [GitHub Actions](docs/github-actions.md) · [Benchmarks](docs/benchmarks.md) · [Compatibility gaps](docs/gaps.md) · [MIT license](LICENSE)
