# 原生与按需 QuickJS 实验

这是独立实验分支，不改变默认打包、运行或发布流程。目标是能证明可原生编译的代码走原生，有明确动态调用才链接 QuickJS，并在第一次动态调用时初始化。不支持的原生构建必须报错，不隐式改用默认后端。

## 编译和运行边界

- 静态可解析的 `createRequire` 是模块解析问题，不因此链接 QuickJS。
- 不能静态编译的动态执行必须有可验证的边界。首个原型是显式声明的同步标量桥，不等于支持任意 `new Function`、`eval` 或脚本之间共享对象。
- 应用代码只在同一套模块解析、缓存、异常与对象语义得到验证后，才允许跨边界执行。不能隔离的动态依赖不得伪装成已支持；默认 QuickJS 路径继续作为兼容对照。
- 用编译器已知输出、链接输入和实际运行证明选择，不用字符串扫描猜测是否需要 JS 引擎。实验原生编译器使用安装好的 scriptc，不捆绑、下载或回退到宿主 Node。

## 验收

`experiments/app-parity/check.py` 使用 `tests/apps` 和实验夹具中的原版包与锁文件，跑 Node 对照后，把可执行文件和测试输入放入不含 Node 或 npm 源码的断网 Linux 文件系统。两个模式分别验收，不把 QuickJS 的成功计作混合编译成功。

```sh
python3 experiments/app-parity/check.py --cli /path/to/thinpack --mode quickjs
THINPACK_SCRIPTC=/path/to/scriptc \
  python3 experiments/app-parity/check.py --cli /path/to/thinpack --mode native
```

基础矩阵：TypeScript 类型检查和真正产出 JS、Prettier 的 Babel 格式化、ESLint 实际检查并返回 JSON、Terser 压缩、js-yaml 解析、Pi 官方 npm 入口离线导出 HTML。矩阵不因为失败就跳过其他应用，也不因产物生成或 `--help` 成功而计为通过。历史测试的其他应用要继续补齐原版本与真实入口；未测、打包失败和运行失败分别记录。Linux 本地验证不是 macOS / Windows 支持声明。

首轮动作是建立原生路径、复现按需桥，以及把这些入口固定成可重复的行为对照。下一步按矩阵失败原因逐类修复，优先静态可解析模块和缺失静态资源；不改上游、不为 Pi 或 Prettier 写包名特判。

### 首轮结果（Linux x64 GNU）

Node 26.13.1 的六个功能对照均通过。QuickJS 对照使用实验分支的分析器和官方 0.5.0 Linux 链接包；原生路径使用 scriptc 0.5.2 严格模式。以下结果来自原始 npm 入口，不改源码、不加 `--include`。

| 应用 | QuickJS 默认路径 | 实验原生路径 |
|---|---|---|
| TypeScript 5.9.3 | 产出的 JS 与 Node 逐字节一致 | 扩展名为空的官方入口未加载 |
| Prettier 3.10.1 | Babel 格式化输出与 Node 一致 | `new Function()` 未编译 |
| ESLint 10.15.0 | 打包成功，运行缺少 JSON formatter | `file-entry-cache` 的 `__toESM` 调用方式不受支持 |
| Terser 5.51.3 | 压缩输出与 Node 一致 | 扩展名为空的官方入口未加载 |
| js-yaml 5.5.0 | YAML 解析 stdout 与 Node 一致 | `argparse` 触发 scriptc 内部类型错误 |
| Pi 1.8.0 | 打包分析进入未走的 Babel 分支而失败 | npm 入口跨模块 `createRequire` 未编译 |

标量桥已经单独通过验收，但这六个应用的原生混合验收都还没通过。TypeScript/Terser 的无扩展名报错是第一个阻塞点，不代表只改入口文件名就能完整编译。

### 第二轮：扩展回归清单

