(() => {
  Object.defineProperty(globalThis, "WebSocket", {
    configurable: true,
    enumerable: false,
    get() {
      const value =
        globalThis.__thinpack_require__("node:thinpack/internal/undici/websocket").WebSocket;
      Object.defineProperty(globalThis, "WebSocket", {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
      return value;
    },
    set(value) {
      Object.defineProperty(globalThis, "WebSocket", {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    },
  });
})();
