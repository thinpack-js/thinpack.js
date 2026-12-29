<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js 标志" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>把你现有的 Node.js CLI 打包成 2.4–5.5 MiB 的单文件可执行程序。</b><br>无需用 Rust 重写 · 覆盖 7 个目标平台 · 运行时无需安装 Node.js、Bun 或 npm。</p>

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
    <img src="docs/assets/benchmark-v0.8.13.svg" alt="Thinpack.js v0.8.13 与 Node.js、Bun 在 Linux x86_64 下的单文件体积与运行时性能对比" width="900">
  </a>
</p>

## 真实 npm CLI 打包体积对比

Thinpack 不再为每个小工具捆绑 104–158 MiB 的完整运行时，而是通过 `oxc` 静态分析 JavaScript 依赖图，在链接期**只编入程序实际用到的 Node.js 标准库模块**，产出极小的 QuickJS-NG 单文件可执行程序。

以下为 Linux x86_64 实测数据，基于 [`tests/apps/`](tests/apps/) 中的固定样本，使用 `thinpack pack --compression max` 打包（整体 Brotli 压缩、关闭打包期 `--precompile`；`Thinpack v0.8.17` Debian 12 Size CI 基线 `6c570e46`，记录于 [`tests/apps/baseline.toml`](tests/apps/baseline.toml)），数值越低越好：

| 打包后的 CLI | Thinpack `v0.8.17`（`--compression max`） | gzip | 默认打包（`balanced` + `--precompile`） |
| --- | ---: | ---: | ---: |
| Hello World | **2.44 MiB** | 1.39 MiB | 2.44 MiB |
| `js-yaml@5.5.0` | **2.98 MiB** | 1.82 MiB | 3.14 MiB |
| `terser@5.51.3` | **3.31 MiB** | 2.08 MiB | 4.40 MiB |
| `eslint@10.15.0` | **5.40 MiB** | 3.48 MiB | 7.18 MiB |
| `tsc` (`typescript@5.9.3`) | **5.45 MiB** | 3.62 MiB | 9.69 MiB |
| `prettier@3.10.1` | **6.15 MiB** | 4.17 MiB | 10.63 MiB |
| `pi-coding-agent@1.8.0` | **11.68 MiB** | 8.01 MiB | 19.32 MiB |

