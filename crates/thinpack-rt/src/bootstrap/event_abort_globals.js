(() => {
  const loadEvent = () => globalThis.__thinpack_require__("node:thinpack/internal/event_impl");
  const loadAbort = () => globalThis.__thinpack_require__("node:thinpack/internal/abort_impl");

  const defineLazyGlobal = (name, load) => {
    const install = (value) => Object.defineProperty(globalThis, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = load()[name];
        install(value);
        return value;
      },
      set: install,
    });
  };

  for (const name of ["Event", "CustomEvent", "EventTarget"]) {
    defineLazyGlobal(name, loadEvent);
  }
  for (const name of ["AbortController", "AbortSignal"]) {
    defineLazyGlobal(name, loadAbort);
  }
})();
