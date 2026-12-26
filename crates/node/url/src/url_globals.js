(() => {
  const defineLazy = (name, loader) => {
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = loader();
        Object.defineProperty(globalThis, name, {
          value,
          writable: true,
          configurable: true,
          enumerable: false,
        });
        return value;
      },
      set(value) {
        Object.defineProperty(globalThis, name, {
          value,
          writable: true,
          configurable: true,
          enumerable: false,
        });
      },
    });
  };

  const loadUrl = () => globalThis.__thinpack_require__("node:thinpack/internal/url_impl");
  defineLazy("URL", () => loadUrl().URL);
  defineLazy("URLSearchParams", () => loadUrl().URLSearchParams);
  defineLazy(
    "URLPattern",
    () => globalThis.__thinpack_require__("node:thinpack/internal/binding/url_pattern").URLPattern,
  );
})();
