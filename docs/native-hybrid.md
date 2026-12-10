# 原生与按需 QuickJS 实验

这是独立实验分支，不改变默认打包、运行或发布流程。目标是能证明可原生编译的代码走原生，有明确动态调用才链接 QuickJS，并在第一次动态调用时初始化。不支持的原生构建必须报错，不隐式改用默认后端。

## 编译和运行边界

- 静态可解析的 `createRequire` 是模块解析问题，不因此链接 QuickJS。
- 不能静态编译的动态执行必须有可验证的边界。首个原型是显式声明的同步标量桥，不等于支持任意 `new Function`、`eval` 或脚本之间共享对象。
- 应用代码只在同一套模块解析、缓存、异常与对象语义得到验证后，才允许跨边界执行。不能隔离的动态依赖不得伪装成已支持；默认 QuickJS 路径继续作为兼容对照。
- 用编译器已知输出、链接输入和实际运行证明选择，不用字符串扫描猜测是否需要 JS 引擎。实验原生编译器使用安装好的 scriptc，不捆绑、下载或回退到宿主 Node。

## 验收

`experiments/app-parity/check.py` 使用 `tests/apps` 中的原版包和锁文件，跑 Node 对照后，把可执行文件和测试输入放入不含 Node 或 npm 源码的断网 Linux 文件系统。两个模式分别验收，不把 QuickJS 的成功计作混合编译成功。

```sh
python3 experiments/app-parity/check.py --cli /path/to/thinpack --mode quickjs
THINPACK_SCRIPTC=/path/to/scriptc \
  python3 experiments/app-parity/check.py --cli /path/to/thinpack --mode native
```

基础矩阵：TypeScript 类型检查和真正产出 JS、Prettier 的 Babel 格式化、ESLint 实际检查并返回 JSON、Terser 压缩、js-yaml 解析、Pi 官方 npm 入口离线导出 HTML。矩阵不因为失败就跳过其他应用，也不因产物生成或 `--help` 成功而计为通过。历史测试的其他应用要继续补齐原版本与真实入口；未测、打包失败和运行失败分别记录。Linux 本地验证不是 macOS / Windows 支持声明。

首轮动作是建立原生路径、复现按需桥，以及把这些入口固定成可重复的行为对照。下一步按矩阵失败原因逐类修复，优先静态可解析模块和缺失静态资源；不改上游、不为 Pi 或 Prettier 写包名特判。
