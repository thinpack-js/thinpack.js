(() => {
  const stubs = new Map(), timerCallbacks = new Map();
  const promiseIdSymbol = Symbol("thinpack.promiseId");
  const timerIdSymbol = Symbol("thinpack.timerId");
  const timerKindSymbol = Symbol("thinpack.timerKind");
  const TIMEOUT_TIMER = 0, INTERVAL_TIMER = 1, IMMEDIATE_TIMER = 2;
  const NumberCtor = Number, TypeErrorCtor = TypeError;
  const numberIsFinite = Number.isFinite, mathFloor = Math.floor;
  const builtinErrors = new Map(Object.entries({ Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError }));
  const defineHidden = (target, name, value) =>
    Object.defineProperty(target, name, { value, writable: false, configurable: false, enumerable: false });
  const makeError = (name, message) => {
    const Ctor = builtinErrors.get(name);
    if (Ctor !== undefined) return new Ctor(message);
    const error = new Error(message);
    error.name = name;
    return error;
  };

  // Rust replaces the bridge methods on `internal` before user code runs.
  const internal = {
    createPromise(id) {
      const promise = new Promise((resolve, reject) => {
        stubs.set(id, { resolve, reject });
      });
      defineHidden(promise, promiseIdSymbol, id);
      return promise;
    },
    resolvePromise(id, value) {
      const stub = stubs.get(id);
      if (stub === undefined) return false;
      stubs.delete(id);
      stub.resolve(value);
      return true;
    },
    rejectPromise(id, name, message) {
      const stub = stubs.get(id);
      if (stub === undefined) return false;
      stubs.delete(id);
      stub.reject(makeError(name, message));
      return true;
    },
    invokeTimer(id, repeating) {
      const entry = timerCallbacks.get(id);
      if (entry === undefined) return false;
      if (!repeating) timerCallbacks.delete(id);
      try { entry.callback.apply(entry.handle, entry.args); }
      catch (error) { timerCallbacks.delete(id); throw error; }
      return true;
    },
  };

  const denoCore = globalThis.Deno.core;
  denoCore.setReportExceptionCallback((error) => internal.reportException(error));

  const promiseIdOf = (promise) => {
    if (promise === null || (typeof promise !== "object" && typeof promise !== "function")) return null;
    const id = promise[promiseIdSymbol];
    return typeof id === "number" ? id : null;
  };

  const thinpack = {};
  defineHidden(thinpack, "ops", {});
  defineHidden(thinpack, "internal", internal);
  for (const name of ["cancelPromise", "refPromise", "unrefPromise"]) {
    defineHidden(thinpack, name, (promise) => {
      const id = promiseIdOf(promise);
      return id === null ? false : internal[name](id);
    });
  }

  const normalizeTimerDelay = (value) => {
    const number = NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) return 1;
    return number > 2147483647 ? 2147483647 : mathFloor(number);
  };

  const handlePrototype = {
    ref() { internal.setTimerRef(this[timerIdSymbol], true); return this; },
    unref() { internal.setTimerRef(this[timerIdSymbol], false); return this; },
    hasRef() { return internal.timerHasRef(this[timerIdSymbol]); },
  };
  const timerHandlePrototype = Object.create(handlePrototype);
  timerHandlePrototype.refresh = function refresh() {
    internal.refreshTimer(this[timerIdSymbol]); return this;
  };
  const immediateHandlePrototype = Object.create(handlePrototype);

  const makeTimerHandle = (id, kind) => {
    const handle = Object.create(kind === IMMEDIATE_TIMER ? immediateHandlePrototype : timerHandlePrototype);
    defineHidden(handle, timerIdSymbol, id);
    defineHidden(handle, timerKindSymbol, kind);
    return handle;
  };

  const scheduleTimer = (kind, callback, delay, args) => {
    if (typeof callback !== "function") throw new TypeErrorCtor("Callback must be a function");
    const id = internal.scheduleTimer(kind, delay, true);
    const handle = makeTimerHandle(id, kind);
    timerCallbacks.set(id, { callback, args, handle });
    return handle;
  };

  const clearTimerHandle = (handle, expectedImmediate) => {
    if (handle === null || (typeof handle !== "object" && typeof handle !== "function")) return;
    const id = handle[timerIdSymbol];
    if (typeof id !== "number") return;
    if ((handle[timerKindSymbol] === IMMEDIATE_TIMER) !== expectedImmediate) return;
    timerCallbacks.delete(id);
    internal.clearTimer(id);
  };

  globalThis.setTimeout = (callback, delay = 0, ...args) => scheduleTimer(TIMEOUT_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setInterval = (callback, delay = 0, ...args) => scheduleTimer(INTERVAL_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setImmediate = (callback, ...args) => scheduleTimer(IMMEDIATE_TIMER, callback, 0, args);
  globalThis.clearTimeout = (handle) => clearTimerHandle(handle, false);
  globalThis.clearInterval = (handle) => clearTimerHandle(handle, false);
  globalThis.clearImmediate = (handle) => clearTimerHandle(handle, true);

  defineHidden(globalThis, "__thinpack", thinpack);
  delete globalThis.Deno;
})();
