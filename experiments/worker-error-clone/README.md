# QuickJS worker 错误传递实验

症状：esbuild 0.25.12 的默认 worker 在缺少平台二进制时尝试通过 `MessagePort` 发回错误。QuickJS 的 `JS_WriteObject` 拒绝 `Error`，worker 因此无法完成回复，调用方停在 `Atomics.wait`。

补丁针对 v8x `0b06c564` 已应用原补丁集的 QuickJS 源码。以单独的测试链接包替换相同 QuickJS 对象，不应修改正式链接包。核心对照是 `node check.cjs` 与候选 `thinpack run check.cjs`。以原版 esbuild 再分别验证缺少平台程序时返回错误、显式提供原版平台程序时输出与 Node 一致。

这只是实验补丁，未接入默认依赖或发布构建。它仅处理常见错误类型和自有数据属性，未验证全部错误类型、跨平台和快照兼容性。esbuild 平台程序仍未自动进入单文件。

Linux x64 GNU 结果：旧产物超过 3 秒无响应；候选在 0.139 秒退出，错误明确指向缺失的 `@esbuild/linux-x64`。挂载原版平台程序后，转换和构建输出与 Node 逐字节一致；worker 保持开启。错误子类型、message、共享引用、循环 cause 的测试与 Node 对齐。
