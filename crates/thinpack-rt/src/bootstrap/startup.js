(() => {
  const defineGlobal = (name, value) => {
    Object.defineProperty(globalThis, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  };

  const defineLazyGlobal = (name, load) => {
    const install = (value) => defineGlobal(name, value);
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        const value = load();
        install(value);
        return value;
      },
      set: install,
    });
  };

  const loadEventImpl = () =>
    globalThis.__thinpack_require__("node:thinpack/internal/event_impl");

  // globalThis implements EventTarget so reportError and error handlers work
  // from the global scope, as on a web worker global.
  for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"]) {
    defineGlobal(name, function (...args) {
      return loadEventImpl().EventTarget.prototype[name].apply(globalThis, args);
    });
  }
  let globalErrorHandlerInstalled = false;
  const installGlobalErrorHandler = () => {
    if (globalErrorHandlerInstalled) return;
    globalErrorHandlerInstalled = true;
    loadEventImpl().defineEventHandler(globalThis, "error", "error", true);
  };
  Object.defineProperty(globalThis, "onerror", {
    configurable: true,
    enumerable: true,
    get() {
      installGlobalErrorHandler();
      return globalThis.onerror;
    },
    set(value) {
      installGlobalErrorHandler();
      globalThis.onerror = value;
    },
  });

  // DOMException
  const domCodes = {
    INDEX_SIZE_ERR: 1, DOMSTRING_SIZE_ERR: 2, HIERARCHY_REQUEST_ERR: 3,
    WRONG_DOCUMENT_ERR: 4, INVALID_CHARACTER_ERR: 5, NO_DATA_ALLOWED_ERR: 6,
    NO_MODIFICATION_ALLOWED_ERR: 7, NOT_FOUND_ERR: 8, NOT_SUPPORTED_ERR: 9,
    INUSE_ATTRIBUTE_ERR: 10, INVALID_STATE_ERR: 11, SYNTAX_ERR: 12,
    INVALID_MODIFICATION_ERR: 13, NAMESPACE_ERR: 14, INVALID_ACCESS_ERR: 15,
    VALIDATION_ERR: 16, TYPE_MISMATCH_ERR: 17, SECURITY_ERR: 18,
    NETWORK_ERR: 19, ABORT_ERR: 20, URL_MISMATCH_ERR: 21,
    QUOTA_EXCEEDED_ERR: 22, TIMEOUT_ERR: 23, INVALID_NODE_TYPE_ERR: 24,
    DATA_CLONE_ERR: 25,
    IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4,
    InvalidCharacterError: 5, NoModificationAllowedError: 7,
    NotFoundError: 8, NotSupportedError: 9, InUseAttributeError: 10,
    InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13,
    NamespaceError: 14, InvalidAccessError: 15, TypeMismatchError: 17,
    SecurityError: 18, NetworkError: 19, AbortError: 20,
    URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23,
    InvalidNodeTypeError: 24, DataCloneError: 25,
  };

  class DOMException extends Error {
    constructor(message = "", name = "Error") {
      super(message);
      this.name = name;
      this.code = domCodes[name] ?? 0;
    }
  }

  defineGlobal("DOMException", DOMException);
  Object.defineProperty(globalThis, "__thinpack_dom_exception", {
    value: DOMException,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // structuredClone
  const dataCloneError = (message) => new DOMException(message, "DataCloneError");

  // `worker_threads.markAsUncloneable` marks an object so cloning it throws; the set lives on
  // globalThis because the worker_threads module owns the marking and this bootstrap owns the
  // cloning, and neither can reach the other's scope.
  const uncloneable = new WeakSet();
  Object.defineProperty(globalThis, "__thinpack_uncloneable", {
    value: uncloneable,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // `markAsUntransferable` marks objects that cannot be moved through a
  // transfer list; the core serializer consults the same per-realm set.
  const untransferable = new WeakSet();
  Object.defineProperty(globalThis, "__thinpack_untransferable", {
    value: untransferable,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  const cloneValue = (value, seen) => {
    if (value === null || typeof value !== "object") {
      if (typeof value === "function" || typeof value === "symbol") {
        throw dataCloneError("Value could not be cloned");
      }
      return value;
    }
    if (seen.has(value)) return seen.get(value);

    if (value instanceof Date) return new Date(value.getTime());
    if (value instanceof RegExp) return new RegExp(value.source, value.flags);
    if (value instanceof ArrayBuffer) {
      const copy = new ArrayBuffer(value.byteLength);
      new Uint8Array(copy).set(new Uint8Array(value));
      return copy;
    }
    if (ArrayBuffer.isView(value)) {
      const buffer = cloneValue(value.buffer, seen);
      if (value instanceof DataView) {
        return new DataView(buffer, value.byteOffset, value.byteLength);
      }
      return new value.constructor(buffer, value.byteOffset, value.length);
    }
    if (typeof Blob !== "undefined" && value instanceof Blob) {
      const blob = new Blob([value], { type: value.type });
      if (typeof File !== "undefined" && value instanceof File) {
        return new File([blob], value.name, {
          type: value.type,
          lastModified: value.lastModified,
        });
      }
      return blob;
    }
    if (value instanceof Map) {
      const copy = new Map();
      seen.set(value, copy);
      for (const [key, entry] of value) {
        copy.set(cloneValue(key, seen), cloneValue(entry, seen));
      }
      return copy;
    }
    if (value instanceof Set) {
      const copy = new Set();
      seen.set(value, copy);
      for (const entry of value) copy.add(cloneValue(entry, seen));
      return copy;
    }
    if (Array.isArray(value)) {
      const copy = [];
      seen.set(value, copy);
      for (const entry of value) copy.push(cloneValue(entry, seen));
      return copy;
    }

    if (uncloneable.has(value)) {
      throw dataCloneError("Cannot clone object of unsupported type.");
    }
    const prototype = Object.getPrototypeOf(value);
    if (prototype !== Object.prototype && prototype !== null) {
      throw dataCloneError("Value could not be cloned");
    }
    const copy = Object.create(prototype);
    seen.set(value, copy);
    for (const key of Object.keys(value)) {
      copy[key] = cloneValue(value[key], seen);
    }
    return copy;
  };

  const structuredClone = (value, options = {}) => {
    if (options && options.transfer !== undefined && options.transfer.length > 0) {
      const error = new Error("structuredClone with a transfer list is not implemented yet");
      error.code = "ERR_NOT_IMPLEMENTED";
      throw error;
    }
    return cloneValue(value, new Map());
  };

  defineGlobal("structuredClone", structuredClone);
  Object.defineProperty(globalThis, "__thinpack_structured_clone", {
    value: structuredClone,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  // Navigator follows Node.js v26.13.1 lib/internal/navigator.js, including
  // the W3C Web Locks API (`navigator.locks`).
  const kNavigatorInitialize = Symbol("kInitialize");
  let navigatorHost;
  const getNavigatorHost = () => {
    if (navigatorHost === undefined) {
      const [platform, arch, nodeMajor, hardwareConcurrency, language] =
        globalThis.__thinpack.core.ops.op_navigator_info().split("\0");
      navigatorHost = {
        platform,
        arch,
        nodeMajor,
        hardwareConcurrency: Number(hardwareConcurrency),
        language,
      };
    }
    return navigatorHost;
  };

  const getNavigatorPlatform = (arch, platform) => {
    if (platform === "darwin") return "MacIntel";
    if (platform === "win32") return "Win32";
    if (platform === "linux") {
      if (arch === "ia32") return "Linux i686";
      if (arch === "x64") return "Linux x86_64";
      return `Linux ${arch}`;
    }
    if (platform === "freebsd") {
      if (arch === "ia32") return "FreeBSD i386";
      if (arch === "x64") return "FreeBSD amd64";
      return `FreeBSD ${arch}`;
    }
    if (platform === "openbsd") {
      if (arch === "ia32") return "OpenBSD i386";
      if (arch === "x64") return "OpenBSD amd64";
      return `OpenBSD ${arch}`;
    }
    if (platform === "sunos") {
      if (arch === "ia32") return "SunOS i86pc";
      return `SunOS ${arch}`;
    }
    if (platform === "aix") return "AIX";
    return `${platform[0].toUpperCase()}${platform.slice(1)} ${arch}`;
  };

  class Navigator {
    #availableParallelism;
    #userAgent;
    #platform;
    #languages;
    #locks;

    constructor() {
      if (arguments[0] === kNavigatorInitialize) return;
      const error = new TypeError("Illegal constructor");
      error.code = "ERR_ILLEGAL_CONSTRUCTOR";
      throw error;
    }

    get hardwareConcurrency() {
      this.#availableParallelism ??= getNavigatorHost().hardwareConcurrency;
      return this.#availableParallelism;
    }

    get language() {
      // Brand-check like Node even though this getter reads no private value.
      this.#languages;
      return getNavigatorHost().language || "en-US";
    }

    get languages() {
      this.#languages ??= Object.freeze([this.language]);
      return this.#languages;
    }

    get userAgent() {
      this.#userAgent ??= `Node.js/${getNavigatorHost().nodeMajor}`;
      return this.#userAgent;
    }

    get platform() {
      this.#platform ??= getNavigatorPlatform(
        getNavigatorHost().arch,
        getNavigatorHost().platform,
      );
      return this.#platform;
    }

    get locks() {
      this.#locks ??= globalThis.__thinpack_require__("node:thinpack/internal/locks").getLocks();
      return this.#locks;
    }
  }

  for (const name of [
    "hardwareConcurrency",
    "language",
    "languages",
    "userAgent",
    "platform",
    "locks",
  ]) {
    const descriptor = Object.getOwnPropertyDescriptor(Navigator.prototype, name);
    descriptor.enumerable = true;
    Object.defineProperty(Navigator.prototype, name, descriptor);
  }
  defineGlobal("Navigator", Navigator);

  let navigatorInstance;
  const navigatorGetter = function() {
    navigatorInstance ??= new Navigator(kNavigatorInitialize);
    return navigatorInstance;
  };
  Object.defineProperty(navigatorGetter, "name", { value: "get navigator" });
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    enumerable: true,
    get: navigatorGetter,
  });

  // Node globals & reportError
  if (typeof globalThis.global === "undefined") {
    defineGlobal("global", globalThis);
  }

  // reportError lives with the event implementation (ported from Deno's
  // ext/web/02_event.js); this lazy wrapper keeps the bootstrap entry point
  // available before the event module loads.
  defineGlobal("reportError", function reportError(error) {
    const impl = loadEventImpl();
    return impl.reportError.apply(this, arguments);
  });

  // Lazy globals: Event, CustomEvent, MessageEvent, CloseEvent, ErrorEvent,
  // EventTarget, AbortController, AbortSignal, TextEncoder, TextDecoder, and
  // fallback Intl.
  for (const name of [
    "Event",
    "CustomEvent",
    "MessageEvent",
    "CloseEvent",
    "ErrorEvent",
    "EventTarget",
  ]) {
    defineLazyGlobal(name, () => globalThis.__thinpack_require__("node:thinpack/internal/event_impl")[name]);
  }
  for (const name of ["AbortController", "AbortSignal"]) {
    defineLazyGlobal(name, () => globalThis.__thinpack_require__("node:thinpack/internal/abort_impl")[name]);
  }
  for (const name of ["TextEncoder", "TextDecoder"]) {
    defineLazyGlobal(name, () => globalThis.__thinpack_require__("node:thinpack/internal/encoding")[name]);
  }
  if (typeof globalThis.Intl === "undefined") {
    defineLazyGlobal("Intl", () => globalThis.__thinpack_require__("node:thinpack/internal/intl_fallback"));
  }
})();
