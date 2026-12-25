(() => {
  const undici = () => globalThis.__thinpack_require__("node:thinpack/internal/undici");
  const loads = {
    fetch: () => undici().fetch,
    Headers: () => undici().Headers,
    Request: () => undici().Request,
    Response: () => undici().Response,
    FormData: () => undici().FormData,
    WebSocket: () =>
      globalThis.__thinpack_require__("node:thinpack/internal/undici/websocket").WebSocket,
  };

  // Node only exposes EventSource with --experimental-eventsource (respecting
  // --no-experimental-eventsource and `--` end-of-options).
  const isEventSourceEnabled = () => {
    let enabled = false;
    const apply = (args) => {
      for (const arg of args) {
        if (arg === "--") break;
        if (arg === "--experimental-eventsource") enabled = true;
        else if (arg === "--no-experimental-eventsource") enabled = false;
      }
    };
    let rawNodeOptions;
    const ops = globalThis.__thinpack?.core?.ops;
    if (typeof ops?.op_process_env_get === "function") {
      rawNodeOptions = ops.op_process_env_get("NODE_OPTIONS");
      if (rawNodeOptions === "\0worker") {
        rawNodeOptions = globalThis.process?.env?.NODE_OPTIONS;
      }
    } else {
      rawNodeOptions = globalThis.process?.env?.NODE_OPTIONS;
    }
    const nodeOptions = String(rawNodeOptions ?? "").trim();
    if (nodeOptions !== "") apply(nodeOptions.split(/\s+/));
    if (Array.isArray(globalThis.process?.execArgv)) apply(globalThis.process.execArgv);
    return enabled;
  };
  if (isEventSourceEnabled()) {
    loads.EventSource = () =>
      globalThis.__thinpack_require__("node:thinpack/internal/event_source").EventSource;
  }

  for (const [name, load] of Object.entries(loads)) {
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = load();
        Object.defineProperty(globalThis, name, {
          value, writable: true, configurable: true, enumerable: false,
        });
        return value;
      },
      set(value) {
        Object.defineProperty(globalThis, name, {
          value, writable: true, configurable: true, enumerable: false,
        });
      },
    });
  }
})();
