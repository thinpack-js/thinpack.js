<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js 标志" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>把 Node.js 程序打包成极小的单文件可执行程序：Hello World 仅 2.62 MiB，TypeScript 的 <code>tsc</code> 仅 5.20 MiB——运行时无需安装 Node.js、Bun 或 npm。</b></p>

<p align="center"><a href="README.md">English</a> | <b>简体中文</b> | <a href="https://thinpack.dev/zh">官网与交互式跑分</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev/zh"><img src="https://img.shields.io/badge/%E5%AE%98%E7%BD%91-thinpack.dev%2Fzh-0f172a" alt="中文官网"></a>
</p>

<p align="center">
  基于 QuickJS-NG，采用链接期标准库按需裁剪与重型引擎按需打包机制。
  面向分发纯 JS/TS 命令行工具与开发工具，<b>不是</b> Node.js 的直接替代品。
  <a href="docs/benchmarks.md">基准测试</a> · <a href="docs/reference.md#known-limits">已知限制</a>
</p>

<p align="center">
  <a href="https://thinpack.dev/zh">
    <img src="docs/assets/benchmark-v0.8.6.svg" alt="Thinpack.js main（post-0.8.6）与 Node.js、Bun 在 Linux x86_64 下的单文件体积与运行时性能对比" width="900">
  </a>
</p>

## 为什么选 Thinpack

- **链接期按需裁剪 Node.js 标准库：** 通过 `oxc` 静态分析模块依赖图，精确推导程序所需的能力集合；随后使用随包附带的[链接套件（Link Kit）](docs/link-kit.md)和内置 `lld`，**只链接实际用到的内置模块**（`fs`、`crypto`、`http`、`tls`、`zlib`、`sqlite`、`worker_threads` 等）生成定制运行时——全程无需安装 Rust 或 Cargo。
- **重型引擎不用即零开销（`WebAssembly` / SWC / `fetch`）：**
  - **WebAssembly（WAMR 2.4.6）：** 完全不链接进基础运行时。仅当代码引用 `WebAssembly`（或传入 `--with wasm`）时才把 WAMR 动态库嵌入 payload 并按需加载；不用 Wasm 的应用增加 0 字节体积*（静态 musl 构建不支持 `dlopen`，不可加载）*。
  - **TypeScript 类型擦除（SWC）：** `.ts`/`.mts`/`.cts` 在打包期完成类型擦除，除非代码显式调用 `module.stripTypeScriptTypes`，否则运行时不携带 SWC。
  - **`fetch` / `WebSocket`（undici）：** 同样仅在被引用时打入。
