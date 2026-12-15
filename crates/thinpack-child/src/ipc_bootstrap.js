(() => {
  if (!globalThis.__thinpack.core.ops.op_thinpack_is_main_isolate?.()) return;
  const port = process.platform === "win32" && process.env.NODE_CHANNEL_PORT;
  if (!process.env.NODE_CHANNEL_FD && !port) return;
  globalThis.__thinpack_require__("node:thinpack/internal/child_process/channel").setup();
})();
