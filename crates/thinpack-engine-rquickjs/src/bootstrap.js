
(() => {
  const stubs = new Map();
  const timerCallbacks = new Map();
  const promiseIdSymbol = Symbol("thinpack.promiseId");
  const timerIdSymbol = Symbol("thinpack.timerId");
  const timerKindSymbol = Symbol("thinpack.timerKind");
  const TIMEOUT = 0, INTERVAL = 1, IMMEDIATE = 2;
  const BigIntCtor = BigInt, NumberCtor = Number, StringCtor = String;
  const TypeErrorCtor = TypeError, Uint8ArrayCtor = Uint8Array;
  const arrayBufferIsView = ArrayBuffer.isView;
  const numberIsFinite = Number.isFinite, mathFloor = Math.floor;
  const errorAdditionalPropertyKeysSymbol =
    Symbol.for("errorAdditionalPropertyKeys");
  const errorClasses = new Map([
    ["Error", Error], ["EvalError", EvalError], ["RangeError", RangeError],
    ["ReferenceError", ReferenceError], ["SyntaxError", SyntaxError],
    ["TypeError", TypeError], ["URIError", URIError],
  ]);
  const hidden = (target, name, value) => Object.defineProperty(target, name, {
    value, writable: false, configurable: false, enumerable: false,
  });
  const errorStackHeader = (error) => {
    const name = error.name === undefined ? "Error" : StringCtor(error.name);
    const message = error.message === undefined ? "" : StringCtor(error.message);
    if (message === "") return name;
    if (name === "") return message;
    return name + ": " + message;
  };
  const normalizeErrorStack = (error, stack) => {
    if (typeof stack !== "string") return stack;
    if (stack !== "" && !stack.startsWith("    at ")) return stack;
    const frames = stack.endsWith("\n") ? stack.slice(0, -1) : stack;
    const header = errorStackHeader(error);
    return frames === "" ? header : header + "\n" + frames;
  };
  const nativeStackDescriptor = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
  if (nativeStackDescriptor !== undefined &&
      typeof nativeStackDescriptor.get === "function") {
    Object.defineProperty(Error.prototype, "stack", {
      configurable: true,
      enumerable: false,
      get() {
        return normalizeErrorStack(this, nativeStackDescriptor.get.call(this));
      },
      set: nativeStackDescriptor.set,
    });
  }
  const nativeCaptureStackTrace = Error.captureStackTrace;
  if (typeof nativeCaptureStackTrace === "function") {
    Object.defineProperty(Error, "captureStackTrace", {
      configurable: true,
      enumerable: false,
      writable: true,
      value: function captureStackTrace(target, constructorOpt) {
        const result = nativeCaptureStackTrace.call(this, target, constructorOpt);
        if (target !== null &&
            (typeof target === "object" || typeof target === "function")) {
          const descriptor = Object.getOwnPropertyDescriptor(target, "stack");
          if (descriptor !== undefined && "value" in descriptor) {
            const normalized = normalizeErrorStack(target, descriptor.value);
            if (normalized !== descriptor.value) {
              Object.defineProperty(target, "stack", { ...descriptor, value: normalized });
            }
          }
        }
        return result;
      },
    });
  }
  const applyErrorProperties = (error, properties) => {
    const keys = [];
    for (let index = 0; index + 1 < properties.length; index += 2) {
      const key = properties[index];
      const value = properties[index + 1];
      if (key !== "stack" && key in error) continue;
      Object.defineProperty(error, key, {
        value, writable: true, enumerable: true, configurable: true,
      });
      keys.push(key);
    }
    if (keys.length > 0) {
      Object.defineProperty(error, errorAdditionalPropertyKeysSymbol, {
        value: keys, writable: false, enumerable: false, configurable: false,
      });
    }
  };
  const makeError = (name, message, properties) => {
    const Ctor = errorClasses.get(name);
    let error;
    if (Ctor !== undefined) {
      error = new Ctor(message);
    } else {
      error = new Error(message);
      error.name = name;
    }
    if (properties !== undefined && properties !== null) {
      applyErrorProperties(error, properties);
    }
    return error;
  };
  const core = {
    createPromise(id) {
      let resolve;
      let reject;
      const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
      });
      hidden(promise, promiseIdSymbol, id);
      stubs.set(id, { resolve, reject });
      return promise;
    },
    resolvePromise(id, value) {
      const stub = stubs.get(id);
      if (stub === undefined) return false;
      stubs.delete(id);
      stub.resolve(value);
      return true;
    },
    rejectPromise(id, name, message, properties) {
      const stub = stubs.get(id);
      if (stub === undefined) return false;
      stubs.delete(id);
      stub.reject(makeError(name, message, properties));
      return true;
    },
    moduleEvaluated() {},
    moduleRejected() {},
    trackModule(specifier, promise) {
      promise.then(() => core.moduleEvaluated(specifier),
                   (reason) => core.moduleRejected(specifier, reason));
    },
    invokeTimer(id, repeating) {
      const entry = timerCallbacks.get(id);
      if (entry === undefined) return false;
      if (!repeating) timerCallbacks.delete(id);
      try {
        entry.callback.apply(entry.handle, entry.args);
      } catch (error) {
        const reporter = core.reportExceptionCallback;
        if (typeof reporter === "function") {
          try {
            reporter(error);
          } catch (fatal) {
            timerCallbacks.delete(id);
            throw fatal;
          }
          return true;
        }
        timerCallbacks.delete(id);
        throw error;
      } finally {
        if (!repeating && entry.handle !== null && typeof entry.handle === "object") {
          entry.handle._destroyed = true;
        }
      }
      return true;
    },
    makeError,
    bigIntToString: (value) => StringCtor(value),
    bigIntFromString: (text) => BigIntCtor(text),
    arrayBufferViewBytes: (value) =>
      arrayBufferIsView(value)
        ? new Uint8ArrayCtor(value.buffer, value.byteOffset, value.byteLength)
        : null,
    writeArrayBufferViewBytes: (target, source) => {
      if (!arrayBufferIsView(target)) {
        return "mutable buffer argument is not an ArrayBuffer view";
      }
      let view;
      try {
        view = new Uint8ArrayCtor(target.buffer, target.byteOffset, target.byteLength);
      } catch (error) {
        const detail = error instanceof Error ? `: ${error.message}` : "";
        return `mutable buffer argument is detached${detail}`;
      }
      if (view.length !== source.length) {
        return `mutable buffer length changed from ${source.length} to ${view.length}`;
      }
      view.set(source);
      return "";
    },
  };
  hidden(globalThis, "__engineCore", core);

  const promiseIdOf = (promise) => {
    if (promise === null ||
        (typeof promise !== "object" && typeof promise !== "function")) return null;
    const id = promise[promiseIdSymbol];
    return typeof id === "number" ? id : null;
  };
  hidden(core, "promiseIdOf", promiseIdOf);
  hidden(core, "timerIdSymbol", timerIdSymbol);
  hidden(core, "timerKindSymbol", timerKindSymbol);
  hidden(core, "registerTimerCallback", (id, callback, args, handle) => {
    timerCallbacks.set(id, { callback, args, handle });
  });
  hidden(core, "unregisterTimerCallback", (id) => {
    timerCallbacks.delete(id);
  });
  hidden(core, "registerErrorClass", (name, errorClass) => {
    if (typeof name !== "string") {
      throw new TypeErrorCtor("Error class name must be a string");
    }
    if (typeof errorClass !== "function") {
      throw new TypeErrorCtor("Error class must be a constructor");
    }
    if (errorClasses.has(name)) {
      throw new TypeErrorCtor(`Error class for "${name}" already registered`);
    }
    errorClasses.set(name, errorClass);
  });
  const thinpack = {};
  hidden(thinpack, "ops", {});
  for (const name of ["cancelPromise", "refPromise", "unrefPromise"]) {
    hidden(thinpack, name, (promise) => {
      const id = promiseIdOf(promise);
      return id === null ? false : core[name](id);
    });
  }

  const normalizeTimerDelay = (value) => {
    const number = NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) return 1;
    return number > 2147483647 ? 2147483647 : mathFloor(number);
  };
  const timerHandlePrototype = {
    ref() { core.setTimerRef(this[timerIdSymbol], true); return this; },
    unref() { core.setTimerRef(this[timerIdSymbol], false); return this; },
    hasRef() { return core.timerHasRef(this[timerIdSymbol]); },
    refresh() { core.refreshTimer(this[timerIdSymbol]); return this; },
  };
  const immediateHandlePrototype = { ...timerHandlePrototype };
  delete immediateHandlePrototype.refresh;
  const makeTimerHandle = (id, kind) => {
    const handle = Object.create(
      kind === IMMEDIATE ? immediateHandlePrototype : timerHandlePrototype,
    );
    hidden(handle, timerIdSymbol, id);
    hidden(handle, timerKindSymbol, kind);
    return handle;
  };
  const scheduleTimer = (kind, callback, delay, args) => {
    if (typeof callback !== "function") throw new TypeErrorCtor("Callback must be a function");
    const id = core.scheduleTimer(kind, delay, true);
    const handle = makeTimerHandle(id, kind);
    timerCallbacks.set(id, { callback, args, handle });
    return handle;
  };
  const clearTimerHandle = (handle, expectedImmediate) => {
    if (handle === null ||
        (typeof handle !== "object" && typeof handle !== "function")) return;
    const id = handle[timerIdSymbol];
    if (typeof id !== "number") return;
    if ((handle[timerKindSymbol] === IMMEDIATE) !== expectedImmediate) return;
    timerCallbacks.delete(id);
    core.clearTimer(id);
  };
  globalThis.setTimeout = (callback, delay = 0, ...args) =>
    scheduleTimer(TIMEOUT, callback, normalizeTimerDelay(delay), args);
  globalThis.setInterval = (callback, delay = 0, ...args) =>
    scheduleTimer(INTERVAL, callback, normalizeTimerDelay(delay), args);
  globalThis.setImmediate = (callback, ...args) =>
    scheduleTimer(IMMEDIATE, callback, 0, args);
  globalThis.clearTimeout = globalThis.clearInterval =
    (handle) => clearTimerHandle(handle, false);
  globalThis.clearImmediate = (handle) => clearTimerHandle(handle, true);
  hidden(globalThis, "__thinpack", thinpack);
})();
