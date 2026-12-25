(() => {
  if (typeof globalThis.Intl !== "undefined") return;
  const install = (value) => {
    Object.defineProperty(globalThis, "Intl", {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  };
  Object.defineProperty(globalThis, "Intl", {
    configurable: true,
    enumerable: false,
    get() {
      const value = globalThis.__thinpack_require__("node:thinpack/internal/intl_fallback");
      install(value);
      return value;
    },
    set: install,
  });
})();
