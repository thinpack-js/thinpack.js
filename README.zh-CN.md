<p align="center">
  <img src="docs/assets/thinpack-logo.png" alt="Thinpack.js 标志" width="144">
</p>

<h1 align="center">thinpack.js</h1>

<p align="center">把 Node.js 程序打包成单个可执行文件。用户运行时无需另外安装 Node.js、Bun 或 npm。</p>

<p align="center"><a href="README.md">English</a> | <b>简体中文</b> | <a href="https://thinpack.dev/zh">官网与交互式跑分</a></p>

<p align="center">
  <a href="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml"><img src="https://github.com/thinpack-js/thinpack.js/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/thinpack-js/thinpack.js/releases/latest"><img src="https://img.shields.io/github/v/release/thinpack-js/thinpack.js?color=059669" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <a href="https://thinpack.dev/zh"><img src="https://img.shields.io/badge/%E5%AE%98%E7%BD%91-thinpack.dev%2Fzh-0f172a" alt="中文官网"></a>
</p>

<p align="center">
  <a href="https://thinpack.dev/zh">
    <img src="docs/assets/benchmark-size.svg" alt="Thinpack.js 与 Bun、Node SEA 在 Linux x86_64 下的单文件体积对比" width="820">
  </a>
</p>

## 快速开始

macOS 或 Linux 用户可以在新建的目录里执行：

```sh
curl -fsSL https://raw.githubusercontent.com/thinpack-js/thinpack.js/main/scripts/install.sh | sh
printf '%s\n' 'console.log("Hello from Thinpack!")' > hello.js
"$HOME/.local/bin/thinpack" pack hello.js -o hello
./hello
```

Windows x64 用户，请下载并解压[对应的发布包](https://github.com/thinpack-js/thinpack.js/releases/latest)（默认 QuickJS 请选择 `thinpack-<version>-x86_64-pc-windows-msvc.tar.gz`，若列表被折叠请点击底部的 **Show all assets** 展开，避免误下载体积更大的 `-v8-` 包），然后在解压目录中运行：

```powershell
'console.log("Hello from Thinpack!")' | Set-Content -Encoding Ascii hello.js
.\thinpack.exe pack hello.js -o hello.exe
.\hello.exe
```

两种方式都会输出 `Hello from Thinpack!`。把 `hello.js` 换成你的程序入口，按目标系统和 CPU 架构打包。打包机器上保留 `thinpack` 和运行时模板，发给用户的只需是生成的可执行文件。

## 体积与兼容性

一行 `console.log("hello")` 在 [Linux x64 CI](https://github.com/thinpack-js/thinpack.js/actions/runs/45758437086) 上用 QuickJS 和 `--rebuild` 打包后为 **4.03 MiB**（4,230,361 字节）。这是包含运行时的独立可执行文件。

在 [Linux x64 基准测试](docs/benchmarks.md)中，同一个 `tsc` 用 Thinpack 打包后为 **9.0 MiB**，用 Bun `--compile` 打包后为 **109.6 MiB**。Thinpack 使用 QuickJS，配合 `--rebuild` 只链接所需的内置模块；预构建发行版为了开箱即用内置了全部 43 个模块（按系统与后端约 7.5–11.6 MiB，如 macOS arm64 QuickJS 开箱 `hello.js` 为 `9.43 MiB`、JSC 为 `7.54 MiB`），且 QuickJS 会以 4–8 倍较慢的冷启动换取更小的体积（需要更快启动可切 `--backend v8`）。

Thinpack 支持许多 Node.js API，但不能完全替代 Node.js，也不能加载 Node 原生扩展。额外资源文件或运行时才确定路径的本地导入，可以用 `--include <path>` 加入包内，路径相对于项目根目录。选择包的配置文件（例如 Babel 的 `.babelrc`）也需要一并加入包内；包内副本位于 `/app` 下，而不是当前目录。参见 [Babel 示例（英文）](docs/reference.md#commands)。分发前，请在每个目标平台上验证常用命令。

- [官网、交互式基准对比与架构说明](https://thinpack.dev/zh)
- [用 GitHub Actions 发布你的应用（英文）](docs/github-actions.md)
- [下载、引擎选项与命令行参数（英文）](docs/reference.md)
- [Node.js 兼容性限制（英文）](docs/reference.md#known-limits)
- [基准测试与测量方法（英文）](docs/benchmarks.md)
- [MIT 许可证](LICENSE)
