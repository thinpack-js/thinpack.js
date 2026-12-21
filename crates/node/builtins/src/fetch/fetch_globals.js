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

  // Node only exposes EventSource with --experimental-eventsource and deletes
  // the global otherwise. The SSE client itself is not implemented here, so
  // the flag gets a constructor that fails loudly instead of a silent absence.
  const flags = [
    ...(globalThis.process?.execArgv ?? []),
    ...String(globalThis.process?.env?.NODE_OPTIONS ?? "").split(/\s+/),
  ];
  if (flags.includes("--experimental-eventsource")) {
    class EventSource {
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSED = 2;

      constructor() {
        const error = new Error(
          "EventSource is not implemented in this runtime",
        );
        error.code = "ERR_NOT_IMPLEMENTED";
        throw error;
      }
    }
    Object.defineProperty(globalThis, "EventSource", {
      value: EventSource,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
})();