复验使用原入口、默认打包、隔离运行。ESLint 验收实际触发 `no-unused-vars`，要求退出码 1、JSON 与 Node 逐字节一致。`bcce015` 修复有界可选动态导入目录后，ESLint 产物为 6,577,975 B，验证通过。

| 新增验收 | QuickJS 默认路径 | 实验原生路径 |
|---|---|---|
| semver 7.7.2 范围筛选 | stdout 和退出码与 Node 一致，4,061,294 B | SC8002 / SC1090，跨模块 `simplifyRange` 引用未编译 |
| webpack 5.102.1 + webpack-cli 6.0.1 生产打包 | 生成的 bundle 与 Node 逐字节一致，9,264,416 B | SC8002 / SC1090，计算得到的 `require()` 路径未编译 |

目前自动回归为 Node 8/8、QuickJS 7/8、实验原生 0/8，以上均为 Linux x64 GNU。QuickJS 尚缺 Pi：默认打包仍解析不到 Babel。Node 对照证明，初始化前调用、循环依赖或状态变更都能令类似的分支实际运行；不能因为匹配到 Pi 当前代码形状就跳过依赖。若继续优化依赖分析，必须把已解析的静态 ESM 边和动态导入分开，并在证明分支不可达之后才省略该动态边。

此前还验证过 Pi 其他版本及扩展加载、Velxio 和服务测试夹具。本轮尚未覆盖这些场景。PM2 历史记录只有打包；Garden 的历史记录是失败，不计入已通过。旧版运行成功不代替本分支复验。

补充场景也在同一个分支验证：webpack 的延迟分块产物（入口及分块）与 Node 逐字节一致，生成的程序实际输出 `lazy:你好`。pnpm 10.34.9 从预置离线 store 安装 picocolors 1.1.1，隔离环境中没有 Node 或 npm 源码，安装后包清单和锁文件与 Node 一致；产物 9,633,071 B，单次冷打包 34.028 秒，不含安装。pnpm 原生编译在字符串与数字比较（SC0001）及跨类型 `var` 重声明（SC1090）处失败。这组补充测试另计：若按九个应用汇总，QuickJS 8/9、原生 0/9。

### 第三轮：历史应用复验

以下均使用历史锁定版本的原始入口，不加 `--include` 或 `--allow-missing`。打包成功后才运行，隔离环境不含 Node 和原始依赖。

| 应用及功能 | Node 对照 | QuickJS 默认路径 | 实验原生路径 |
|---|---|---|---|
| Node-RED 5.0.10 headless HTTP flow | HTTP 200、正文正确 | 产物 9,568,384 B，首次打包 33.672 秒；启动后扫描不到核心 examples 目录，flow 未通过 | SC2013/SC1090，`tar` 未编译 |
| Marp CLI 4.5.1 Markdown → HTML | 成功生成 HTML | 无产物；`batch` 的备用分支引用未声明的 `emitter` | 编译时 TypeScript 服务达到堆上限并退出；未得出语义兼容性结论 |
| Jest 30.2.0 执行测试断言 | 1/1 通过 | 产物 6,824,973 B，首次打包 34.440 秒；默认解析没找到 `jest-circus/build/runner.js`，断言未执行 | SC1010，`jest-cli/bin/jest` 未编译 |

已复验 12 个应用：Node 12/12、QuickJS 8/12、实验原生 0/12。Jest 的报错不能当作漏打包：产物清单含 `jest-circus/build/runner.js`。默认解析器会吞掉内部异常，仍需定位具体解析或加载错误。

### 补充验收：Bun 入口与原生子进程