默认 `thinpack pack`（`--compression balanced` 且内嵌打包期 `--precompile` 字节码，实现零落盘冷启动）对小型 CLI 体积几乎无变化（Hello World 为 **2.44 MiB**），对大型 JS 包体积更大（`tsc`：**9.69 MiB**，对比 `--compression max` 的 **5.45 MiB**）。以下各项跨运行时对比均标注了对应打包模式与测量版本，详见 [基准测试文档（英文）](docs/benchmarks.md)：
- **单文件体积（`v0.8.17` `--compression max` CI 对比 `v0.5.0` 跨运行时参考）：** Thinpack `v0.8.17 --compression max`（`2.44–11.68 MiB`）相比 `v0.5.0` 同批次参考中的 Node.js `26.12.0` SEA（`143.50–158.32 MiB`）小 **14–59 倍**，比 Bun `1.4.4` `--compile`（`104.07–115.90 MiB`）小 **10–43 倍**（`tsc`：`--compression max` 为 **5.45 MiB**、默认 `--precompile` 为 **9.69 MiB**，对比 149.69 MiB / 109.56 MiB；[详情](docs/benchmarks.md#v050-cross-runtime-size-reference)）。Bun 与 Node.js SEA 单文件体积来自 `v0.5.0` 参考数据（未在 `v0.8.17` 重新测量）；上方对比图表为 `v0.8.13` 同批次实测。
- **峰值内存（默认 `thinpack pack`，`v0.8.13` `933657d5`，15 项工作负载同批次实测）：** 峰值内存中位数比 Node.js `26.12.0` 低 **7.0 倍**（**7.4 MiB** vs 52.3 MiB），比 Bun `1.4.4` 低 **4.3 倍**（31.8 MiB）。
- **启动耗时（`v0.8.13` `933657d5`，同批次实测）：** **默认 `thinpack pack`**（`balanced` + `--precompile`、零磁盘写入、关闭磁盘缓存）冷启动比 Node.js `26.12.0` 快 **1.9 倍**（**8.1 ms** vs 15.1 ms；Bun `1.4.4` 冷启动为 3.9 ms）；在单独启用 **`--bytecode-cache`** 的构建中，热磁盘 `.qbc` 缓存启动耗时降至 **3.5 ms**（比 Node.js 快 **4.4 倍**）。
- **计算吞吐取舍（默认 `thinpack pack`，`v0.8.13` `933657d5`，同批次实测）：** QuickJS-NG **没有 JIT**，持续 JS 计算慢于 V8/JSC（`tsc`：**4.08 s** vs Node.js `26.12.0` 的 **0.45 s**、Bun `1.4.4` 的 **0.44 s**，比 Node.js 慢 **9.0 倍**）。

## 快速开始

**直接用 `npx` 一行体验**（支持 macOS / Linux / Windows x64，自动下载并校验对应平台发布包，无需安装 Rust 或 Cargo）：

```sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
npx thinpack pack hello.js -o hello
./hello
```

首次运行会下载并缓存对应平台的发布包（包含 CLI、链接器与链接套件）；对外分发只需打包产出的单个可执行文件。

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
- uses: thinpack-js/thinpack.js@a11bb1e56928d4a4e4370573d10ce7fe6733bfce # v0.8.17
  id: pack
  with:
    version: v0.8.17
    entry: src/cli.js
    name: my-cli
```

完整原生与交叉打包工作流示例见 [docs/github-actions.md](docs/github-actions.md)。

> **提示：** 请保持 `host/` 与 `link-kit/` 位于 `thinpack` 同级目录（Shell 安装脚本会将解压后的发行包存放在 `${XDG_DATA_HOME:-~/.local/share}/thinpack`，仅在 `~/.local/bin/thinpack` 创建符号链接；对外分发只需打包产出的单个可执行文件）。预编译链接套件在 Linux GNU 上为新的 `(目标平台, 能力集合)` 组合做冷链接仅需毫秒级耗时（约 70–90 MiB 内存，使用 `lld --gc-sections --icf=safe`，无需打包期 LTO）；命中本地模板缓存（默认按 LRU 自动限制为 16 个模板 / 128 MiB）后，**Linux、macOS 与 Windows 均可完全跳过链接**（macOS 缓存已链接的 Mach-O 模板，复打包时以纯 Rust 注入 payload 并做 SHA-256 ad-hoc 签名）。传入 `thinpack pack --full` 可跳过静态能力裁剪、链接套件支持的全部能力（约 9.4 MiB 运行时，并与 `thinpack run` 共享模板缓存）以消除 `run`/`pack` 差异。打包产出的可执行文件在 `fast`/`balanced` 模式下默认内嵌打包期预编译的 QuickJS-NG 字节码，且默认不写入磁盘 `.qbc` 缓存（除非显式传入 `--bytecode-cache`）。`thinpack run` 会复用共享开发运行时以跳过编辑-运行循环中的重复链接；可用 `thinpack cache {info,prune,clean}` 查看与清理模板、套件、启动器与按需启用的 `.qbc` 字节码缓存。在 Linux 上，Shell 安装脚本、npm 启动器与 Homebrew 公式均优先安装 GNU 构建（`glibc >= 2.36`），旧版或非 glibc 主机自动回退到静态 musl 构建（静态 musl 通过静态链接 `libiwasm.a` 支持 WebAssembly，但不支持 `--target` 交叉打包或 `.node` 原生扩展）。

## 核心特性

- **链接期按需裁剪标准库：** `oxc` 静态分析 JavaScript / 仅剥离类型 TypeScript 的模块依赖图，精确推导能力集合；使用随包附带的预编译[链接套件（Link Kit）](docs/link-kit.md)与 `lld` 在毫秒级时间内仅链接实际用到的内置模块（`fs`、`crypto`、`http`、`tls`、`zlib`、`sqlite`、`worker_threads` 等），也可传入 `--full` 打包全能力运行时以获得与 `thinpack run` 完全一致的行为。
- **重型可选引擎不用即零开销（`WebAssembly` / `fetch` / `WebSocket` / `Intl` / `napi` / `encoding`）：**
  - **WebAssembly（WAMR 2.4.6）：** 仅在引用 `WebAssembly`（或传入 `--with wasm`）时从静态库 `libiwasm.a` 链接进运行时，未引用时由链接器 GC 完全裁掉（0 字节开销），运行时无需释放任何 `.so`/`.dylib`/`.dll`（支持静态 musl 与 `noexec` 挂载点）。
  - **原生 Rust `fetch`、独立 `WebSocket`、`Intl`、Node-API 与传统字符集 `encoding`：** 原生 Rust HTTP/1.1 + rustls `fetch`（`thinpack-node-fetch`，流式 gzip/deflate/br 解压）、独立 RFC 6455 `WebSocket`（`[modules.websocket]`）、可选 ECMA-402 `Intl`（`[modules.intl]`）、Node-API（`[modules.napi]`，未引用原生扩展或 `process.dlopen` 时导出 0 个动态 `napi_*` 符号）以及传统 `encoding_rs` 编码表均按能力门控，仅在被引用时打入。
- **保留真实 Node.js 模块语义与零落盘启动：** 在只读 `/__thinpack__` 虚拟文件系统内保留逐文件 ESM/CJS 边界、`import.meta` 与 pnpm/monorepo 符号链接规范化（含 VFS 符号链接），在 `fast`/`balanced` 下默认内嵌打包期预编译的 QuickJS-NG 字节码实现零落盘热启动，隔离宿主机 `NODE_OPTIONS`，并提供 Node-API（`.node`）原生扩展桥接（Linux 运行时已验证）。
- **可追踪、可解释、可校验一致性：** 支持 `thinpack.json` 与 `package.json#thinpack`（含依赖包自声明资源与能力），用 `--list-capabilities`、`--list-files`、`--explain <query>` 透明查看每个文件与能力的引入原因，用 `thinpack trace` + `--trace-file` 确定性采集动态模块/资源/能力，用 `thinpack run --check-pack` 校验开发与打包一致性，也可按需使用 `--full`、`--with`/`--without` 与 `--include <path|glob>`。

## 取舍与适用边界

Thinpack 面向分发**JavaScript（`.js`/`.mjs`/`.cjs`）与仅剥离类型 TypeScript（`.ts`/`.mts`/`.cts`）命令行工具、linter、格式化器与开发工具**，**不是** Node.js 的直接替代品。

| | Thinpack | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| 运行时 | QuickJS-NG（解释器，无 JIT） | Bun（JavaScriptCore + JIT） | Node.js（V8 + JIT） | Node.js（V8 + JIT） |
| Hello / `tsc` 体积（`v0.8.16`，`--compression max`） | **~2.42 / 5.42 MiB** | `v0.8.16` 未重新测量 | `v0.8.16` 未重新测量 | 未测量 |
| Hello / `tsc` 体积（`v0.8.16`，默认 `--precompile`） | **~2.42 / 9.66 MiB** | `v0.8.16` 未重新测量 | `v0.8.16` 未重新测量 | 未测量 |
| Hello / `tsc` 体积（`v0.5.0` 同批次，`--compression max`） | **2.20 / 4.55 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | 完整 Node 二进制（未测量） |
| Hello 启动（`v0.8.13`，默认冷启 / 按需 `--bytecode-cache` 热启） | 8.1 ms / **3.5 ms** | 3.9 ms（冷启动） | 15.1 ms（冷启动） | 未测量 |
| 峰值内存中位数：15 项负载（`v0.8.13`，默认打包） | **7.4 MiB** | 31.8 MiB | 52.3 MiB | 未测量 |
| `tsc` 耗时（`v0.8.13`，默认打包） | 4.08 s | **0.44 s** | 0.45 s | 未测量 |
| TypeScript | **仅剥离类型**（`.ts`/`.mts`/`.cts`，可擦除语法） | 内置支持（完整） | 默认 Strip-only | 需先编译为 JS |
| Node.js 兼容性 | 覆盖广泛；[差异清单](docs/gaps.md) | 较高；部分 API 有差异 | 完整 Node.js 运行时 | 完整 Node.js |
| 原生扩展 | Node-API 桥接（Linux 已验证）；不支持 V8/NAN | 部分 N-API | 完整 Node.js 支持 | 支持 |
| 交叉编译 | 支持（7 平台自动拉取链接套件） | 支持（`--target`） | 按目标平台构建 | 支持（`--targets`） |

- **仅剥离类型 TypeScript（非完整 TS 编译器）：** `thinpack run` 与 `thinpack pack` 均通过 OXC（`thinpack-ts-strip`）支持 Node.js 风格的仅剥离类型 TypeScript（`.ts`/`.mts`/`.cts`），原地擦除类型注解并保留行号（打包时会在写入 payload 前将 `.ts` 剥离为 JS）。与 Node.js 一致，仅支持可擦除语法：不支持 `enum`、含运行时代码的 `namespace`、构造函数参数属性、装饰器、`.tsx`/`.jsx`、`tsconfig.json` 的 `paths`/`baseUrl`、`NodeNext` 的 `.js` → `.ts` 扩展名映射、省略扩展名的 `.ts` 导入以及 `node_modules` 下的 TypeScript。请使用显式 `.ts`/`.mts`/`.cts` 导入扩展名，或先用 `tsc`、`esbuild`、`tsdown` 预编译后再打包 JS 入口（`thinpack pack dist/cli.js -o my-cli`）。
- **无 JIT 解释器与正则性能取舍：** QuickJS-NG **没有 JIT** 且采用回溯式正则引擎，持续 CPU 密集型 JS（如 `tsc`：`4.08 s` vs Node.js `26.12.0` 的 `0.45 s` / Bun `1.4.4` 的 `0.44 s`，比 Node.js 慢 **9.0 倍**）及正则/解析器密集型热循环（如 `marked.parse()`）会明显慢于 V8/JSC（热点循环常见 7–75 倍差距）。Thinpack 更适合看重体积、低内存与快速启动的短生命周期 CLI 及原生操作主导型工具。
- **非英语 `Intl` 国际化限制：** QuickJS-NG 不包含完整 ICU 数据，也不支持 `Temporal`；`Intl` 是可选能力（`[modules.intl]`，仅在引用 `Intl` 或带参数调用 `toLocaleString`/`localeCompare` 等原型方法时打入），遵循如实的 ECMA-402 区域解析语义（`supportedLocalesOf` 与 `resolvedOptions().locale`），并惰性接线 `Number`/`BigInt`/`Date`/`String`/`Array`/`TypedArray` 原型方法。`Intl.DateTimeFormat`、`Intl.NumberFormat`、`Intl.PluralRules`、`Intl.RelativeTimeFormat`、`Intl.ListFormat` 内嵌紧凑的 CLDR 48.0 主要语言子集（其中 `DateTimeFormat`/`NumberFormat`/`ListFormat` 包含 `en`、`zh`/`zh-TW`/`zh-HK`、`ja`、`ko`、`de`、`fr`、`es`、`pt`、`it`、`ru`），其余语言回退为 `"en-US"`；日历与数字系统固定为公历/拉丁数字（`gregory`/`latn`）。`Intl.DisplayNames` 仅内嵌英语 CLDR 48.0 数据；`Intl.Segmenter` 按 UAX #29 规则对汉字逐字切词（不内置数 MB 的中日韩词典）；`Intl.Collator` 实现了对齐 DUCET/UCA 的英语/拉丁排序权重（不含非英语 ICU 定制排序表），`Locale`/`DurationFormat` 仍为确定性英语近似实现。详见[国际化差异清单](docs/gaps.md#internationalization)。
- **大型多文件 CLI 建议先预打包：** 首页启动数据（冷启 `8.1 ms` / 按需启用热 `.qbc` `3.5 ms`）基于紧凑入口；打包期字节码预编译（`--precompile`，`fast`/`balanced` 默认开启、`--compression max` 默认关闭）在不写入磁盘的前提下消除冷启动 JS 解析开销，并保留函数源码文本（`Function.prototype.toString()`）与精确的栈行号/列号。对包含 100+ 未合并文件的多文件 CLI，在 `thinpack pack` 前先用 `esbuild`、`rolldown` 或 `tsdown` 预打包仍能进一步降低逐文件模块解析开销并减小产物体积。
- 依赖外部平台二进制的 npm CLI（如 `typescript@7.x`）无法打包为自包含 JS 可执行文件。
- 重计算/重正则吞吐或需要完整 ICU `Intl` 请选 **Bun `--compile`** / **Node.js SEA**；依赖旧版 V8/NAN 或非 Linux 原生扩展请选 **`@yao-pkg/pkg`**（或 Node.js SEA）。

## 文档导航

- [官网、交互式基准对比与架构说明](https://thinpack.dev/zh)
- [使用手册、命令行参数、内置模块与常见应用示例（英文）](docs/reference.md)
- [链接套件与交叉编译说明（英文）](docs/link-kit.md)
- [用 GitHub Actions 发布你的应用（英文）](docs/github-actions.md)
- [基准测试与测量方法（英文）](docs/benchmarks.md)
- [已知限制（英文）](docs/reference.md#known-limits) 与 [兼容性差异清单（英文）](docs/gaps.md)
- [分发与启动器模板（`npm/thinpack`、Homebrew）](npm/thinpack/README.md)
- [MIT 许可证](LICENSE)
