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
})();
