<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js 标志" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>把你现有的 Node.js 或 TypeScript CLI 打包成 2.6–5.2 MiB 的单文件可执行程序。</b><br>无需用 Rust 重写 · 覆盖 7 个目标平台 · 运行时无需安装 Node.js、Bun 或 npm。</p>

<p align="center"><a href="README.md">English</a> | <b>简体中文</b> | <a href="https://thinpack.dev/zh">官网与交互式跑分</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="https://www.npmjs.com/package/thinpack"><img src="https://img.shields.io/npm/v/thinpack?color=cb3837" alt="npm"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev/zh"><img src="https://img.shields.io/badge/%E5%AE%98%E7%BD%91-thinpack.dev%2Fzh-0f172a" alt="中文官网"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/zh">
    <img src="docs/assets/benchmark-v0.8.7.svg" alt="Thinpack.js v0.8.7 与 Node.js、Bun 在 Linux x86_64 下的单文件体积与运行时性能对比" width="900">
  </a>
</p>

## 真实 npm CLI 打包体积对比

Thinpack 不再为每个小工具捆绑 104–158 MiB 的完整运行时，而是通过 `oxc` 静态分析依赖图，在链接期**只编入程序实际用到的 Node.js 标准库模块**，产出极小的 QuickJS-NG 单文件可执行程序。

以下为 Linux x86_64 实测数据，基于 [`tests/apps/`](tests/apps/) 中的固定样本（Thinpack：`v0.8.7` Debian 12 Size CI 基线 `aefe4cea`；Bun 1.4.4 `--compile` 与 Node.js 26.12.0 SEA：沿用 [基准测试文档（英文）](docs/benchmarks.md) 的 `v0.5.0` 参考数据），数值越低越好：

| 打包后的 CLI | Thinpack | gzip | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA |
| --- | ---: | ---: | ---: | ---: |
| Hello World | **2.62 MiB** | 1.40 MiB | 104.07 MiB | 143.50 MiB |
| `js-yaml@5.5.0` | **3.00 MiB** | 1.67 MiB | 104.29 MiB | 143.69 MiB |
| `terser@5.51.3` | **3.31 MiB** | 1.92 MiB | 105.38 MiB | 144.88 MiB |
| `eslint@10.15.0` | **5.13 MiB** | 3.12 MiB | 107.14 MiB | 147.19 MiB |
| `tsc` (`typescript@5.9.3`) | **5.20 MiB** | 3.30 MiB | 109.56 MiB | 149.69 MiB |
| `prettier@3.10.1` | **5.75 MiB** | 3.81 MiB | 110.04 MiB | 143.50 MiB |
| `pi-coding-agent@1.8.0` | **11.13 MiB** | 7.58 MiB | 115.90 MiB | 158.32 MiB |

在 [Benchmarks](docs/benchmarks.md) 的 15 项工作负载中：
- 体积比 Node.js SEA 小 **14–55 倍**，比 Bun `--compile` 小 **10–40 倍**（`tsc` 分别小 **29 倍** / **21 倍**）
- 峰值内存中位数比 Node.js 26 低 **6.4 倍**（**8.1 MiB** vs 52.1 MiB），比 Bun 低 **3.9 倍**（31.4 MiB）
- 冷启动比 Node.js 快 **2.1 倍**（**6.9 ms** vs 14.7 ms），热 `.qbc` 字节码缓存下快 **4.3 倍**（**3.4 ms**，快于 Bun 的 3.7 ms）

## 快速开始

**直接用 `npx` 一行体验**（支持 macOS / Linux / Windows x64，自动下载并校验对应平台发布包，无需安装 Rust 或 Cargo）：

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

首次运行会下载对应平台的发布包（Linux x64 约 105 MiB）并在本地缓存 CLI、链接器与链接套件（约 330 MiB）；对外分发只需打包产出的单个可执行文件。

或全局安装：

```sh
npm install -g thinpack
# 或通过 Homebrew（macOS / Linux）
brew install thinpack-js/tap/thinpack
```

<details>
<summary>不通过 npm 安装（Shell 脚本 / Windows 压缩包）</summary>

**macOS 或 Linux：**

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

