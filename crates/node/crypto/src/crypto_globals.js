(() => {
  for (const [name, exported] of [["CryptoKey", "CryptoKey"], ["crypto", "webcrypto"]]) {
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = globalThis.__thinpack_require__("node:crypto")[exported];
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
