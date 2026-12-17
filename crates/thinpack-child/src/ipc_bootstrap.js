(() => {
  if (!globalThis.__thinpack.core.ops.op_thinpack_is_main_isolate?.()) return;
  const port = process.platform === "win32" && process.env.NODE_CHANNEL_PORT;
  if (process.platform === "win32" && (process.env.NODE_CHANNEL_FD || process.env.NODE_CHANNEL_PORT)) {
    console.error("DBG ipc-bootstrap start", process.pid, "port=", port);
  }
  if (!process.env.NODE_CHANNEL_FD && !port) return;
  globalThis.__thinpack_require__("node:thinpack/internal/child_process/channel").setup();
  if (process.platform === "win32") console.error("DBG ipc-bootstrap done", process.pid);
})();
