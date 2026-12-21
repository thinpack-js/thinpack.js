// AbortSignal follows Node.js v26.13.1 lib/internal/abort_controller.js (MIT,
// https://github.com/nodejs/node): one EventTarget implementation and one
// dispatch path are shared with the global EventTarget.

(() => {
  const {
    Event,
    EventTarget,
    defineEventHandler,
    kTrustEvent,
    kWeakHandler,
    kResistStopPropagation,
    kMaxEventTargetListeners,
  } = globalThis.__thinpack_event ??
    require("node:thinpack/internal/event_impl");

  const kAborted = Symbol("kAborted");
  const kReason = Symbol("kReason");
  const kSignal = Symbol("kSignal");
  const kDontThrow = Symbol("kDontThrow");
  const kInspect = Symbol.for("nodejs.util.inspect.custom");

  let inspectValue;
  const inspect = (value, options) => {
    inspectValue ??= require("node:thinpack/internal/util/inspect").inspect;
    return inspectValue(value, options);
  };

  function customInspect(self, value, depth, options) {
    if (depth < 0) return self;
    const opts = {
      ...options,
      depth: options?.depth == null ? null : options.depth - 1,
    };
    return `${self.constructor.name} ${inspect(value, opts)}`;
  }

  const abortError = () =>
    new DOMException("This operation was aborted", "AbortError");

  const timeoutError = () =>
    new DOMException("The operation was aborted due to timeout", "TimeoutError");

  const invalidArgType = (name, expected, actual) => {
    const error = new TypeError(
      `The "${name}" argument must be ${expected}. Received ${String(actual)}`,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };

  function makeEnumerable(prototype, names) {
    const descriptors = Object.getOwnPropertyDescriptors(prototype);
    for (const name of names) {
      const descriptor = descriptors[name];
      descriptor.enumerable = true;
      Object.defineProperty(prototype, name, descriptor);
    }
  }

  function abortSignal(signal, reason) {
    if (signal[kAborted]) return;
    signal[kAborted] = true;
    signal[kReason] = reason;
    signal.dispatchEvent(new Event("abort", { [kTrustEvent]: true }));
  }

  class AbortSignal extends EventTarget {
    constructor(token) {
      if (token !== kDontThrow) {
        const error = new TypeError("Illegal constructor");
        error.code = "ERR_ILLEGAL_CONSTRUCTOR";
        throw error;
      }
      super();
      this[kMaxEventTargetListeners] = 0;
      this[kAborted] = false;
      this[kReason] = undefined;
    }

    get aborted() {
      return this[kAborted];
    }

    get reason() {
      return this[kReason];
    }

    throwIfAborted() {
      if (this[kAborted]) throw this[kReason];
    }

    [kInspect](depth, options) {
      return customInspect(this, { aborted: this.aborted }, depth, options);
    }

    static abort(reason = abortError()) {
      const signal = new AbortSignal(kDontThrow);
      signal[kAborted] = true;
      signal[kReason] = reason;
      return signal;
    }

    static any(signals) {
      const sources = Array.from(signals);
      for (const source of sources) {
        if (!(source instanceof AbortSignal)) {
          throw invalidArgType("signals", "sequence of AbortSignal", source);
        }
      }

      const signal = new AbortSignal(kDontThrow);
      const removers = [];

      const abort = (reason) => {
        if (signal[kAborted]) return;
        abortSignal(signal, reason);
        for (const remove of removers) remove();
        removers.length = 0;
      };

      for (const source of sources) {
        if (source[kAborted]) {
          abort(source[kReason]);
          break;
        }
        const onAbort = () => abort(source[kReason]);
        source.addEventListener("abort", onAbort, {
          __proto__: null,
          once: true,
          [kWeakHandler]: signal,
          [kResistStopPropagation]: true,
        });
        removers.push(() => source.removeEventListener("abort", onAbort));
      }
      return signal;
    }

    static timeout(milliseconds) {
      const signal = new AbortSignal(kDontThrow);
      const timer = setTimeout(
        () => abortSignal(signal, timeoutError()),
        milliseconds,
      );
      if (typeof timer.unref === "function") timer.unref();
      return signal;
    }
  }

  makeEnumerable(AbortSignal.prototype, ["aborted", "reason", "throwIfAborted"]);
  Object.defineProperty(AbortSignal.prototype, Symbol.toStringTag, {
    __proto__: null,
    writable: false,
    enumerable: false,
    configurable: true,
    value: "AbortSignal",
  });
  defineEventHandler(AbortSignal.prototype, "abort");

  class AbortController {
    get signal() {
      this[kSignal] ??= new AbortSignal(kDontThrow);
      return this[kSignal];
    }

    abort(reason = abortError()) {
      this[kSignal] ??= new AbortSignal(kDontThrow);
      abortSignal(this[kSignal], reason);
    }

    [kInspect](depth, options) {
      return customInspect(this, { signal: this.signal }, depth, options);
    }
  }

  makeEnumerable(AbortController.prototype, ["signal", "abort"]);
  Object.defineProperty(AbortController.prototype, Symbol.toStringTag, {
    __proto__: null,
    writable: false,
    enumerable: false,
    configurable: true,
    value: "AbortController",
  });

  function aborted(signal, resource) {
    if (
      signal === undefined ||
      signal === null ||
      typeof signal !== "object" ||
      !("aborted" in signal)
    ) {
      const error = new TypeError(
        `The "signal" argument must be an instance of AbortSignal. Received ${String(signal)}`,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (
      resource === null ||
      (typeof resource !== "object" && typeof resource !== "function")
    ) {
      const error = new TypeError(
        `The "resource" argument must be of type object. Received ${
          resource === undefined
            ? "undefined"
            : typeof resource === "object"
              ? "null"
              : `type ${typeof resource} (${String(resource)})`
        }`,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (signal.aborted) return Promise.resolve();
    return new Promise((resolve) => {
      signal.addEventListener("abort", resolve, {
        __proto__: null,
        once: true,
        [kWeakHandler]: resource,
        [kResistStopPropagation]: true,
      });
    });
  }

  // The globals are installed by the lazy startup getter
  // (event_abort_globals.js); this module owns the classes and internal table.
  const internal = { AbortController, AbortSignal, aborted };
  Object.defineProperty(globalThis, "__thinpack_abort", {
    value: internal,
    writable: false,
    configurable: false,
    enumerable: false,
  });
  module.exports = internal;
})();
