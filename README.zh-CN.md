<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js 标志" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center"><b>把 Node.js 程序打包成单个可执行文件：Hello World 仅 2.22 MiB，TypeScript 的 <code>tsc</code> 仅 4.62 MiB——运行时无需安装 Node.js、Bun 或 npm。</b></p>

<p align="center"><a href="README.md">English</a> | <b>简体中文</b> | <a href="https://thinpack.dev/zh">官网与交互式跑分</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev/zh"><img src="https://img.shields.io/badge/%E5%AE%98%E7%BD%91-thinpack.dev%2Fzh-0f172a" alt="中文官网"></a>
</p>

<p align="center">
  在 Linux x86_64 上，<code>tsc</code> 打包后为 4.62 MiB，而 Bun 1.4.4 <code>--compile</code> 为 109.6 MiB、
  Node.js 26.12.0 SEA 为 149.7 MiB——约小 24 倍和 32 倍——同时保留逐文件的 ESM/CJS 与
  <code>import.meta</code> 语义。启动与内存占用低于 Node.js；计算密集型 JavaScript 更慢
  （QuickJS 无 JIT）。Thinpack 面向分发纯 JS/TS 命令行工具与开发工具，<b>不是</b> Node.js 的直接替代品。
  <a href="docs/benchmarks.md">基准测试</a> · <a href="docs/reference.md#known-limits">已知限制</a>
</p>

## 快速开始

macOS 或 Linux 用户可以在新建的目录里执行：

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