**Windows x64**：下载并解压[最新 Release 压缩包](https://github.com/thinpack-js/thinpack.js/releases/latest)，在解压目录运行：

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

</details>

**直接打包项目或已安装的 npm CLI：**

```sh
# 直接打包当前包目录（自动读取 thinpack.json、package.json#thinpack、bin 或 main）：
thinpack pack .

# 或直接打包已安装的 npm CLI：
thinpack pack node_modules/js-yaml/bin/js-yaml.mjs -o js-yaml
```

**一台主机交叉打包 7 个目标平台**（Linux `x64`/`arm64` GNU 与静态 musl、macOS `arm64`/`x64`、Windows `x64`）：

```sh
thinpack pack app.js --target darwin-arm64 -o app-macos
```

缺失的目标独立链接套件会自动下载并做 SHA-256 校验后写入本地缓存；也可使用 `thinpack target {list,add,remove}` 显式管理，或在离线环境传入 `--link-kit <dir> --offline`（详见 [docs/link-kit.md](docs/link-kit.md)）。

**用 GitHub Actions 在打 tag 时自动发布全平台二进制**（支持原生矩阵，也支持单 Linux Runner 传 `target:` 交叉打包）：

```yaml
- uses: thinpack-js/thinpack.js@d22c63caa27ad56c39941ef7d0bae7ecd7f2ae3d # v0.8.12
  id: pack
  with:
    version: v0.8.12
    entry: src/cli.js
    name: my-cli
```

完整原生与交叉打包工作流示例见 [docs/github-actions.md](docs/github-actions.md)。

> **提示：** 请保持 `host/` 与 `link-kit/` 位于 `thinpack` 同级目录（对外分发只需单个输出可执行文件）。首次为某个 `(目标平台, 能力集合)` 组合链接可能耗时约一分钟；命中本地缓存后，**Linux、macOS 与 Windows 均可跳过链接**（macOS 缓存已链接的 Mach-O 模板，复打包时以纯 Rust 注入 payload 并做 SHA-256 ad-hoc 签名）。`thinpack run` 会复用共享开发运行时以跳过编辑-运行循环中的重复链接；可用 `thinpack cache {info,prune,clean}` 查看与清理缓存。在 Linux 上，Shell 安装脚本、npm 启动器与 Homebrew 公式均优先安装 GNU 构建（`glibc >= 2.36`），旧版或非 glibc 主机自动回退到静态 musl 构建（静态 musl 不支持 `--target` 交叉打包、WebAssembly 及 `.node` 原生扩展）。

## 核心特性

- **链接期按需裁剪标准库：** `oxc` 静态分析模块依赖图，精确推导能力集合；使用随包附带的[链接套件（Link Kit）](docs/link-kit.md)与 `lld` 仅链接实际用到的内置模块（`fs`、`crypto`、`http`、`tls`、`zlib`、`sqlite`、`worker_threads` 等）。
- **重型引擎不用即零开销（`WebAssembly` / OXC `ts_strip` / `fetch` / `encoding`）：**
  - **WebAssembly（WAMR 2.4.6）：** 不链接进基础运行时，仅在引用 `WebAssembly`（或传入 `--with wasm`）时随包嵌入并按需加载，不用增加 0 字节*（静态 musl 不支持 `dlopen`）*。
  - **TypeScript 类型擦除（OXC）：** `.ts`/`.mts`/`.cts` 在打包期按 Node.js strip-only 语义原地擦除，除非显式调用 `module.stripTypeScriptTypes`（或 `--with ts_strip`），否则运行时不携带类型擦除器。
  - **`fetch` / `WebSocket`（undici）与传统字符集 `encoding`（`encoding_rs`）：** 仅在被引用时打入。
- **保留真实 Node.js 模块语义：** 在只读 `/__thinpack__` 虚拟文件系统内保留逐文件 ESM/CJS 边界与 `import.meta`，开箱支持 strip-only TypeScript（仅可擦除类型且需显式 `.ts` 扩展名），并提供 Node-API（`.node`）原生扩展桥接（Linux 运行时已验证）。
- **可配置、可查看与可定制：** 支持 `thinpack.json` 与 `package.json#thinpack` 配置，用 `--list-capabilities` 查看能力来源，用 `--with` / `--without` 手动增减，用 `--include <path|glob>` 打入运行时动态拼接的资源文件。

## 取舍与适用边界

Thinpack 面向分发**纯 JS/TS 命令行工具、linter、格式化器与代码生成器**，**不是** Node.js 的直接替代品。

| | Thinpack（`v0.8.7` 数据） | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| 运行时 | QuickJS-NG（解释器） | Bun（JavaScriptCore） | Node.js（V8） | Node.js（V8） |
| Hello / `tsc` 体积 | **2.62 / 5.20 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | 完整 Node 二进制（未测量） |
| Hello 启动（冷 / 热 `.qbc`） | 6.9 ms / **3.4 ms** | 3.7 ms | 14.7 ms | 未测量 |
| 峰值内存中位数（15 项工作负载） | **8.1 MiB** | 31.4 MiB | 52.1 MiB | 未测量 |
| `tsc` 耗时 | 3.27 s | **0.43 s** | 0.45 s | 未测量 |
| Node.js 兼容性 | 覆盖广泛；[差异清单](docs/gaps.md) | 较高；部分 API 有差异 | 完整 Node.js 运行时 | 完整 Node.js |
| 原生扩展 | Node-API 桥接（Linux 已验证）；不支持 V8/NAN | 部分 N-API | 完整 Node.js 支持 | 支持 |
| 交叉编译 | 支持（7 平台自动拉取链接套件） | 支持（`--target`） | 按目标平台构建 | 支持（`--targets`） |

- **Strip-only TypeScript 适用范围：** 直接输入 `.ts`/`.mts`/`.cts` 遵循 Node.js strip-only 模式——仅支持可擦除类型语法且相对导入必须写明磁盘上的 `.ts`/`.mts`/`.cts` 扩展名（不支持 `enum`、`namespace`、参数属性、`.tsx`/`.jsx` 或 `NodeNext` `.js` → `.ts` 映射）。完整 TypeScript 项目请先用 `tsc`、`esbuild` 或 `tsdown` 预编译，再打包产出的 JS 入口。
- **大型多文件 CLI 建议先预打包：** 首页冷启动数据（冷启 `6.9 ms` / 热 `.qbc` `3.4 ms`）基于紧凑入口；包含 100+ 未合并文件的多文件 CLI 在冷启动时会承担逐文件解析开销。推荐在执行 `thinpack pack` 前先用 `esbuild`、`rolldown` 或 `tsdown` 预打包，以兼顾快速启动与更小体积。
- **解释器与正则性能画像：** QuickJS-NG **没有 JIT** 且采用回溯式正则引擎，重计算 JS（如 `tsc` 基准 `3.27 s` vs `0.45 s` / `0.43 s`）及正则/解析器密集型任务（如 `marked.parse()`）在热点循环中可能明显慢于 V8/JSC（10–75 倍）；尽管 13 项进程内工作负载的几何均值为 Node.js 26 的 `0.80×`，且单文件体积与峰值内存优势显著。
- 依赖外部平台二进制的 npm CLI（如 `typescript@7.x`）无法打包为自包含 JS 可执行文件。
- 重计算或重正则吞吐请选 **Bun `--compile`** / **Node.js SEA**；依赖旧版 V8/NAN 或非 Linux 原生扩展请选 **`@yao-pkg/pkg`**（或 Node.js SEA）。

## 文档导航

- [官网、交互式基准对比与架构说明](https://thinpack.dev/zh)
- [使用手册、命令行参数、内置模块与常见应用示例（英文）](docs/reference.md)
- [链接套件与交叉编译说明（英文）](docs/link-kit.md)
- [用 GitHub Actions 发布你的应用（英文）](docs/github-actions.md)
- [基准测试与测量方法（英文）](docs/benchmarks.md)
- [已知限制（英文）](docs/reference.md#known-limits) 与 [兼容性差异清单（英文）](docs/gaps.md)
- [分发与启动器模板（`npm/thinpack`、Homebrew）](npm/thinpack/README.md)
- [MIT 许可证](LICENSE)
