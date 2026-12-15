(() => {
  // QuickJS releases unreferenced objects immediately, whereas WeakRef targets must stay
  // alive until the end of the current microtask turn. Keep targets strongly referenced
  // until a queued microtask clears the kept set, then defer to the native WeakRef when
  // the target is still alive through another reference.
  const NativeWeakRef = globalThis.WeakRef;
  if (typeof NativeWeakRef === "function") {
    const scheduleMicrotask = globalThis.queueMicrotask;
    const kept = new Map();
    let scheduled = false;
    const clearKept = () => {
      kept.clear();
      scheduled = false;
    };
    const scheduleClear = () => {
      if (scheduled) return;
      scheduled = true;
      scheduleMicrotask(clearKept);
    };
    class WeakRef {
      #native;
      constructor(target) {
        if (target === null ||
            (typeof target !== "object" && typeof target !== "function")) {
          throw new TypeError("WeakRef target must be an object");
        }
        this.#native = new NativeWeakRef(target);
        kept.set(this, target);
        scheduleClear();
      }
      deref() {
        const target = kept.get(this);
        if (target !== undefined) {
          scheduleClear();
          return target;
        }
        return this.#native.deref();
      }
    }
    Object.defineProperty(WeakRef.prototype, Symbol.toStringTag, {
      value: "WeakRef",
      configurable: true,
    });
    globalThis.WeakRef = WeakRef;
  }

  const load = () => globalThis.__thinpack_require__("node:thinpack/internal/primordials");
  const install = (value) => Object.defineProperty(globalThis, "primordials", {
    value,
    writable: true,
    configurable: true,
    enumerable: false,
  });

  Object.defineProperty(globalThis, "primordials", {
    configurable: true,
    enumerable: false,
    get() {
      const value = load();
      install(value);
      return value;
    },
    set: install,
  });
})();