- Velxio CLI 0.2.4（源码提交 `2ba9f960`）：原版 `src/cli.ts` 在 Bun 断网环境成功完成 `init` 及示例项目 `lint --json`。Node 26.13.1 直跑该入口拒绝缺少属性的 JSON import；QuickJS 打包拒绝 TypeScript 参数属性，scriptc 拒绝部分 WebSocket 源码。不把 Bun 专用入口纳入 Node 应用通过率，也不把历史预编译结果算作直打通过。
- esbuild 0.25.12 同步转换和构建：Node 成功。QuickJS 默认打包产物为 5,606,347 B，但断网运行超过 20 秒无输出。关闭 esbuild worker 后，运行立即报告找不到平台二进制；保留 worker、仅显式提供原版平台二进制后，两个输出都与 Node 逐字节一致。这是诊断，不是单文件验收通过。原生编译不支持此依赖使用的 `Object.defineProperty`。
- 同仓 esbuild 生成的 `createRequire` 包装夹具是独立测试。默认 QuickJS 的行为与 Node 一致；scriptc 虽生成产物，但执行时拒绝计算得到的内置模块名（SC2020）。

### 补充验收：服务夹具

- WebSocket：在仅有回环网卡的网络命名空间，Node 对照与默认 QuickJS 打包的原版 `ws` 服务端 + 客户端都真实收发 `echo:hello`，并产生相同的关闭事件。scriptc 生成客户端二进制，但连 Node 服务端未完成交互；服务端也未能编译。不算原生通过。
- gRPC 明文：Node 客户端对原版 Node 服务端通过一元调用、状态码 3 和三条服务端流消息。QuickJS 默认产物缺少 `echo.proto`；即使用显式 include，客户端还是在 TCP 已连接后等不到 HTTP/2 `remoteSettings`。分支调试运行时直接跑原始 JS 也会等待，因此不只是打包资源问题。最小回环复验让对端把 `maxConcurrentStreams` 设为 19，Node 在真实事件中读到 19，Thinpack 只触发 `connect`。修复需传递真实 peer SETTINGS；不能用默认值模拟事件。scriptc 在 gRPC 的 CommonJS 循环依赖处拒绝编译。
- OIDC：使用仓库 RS256 夹具的公开 JWKS 和固定时间，原版 `jose@6.2.17` 在 Node 与隔离的默认 QuickJS 单文件中均完成真实验签，主体和算法输出一致。scriptc 拒绝编译该依赖的 `pending` 绑定（SC1090）。
- Kubernetes：原版 `@kubernetes/client-node@2.0.2` 对本地 HTTPS 模拟 API 发起真实 `listNamespacedPod`，通过显式测试 CA 验证服务端。旧链接包的 `node:buffer` ESM 门面缺少 `File`，修复复用内建 getter 导出机制。原始依赖与产物有效载荷不变，换上修复后的全模块调试运行时后，在没有宿主 Node 和源文件的隔离环境里得到与 Node 一致的 Pod 名称及状态。随后用相同提交重建的 Linux x64 GNU 链接包重新打包，隔离环境输出仍一致（10,362,344 字节）；未验证真实集群或其他平台。scriptc 仍拒绝依赖中的 `vm` 和类型降级路径（SC2013/SC1010/SC1090）。

同一 Linux x64 GNU 链接包也验证了显式 esbuild 启动器：原版 worker 保持开启，无宿主 Node 或外部 esbuild 程序时，两项同步调用的输出与 Node 逐字节一致（9,713,251 字节）。不是 esbuild 默认打包通过；需要显式指定平台程序。

### 无扩展名入口复验

scriptc 0.5.2 直接拒绝无扩展名的 TSC/Terser 官方入口（SC3004）。在隔离副本里用相同字节和原包的 CommonJS 语义提供 `.cjs` 入口后，TSC 仍因 `_tsc.js` 里的变量读取失败（SC1090），Terser 仍因 `source-map-support` 的加载边与 Commander 的非严格模式参数语义失败（SC8002）。这只用于分离故障原因，不改原包，也不计入通过。仅给入口补扩展名不能修复这两个应用。

复验还发现，默认打包当前目录的无扩展名入口时，默认输出与输入同名，旧版会把源码换成可执行文件。两条打包路径现在会拒绝写到入口本身（包括同一文件的别名）；此时用 `-o` 显式指定另一个文件。

### 预打包对照与原生验收门槛

