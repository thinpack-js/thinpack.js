# esbuild 显式单文件实验（Linux x64）

目标是让原版 esbuild 继续使用默认 worker 和平台程序，不修改依赖。启动器通过现有 `node:sea` 读取明确选中的平台程序，在临时目录中写出并启动，进程正常退出时清理。单文件指分发时只需一个文件；执行实际依赖可执行的临时目录。

在 `tests/esbuild` 的干净副本执行：

```sh
npm ci --ignore-scripts
cp /path/to/thinpack.js/experiments/esbuild-single/launch.cjs .
/path/to/thinpack pack launch.cjs \
  --asset esbuild-program=node_modules/@esbuild/linux-x64/bin/esbuild -o packed
./packed
```

链接包必须包含 worker 环境快照修复。旧包里的 worker 读取系统进程初始环境，而不是创建它的 JS 线程在构造时的 `process.env`，因而丢失启动器设置的 `ESBUILD_BINARY_PATH`。实验用新编译的全模块调试运行时与同一有效载荷验证，未声称等同正式链接包或体积。断网、无 Node、无原始依赖、无外部 esbuild 程序时，两项同步操作的输出均与 Node 一致，临时程序正常删除。

显式资产与启动器不是默认 esbuild 支持。尚未自动发现平台程序，也未验证其他系统或非正常退出时的临时目录清理。