Windows x64 用户，请下载并解压[对应的发布包](https://github.com/thinpack-js/thinpack.js/releases/latest)，然后在解压目录中运行：

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

两种方式都会输出 `Hello from Thinpack!`。把 `hello.js` 换成程序入口。默认针对当前宿主机打包；传入 `--target <triple>` 并提供目标平台的链接套件即可交叉打包到其他受支持平台（参见[交叉编译（英文）](docs/reference.md#cross-compiling)）。保留已安装的宿主链接器与链接套件，分发时只需提供生成的可执行文件。

发布包包含与目标平台和 JavaScript 引擎匹配的[链接套件（英文）](docs/link-kit.md)。直接运行 `thinpack pack` 即可链接程序所需的内置模块。Linux GNU 发布包标明最低 glibc 版本。版本不足时，安装脚本会选择静态 QuickJS 发布包。

未命中缓存时，即使是 Hello World，首次打包也可能花约一分钟链接。兼容的运行时构建会缓存在本地，并按目标平台和推导出的内置模块能力集合分别缓存，因此能力集合不同的应用会分别链接和缓存运行时。Linux 命中相同运行时的本地缓存后可跳过这次链接，但应用仍需要分析和压缩。使用随发布包提供的链接套件打包，不需要安装 Rust 或 Cargo。

## 对比

Thinpack 体积数据来自当前体积基线；Bun/Node SEA 体积以及启动时间、内存和 `tsc` 耗时来自
[基准测试文档（英文）](docs/benchmarks.md) 中的 v0.5 15 项工作负载测试。所有数据均在 Linux x86_64
上使用 [`tests/apps/`](tests/apps) 中的固定测试样例测得。体积、启动时间、内存和 `tsc`
耗时均越低越好。`@yao-pkg/pkg` 仅用于生态对比，本仓库未对其进行测量。

| | Thinpack 0.8.1 | Bun 1.4.4 `--compile` | Node.js 26.12.0 SEA | @yao-pkg/pkg |
| --- | --- | --- | --- | --- |
| 运行时 | QuickJS-NG（解释器） | Bun（JavaScriptCore） | Node.js（V8） | Node.js（V8；修补版或官方 SEA） |
| Hello / `tsc` 体积 | **2.45 / 4.92 MiB** | 104.1 / 109.6 MiB | 143.5 / 149.7 MiB | 完整 Node 二进制（本仓库未测量） |
| Hello 墙钟耗时 | 6.0 ms | 3.1 ms | 16.0 ms | 未测量 |
| 峰值内存中位数（15 项工作负载） | **8.8 MiB** | 26.4 MiB | 52.5 MiB | 未测量 |
| `tsc` 墙钟耗时 | 3.34 s | 0.43 s | 0.44 s | 未测量 |
| Node.js 兼容性 | 覆盖广泛但仍有差距；已记录 | 较高；部分 API 有差异 | 完整 Node.js 运行时 | 完整 Node.js（标准模式或 SEA 模式） |
| ESM、`import.meta`、TypeScript | 保留逐文件边界；仅 strip-only `.ts`/`.mts`/`.cts` | 打包合并；部分 CLI 需调整入口 | 本次测量的 CJS blob 方案受限 | ESM 会转译并 polyfill `import.meta`；SEA 模式支持现代 ESM |
| 原生扩展 | Node-API 桥接（Linux 已验证）；不支持旧版 V8/NAN | 部分 N-API | 支持 Node.js 运行时扩展 | 支持 |
| 交叉编译 | 支持：`--target` 加目标链接套件（LLD 套件；musl 仅原生） | 支持（`--target`） | 按目标平台构建 | 支持（`--targets`） |

适合 Thinpack 的场景：分发的纯 JS/TS 命令行工具、linter、格式化器和代码生成器，体积
2–10 MiB 比 JIT 速度更重要。若依赖旧版 V8/NAN 原生扩展或非 Linux 原生扩展，请选
`@yao-pkg/pkg`；若计算密集、追求最快冷启动，请选 Bun `--compile` 或 Node.js SEA；若需要从
非 musl 主机交叉编译静态 musl 程序，请选 Bun `--compile` 或 `@yao-pkg/pkg`。

<p align="center">
  <a href="https://thinpack.dev/zh">
    <img src="docs/assets/benchmark-v0.8.1.svg" alt="Thinpack.js v0.8.1 与 Node.js、Bun 在 Linux x86_64 下的单文件体积与运行时性能对比" width="900">
  </a>
</p>

## 体积与兼容性

使用 Linux x64 GNU QuickJS 发布包中的链接套件，单行 hello 示例打包后为 **2.45 MiB**（2,572,993 字节），包含运行时。固定版本、纯 JavaScript 实现的 TypeScript 5.9.3 命令行工具（`tsc`）打包后为 **4.92 MiB**；依赖外部平台二进制（例如 `typescript@7.x` 的原生包装器）的 npm 命令行工具无法作为自包含 JavaScript 可执行文件打包。在 15 项工作负载测试中，Thinpack 的中位峰值内存比 Node.js 低约 6 倍，启动速度比 Node.js 26 快 2.7 倍；但计算密集型工作负载更慢（`tsc` 耗时 3.34 秒，Node.js 为 0.44 秒；进程内工作几何平均慢 1.35 倍）。[基准测试与测量方法（英文）](docs/benchmarks.md)

Thinpack 支持许多 Node.js API，但不能完全替代 Node.js。它支持从宿主机路径或打包载荷加载 Node-API（N-API）原生扩展（Linux 运行时加载已验证，macOS/Windows 链接套件会导出桥接符号）；不支持旧版 V8/NAN 扩展，也不会自动发现原生库。额外资源文件、目录或运行时才确定路径的本地导入，可以用 `--include <path>` 加入包内，路径相对于项目根目录（例如 `--include node_modules/some-package`）。在工作区项目中，项目根目录是工作区根目录，因此提升到根目录的依赖也会被打包；也可以用 `--root <path>` 显式指定。打包已安装软件包的命令行入口时，可以直接传入其 bin 脚本：`thinpack pack node_modules/<pkg>/bin/<cli> -o <out>`。选择包的配置文件（例如 Babel 的 `.babelrc`）也需要一并加入包内；包内副本位于 `/app` 下，而不是当前目录。参见 [Babel 示例（英文）](docs/reference.md#commands)。分发前，请在每个目标平台上验证常用命令。

- [官网、交互式基准对比与架构说明](https://thinpack.dev/zh)
- [用 GitHub Actions 发布你的应用（英文）](docs/github-actions.md)
- [下载、引擎选项与命令行参数（英文）](docs/reference.md)
- [Node.js 兼容性限制（英文）](docs/reference.md#known-limits)
- [基准测试与测量方法（英文）](docs/benchmarks.md)
- [MIT 许可证](LICENSE)
