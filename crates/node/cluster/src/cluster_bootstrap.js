(() => {
  if (!globalThis.__thinpack.core.ops.op_thinpack_is_main_isolate?.()) return;
  if (process.platform === "win32") {
    console.error("DBG cluster-bootstrap", process.pid, "connected=", process.connected, "unique=", Object.hasOwn(process.env, "NODE_UNIQUE_ID"));
  }
  if (!process.connected || !Object.hasOwn(process.env, "NODE_UNIQUE_ID")) return;
  globalThis.__thinpack_require__("node:cluster")._setupWorker();
  if (process.platform === "win32") console.error("DBG cluster-bootstrap done", process.pid);
})();
