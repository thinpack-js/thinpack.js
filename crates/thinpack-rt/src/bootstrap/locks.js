// W3C Web Locks API (`navigator.locks`), modeled after Node.js v26.13.1
// and https://w3c.github.io/web-locks/.

(() => {
  const kInitialize = Symbol("kInitialize");

  const illegalConstructor = () => {
    const error = new TypeError("Illegal constructor");
    error.code = "ERR_ILLEGAL_CONSTRUCTOR";
    return error;
  };

  const invalidArgType = (name, expected, actual) => {
    const received = actual === undefined
      ? "undefined"
      : actual === null
        ? "null"
        : typeof actual === "object"
          ? `an instance of ${actual.constructor?.name ?? "Object"}`
          : `type ${typeof actual} (${String(actual)})`;
    const error = new TypeError(
      `The "${name}" argument must be ${expected}. Received ${received}`,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };

  const abortError = () =>
    new DOMException("The operation was aborted", "AbortError");

  const notSupportedError = (message) =>
    new DOMException(message, "NotSupportedError");

  const makeEnumerable = (prototype, names) => {
    for (const name of names) {
      const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
      descriptor.enumerable = true;
      Object.defineProperty(prototype, name, descriptor);
    }
  };

  const invokeCallback = (callback, lock) => {
    try {
      return Promise.resolve(callback(lock));
    } catch (error) {
      return Promise.reject(error);
    }
  };

  class Lock {
    #name;
    #mode;

    constructor(token, name, mode) {
      if (token !== kInitialize) {
        throw illegalConstructor();
      }
      this.#name = name;
      this.#mode = mode;
    }

    get name() {
      return this.#name;
    }

    get mode() {
      return this.#mode;
    }
  }

  makeEnumerable(Lock.prototype, ["name", "mode"]);
  Object.defineProperty(Lock.prototype, Symbol.toStringTag, {
    __proto__: null,
    value: "Lock",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  class LockManager {
    #held = [];
    #pending = [];
    #clientId;

    constructor(token) {
      if (token !== kInitialize) {
        throw illegalConstructor();
      }
      this.#clientId = `thinpack-${Math.random().toString(16).slice(2, 10)}`;
    }

    async request(name, optionsOrCallback, maybeCallback) {
      this.#held; // Brand check before argument validation.

      let options;
      let callback;
      if (typeof optionsOrCallback === "function" && maybeCallback === undefined) {
        options = {};
        callback = optionsOrCallback;
      } else {
        options = optionsOrCallback ?? {};
        callback = maybeCallback;
      }

      if (typeof callback !== "function") {
        throw invalidArgType("callback", "of type function", callback);
      }
      if (typeof options !== "object" && typeof options !== "function") {
        throw invalidArgType("options", "of type object", options);
      }
      if (typeof name === "symbol") {
        throw new TypeError("Cannot convert a Symbol value to a string");
      }

      const lockName = String(name);
      if (lockName.startsWith("-")) {
        throw notSupportedError("Lock name may not start with hyphen");
      }

      const mode = options.mode === undefined ? "exclusive" : options.mode;
      if (mode !== "exclusive" && mode !== "shared") {
        const error = new TypeError(
          `mode '${mode}' is not a valid enum value of type LockMode.`,
        );
        error.code = "ERR_INVALID_ARG_VALUE";
        throw error;
      }

      const ifAvailable = Boolean(options.ifAvailable);
      const steal = Boolean(options.steal);
      const signal = options.signal;
      if (signal !== undefined && !(signal instanceof globalThis.AbortSignal)) {
        throw invalidArgType(
          "options.signal",
          "an instance of AbortSignal",
          signal,
        );
      }
      if (steal && ifAvailable) {
        throw notSupportedError("ifAvailable and steal are mutually exclusive");
      }
      if (steal && mode !== "exclusive") {
        throw notSupportedError('mode: "shared" and steal are mutually exclusive');
      }
      if (signal !== undefined && (steal || ifAvailable)) {
        throw notSupportedError(
          "signal cannot be used with steal or ifAvailable",
        );
      }
      if (signal?.aborted) {
        throw signal.reason;
      }

      if (ifAvailable && !this.#isGrantableAt(lockName, mode, this.#pending.length)) {
        return new Promise((resolve, reject) => {
          queueMicrotask(() => {
            invokeCallback(callback, null).then(resolve, reject);
          });
        });
      }

      return new Promise((resolve, reject) => {
        if (steal) {
          const stolen = [];
          for (let i = this.#held.length - 1; i >= 0; i--) {
            if (this.#held[i].name === lockName) {
              stolen.push(this.#held[i]);
              this.#held.splice(i, 1);
            }
          }
          const entry = this.#createEntry(lockName, mode);
          this.#held.push(entry);
          for (let i = stolen.length - 1; i >= 0; i--) {
            stolen[i].released = true;
            stolen[i].abort(abortError());
          }
          this.#runGranted(entry, callback, resolve, reject);
          return;
        }

        if (this.#isGrantableAt(lockName, mode, this.#pending.length)) {
          const entry = this.#createEntry(lockName, mode);
          this.#held.push(entry);
          this.#runGranted(entry, callback, resolve, reject);
          return;
        }

        const pending = {
          name: lockName,
          mode,
          clientId: this.#clientId,
          signal,
          onAbort: null,
          grant: () => {
            const entry = this.#createEntry(lockName, mode);
            this.#held.push(entry);
            this.#runGranted(entry, callback, resolve, reject);
          },
        };

        if (signal !== undefined) {
          pending.onAbort = () => {
            const index = this.#pending.indexOf(pending);
            if (index === -1) return;
            this.#pending.splice(index, 1);
            pending.onAbort = null;
            this.#processQueue();
            reject(signal.reason);
          };
          signal.addEventListener("abort", pending.onAbort, { once: true });
        }

        this.#pending.push(pending);
      });
    }

    async query() {
      this.#held; // Brand check.
      return {
        held: this.#held.map(({ name, mode, clientId }) => ({
          name,
          mode,
          clientId,
        })),
        pending: this.#pending.map(({ name, mode, clientId }) => ({
          name,
          mode,
          clientId,
        })),
      };
    }

    #createEntry(name, mode) {
      return {
        name,
        mode,
        clientId: this.#clientId,
        released: false,
        abort: () => {},
      };
    }

    #isGrantableAt(name, mode, queueIndex) {
      for (let i = 0; i < queueIndex; i++) {
        if (this.#pending[i].name === name) return false;
      }
      for (const held of this.#held) {
        if (held.name !== name) continue;
        if (mode === "exclusive" || held.mode === "exclusive") return false;
      }
      return true;
    }

    #runGranted(entry, callback, resolve, reject) {
      let settled = false;
      entry.abort = (error) => {
        if (settled) return;
        settled = true;
        entry.released = true;
        reject(error);
      };
      const lock = new Lock(kInitialize, entry.name, entry.mode);
      queueMicrotask(() => {
        if (settled) return;
        invokeCallback(callback, lock).then(
          (value) => {
            if (settled) return;
            settled = true;
            this.#release(entry);
            resolve(value);
          },
          (error) => {
            if (settled) return;
            settled = true;
            this.#release(entry);
            reject(error);
          },
        );
      });
    }

    #release(entry) {
      if (entry.released) return;
      entry.released = true;
      const index = this.#held.indexOf(entry);
      if (index !== -1) {
        this.#held.splice(index, 1);
      }
      this.#processQueue();
    }

    #processQueue() {
      let i = 0;
      while (i < this.#pending.length) {
        const req = this.#pending[i];
        if (this.#isGrantableAt(req.name, req.mode, i)) {
          this.#pending.splice(i, 1);
          if (req.onAbort !== null) {
            req.signal.removeEventListener("abort", req.onAbort);
            req.onAbort = null;
          }
          req.grant();
        } else {
          i++;
        }
      }
    }
  }

  makeEnumerable(LockManager.prototype, ["request", "query"]);
  Object.defineProperty(LockManager.prototype, Symbol.toStringTag, {
    __proto__: null,
    value: "LockManager",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  let locksInstance;
  const getLocks = () => {
    locksInstance ??= new LockManager(kInitialize);
    return locksInstance;
  };

  module.exports = { Lock, LockManager, getLocks };
})();
