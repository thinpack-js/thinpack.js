(() => {
  const stubs = new Map();
  const timerCallbacks = new Map();
  const promiseIdSymbol = Symbol("thinpack.promiseId");
  const timerIdSymbol = Symbol("thinpack.timerId");
  const timerKindSymbol = Symbol("thinpack.timerKind");
  const TIMEOUT_TIMER = 0;
  const INTERVAL_TIMER = 1;
  const IMMEDIATE_TIMER = 2;
  const NumberCtor = Number;
  const StringCtor = String;
  const TypeErrorCtor = TypeError;
  const arrayBufferIsView = ArrayBuffer.isView;
  const Uint8ArrayCtor = Uint8Array;
  const numberIsFinite = Number.isFinite;
  const mathFloor = Math.floor;
  const builtinErrors = new Map([
    ["Error", Error],
    ["EvalError", EvalError],
    ["RangeError", RangeError],
    ["ReferenceError", ReferenceError],
    ["SyntaxError", SyntaxError],
    ["TypeError", TypeError],
    ["URIError", URIError],
  ]);
  const makeError = (name, message) => {
    const Ctor = builtinErrors.get(name);
    if (Ctor !== undefined) {
      return new Ctor(message);
    }
    const error = new Error(message);
    error.name = name;
    return error;
  };

  const internal = {
    createPromise(id) {
      let resolve;
      let reject;
      const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
      });
      Object.defineProperty(promise, promiseIdSymbol, {
        value: id,
        writable: false,
        configurable: false,
        enumerable: false,
      });
      stubs.set(id, { resolve, reject });
      return promise;
    },
    resolvePromise(id, value) {
      const stub = stubs.get(id);
      if (stub === undefined) {
        return false;
      }
      stubs.delete(id);
      stub.resolve(value);
      return true;
    },
    rejectPromise(id, name, message) {
      const stub = stubs.get(id);
      if (stub === undefined) {
        return false;
      }
      stubs.delete(id);
      stub.reject(makeError(name, message));
      return true;
    },
    invokeTimer(id, repeating) {
      const entry = timerCallbacks.get(id);
      if (entry === undefined) {
        return false;
      }
      if (!repeating) {
        timerCallbacks.delete(id);
      }
      try {
        entry.callback.apply(entry.handle, entry.args);
      } catch (error) {
        timerCallbacks.delete(id);
        throw error;
      }
      return true;
    },
    makeError,
    arrayBufferViewBytes(value) {
      if (!arrayBufferIsView(value)) {
        return null;
      }
      return new Uint8ArrayCtor(
        value.buffer,
        value.byteOffset,
        value.byteLength,
      );
    },
    // Replaced by Rust callbacks before any user code runs.
    scheduleTimer() {
      throw new Error("timer bridge is not installed");
    },
    clearTimer() {
      throw new Error("timer bridge is not installed");
    },
    setTimerRef() {
      throw new Error("timer bridge is not installed");
    },
    timerHasRef() {
      throw new Error("timer bridge is not installed");
    },
    refreshTimer() {
      throw new Error("timer bridge is not installed");
    },
    cancelPromise() {
      throw new Error("promise bridge is not installed");
    },
    refPromise() {
      throw new Error("promise bridge is not installed");
    },
    unrefPromise() {
      throw new Error("promise bridge is not installed");
    },
    reportException() {
      throw new Error("exception bridge is not installed");
    },
  };

  const denoCore = globalThis.Deno.core;
  denoCore.setReportExceptionCallback((error) => {
    internal.reportException(error);
  });

  const promiseIdOf = (promise) => {
    if (
      promise === null ||
      (typeof promise !== "object" && typeof promise !== "function")
    ) {
      return null;
    }
    const id = promise[promiseIdSymbol];
    return typeof id === "number" ? id : null;
  };

  const thinpack = {};
  const defineHidden = (target, name, value) => {
    Object.defineProperty(target, name, {
      value,
      writable: false,
      configurable: false,
      enumerable: false,
    });
  };
  defineHidden(thinpack, "ops", {});
  defineHidden(thinpack, "internal", internal);
  defineHidden(thinpack, "cancelPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : internal.cancelPromise(id);
  });
  defineHidden(thinpack, "refPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : internal.refPromise(id);
  });
  defineHidden(thinpack, "unrefPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : internal.unrefPromise(id);
  });

  const normalizeTimerDelay = (value) => {
    const number = NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) {
      return 1;
    }
    if (number > 2147483647) {
      return 2147483647;
    }
    return mathFloor(number);
  };

  const timerHandlePrototype = {
    ref() {
      internal.setTimerRef(this[timerIdSymbol], true);
      return this;
    },
    unref() {
      internal.setTimerRef(this[timerIdSymbol], false);
      return this;
    },
    hasRef() {
      return internal.timerHasRef(this[timerIdSymbol]);
    },
    refresh() {
      internal.refreshTimer(this[timerIdSymbol]);
      return this;
    },
  };

  const immediateHandlePrototype = {
    ref() {
      internal.setTimerRef(this[timerIdSymbol], true);
      return this;
    },
    unref() {
      internal.setTimerRef(this[timerIdSymbol], false);
      return this;
    },
    hasRef() {
      return internal.timerHasRef(this[timerIdSymbol]);
    },
  };

  const makeTimerHandle = (id, kind) => {
    const handle = Object.create(
      kind === IMMEDIATE_TIMER ? immediateHandlePrototype : timerHandlePrototype,
    );
    Object.defineProperty(handle, timerIdSymbol, {
      value: id,
      writable: false,
      configurable: false,
      enumerable: false,
    });
    Object.defineProperty(handle, timerKindSymbol, {
      value: kind,
      writable: false,
      configurable: false,
      enumerable: false,
    });
    return handle;
  };

  const scheduleTimer = (kind, callback, delay, args) => {
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("Callback must be a function");
    }
    const id = internal.scheduleTimer(kind, delay, true);
    const handle = makeTimerHandle(id, kind);
    timerCallbacks.set(id, { callback, args, handle });
    return handle;
  };

  const clearTimerHandle = (handle, expectedImmediate) => {
    if (
      handle === null ||
      (typeof handle !== "object" && typeof handle !== "function")
    ) {
      return;
    }
    const id = handle[timerIdSymbol];
    if (typeof id !== "number") {
      return;
    }
    const isImmediate = handle[timerKindSymbol] === IMMEDIATE_TIMER;
    if (isImmediate !== expectedImmediate) {
      return;
    }
    timerCallbacks.delete(id);
    internal.clearTimer(id);
  };

  globalThis.setTimeout = (callback, delay = 0, ...args) =>
    scheduleTimer(TIMEOUT_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setInterval = (callback, delay = 0, ...args) =>
    scheduleTimer(INTERVAL_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setImmediate = (callback, ...args) =>
    scheduleTimer(IMMEDIATE_TIMER, callback, 0, args);
  globalThis.clearTimeout = (handle) => {
    clearTimerHandle(handle, false);
  };
  globalThis.clearInterval = (handle) => {
    clearTimerHandle(handle, false);
  };
  globalThis.clearImmediate = (handle) => {
    clearTimerHandle(handle, true);
  };

  Object.defineProperty(globalThis, "__thinpack", {
    value: thinpack,
    writable: false,
    configurable: false,
    enumerable: false,
  });
  delete globalThis.Deno;
})();
