(() => {
  const ops = globalThis.__thinpack.core.ops;
  if (!ops.op_thinpack_is_main_isolate?.()) return;
  const getEnv = (key) => {
    if (typeof ops.op_process_env_get === "function") {
      const value = ops.op_process_env_get(key);
      if (value !== "\0worker") return value;
    }
    return globalThis.process?.env?.[key];
  };
  const port = process.platform === "win32" && getEnv("NODE_CHANNEL_PORT");
  if (!getEnv("NODE_CHANNEL_FD") && !port) return;
  globalThis.__thinpack_require__("node:thinpack/internal/child_process/channel").setup();
})();
