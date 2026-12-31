<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js logo" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>把你的 Node.js CLI 打包成 2.4–5.5 MiB 的单文件可执行程序。</b><br>无需用 Rust 重写 · 7 个目标平台 · 运行时无需 Node.js、Bun 或 npm。</p>

<p align="center"><a href="README.md">English</a> | <b>简体中文</b> | <a href="https://thinpack.dev/zh">官网与跑分</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="https://www.npmjs.com/package/thinpack"><img src="https://img.shields.io/npm/v/thinpack?color=cb3837" alt="npm"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/benchmarks">
    <img src="docs/assets/benchmark-v0.8.13.svg" alt="Thinpack.js v0.8.13 与 Node.js、Bun 在 Linux x86_64 上的体积和运行性能对比" width="900">
  </a>
</p>

Thinpack 分析你的 JavaScript 依赖图，**只把应用实际用到的 Node.js 内置模块**链接进一个精简的 QuickJS-NG 可执行文件。

| 打包后的 CLI（Linux x86_64，`--compression max`） | Thinpack `v0.8.17` | Node.js SEA | Bun `--compile` |
| --- | ---: | ---: | ---: |
| Hello World | **2.44 MiB** | 143.5 MiB | 104.1 MiB |
| `eslint@10.15.0` | **5.40 MiB** | — | — |
| `tsc`（`typescript@5.9.3`） | **5.45 MiB** | 149.7 MiB | 109.6 MiB |
| `prettier@3.10.1` | **6.15 MiB** | — | — |

峰值内存中位数 **7.4 MiB**（Node.js：52.3 MiB），冷启动 **8.1 ms**（Node.js：15.1 ms）。Node.js SEA 与 Bun 的体积来自 `v0.5.0` 基准测试。测量方法和完整数据见 [Benchmarks](docs/benchmarks.md)。

## 快速开始

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

也可以用 `npm install -g thinpack`、`brew install thinpack-js/tap/thinpack` 安装，或运行：

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
```

Windows 用户请解压 [最新 Release](https://github.com/thinpack-js/thinpack.js/releases/latest) 后运行 `thinpack.exe`。

## 用法

```sh
thinpack pack .                                      # 打包当前包（thinpack.json、bin 或 main）
thinpack pack node_modules/js-yaml/bin/js-yaml.mjs   # 打包已安装的 npm CLI
thinpack pack app.js --target darwin-arm64 -o app    # 交叉打包：linux-{x64,arm64}[-musl]、darwin-{arm64,x64}、windows-x64
thinpack trace app.js -- --some-flag                 # 记录运行时动态加载的模块、资源和内置模块
thinpack pack app.js --trace-file thinpack.trace.json
```

用 GitHub Actions 发布全平台产物：

```yaml
- uses: thinpack-js/thinpack.js@a11bb1e56928d4a4e4370573d10ce7fe6733bfce # v0.8.17
  with:
    version: v0.8.17
    entry: src/cli.js
    name: my-cli
```

## 核心特性

- **链接期裁剪 Node.js 标准库**：`oxc` 找出你用到的内置模块（`fs`、`crypto`、`http`、`zlib`、`sqlite`……），由 `lld` 在毫秒级只链接这些模块。`--full` 则链接全部。
- **可选引擎不用就不占体积**：WebAssembly（WAMR）、原生 `fetch`、`WebSocket`、`Intl`、Node-API 扩展。
- **真实的 Node.js 模块语义**：在只读的 `/__thinpack__` 文件系统内保留逐文件 ESM/CJS、`import.meta` 与 pnpm/monorepo 符号链接。字节码在打包时预编译，启动时不写磁盘。
- **过程可检查**：`--list-files`、`--list-capabilities`、`--explain <query>`、`thinpack trace` 与 `thinpack run --check-pack`。

## 取舍

- **QuickJS-NG 没有 JIT**：CPU 密集型任务比 V8 慢很多（`tsc` 约慢 9 倍）。Thinpack 适合短时运行的 CLI 和开发工具。
- **TypeScript 仅剥离类型**（`.ts`/`.mts`/`.cts`，只接受可擦除语法）。其他写法请先编译为 JS。
- **Node.js 兼容覆盖广，但并不完整**，详见 [差异清单](docs/gaps.md)。`Intl` 只内置主要语言的精简 CLDR 数据。
- **原生扩展** 通过 Node-API 支持（已在 Linux 上验证），不支持 V8/NAN 扩展。

如果需要 JIT 性能、完整 ICU 或 V8 原生扩展，请使用 Bun `--compile` 或 Node.js SEA。

## 文档

[参考手册](docs/reference.md) · [链接套件与交叉编译](docs/link-kit.md) · [GitHub Actions](docs/github-actions.md) · [Benchmarks](docs/benchmarks.md) · [兼容性差异](docs/gaps.md) · [MIT 许可证](LICENSE)
