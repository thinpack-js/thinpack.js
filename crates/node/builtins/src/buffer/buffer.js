(() => {
  for (const name of ["Buffer", "Blob", "File", "atob", "btoa"]) {
    const install = (value) => {
      Object.defineProperty(globalThis, name, {
        configurable: true,
        enumerable: false,
        value,
        writable: true,
      });
    };

    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = globalThis.__thinpack_require__("node:buffer")[name];
        install(value);
        return value;
      },
      set: install,
    });
  }
})();
