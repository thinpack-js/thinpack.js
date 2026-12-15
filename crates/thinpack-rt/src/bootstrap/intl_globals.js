(() => {
  if (typeof globalThis.Intl !== "undefined") return;
  const load = () => globalThis.__thinpack_require__("node:thinpack/internal/intl_fallback");
  Object.defineProperty(globalThis, "Intl", {
    configurable: true,
    enumerable: false,
    get() {
      const value = load();
      Object.defineProperty(globalThis, "Intl", {
        value, writable: true, configurable: true, enumerable: false,
      });
      return value;
    },
    set(value) {
      Object.defineProperty(globalThis, "Intl", {
        value, writable: true, configurable: true, enumerable: false,
      });
    },
  });
})();
