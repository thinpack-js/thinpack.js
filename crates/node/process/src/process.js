(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;

  const fields = (raw) => (raw === "" ? [] : raw.split("\0"));

  const [platform, arch, pidText] = fields(ops.op_process_info());
  const pid = Number(pidText);
  let processIds;
  const readProcessIds = () => processIds ??= ops.op_process_ids();
  const [rawArgv0 = "", ...argv] = fields(ops.op_process_argv());
  const executable = argv[0] ?? rawArgv0;
  const invocation = ops.op_thinpack_invocation?.();
  if (typeof invocation === "string" && invocation.length > 0) {
    argv.splice(1, 0, invocation);
  }
  const argv0Override = ops.op_thinpack_argv0?.();
  const argv0 = typeof argv0Override === "string" && argv0Override.length > 0
    ? argv0Override
    : rawArgv0;
  const execArgvRaw = ops.op_thinpack_exec_argv?.();
  const execArgv = typeof execArgvRaw === "string" ? fields(execArgvRaw) : [];
  Object.defineProperty(globalThis, "__thinpack_async_hooks_active", {
    value: globalThis.__thinpack_async_hooks_active ?? 0,
    writable: true,
    enumerable: false,
    configurable: true,
  });

  const loadEnv = () => {
    const snapshot = ops.op_worker_env?.();
    if (snapshot) return JSON.parse(snapshot);
    return ops.op_process_env();
  };

  const invalidArgument = (name, expected) => {
    const error = new TypeError(
      'The "' + name + '" argument must be of type ' + expected,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };
  const internalErrors = () =>
    globalThis.__thinpack_require__("node:thinpack/internal/errors");
  const internalValidators = () =>
    globalThis.__thinpack_require__("node:thinpack/internal/validators");

  // Color support belongs to the terminal environment, not to a stream. The
  // shared implementation loads on first use: extension startup scripts run
  // before a packed runtime installs the builtin sources a `require` needs.
  let ttyColors;
  const ttyColorSupport = () =>
    ttyColors ??= globalThis.__thinpack_require__("node:thinpack/internal/tty");

  // `process.stdin` is the only readable stdio stream, so it owns the one raw
  // mode the process surface exposes.
  let stdinRawMode = false;
  const setRawMode = (mode) => {
    let rawMode;
    if (mode === "io" || mode === "raw") {
      rawMode = mode;
    } else if (typeof mode === "string") {
      const { codes } = internalErrors();
      throw new codes.ERR_INVALID_ARG_VALUE(
        "mode", mode, "must be true, false, 'raw', or 'io'",
      );
    } else {
      rawMode = mode ? "raw" : false;
    }
    // Disabling raw mode that was never enabled must not create the terminal.
    if (rawMode === false && !stdinRawMode) return;
    const ttyMode = rawMode === false ? "normal" : rawMode;
    try {
      ops.op_process_set_raw_mode(0, ttyMode);
    } catch (error) {
      const errno = Number(error.message);
      if (!Number.isInteger(errno)) throw error;
      const { ErrnoException } = internalErrors();
      throw new ErrnoException(errno, "setRawMode");
    }
    stdinRawMode = rawMode !== false;
  };

  const restoreTerminal = () => {
    if (stdinRawMode) setRawMode(false);
  };
  let asyncHooks;
  const internalAsyncHooks = () =>
    asyncHooks ??= globalThis.__thinpack_require__(
      "node:thinpack/internal/async_hooks",
    );

  const scheduleNextTick = core.scheduleNextTick;
  const nextTickQueue = [];
  let nextTickHead = 0;
  let nextTickScheduled = false;
  const drainNextTick = () => {
    try {
      while (nextTickHead < nextTickQueue.length) {
        const callback = nextTickQueue[nextTickHead];
        const args = nextTickQueue[nextTickHead + 1];
        const scope = nextTickQueue[nextTickHead + 2];
        nextTickQueue[nextTickHead] = undefined;
        nextTickQueue[nextTickHead + 1] = undefined;
        nextTickQueue[nextTickHead + 2] = undefined;
        nextTickHead += 3;
        if (nextTickHead === nextTickQueue.length) {
          nextTickQueue.length = 0;
          nextTickHead = 0;
        } else if (nextTickHead >= 3072 && nextTickHead * 2 >= nextTickQueue.length) {
          nextTickQueue.splice(0, nextTickHead);
          nextTickHead = 0;
        }
        if (scope === undefined) {
          const previousContext = core.getAsyncContext();
          try {
            if (args === undefined) callback();
            else Reflect.apply(callback, undefined, args);
          } finally {
            if (core.getAsyncContext() !== previousContext) {
              core.setAsyncContext(previousContext);
            }
          }
        } else {
          const hooks = internalAsyncHooks();
          try {
            hooks.runInScope(scope, callback, undefined, args ?? []);
          } finally {
            hooks.destroyScope(scope);
          }
        }
      }
    } finally {
      // A callback that throws stops this drain. Re-arm the dedicated nextTick
      // drain so remaining ticks run before any microtask instead of dropping them.
      if (nextTickHead < nextTickQueue.length) {
        scheduleNextTick();
      } else {
        nextTickQueue.length = 0;
        nextTickHead = 0;
        nextTickScheduled = false;
      }
    }
  };
  core.setNextTickCallback(drainNextTick);
  function nextTick(callback) {
    if (typeof callback !== "function") {
      throw invalidArgument("callback", "function");
    }
    let args;
    const argCount = arguments.length;
    if (argCount > 1) {
      args = new Array(argCount - 1);
      for (let i = 1; i < argCount; i++) args[i - 1] = arguments[i];
    }
    let scope;
    if ((globalThis.__thinpack_async_hooks_active | 0) !== 0) {
      const hooks = internalAsyncHooks();
      scope = hooks.createResourceScope("TickObject");
      if (scope !== undefined) {
        hooks.attachResource(scope, { callback, args: args ?? [] });
      }
    }
    nextTickQueue.push(callback, args, scope);
    if (!nextTickScheduled) {
      nextTickScheduled = true;
      scheduleNextTick();
    }
  }

  const stdoutPrototype = Object.create(Object.prototype);
  const stdinPrototype = Object.create(Object.prototype);

  const isUtf8Encoding = (encoding) => {
    if (encoding === undefined || encoding === null || encoding === "") return true;
    if (typeof encoding !== "string") return false;
    const lower = encoding.toLowerCase();
    return lower === "utf8" || lower === "utf-8";
  };

  const normalizeBufferEncoding = (encoding) => {
    if (typeof encoding !== "string" || encoding.length === 0) return undefined;
    switch (encoding.toLowerCase()) {
      case "utf8":
      case "utf-8":
        return "utf8";
      case "utf16le":
      case "utf-16le":
      case "ucs2":
      case "ucs-2":
        return "utf16le";
      case "base64":
        return "base64";
      case "base64url":
        return "base64url";
      case "hex":
        return "hex";
      case "latin1":
      case "binary":
        return "latin1";
      case "ascii":
        return "ascii";
      default:
        return undefined;
    }
  };

  const utf8LeadLen = (byte) => {
    if ((byte & 0xe0) === 0xc0) return 2;
    if ((byte & 0xf0) === 0xe0) return 3;
    if ((byte & 0xf8) === 0xf0) return 4;
    return 0;
  };

  const utf8IncompleteTail = (buf) => {
    for (let back = 1; back <= 3 && back <= buf.length; back += 1) {
      const byte = buf[buf.length - back];
      if ((byte & 0xc0) === 0x80) continue;
      const expected = utf8LeadLen(byte);
      return back < expected ? back : 0;
    }
    return 0;
  };

  const createStdinDecoder = (enc) => {
    if (enc === "hex" || enc === "latin1" || enc === "ascii") {
      return {
        decode(bytes) {
          if (bytes === undefined || bytes.length === 0) return "";
          return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString(enc);
        },
      };
    }
    let carry = null;
    return {
      decode(bytes, options) {
        if (bytes === undefined || !options?.stream) {
          let buf = carry;
          carry = null;
          if (bytes !== undefined && bytes.length > 0) {
            const chunk = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            buf = buf === null ? chunk : Buffer.concat([buf, chunk]);
          }
          if (buf === null || buf.length === 0) return "";
          return buf.toString(enc);
        }
        if (bytes.length === 0) return "";
        let buf = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        if (carry !== null) {
          buf = Buffer.concat([carry, buf]);
          carry = null;
        }
        let complete = buf.length;
        if (enc === "utf8") {
          complete -= utf8IncompleteTail(buf);
        } else if (enc === "utf16le") {
          complete = buf.length & ~1;
          if (complete >= 2) {
            const lastUnit = buf[complete - 2] | (buf[complete - 1] << 8);
            if (lastUnit >= 0xd800 && lastUnit <= 0xdbff) complete -= 2;
          }
        } else {
          complete -= buf.length % 3;
        }
        if (complete < buf.length) carry = Buffer.from(buf.subarray(complete));
        return complete > 0 ? buf.toString(enc, 0, complete) : "";
      },
    };
  };

  const stream = (isError, fd) => {
    const isTTY = ops.op_thinpack_io_isatty(fd);
    let emitter;
    let writeErrorEmitted = null;
    let defaultEncoding = "utf8";
    const sink = (chunk, encoding, callback) => {
      if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      const effectiveEncoding = encoding === undefined ? defaultEncoding : encoding;
      let text = null;
      let bytes = null;
      if (typeof chunk === "string") {
        if (isUtf8Encoding(effectiveEncoding)) {
          text = chunk;
        } else {
          if (typeof Buffer !== "function" || !Buffer.isEncoding(effectiveEncoding)) {
            const { codes } = internalErrors();
            throw new codes.ERR_UNKNOWN_ENCODING(effectiveEncoding);
          }
          bytes = Buffer.from(chunk, effectiveEncoding);
        }
      } else if (ArrayBuffer.isView(chunk)) {
        bytes = new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
      } else if (chunk instanceof ArrayBuffer) {
        bytes = new Uint8Array(chunk);
      } else {
        throw invalidArgument("chunk", "string, Buffer, or Uint8Array");
      }

      if (writeErrorEmitted !== null) {
        if (!emitter.isListening("error")) throw writeErrorEmitted;
        if (typeof callback === "function") {
          const err = writeErrorEmitted;
          queueMicrotask(() => callback(err));
        }
        return false;
      }

      try {
        if (text !== null) ops.op_thinpack_io_write(text, isError);
        else ops.op_thinpack_io_write_bytes(bytes, isError);
      } catch (error) {
        const errno = Number(String(error.message).split("\0")[0]);
        const writeError = Number.isInteger(errno)
          ? new (internalErrors().ErrnoException)(errno, "write")
          : error;
        if (writeError.code === "EPIPE") {
          writeErrorEmitted = writeError;
          result.writableErrored = writeError;
        }
        if (typeof callback === "function") {
          queueMicrotask(() => callback(writeError));
        }
        emitter.emit("error", writeError);
        return false;
      }

      if (typeof callback === "function") {
        queueMicrotask(callback);
      }
      return true;
    };
    const result = {
      fd,
      isTTY,
      writable: true,
      destroyed: false,
      closed: false,
      writableEnded: false,
      writableFinished: false,
      writableErrored: null,
      writableAborted: false,
      writableLength: 0,
      writableHighWaterMark: 16384,
      writableNeedDrain: false,
      get errored() {
        return result.writableErrored;
      },
      setDefaultEncoding(encoding) {
        if (typeof encoding === "string") encoding = encoding.toLowerCase();
        if (typeof Buffer !== "function" || !Buffer.isEncoding(encoding)) {
          const { codes } = internalErrors();
          throw new codes.ERR_UNKNOWN_ENCODING(encoding);
        }
        defaultEncoding = encoding;
        return result;
      },
      write: sink,
      cork() {},
      uncork() {},
      // A Writable destination forwards its chunk here. This stays on the same
      // sink as `write`; routing it back through the public method would
      // recurse if stdio were a Writable.
      _write(chunk, encoding, callback) {
        sink(chunk, encoding, callback);
      },
      end(chunk, encoding, callback) {
        if (typeof chunk === "function") {
          callback = chunk;
          chunk = undefined;
          encoding = undefined;
        } else if (typeof encoding === "function") {
          callback = encoding;
          encoding = undefined;
        }
        if (chunk !== undefined) result.write(chunk, encoding);
        if (typeof callback === "function") queueMicrotask(callback);
        return result;
      },
      destroy() {
        return result;
      },
    };
    Object.setPrototypeOf(result, stdoutPrototype);
    emitter = installEmitter(result);
    if (isTTY) {
      const [columns, rows] = fields(ops.op_process_tty_size(fd)).map(Number);
      result.columns = columns;
      result.rows = rows;
      result.getWindowSize = () => {
        const size = fields(ops.op_process_tty_size(fd)).map(Number);
        [result.columns, result.rows] = size;
        return size;
      };
      result.getColorDepth = (environment = process.env) =>
        ttyColorSupport().getColorDepth(environment);
      result.hasColors = (count, environment) =>
        ttyColorSupport().hasColors(count, environment);
    }
    return result;
  };
  const emitWarning = (warning, type, code) => {
    const details = warning instanceof Error ? warning : new Error(String(warning));
    const name = type || details.name || "Warning";
    const warningCode = code || details.code;
    if (type) details.name = type;
    if (warningCode) details.code = warningCode;
    const prefix = warningCode ? "[" + warningCode + "] " : "";
    try {
      ops.op_thinpack_io_write(
        "(node:" + pid + ") " + prefix + name + ": " + details.message + "\n",
        true,
      );
    } catch {
      // Ignore closed stderr when emitting process warnings.
    }
    process.nextTick(() => process.emit("warning", details));
  };

  const monotonicNanoseconds = () => ops.op_thinpack_monotonic_now_ns();
  const startNanoseconds = monotonicNanoseconds();

  const hrtime = (previous) => {
    const current = monotonicNanoseconds();
    const seconds = Number(current / 1_000_000_000n);
    const nanoseconds = Number(current % 1_000_000_000n);
    if (previous === undefined) return [seconds, nanoseconds];
    let deltaSeconds = seconds - previous[0];
    let deltaNanoseconds = nanoseconds - previous[1];
    if (deltaNanoseconds < 0) {
      deltaSeconds -= 1;
      deltaNanoseconds += 1_000_000_000;
    }
    return [deltaSeconds, deltaNanoseconds];
  };
  hrtime.bigint = monotonicNanoseconds;

  // Node's `lib/internal/process/per_thread.js` `memoryUsage` shape: rss,
  // heapTotal, heapUsed, external and arrayBuffers. The engine supplies the
  // heap/array-buffer figures and the process layer keeps rss from the OS.
  const memoryUsage = () => {
    const { heapTotal, heapUsed, external, arrayBuffers } = core.memoryUsage();
    return {
      rss: ops.op_process_rss(),
      heapTotal,
      heapUsed,
      external,
      arrayBuffers,
    };
  };
  memoryUsage.rss = () => ops.op_process_rss();

  let exitCode;
  let sourceMapsEnabled = false;
  let exiting = false;
  // The shared host table, loaded lazily on first named signal lookup so startup
  // avoids parsing signal constants when `process.kill` is unused.
  let signals;
  const loadSignals = () => {
    if (signals !== undefined) return signals;
    signals = Object.create(null);
    for (const line of ops.op_binding_signals().split("\n")) {
      const separator = line.indexOf("=");
      if (separator <= 0) continue;
      signals[line.slice(0, separator)] = Number(line.slice(separator + 1));
    }
    return signals;
  };
  const signalNumber = (signal) => {
    if (typeof signal === "number") return signal;
    const table = loadSignals();
    if (signal === undefined) return table.SIGTERM;
    const number = table[String(signal)];
    if (number !== undefined) return number;
    const error = new Error(`Unknown signal: ${signal}`);
    error.code = "ERR_UNKNOWN_SIGNAL";
    throw error;
  };
  const processListeners = new Map();
  const emitProcessListeners = (event, ...args) => {
    const entries = processListeners.get(event) ?? [];
    const hadListeners = entries.length > 0;
    for (const listener of entries.slice()) listener.apply(process, args);
    return hadListeners;
  };

  // A signal listener owns a native watch token. Like Node's uv_signal
  // wrapper the wait is unrefed, so listeners alone do not keep the process
  // alive, and closing the last listener restores the signal's default action.
  const signalWatchers = new Map();
  const signalNumberForEvent = (event) => {
    if (typeof event !== "string" || !event.startsWith("SIG")) return 0;
    return loadSignals()[event] ?? 0;
  };
  const reportSignalException = (error) => {
    // A listener exception is an uncaught exception, not a rejected internal
    // wait promise; deferring it through the microtask reporter matches timer
    // callback failures without inventing an unhandledRejection.
    queueMicrotask(() => {
      throw error;
    });
  };
  const watchSignal = async (event, watcher) => {
    while (watcher.active) {
      const pending = ops.op_process_signal_wait(watcher.token);
      core.unrefOpPromise(pending);
      const received = await pending;
      if (!watcher.active || received === 0) return;
      try {
        process.emit(event, event, received);
      } catch (error) {
        reportSignalException(error);
      }
    }
  };
  const startSignalWatch = (event) => {
    if (signalWatchers.has(event)) return;
    const signum = signalNumberForEvent(event);
    if (signum === 0) return;
    const token = ops.op_process_signal_open(signum);
    if (token === 0) return;
    const watcher = { token, active: true };
    signalWatchers.set(event, watcher);
    watchSignal(event, watcher);
  };
  const stopSignalWatch = (event) => {
    const watcher = signalWatchers.get(event);
    if (watcher === undefined) return;
    if ((processListeners.get(event)?.length ?? 0) > 0) return;
    signalWatchers.delete(event);
    watcher.active = false;
    ops.op_process_signal_close(watcher.token);
  };

  const addProcessListener = (event, listener, prepend = false) => {
    emitProcessListeners("newListener", event, listener);
    startSignalWatch(event);
    if (!processListeners.has(event)) processListeners.set(event, []);
    const entries = processListeners.get(event);
    if (prepend) entries.unshift(listener);
    else entries.push(listener);
    return process;
  };
  const removeProcessListener = (event, listener) => {
    const entries = processListeners.get(event);
    if (entries === undefined) return process;
    let index = -1;
    for (let position = entries.length - 1; position >= 0; position--) {
      const entry = entries[position];
      if (entry === listener || entry.listener === listener) {
        index = position;
        break;
      }
    }
    if (index === -1) return process;
    entries.splice(index, 1);
    if (entries.length === 0) processListeners.delete(event);
    stopSignalWatch(event);
    emitProcessListeners("removeListener", event, listener);
    return process;
  };

  const addOnceListener = (event, listener, prepend) => {
    const wrapper = (...args) => {
      removeProcessListener(event, wrapper);
      return listener(...args);
    };
    wrapper.listener = listener;
    return addProcessListener(event, wrapper, prepend);
  };
  // Node's process is an EventEmitter, so an unset limit follows the live
  // `EventEmitter.defaultMaxListeners`. `events` is optional: probe the builtin
  // list before loading it, and keep Node's initial default when it is absent.
  const defaultMaxListeners = () => {
    if (!globalThis.__thinpack_builtin_modules.includes("node:events")) return 10;
    return globalThis.__thinpack_require__("node:events").defaultMaxListeners;
  };

  const installEmitter = (target, onAdd) => {
    const listeners = new Map();
    let maxListeners;
    const add = (event, listener, prepend) => {
      if (typeof listener !== "function") {
        throw invalidArgument("listener", "function");
      }
      emit("newListener", event, listener);
      const entries = listeners.get(event);
      if (entries === undefined) listeners.set(event, [listener]);
      else if (prepend) entries.unshift(listener);
      else entries.push(listener);
      onAdd?.(event);
      return target;
    };
    const remove = (event, listener) => {
      const entries = listeners.get(event);
      if (entries === undefined) return target;
      const kept = entries.filter(
        (entry) => entry !== listener && entry.listener !== listener,
      );
      if (kept.length === 0) listeners.delete(event);
      else listeners.set(event, kept);
      emit("removeListener", event, listener);
      return target;
    };
    const once = (event, listener, prepend) => {
      if (typeof listener !== "function") {
        throw invalidArgument("listener", "function");
      }
      const wrapper = (...args) => {
        remove(event, wrapper);
        return listener.apply(target, args);
      };
      wrapper.listener = listener;
      return add(event, wrapper, prepend);
    };
    const emit = (event, ...args) => {
      const entries = listeners.get(event);
      if (entries === undefined || entries.length === 0) {
        if (event === "error") {
          throw args[0] !== undefined ? args[0] : new Error("Unhandled error.");
        }
        return false;
      }
      for (const listener of entries.slice()) listener.apply(target, args);
      return true;
    };
    Object.assign(target, {
      on(event, listener) { return add(event, listener, false); },
      addListener(event, listener) { return add(event, listener, false); },
      prependListener(event, listener) { return add(event, listener, true); },
      once(event, listener) { return once(event, listener, false); },
      prependOnceListener(event, listener) { return once(event, listener, true); },
      off(event, listener) { return remove(event, listener); },
      removeListener(event, listener) { return remove(event, listener); },
      removeAllListeners(event) {
        if (arguments.length === 0) listeners.clear();
        else listeners.delete(event);
        return target;
      },
      emit,
      listeners(event) {
        return (listeners.get(event) ?? []).map((entry) => entry.listener ?? entry);
      },
      rawListeners(event) {
        return (listeners.get(event) ?? []).slice();
      },
      listenerCount(event, listener) {
        const entries = listeners.get(event) ?? [];
        if (listener === undefined) return entries.length;
        return entries.filter(
          (entry) => entry === listener || entry.listener === listener,
        ).length;
      },
      eventNames() {
        const names = [];
        for (const [event, entries] of listeners) {
          if (entries.length > 0) names.push(event);
        }
        return names;
      },
      getMaxListeners() {
        return maxListeners ?? defaultMaxListeners();
      },
      setMaxListeners(n) {
        internalValidators().validateNumber(n, "setMaxListeners", 0);
        maxListeners = n;
        return target;
      },
    });
    return {
      emit,
      isListening: (event) => (listeners.get(event)?.length ?? 0) > 0,
    };
  };

  let nativeModuleTable;
  const loadNativeModuleTable = () => {
    if (nativeModuleTable !== undefined) return nativeModuleTable;
    nativeModuleTable = Object.create(null);
    for (const specifier of globalThis.__thinpack_builtin_modules ?? []) {
      if (!specifier.startsWith("node:")) continue;
      const name = specifier.slice("node:".length);
      if (!name.startsWith("thinpack/")) nativeModuleTable[name] = "";
    }
    return nativeModuleTable;
  };

  let bindingConstants;
  const loadBindingConstants = () => {
    if (bindingConstants !== undefined) return bindingConstants;
    const constants = globalThis.__thinpack_require__(
      "node:thinpack/internal/constants",
    );
    bindingConstants = {
      os: constants.os,
      fs: constants.fs,
      crypto: constants.crypto ?? {},
      zlib: constants.zlib,
    };
    return bindingConstants;
  };

  let ttyWrapBinding;
  const loadTtyWrapBinding = () => {
    if (ttyWrapBinding !== undefined) return ttyWrapBinding;
    // libuv's tty_wrap exposes a small handle object. readline-sync and older
    // prompt libraries only need the constructor to exist and answer the few
    // terminal calls below; the process layer owns the underlying modes.
    const ttyMode = (mode) => {
      if (mode === "io" || mode === 2) return "io";
      if (mode === false || mode === 0) return "normal";
      if (mode === "raw" || mode === "raw_vt" || mode === 3) return "raw";
      return mode ? "raw" : "normal";
    };
    class TTY {
      constructor(fd, readable) {
        if (typeof fd !== "number" || !Number.isInteger(fd)) {
          const error = new TypeError(
            'The "fd" argument must be of type number',
          );
          error.code = "ERR_INVALID_ARG_TYPE";
          throw error;
        }
        this.fd = fd;
        this.readable = Boolean(readable);
      }

      setRawMode(mode) {
        try {
          ops.op_process_set_raw_mode(this.fd, ttyMode(mode));
          return 0;
        } catch (error) {
          const errno = Number(error.message);
          if (Number.isInteger(errno)) return errno;
          throw error;
        }
      }

      getWindowSize(out) {
        const [columns, rows] = fields(ops.op_process_tty_size(this.fd)).map(Number);
        out[0] = columns;
        out[1] = rows;
        return 0;
      }

      setBlocking() {
        return 0;
      }

      close() {}
    }
    ttyWrapBinding = {
      TTY,
      isTTY: (fd) =>
        typeof fd === "number" &&
        Number.isInteger(fd) &&
        fd >= 0 &&
        fd <= 2147483647 &&
        ops.op_thinpack_io_isatty(fd),
      UV_TTY_MODE_NORMAL: 0,
      UV_TTY_MODE_IO: 2,
      UV_TTY_MODE_RAW_VT: 3,
    };
    return ttyWrapBinding;
  };

  const availableBuiltins = () => {
    try {
      const modules = globalThis.__thinpack_builtin_modules;
      if (Array.isArray(modules)) return modules;
    } catch {
      // Custom extension orders without the loader leave optional builtins absent.
    }
    return [];
  };

  const NODE_ONLY_BUILTINS = new Set([
    "sea",
    "sqlite",
    "test",
    "test/reporters",
    "ffi",
  ]);

  // Node reports toolchain/library versions from its build configuration and
  // omits features that were compiled out (`NODE_VERSIONS_KEYS` in
  // src/node_metadata.h). Build `process.versions` lazily on first access so
  // every extension — including op-only capabilities such as `ts_strip` that
  // register after `process` — has installed its builtins and ops before the
  // table is materialized.
  const loadVersions = () => {
    const builtins = availableBuiltins();
    const versions = {
      node: "26.13.1",
      thinpack: "0.8.14",
      modules: "147",
    };
    const defineGatedVersion = (name, available, value) => {
      if (available) versions[name] = value;
    };
    const hasBuiltin = (builtin) => builtins.includes(builtin);
    // Optional capability-backed versions: omitted unless the matching
    // capability is linked into this runtime. Thinpack runs on Tokio rather
    // than libuv, so `uv` is intentionally omitted.
    defineGatedVersion(
      "amaro",
      typeof ops.op_module_strip_typescript_types === "function",
      "1.1.11",
    );
    defineGatedVersion("ares", hasBuiltin("node:dns"), "1.34.9");
    defineGatedVersion("brotli", hasBuiltin("node:zlib"), "1.2.1");
    defineGatedVersion("libffi", hasBuiltin("node:ffi"), "3.8.0");
    defineGatedVersion("llhttp", hasBuiltin("node:http"), "9.4.4");
    defineGatedVersion(
      "napi",
      typeof ops.op_napi_available === "function",
      "10",
    );
    // Compat markers only present when the build includes `node:crypto`: values
    // are the OpenSSL and ncrypto versions bundled with Node 26.13.1. This
    // runtime's crypto is Rust crates (ring/aes), not OpenSSL, but consumers
    // such as `util.isKeyObject` gate on the field being set.
    defineGatedVersion("ncrypto", hasBuiltin("node:crypto"), "0.0.1");
    defineGatedVersion("nghttp2", hasBuiltin("node:http2"), "1.70.0");
    defineGatedVersion("openssl", hasBuiltin("node:crypto"), "3.5.9");
    defineGatedVersion("sqlite", hasBuiltin("node:sqlite"), "3.54.1");
    // The vendored undici bundle belongs to the fetch capability.
    defineGatedVersion(
      "undici",
      hasBuiltin("node:thinpack/internal/undici"),
      "8.12.4",
    );
    // Keep `process.versions.v8` aligned with `v8.getV8Version()` only when
    // `node:v8` is linked; omit it otherwise so QuickJS is not misdetected.
    defineGatedVersion("v8", hasBuiltin("node:v8"), "14.6.202.34-node.40");
    defineGatedVersion("zlib", hasBuiltin("node:zlib"), "1.3.2.1-motley-456ae73");
    defineGatedVersion("zstd", hasBuiltin("node:zlib"), "1.5.7");
    return versions;
  };

  const loadFeatures = () => {
    const hasTls = availableBuiltins().includes("node:tls");
    return {
      inspector: false,
      debug: false,
      uv: false,
      ipv6: true,
      tls_alpn: hasTls,
      tls_sni: hasTls,
      tls_ocsp: false,
      tls: hasTls,
      openssl_is_boringssl: false,
      sea: false,
      cached_builtins: false,
      require_module: true,
      dtls: false,
      quic: false,
      typescript: typeof ops.op_module_strip_typescript_types === "function"
        ? "strip"
        : false,
    };
  };

  // Node's process is an EventEmitter instance whose constructor is named
  // `process`; this prototype carries that constructor identity.
  const processPrototype = (function process() {}).prototype;

  const process = {
    argv,
    argv0,
    execPath: executable,
    execArgv,
    binding(name) {
      if (name === "natives") return loadNativeModuleTable();
      if (name === "constants") return loadBindingConstants();
      if (name === "tty_wrap") return loadTtyWrapBinding();
      throw new Error(`No such module: ${name}`);
    },
    version: "v26.13.1",
    get versions() { return process.versions = loadVersions(); },
    set versions(value) {
      Object.defineProperty(process, "versions", {
        value, writable: true, configurable: true, enumerable: true,
      });
    },
    release: { name: "node" },
    config: { variables: {}, target_defaults: {} },
    title: "node",
    mainModule: undefined,
    resourceUsage: () => {
      const values = ops.op_process_resource_usage();
      return {
        userCPUTime: values[0],
        systemCPUTime: values[1],
        maxRSS: values[2],
        sharedMemorySize: values[3],
        unsharedDataSize: values[4],
        unsharedStackSize: values[5],
        minorPageFault: values[6],
        majorPageFault: values[7],
        swappedOut: values[8],
        fsRead: values[9],
        fsWrite: values[10],
        ipcSent: values[11],
        ipcReceived: values[12],
        signalsCount: values[13],
        voluntaryContextSwitches: values[14],
        involuntaryContextSwitches: values[15],
      };
    },
    get env() { return process.env = loadEnv(); },
    set env(value) {
      Object.defineProperty(process, "env", {
        value, writable: true, configurable: true, enumerable: true,
      });
    },
    on: (event, listener) => addProcessListener(event, listener),
    addListener: (event, listener) => addProcessListener(event, listener),
    prependListener: (event, listener) => addProcessListener(event, listener, true),
    once: (event, listener) => addOnceListener(event, listener, false),
    prependOnceListener: (event, listener) => addOnceListener(event, listener, true),
    off: (event, listener) => removeProcessListener(event, listener),
    removeListener: (event, listener) => removeProcessListener(event, listener),
    removeAllListeners: (event) => {
      if (event === undefined) {
        for (const [name, entries] of [...processListeners]) {
          if (name === "removeListener") continue;
          processListeners.delete(name);
          stopSignalWatch(name);
          for (const listener of entries.slice()) {
            emitProcessListeners("removeListener", name, listener);
          }
        }
        processListeners.delete("removeListener");
      } else {
        const entries = processListeners.get(event);
        if (entries !== undefined) {
          processListeners.delete(event);
          stopSignalWatch(event);
          for (const listener of entries.slice()) {
            emitProcessListeners("removeListener", event, listener);
          }
        }
      }
      return process;
    },
    emit: (event, ...args) => emitProcessListeners(event, ...args),
    listeners: (event) =>
      (processListeners.get(event) ?? []).map((entry) => entry.listener ?? entry),
    rawListeners: (event) => (processListeners.get(event) ?? []).slice(),
    listenerCount: (event) => (processListeners.get(event) ?? []).length,
    eventNames: () => Array.from(processListeners.keys()),
    _maxListeners: undefined,
    getMaxListeners() {
      if (this._maxListeners !== undefined) return this._maxListeners;
      return defaultMaxListeners();
    },
    setMaxListeners(n) {
      internalValidators().validateNumber(n, "setMaxListeners", 0);
      this._maxListeners = n;
      return this;
    },
    get features() { return process.features = loadFeatures(); },
    set features(value) {
      Object.defineProperty(process, "features", {
        value, writable: true, configurable: true, enumerable: true,
      });
    },
    getBuiltinModule(id) {
      if (typeof id !== "string") {
        const { codes } = internalErrors();
        throw new codes.ERR_INVALID_ARG_TYPE("id", "string", id);
      }
      if (typeof ops.op_loader_resolve_builtin === "function") {
        const canonical = ops.op_loader_resolve_builtin(id);
        if (!canonical) return undefined;
        return globalThis.__thinpack_require__(canonical);
      }
      if (id.startsWith("node:thinpack/") || id.startsWith("thinpack/")) {
        return undefined;
      }
      const builtins = availableBuiltins();
      if (id.startsWith("node:")) {
        return builtins.includes(id)
          ? globalThis.__thinpack_require__(id)
          : undefined;
      }
      if (NODE_ONLY_BUILTINS.has(id)) return undefined;
      const canonical = "node:" + id;
      return builtins.includes(canonical)
        ? globalThis.__thinpack_require__(canonical)
        : undefined;
    },
    loadEnvFile(path = ".env") {
      let resolvedPath;
      if (path === null || path === undefined) {
        resolvedPath = ".env";
      } else if (typeof path === "string") {
        resolvedPath = path;
      } else if (typeof Buffer === "function" && Buffer.isBuffer(path)) {
        resolvedPath = path.toString("utf8");
      } else if (
        typeof path === "object" &&
        typeof path.href === "string" &&
        typeof path.protocol === "string"
      ) {
        resolvedPath = globalThis
          .__thinpack_require__("node:thinpack/internal/url")
          .fileURLToPath(path);
      } else {
        const { codes } = internalErrors();
        throw new codes.ERR_INVALID_ARG_TYPE("path", ["string", "Buffer", "URL"], path);
      }
      let content;
      try {
        content = ops.op_process_read_env_file(resolvedPath);
      } catch (error) {
        const errno = Number(String(error.message).split("\0")[0]);
        if (!Number.isInteger(errno)) throw error;
        const { UVException } = internalErrors();
        throw new UVException({ errno, syscall: "open", path: resolvedPath });
      }
      const { parseEnv } = globalThis.__thinpack_require__(
        "node:thinpack/internal/binding/util",
      );
      const parsed = parseEnv(content);
      const env = process.env;
      for (const [key, value] of Object.entries(parsed)) {
        if (!Object.hasOwn(env, key) || env[key] === undefined) {
          env[key] = value;
        }
      }
    },
    memoryUsage,
    cpuUsage: (previous) => {
      const [user, system] = fields(ops.op_process_cpu_usage()).map(Number);
      if (previous === undefined) return { user, system };
      return { user: user - previous.user, system: system - previous.system };
    },
    ...(platform === "win32"
      ? {}
      : {
        getuid: () => readProcessIds()[0],
        getgid: () => readProcessIds()[1],
        geteuid: () => readProcessIds()[2],
        getegid: () => readProcessIds()[3],
      }),
    umask: (mask) => {
      if (mask === undefined) return ops.op_process_umask(-1);
      const value = typeof mask === "string" ? Number.parseInt(mask, 8) : mask;
      if (!Number.isInteger(value) || value < 0 || value > 0o777) {
        throw invalidArgument("mask", "integer");
      }
      return ops.op_process_umask(value);
    },
    hrtime,
    uptime: () => Number(monotonicNanoseconds() - startNanoseconds) / 1e9,
    platform,
    arch,
    pid,
    stdin: (() => {
      let emitter;
      const emit = (event, ...args) => emitter.emit(event, ...args);
      const listening = (event) => emitter.isListening(event);
      // Node 26 reports this for a pipe-backed socket. Pull readers stop at
      // this many buffered units and resume the read op from `read()`.
      let highWaterMark = 64 * 1024;
      const queue = [];
      let queueHead = 0;
      let queuedLength = 0;
      let decoder = null;
      let readableEncoding = null;
      let didRead = false;
      // A readable listener pulls chunks, a data listener consumes all of them.
      let demand = false;
      let flowing = false;
      let paused = false;
      let reading = false;
      let ended = false;
      let endEmitted = false;
      let readableScheduled = false;
      let pending = null;
      const pipes = [];
      const popQueue = () => {
        const chunk = queue[queueHead];
        queue[queueHead++] = undefined;
        if (queueHead === queue.length) {
          queue.length = 0;
          queueHead = 0;
        } else if (queueHead > 64 && queueHead * 2 >= queue.length) {
          queue.splice(0, queueHead);
          queueHead = 0;
        }
        return chunk;
      };
      const sliceChunk = (chunk, start, end) =>
        typeof chunk === "string" ? chunk.slice(start, end) : chunk.subarray(start, end);
      const take = (size) => {
        const chunk = queue[queueHead];
        if (size >= chunk.length) {
          popQueue();
          queuedLength -= chunk.length;
          return chunk;
        }
        queue[queueHead] = sliceChunk(chunk, size);
        queuedLength -= size;
        return sliceChunk(chunk, 0, size);
      };
      // A multi-piece read allocates its result once instead of recopying the
      // prefix for every chunk it joins.
      const collect = (amount) => {
        if (amount === 0) return null;
        if (amount <= queue[queueHead].length) return take(amount);
        const text = typeof queue[queueHead] === "string";
        let chunk = text ? "" : Buffer.allocUnsafe(amount);
        let offset = 0;
        while (amount > 0) {
          const piece = take(Math.min(amount, queue[queueHead].length));
          if (text) chunk += piece;
          else {
            chunk.set(piece, offset);
            offset += piece.length;
          }
          amount -= piece.length;
        }
        return chunk;
      };
      const finish = () => {
        if (endEmitted) return;
        endEmitted = true;
        result.readableEnded = true;
        nextTick(() => emit("end"));
      };
      const drain = () => {
        while (flowing && queueHead < queue.length) {
          const chunk = popQueue();
          queuedLength -= chunk.length;
          didRead = true;
          emit("data", chunk);
        }
        if (ended && queuedLength === 0) finish();
      };
      const deliver = (chunk) => {
        if (chunk.length === 0) return;
        queue.push(chunk);
        queuedLength += chunk.length;
        if (listening("readable")) emit("readable");
        drain();
      };
      // A sized read can leave data buffered; Node signals another `readable`
      // for it instead of waiting for more bytes from the pipe.
      const signalReadable = () => {
        if (readableScheduled || flowing || paused || !demand || queuedLength === 0) return;
        readableScheduled = true;
        nextTick(() => {
          readableScheduled = false;
          if (queuedLength > 0 && demand && !flowing && !paused) emit("readable");
        });
      };
      // Node raises the high-water mark to the next power of two when a sized
      // read asks for more, so the pump keeps pulling until it can satisfy it.
      const MAX_HWM = 0x40000000;
      const demandFor = (size) => {
        if (size <= highWaterMark) return;
        if (size > MAX_HWM) {
          const { codes } = internalErrors();
          throw new codes.ERR_OUT_OF_RANGE("size", "<= 1GiB", size);
        }
        let bound = 1;
        while (bound < size) bound *= 2;
        highWaterMark = bound;
      };
      const more = () => {
        if (ended || paused || !(flowing || demand)) return;
        if (!flowing && queuedLength >= highWaterMark) return;
        pump();
      };
      const pump = () => {
        if (reading || ended) return;
        reading = true;
        const read = ops.op_thinpack_io_read_stdin();
        pending = read;
        if (paused) core.unrefOpPromise(read);
        read.then(
          (bytes) => {
            reading = false;
            pending = null;
            if (bytes.length === 0) {
              ended = true;
              // A trailing partial character is only decodable at EOF.
              if (decoder !== null) {
                const tail = decoder.decode();
                if (tail.length > 0) deliver(tail);
              }
              if (queuedLength === 0) finish();
              else signalReadable();
              return;
            }
            deliver(
              decoder === null
                ? Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength)
                : decoder.decode(bytes, { stream: true }),
            );
            more();
          },
          // Only the read op rejects here. A throwing listener rejects the
          // promise from the fulfilled handler and must stay an uncaught
          // consumer error, not a stream `error` event.
          (error) => {
            reading = false;
            pending = null;
            result.readableErrored = error;
            emit("error", error);
          },
        );
      };
      const result = {
        fd: 0,
        isTTY: ops.op_thinpack_io_isatty(0),
        readable: true,
        destroyed: false,
        closed: false,
        readableEnded: false,
        readableErrored: null,
        readableAborted: false,
        get errored() {
          return result.readableErrored;
        },
        isPaused() {
          return paused;
        },
        get readableDidRead() {
          return didRead;
        },
        get readableHighWaterMark() {
          return highWaterMark;
        },
        get readableFlowing() {
          return flowing ? true : paused ? false : null;
        },
        get readableLength() {
          return queuedLength;
        },
        get readableEncoding() {
          return readableEncoding;
        },
        setEncoding(encoding) {
          if (encoding === null || encoding === undefined) {
            decoder = null;
            readableEncoding = null;
            return this;
          }
          if (typeof Buffer !== "function" || !Buffer.isEncoding(encoding)) {
            const { codes } = internalErrors();
            throw new codes.ERR_UNKNOWN_ENCODING(encoding);
          }
          const normalized = normalizeBufferEncoding(encoding);
          if (normalized === undefined) {
            const { codes } = internalErrors();
            throw new codes.ERR_UNKNOWN_ENCODING(encoding);
          }
          readableEncoding = normalized;
          decoder = createStdinDecoder(normalized);
          return this;
        },
        destroy() {
          paused = true;
          flowing = false;
          result.destroyed = true;
          result.readable = false;
          if (pending !== null) core.unrefOpPromise(pending);
          return this;
        },
        read(size) {
          let requested = size;
          if (requested === undefined) requested = NaN;
          else if (!Number.isInteger(requested)) requested = Number.parseInt(requested, 10);
          const all = Number.isNaN(requested);
          const wanted = all ? queuedLength : Math.max(requested, 0);
          if (!all) demandFor(wanted);
          // Node's read() starts the stream even before a listener is attached.
          demand = true;
          if (!paused && pending !== null) core.refOpPromise(pending);
          // Node returns null until the requested size is buffered, except
          // at EOF, where it returns what is left.
          if (!all && wanted > queuedLength && !ended) {
            more();
            return null;
          }
          const chunk = collect(Math.min(wanted, queuedLength));
          if (chunk !== null) didRead = true;
          if (ended && queuedLength === 0) finish();
          else {
            more();
            if (chunk !== null) signalReadable();
          }
          return chunk;
        },
        // Node's stdin is a Readable; this object is not, so `for await` and
        // `node:stream/consumers` need the pull loop here. The generator
        // serializes next() calls and runs its finally block on early return.
        async *[Symbol.asyncIterator]() {
          try {
            for (;;) {
              const chunk = this.read();
              if (chunk !== null) {
                yield chunk;
                continue;
              }
              if (ended && queuedLength === 0) return;
              await new Promise((resolve, reject) => {
                const settle = () => {
                  this.removeListener("readable", settle);
                  this.removeListener("end", settle);
                  this.removeListener("error", fail);
                  resolve();
                };
                const fail = (error) => {
                  this.removeListener("readable", settle);
                  this.removeListener("end", settle);
                  this.removeListener("error", fail);
                  reject(error);
                };
                this.on("error", fail);
                this.on("end", settle);
                this.on("readable", settle);
              });
            }
          } finally {
            paused = true;
            if (pending !== null) core.unrefOpPromise(pending);
          }
        },
        pause() {
          paused = true;
          flowing = false;
          if (pending !== null) core.unrefOpPromise(pending);
          return this;
        },
        resume() {
          paused = false;
          flowing = true;
          if (pending !== null) core.refOpPromise(pending);
          drain();
          more();
          return this;
        },
        pipe(destination, options) {
          const source = this;
          let didOnEnd = false;
          const ondata = (chunk) => {
            if (destination.write(chunk) === false) source.pause();
          };
          const ondrain = () => { source.resume(); };
          let entry;
          const cleanup = () => {
            source.removeListener("data", ondata);
            source.removeListener("end", onend);
            source.removeListener("close", onclose);
            source.removeListener("error", onerror);
            destination.removeListener?.("drain", ondrain);
            destination.removeListener?.("error", onerror);
            destination.removeListener?.("close", onclose);
            const index = pipes.indexOf(entry);
            if (index !== -1) pipes.splice(index, 1);
          };
          function onend() {
            if (didOnEnd) return;
            didOnEnd = true;
            if (typeof destination.end === "function") destination.end();
            cleanup();
          }
          function onclose() {
            if (didOnEnd) return;
            didOnEnd = true;
            if (typeof destination.destroy === "function") destination.destroy();
            cleanup();
          }
          function onerror(error) {
            cleanup();
            if ((this.listenerCount?.("error") ?? 0) === 0) this.emit("error", error);
          }
          entry = { destination, cleanup };
          pipes.push(entry);
          source.on("data", ondata);
          if (!options || options.end !== false) source.on("end", onend);
          source.once("close", onclose);
          source.prependListener("error", onerror);
          destination.on?.("drain", ondrain);
          destination.once?.("close", onclose);
          if (typeof destination.prependListener === "function") {
            destination.prependListener("error", onerror);
          } else {
            destination.on?.("error", onerror);
          }
          destination.emit?.("pipe", source);
          return destination;
        },
        unpipe(destination) {
          const targets = destination === undefined
            ? pipes.slice()
            : pipes.filter((entry) => entry.destination === destination);
          for (const entry of targets) {
            entry.cleanup();
            entry.destination.emit?.("unpipe", this);
          }
          return this;
        },
        get isRaw() {
          return stdinRawMode;
        },
        setRawMode(mode) {
          setRawMode(mode);
          return this;
        },
      };
      if (!result.isTTY) {
        // Node's non-TTY stdin is a plain readable socket, not a TTY stream;
        // feature detection relies on both raw-mode members being absent.
        delete result.isRaw;
        delete result.setRawMode;
      }
      Object.setPrototypeOf(result, stdinPrototype);
      emitter = installEmitter(result, (event) => {
        if (event === "data") {
          flowing = true;
          paused = false;
          if (pending !== null) core.refOpPromise(pending);
          drain();
          more();
        } else if (event === "readable") {
          demand = true;
          paused = false;
          if (pending !== null) core.refOpPromise(pending);
          if (queuedLength > 0) emit("readable");
          else more();
        }
      });
      return result;
    })(),
    stdout: stream(false, 1),
    stderr: stream(true, 2),
    cwd: () => ops.op_process_cwd(),
    chdir: (directory) => {
      const path = String(directory);
      try {
        ops.op_process_chdir(path);
      } catch (error) {
        const errno = Number(error.message);
        if (!Number.isInteger(errno)) throw error;
        const { UVException } = internalErrors();
        throw new UVException({ errno, syscall: "chdir", path });
      }
    },
    nextTick,
    dlopen: (module, filename, _flags) => {
      if (
        module === null ||
        (typeof module !== "object" && typeof module !== "function")
      ) {
        throw invalidArgument("module", "object");
      }
      let resolvedPath;
      let fileUrl;
      if (typeof filename === "string") {
        resolvedPath = filename;
      } else if (typeof Buffer === "function" && Buffer.isBuffer(filename)) {
        resolvedPath = filename.toString("utf8");
      } else if (
        filename !== null &&
        typeof filename === "object" &&
        filename.protocol === "file:" &&
        typeof filename.href === "string"
      ) {
        fileUrl = filename.href;
        resolvedPath = globalThis
          .__thinpack_require__("node:thinpack/internal/url")
          .fileURLToPath(filename);
      } else {
        throw invalidArgument("filename", "string");
      }
      if (fileUrl === undefined) {
        let pathname = resolvedPath;
        const isWindowsAbs =
          platform === "win32" &&
          (/^[A-Za-z]:[\\/]/.test(pathname) || pathname.startsWith("\\\\"));
        if (!pathname.startsWith("/") && !isWindowsAbs) {
          const cwd = ops.op_process_cwd();
          pathname = cwd.endsWith("/") || cwd.endsWith("\\")
            ? cwd + pathname
            : cwd + "/" + pathname;
        }
        pathname = pathname.replace(/\\/g, "/");
        if (!pathname.startsWith("/")) pathname = "/" + pathname;
        const prefix = platform === "win32" && pathname.startsWith("//")
          ? "file:"
          : "file://";
        fileUrl =
          prefix +
          encodeURI(pathname)
            .replace(/\?/g, "%3F")
            .replace(/#/g, "%23");
      }
      if (typeof ops.op_require_source_bytes !== "function") {
        throw new Error(
          `${resolvedPath}: native addon loader is unavailable in this runtime`,
        );
      }
      const bytes = ops.op_require_source_bytes(fileUrl);
      module.exports = core.loadNativeAddon(resolvedPath, bytes);
    },
    emitWarning,
    get sourceMapsEnabled() {
      return sourceMapsEnabled;
    },
    setSourceMapsEnabled(enabled) {
      if (typeof enabled !== "boolean") {
        const { codes } = internalErrors();
        throw new codes.ERR_INVALID_ARG_TYPE("enabled", "boolean", enabled);
      }
      sourceMapsEnabled = enabled;
    },
    kill: (pid, signal) => {
      try {
        ops.op_process_kill(pid | 0, signalNumber(signal));
      } catch (error) {
        const errno = Number(String(error.message).split("\0")[0]);
        if (!Number.isInteger(errno)) throw error;
        const { UVException } = internalErrors();
        throw new UVException({ errno, syscall: "kill" });
      }
      return true;
    },
    exit: (code) => {
      if (code !== undefined) exitCode = code | 0;
      const resolved = exitCode === undefined ? 0 : exitCode | 0;
      if (!exiting) {
        exiting = true;
        process.emit("exit", resolved);
      }
      ops.op_child_channel_flush_all_sync?.();
      ops.op_process_exit(exitCode === undefined ? resolved : exitCode | 0);
    },
  };

  Object.setPrototypeOf(process, processPrototype);
  Object.defineProperty(process, Symbol.toStringTag, {
    value: "process",
    writable: true,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(process, "exitCode", {
    get: () => exitCode,
    set: (value) => {
      exitCode = value;
    },
  });
  Object.defineProperty(process, "allowedNodeEnvironmentFlags", {
    enumerable: true,
    configurable: true,
    get() {
      const flags = globalThis.__thinpack_require__(
        "node:thinpack/internal/process/env_flags",
      )();
      process.allowedNodeEnvironmentFlags = flags;
      return process.allowedNodeEnvironmentFlags;
    },
    set(value) {
      Object.defineProperty(process, "allowedNodeEnvironmentFlags", {
        value,
        writable: true,
        configurable: true,
        enumerable: true,
      });
    },
  });

  // Node's `process.report` diagnostic report surface, lazy-loaded on first access.
  let loadedProcessReport;
  let writeUncaughtExceptionReport;
  Object.defineProperty(process, "report", {
    enumerable: true,
    configurable: true,
    get() {
      loadedProcessReport ??= globalThis.__thinpack_require__(
        "node:thinpack/internal/process/report",
      )({
        core,
        ops,
        process,
        pid,
        argv,
        arch,
        platform,
        loadSignals,
        setWriteUncaughtExceptionReport: (fn) => {
          writeUncaughtExceptionReport = fn;
        },
      });
      return loadedProcessReport;
    },
  });

  globalThis.process = process;
  // Node reports an exception no callback handled through the process listeners:
  // `uncaughtExceptionMonitor` first, then `uncaughtException`. A listener
  // handles it; otherwise the `exit` event runs and the runtime's fatal report
  // follows.
  const handleActiveDomainError = (error) => {
    const handler = process._handleDomainError;
    return typeof handler === "function" && handler(error) === true;
  };
  const handleDomainError = (error, domain) => {
    const handler = process._handleDomainError;
    return typeof handler === "function" && handler(error, domain) === true;
  };
  process._fatalException = (error, fromPromise) => {
    const origin = fromPromise ? "unhandledRejection" : "uncaughtException";
    process.emit("uncaughtExceptionMonitor", error, origin);
    if (handleActiveDomainError(error)) return true;
    if (process.emit("uncaughtException", error, origin)) return true;
    let shouldReport = false;
    try {
      if (!exiting) {
        exiting = true;
        exitCode = 1;
        shouldReport = true;
        process.emit("exit", 1);
      }
    } catch {
      // Node ignores a throwing `exit` listener on this path.
    }
    if (shouldReport && loadedProcessReport?.reportOnUncaughtException) {
      try {
        writeUncaughtExceptionReport(error);
      } catch {
        // Node preserves the original uncaught exception when report output fails.
      }
    }
    return false;
  };
  // Node's default `--unhandled-rejections=throw`. A registered listener sees the
  // raw reason whatever its type, without converting it; only an unhandled error-like
  // reason (an own `stack`) reaches `uncaughtException`. Node wraps any other reason in
  // `UnhandledPromiseRejection` with an engine-side rendering that runs no user code.
  // That wrapper is out of reach here, so such a reason keeps the runtime's report.
  core.setUnhandledPromiseRejectionHandler((promise, reason) => {
    const domain = promise?.domain ??
      (reason !== null && typeof reason === "object" ? reason.domain : undefined);
    if (domain !== undefined && handleDomainError(reason, domain)) return true;
    let handled;
    try {
      handled = process.emit("unhandledRejection", reason, promise);
    } catch (error) {
      // Node reports a throwing rejection listener as an uncaught exception.
      if (!process._fatalException(error, false)) {
        core.reportUnhandledException(error);
      }
      return true;
    }
    if (handled) return true;
    if (typeof reason !== "object" || reason === null || !Object.hasOwn(reason, "stack")) {
      // Returning false lets the runtime report the rejection it already holds.
      return false;
    }
    return process._fatalException(reason, true);
  });
  core.setHandledPromiseRejectionHandler((promise) => {
    process.emit("rejectionHandled", promise);
  });
  // A throwing timer, immediate, tick or microtask callback reaches the same
  // listeners before the core's fatal report.
  core.setReportExceptionCallback((error) => {
    if (!process._fatalException(error, false)) {
      core.reportUnhandledException(error);
    }
  });
  // `node:events` wires `EventEmitter.prototype` into `processPrototype` on
  // first load so cold startup avoids loading 1,300+ LOC of `node:events`.
  __thinpack_on_finish(restoreTerminal);
  __thinpack_on_finish(() => {
    if (exiting) return;
    exiting = true;
    process.emit("exit", exitCode === undefined ? 0 : exitCode | 0);
    ops.op_child_channel_flush_all_sync?.();
    if (exitCode !== undefined) {
      ops.op_process_set_exit_code(exitCode | 0);
    }
  });
})();