- **一台主机，交叉打包 7 个目标平台：** 传入 `--target` 与目标链接套件，即可在单台宿主机直接产出 Linux（`x64`/`arm64` 的 GNU 与静态 musl）、macOS（`arm64`/`x64`）与 Windows `x64` 的 ELF / Mach-O / PE 可执行文件，打包过程不执行任何目标二进制（参见[交叉编译（英文）](docs/reference.md#cross-compiling)）。
- **保留真实 Node.js 模块语义：** 在只读 `/app` 虚拟文件系统内保留逐文件 ESM/CJS 边界与 `import.meta` 语义，开箱支持 strip-only TypeScript，并提供 Node-API（`.node`）原生扩展桥接（Linux 运行时已验证；不支持旧版 V8/NAN）。

## 快速开始

macOS 或 Linux 用户可以在新建目录中运行：

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

Windows x64 用户请下载并解压[对应的发布包](https://github.com/thinpack-js/thinpack.js/releases/latest)，在解压目录中运行：

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

交叉打包到其他平台，只需指定 `--target` 和目标平台的链接套件目录：

```sh
thinpack pack app.js --target aarch64-apple-darwin --link-kit /path/to/link-kit -o app-macos
```

- **离线链接与本地缓存：** 打包不需要安装 Rust 或 Cargo。首次为某个 `(目标平台, 能力集合)` 组合链接运行时可能耗时约一分钟；结果会缓存在本地，后续命中缓存可跳过链接，仅做分析与压缩。
- **查看与微调打包内容：** 用 `thinpack pack --list-capabilities <entry>` 查看推导出的能力集合，用 `--with` / `--without` 手动增减，用 `--include <path>` 打入运行时动态拼接的资源文件（路径相对于项目或工作区根目录，包内位于 `/app`）。打包已安装的 npm CLI 时，可直接传入 `node_modules/<pkg>/bin/<cli>`。
- **目录结构与旧版 Linux：** 请将 `host/` 和 `link-kit/` 保留在 `thinpack` 同级目录，分发时只需提供最终生成的可执行文件。在 glibc 版本低于 GNU 发布包要求的旧版 Linux 上，安装脚本会自动选用静态 musl 版本。

## 对比

在 Linux x86_64 上，`tsc`（`typescript@5.9.3`）打包后为 **5.20 MiB**，而 Bun 1.4.4 `--compile` 为 **109.6 MiB**、Node.js 26.12.0 SEA 为 **149.7 MiB**——分别约小 **21 倍** 和 **29 倍**。Thinpack 体积来自 Debian 12 Size CI 基线（`aefe4cea`，post-0.8.6）；启动、内存和 `tsc` 耗时来自[基准测试文档（英文）](docs/benchmarks.md)中基于 `aefe4cea` 重测的 15 项工作负载测试（`tests/apps/`）；Bun/Node SEA 体积沿用 v0.5.0 参考数据。数值越低越好；`@yao-pkg/pkg` 仅作生态参考，本仓库未实测。

| | Thinpack `main`（post-0.8.6） | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| 运行时 | QuickJS-NG（解释器） | Bun（JavaScriptCore） | Node.js（V8） | Node.js（V8；修补版或官方 SEA） |
| 标准库与 Wasm | 链接期按需裁剪标准库；仅引用 `WebAssembly` 时嵌入 WAMR | 完整单体运行时 | 完整单体运行时 | 完整单体运行时 |
| Hello / `tsc` 体积 | **2.62 / 5.20 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | 完整 Node 二进制（未测量） |
| Hello 墙钟耗时（冷 / 热 `.qbc`） | 6.9 ms / **3.4 ms** | 3.7 ms | 14.7 ms | 未测量 |
| 峰值内存中位数（15 项工作负载） | **8.1 MiB** | 31.4 MiB | 52.1 MiB | 未测量 |
| `tsc` 墙钟耗时 | 3.27 s | **0.43 s** | 0.45 s | 未测量 |
| Node.js 兼容性 | 覆盖广泛；差异已记录 | 较高；部分 API 有差异 | 完整 Node.js 运行时 | 完整 Node.js（标准或 SEA 模式） |
| ESM、`import.meta`、TypeScript | 保留逐文件边界；strip-only `.ts`/`.mts`/`.cts` | 打包合并；部分 CLI 需改入口 | 实测的 CJS blob 方案受限 | ESM 转译 + polyfill；SEA 支持现代 ESM |
| 原生扩展 | Node-API 桥接（Linux 已验证）；不支持旧版 V8/NAN | 部分 N-API | 完整 Node.js 支持 | 支持 |
| 交叉编译 | 支持（`--target` + 目标链接套件） | 支持（`--target`） | 按目标平台构建 | 支持（`--targets`） |

**适合 Thinpack 的场景：** 分发纯 JS/TS 命令行工具、linter、格式化器和代码生成器，看重 2–11 MiB 极小体积与低内存（15 项工作负载中，冷启动比 Node.js 26 快 2.1 倍、热 `.qbc` 字节码缓存下快 4.3 倍，峰值内存中位数低 6.4 倍，13 项进程内耗时几何均值为 Node.js 26 的 0.80 倍；但 QuickJS 无 JIT，计算密集型 JS 更慢）。依赖外部平台二进制的 npm CLI（如 `typescript@7.x` 原生包装器）无法打包为自包含 JS 可执行文件。

**何时选其他工具：** 若重度计算或追求极致冷启动，选 **Bun `--compile`** 或 **Node.js SEA**；若依赖旧版 V8/NAN 扩展或非 Linux 原生扩展，选 **`@yao-pkg/pkg`**（或 Node.js SEA）。发布前请在各目标平台验证核心命令。

## 文档导航

- [官网、交互式基准对比与架构说明](https://thinpack.dev/zh)
- [使用手册、命令行参数、内置模块与常见应用示例（英文）](docs/reference.md)
- [链接套件与交叉编译说明（英文）](docs/link-kit.md)
- [用 GitHub Actions 发布你的应用（英文）](docs/github-actions.md)
- [基准测试与测量方法（英文）](docs/benchmarks.md)
- [已知限制（英文）](docs/reference.md#known-limits) 与 [兼容性差异清单（英文）](docs/gaps.md)
- [MIT 许可证](LICENSE)
