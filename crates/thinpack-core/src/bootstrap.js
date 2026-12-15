// deno_core installs its public runtime namespace before extension scripts run.
// `Runtime::with_state_init` inserts `thinpack_state_seed` at extension index 0
// with this file, so it runs after deno_core's own bootstrap (which has already
// captured the runtime callbacks in Rust) and before any other extension or
// user script. Capture the core binding under the hidden engine-neutral
// `__thinpack` namespace, then remove the public `Deno` global.
(() => {
  const core = globalThis.__bootstrap.core;
  Object.defineProperty(globalThis, "__thinpack", {
    value: Object.freeze({ core }),
    writable: false,
    configurable: false,
    enumerable: false,
  });
  delete globalThis.Deno;
})();
