# 混合原生打包实验

原生代码由 scriptc 编译。只有程序引用 C ABI 桥时才静态链接 QuickJS-NG，首次调用桥才初始化 QuickJS。桥只支持把 UTF-8 函数体编译成单参数函数，再通过 f64 调用和返回数字；不共享对象、词法作用域或 Node API。函数体必须来自可信输入，桥不提供面向不可信代码的沙箱。桥在单进程主线程使用，遇到异常退出。

这是显式选择动态边界的实验，不是自动 AST 回退或 Node 兼容后端。默认打包模式不变。

## 复现

在 GNU Linux 上准备 [QuickJS-NG v0.15.1 源码](https://github.com/quickjs-ng/quickjs/releases/tag/v0.15.1)、scriptc 0.5.2、此分支构建且配有链接套件的 Thinpack、Node、clang、ar 和 bubblewrap。用本地路径运行：

```bash
./verify.sh /path/to/quickjs-ng /path/to/scriptc /path/to/thinpack
```

验证脚本通过 `thinpack pack --native` 及 `--native-ffi` 构建原生和混合产物；普通 `thinpack pack` 构建 QuickJS 对照。若只有旧版 Thinpack，在参数最前加 `--direct-scriptc`，用本地 scriptc 直接验证实验。验证时只挂载生成的二进制和系统库，清除环境并断开网络；比较两种产物和 Node 的输出，确认不调用动态路径时无初始化、调用时仅初始化一次，并校验未引用桥的原生程序字节不变。所有生成文件放在临时目录，退出即清理。