另外试了 esbuild 0.25.12 的 `--bundle --platform=node --format=cjs`，只作为诊断，不进入默认流程，也不修改 npm 包。Terser 仍因跨类型的 `var` 重声明拒绝编译；js-yaml 仍不支持继承 `Function`。semver 7.7.2 合并模块后确实能生成 3,055,072 字节的可执行文件，但 scriptc 0.5.2 把 16 处不支持的操作留到运行时抛错（SC6015），显式使用 `--tier static-only` 也没有消除这些诊断。Node 运行原入口和预打包入口的范围筛选、排序、预发行、升级、无匹配及宽松版本等 7 个用例全部一致；隔离运行原生产物，7 个都触发了延迟错误。

`thinpack pack --native` 现在读取 scriptc 的结构化构建诊断，在替换输出之前拒绝任何 SC6015；性能提示不会阻止构建。该检查只挡住编译器已知会偏离 Node 的延迟错误，不替代实际运行验收。原生矩阵仍为 0/12。

### 原版 semver 局部原生验证

整包失败来自编译器对 JS 语义的支持，不是链接器。对同一个发布包，esbuild 产物切到 ESM、或只精简语法和变量名，仍留下 12–16 组延迟错误，涉及从构造函数返回已有对象、跨模块取出的绑定，以及依赖这些绑定的表达式。scriptc 0.5.2 的 `--node-islands` 只生成分析报告，不能让 QuickJS 接管这些代码。

scriptc 0.4.14 的相同版本号诊断格式也会成功生成有延迟错误的二进制，却不报告 SC6015：打成单文件的 semver 对照仍是 0/7，直接编译原入口也只与 Node 对上 3/7。原生试验因此暂锁在已验证的 0.5.2，不接受旧版本，也不假设未来版本有同样的诊断契约。

不改原包，从 semver 7.7.2 读取原版 `compareIdentifiers`，只剥掉末尾的 CommonJS 导出包装。原版 Node 导出、scriptc 及 QuickJS 对同一组 400 对输入逐条一致，覆盖混合数字/字符串、前导零、极大整数和 Unicode；后两者都在无 Node、无源码和断网的环境里运行。另用固定的 200 万次字符串比较，同核交错启动 31 次取中位数（Linux x64 / i5-13600KF）：

| 后端 | 中位数 | 测试程序体积 |
|---|---:|---:|
| Node 26.13.1 | 83.198 ms | — |
| scriptc 0.5.2 | 121.826 ms | 472,320 B |
| Thinpack QuickJS | 1,598.075 ms | 4,034,018 B |

这是比较函数的独立微基准，原生比 QuickJS 快约 13 倍，但仍慢于 Node；不包含跨运行时传参成本，不等于 semver 整体加速，原生整应用矩阵仍为 0/12。后续若做混合路径，应先验证同进程、批量传递的边界能否在实际命令上获得收益，再决定是否进入产品代码。

```sh
BENCHMARK=1 taskset -c 7 experiments/native-hybrid/semver-identifiers.sh \
  /path/to/semver-7.7.2 /path/to/scriptc /path/to/thinpack
```

### 动态执行的诊断盲区

scriptc 0.5.2 对下面这个例子会成功构建，构建 JSON 无诊断；`coverage --fail-on divergences` 也返回成功。Linux 隔离运行时，Node 和默认 Thinpack QuickJS 都输出 `42`，而原生产物输出 `caught`，同样以状态码 0 退出。记录到的异常是 `EvalError: Code generation from strings disallowed for this context`，不是 SC6015 延迟诊断。用 `--tier static-only` 也不改变这个结果。

```js
function read() {
  try {
    console.log(new Function('return 42')())
  } catch {
    console.log('caught')
  }
}
read()
```

这类输入不能通过校验诊断或退出码来证明兼容。原生验收必须比较实际输出和行为。`--strict` 会在这个例子中报 SC6107，但也会拒绝无关的性能提示，不能用它精确筛出兼容性问题。
