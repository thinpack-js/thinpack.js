(() => {
  for (const name of ["TextEncoder", "TextDecoder"]) {
    const install = (value) => {
      Object.defineProperty(globalThis, name, {
        value,
        configurable: true,
        enumerable: false,
        writable: true,
      });
    };
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = globalThis.__thinpack_require__("node:thinpack/internal/encoding")[name];
        install(value);
        return value;
      },
      set: install,
    });
  }
})();
