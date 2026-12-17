(() => {
  if (!globalThis.__thinpack.core.ops.op_thinpack_is_main_isolate?.()) return;
  if (!process.connected || !Object.hasOwn(process.env, "NODE_UNIQUE_ID")) return;
  globalThis.__thinpack_require__("node:cluster")._setupWorker();
})();
