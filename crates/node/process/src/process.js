(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;

  const fields = (raw) => (raw === "" ? [] : raw.split("\0"));

  const [platform, arch, pidText] = fields(ops.op_process_info());
  const pid = Number(pidText);
  let processIds;
  const readProcessIds = () => processIds ??= ops.op_process_ids();
  const argv = fields(ops.op_process_argv());
  const executable = argv[0];
  const invocation = ops.op_thinpack_invocation?.();
  if (typeof invocation === "string" && invocation.length > 0) {
    argv.splice(1, 0, invocation);
  }
  const argv0Override = ops.op_thinpack_argv0?.();
  const argv0 = typeof argv0Override === "string" && argv0Override.length > 0
    ? argv0Override
    : executable;
  const execArgvRaw = ops.op_thinpack_exec_argv?.();
  const execArgv = typeof execArgvRaw === "string" ? fields(execArgvRaw) : [];
  // Node 26.13.1's NODE_OPTIONS policy: libraries such as v8flags iterate this
  // Set and supports-preserve-symlinks-flag probes it. Build it on first access:
  // every packed app starts this script, while most never read the flag list.
  const loadAllowedNodeEnvironmentFlags = () => new Set((
    "--allow-addons --no-allow-addons --experimental-package-map --allow-fs-read --experimental-abortcontroller --experimental-report --experimental-modules --force-context-aware " +
    "--no-force-context-aware --max-semi-space-size --perf-prof-unwinding-info --http-parser --experimental-fetch --experimental-quic --disable-sigusr1 --no-disable-sigusr1 " +
    "--allow-wasi --no-allow-wasi --input-type --jitless --experimental-sqlite --no-experimental-sqlite --allow-inspector --no-allow-inspector " +
    "--experimental-web-worker --no-experimental-web-worker --experimental-addon-modules --no-experimental-addon-modules --test-coverage-functions --expose-gc --experimental-loader --allow-net " +
    "--no-allow-net --experimental-require-module --no-experimental-require-module --watch --no-watch --bench-reporter --preserve-symlinks-main --no-preserve-symlinks-main " +
    "--allow-fs-write --allow-child-process --no-allow-child-process --allow-ffi --no-allow-ffi --permission-audit --no-permission-audit --trace-require-module " +
    "--experimental-import-meta-resolve --no-experimental-import-meta-resolve --allow-worker --no-allow-worker --experimental-vm-modules --no-experimental-vm-modules --experimental-ffi --no-experimental-ffi " +
    "--experimental-wasi-unstable-preview1 --test-randomize --no-test-randomize --test-coverage-include --test-coverage-exclude --inspect-publish-uid --inspect-brk --no-inspect-brk " +
    "--inspect-port --trace-exit --no-trace-exit --experimental-top-level-await --report-on-signal --no-report-on-signal --cpu-prof-dir --experimental-json-modules " +
    "--enable-etw-stack-walking --max-old-space-size --perf-basic-prof --inspect-wait --no-inspect-wait --perf-prof --track-heap-objects --no-track-heap-objects " +
    "--max-heap-size --worker-snapshot --no-worker-snapshot --experimental-dtls --watch-path --max-old-space-size-percentage --extra-info-on-fatal-exception --no-extra-info-on-fatal-exception " +
    "--stack-trace-limit --network-family-autoselection --no-network-family-autoselection --report-signal --abort-on-uncaught-exception --test-random-seed --tls-min-v1.0 --no-tls-min-v1.0 " +
    "--interpreted-frames-native-stack --inspect --no-inspect --report-uncaught-exception --no-report-uncaught-exception --cpu-prof-name --tls-min-v1.2 --no-tls-min-v1.2 " +
    "--experimental-import-text --no-experimental-import-text --trace-promises --no-trace-promises --tls-keylog --async-context-frame --no-async-context-frame --experimental-shadow-realm " +
    "--no-experimental-shadow-realm --experimental-print-required-tla --no-experimental-print-required-tla --use-system-ca --no-use-system-ca --warnings --no-warnings --perf-basic-prof-only-functions " +
    "--tls-max-v1.3 --no-tls-max-v1.3 --experimental-repl-await --no-experimental-repl-await --test-coverage-include-all --no-test-coverage-include-all --trace-env-native-stack --no-trace-env-native-stack " +
    "--report-exclude-network --no-report-exclude-network --heap-prof-dir --allow-fs-vfs --no-allow-fs-vfs --bench-samples --test-coverage-lines --bench-name-pattern " +
    "--disallow-code-generation-from-strings --title --use-largepages --import --localstorage-file --trace-sigint --no-trace-sigint --experimental-bench " +
    "--no-experimental-bench --secure-heap-min --enable-fips-indicator-events --no-enable-fips-indicator-events --allow-openssl-store --no-allow-openssl-store --redirect-warnings --max-http-header-size " +
    "--test-name-pattern --test-isolation --entry-url --no-entry-url --test-rerun-failures --trace-env --no-trace-env --openssl-shared-config " +
    "--no-openssl-shared-config --heap-prof-interval --cpu-prof-interval --disable-proto --cpu-prof --no-cpu-prof --zero-fill-buffers --no-zero-fill-buffers " +
    "--experimental-global-webcrypto --trace-event-categories --force-fips --no-force-fips --trace-sync-io --no-trace-sync-io --report-compact --no-report-compact " +
    "--debug-arraybuffer-allocations --no-debug-arraybuffer-allocations --addons --no-addons --node-memory-debug --experimental-specifier-resolution --test-reporter-destination --trace-event-file-pattern " +
    "--trace-env-js-stack --no-trace-env-js-stack --disable-wasm-trap-handler --no-disable-wasm-trap-handler --snapshot-blob --unhandled-rejections --test-coverage-branches --network-family-autoselection-attempt-timeout " +
    "--report-dir --tls-min-v1.3 --no-tls-min-v1.3 --experimental-websocket --no-experimental-websocket --enable-fips --no-enable-fips --test-global-setup " +
    "--report-on-fatalerror --no-report-on-fatalerror --diagnostic-dir --trace-uncaught --no-trace-uncaught --openssl-config --bench-warmup --enable-source-maps " +
    "--no-enable-source-maps --report-filename --tls-cipher-list --experimental-wasm-modules --use-openssl-ca --no-use-openssl-ca --experimental-worker --use-bundled-ca " +
    "--no-use-bundled-ca --test-shard --tls-min-v1.1 --no-tls-min-v1.1 --experimental-global-navigator --no-experimental-global-navigator --heap-prof --no-heap-prof " +
    "--node-snapshot --no-node-snapshot --icu-data-dir --frozen-intrinsics --no-frozen-intrinsics --heap-prof-name --preserve-symlinks --no-preserve-symlinks " +
    "--secure-heap --test-reporter --experimental-eventsource --no-experimental-eventsource --use-env-proxy --no-use-env-proxy --test-skip-pattern --force-node-api-uncaught-exceptions-policy " +
    "--no-force-node-api-uncaught-exceptions-policy --deprecation --no-deprecation --global-search-paths --no-global-search-paths --watch-kill-signal --trace-warnings --no-trace-warnings " +
    "--insecure-http-parser --no-insecure-http-parser --watch-preserve-output --no-watch-preserve-output --bench-isolation --disable-warning --heapsnapshot-near-heap-limit --heapsnapshot-signal " +
    "--openssl-legacy-provider --no-openssl-legacy-provider --v8-pool-size --experimental-webstorage --no-experimental-webstorage --experimental-vfs --no-experimental-vfs --report-exclude-env " +
    "--no-report-exclude-env --experimental-global-customevent --bench-reporter-destination --force-async-hooks-checks --no-force-async-hooks-checks --strip-types --no-strip-types --pending-deprecation " +
    "--no-pending-deprecation --dns-result-order --test-only --no-test-only --require-module --no-require-module --experimental-stream-iter --no-experimental-stream-iter " +
    "--conditions --experimental-detect-module --no-experimental-detect-module --throw-deprecation --no-throw-deprecation --trace-deprecation --no-trace-deprecation --verify-base-objects " +
    "--no-verify-base-objects --require --napi-modules --trace-tls --no-trace-tls --permission --no-permission --tls-max-v1.2 " +
    "--no-tls-max-v1.2 --enable-network-family-autoselection --report-directory --es-module-specifier-resolution --loader --debug-port --experimental-test-isolation -r " +
    "--trace-events-enabled --experimental-strip-types -C --prof-process --webstorage "
  ).trim().split(" "));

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

  const nextTickQueue = [];
  let nextTickHead = 0;
  let nextTickScheduled = false;
  const drainNextTick = () => {
    const hooks = internalAsyncHooks();
    try {
      while (nextTickHead < nextTickQueue.length) {
        const tick = nextTickQueue[nextTickHead];
        nextTickQueue[nextTickHead++] = undefined;
        try {
          hooks.runInScope(tick.scope, tick.callback, undefined, tick.args);
        } finally {
          hooks.destroyScope(tick.scope);
        }
      }
    } finally {
      // A callback that throws stops this drain. Keep the rest of the queue
      // draining instead of dropping those callbacks.
      if (nextTickHead < nextTickQueue.length) {
        queueMicrotask(drainNextTick);
      } else {
        nextTickQueue.length = 0;
        nextTickHead = 0;
        nextTickScheduled = false;
      }
    }
  };
  const nextTick = (callback, ...args) => {
    if (typeof callback !== "function") {
      throw invalidArgument("callback", "function");
    }
    const hooks = internalAsyncHooks();
    const tick = { callback, args, scope: hooks.createResourceScope("TickObject") };
    hooks.attachResource(tick.scope, tick);
    nextTickQueue.push(tick);
    if (!nextTickScheduled) {
      nextTickScheduled = true;
      queueMicrotask(drainNextTick);
    }
  };

  const write = (isError) => (chunk, encoding, callback) => {
    if (typeof chunk === "string") {
      ops.op_thinpack_io_write(chunk, isError);
    } else if (ArrayBuffer.isView(chunk)) {
      ops.op_thinpack_io_write_bytes(
        new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength),
        isError,
      );
    } else if (chunk instanceof ArrayBuffer) {
      ops.op_thinpack_io_write_bytes(new Uint8Array(chunk), isError);
    } else {
      throw invalidArgument("chunk", "string, Buffer, or Uint8Array");
    }
    const done = typeof encoding === "function" ? encoding : callback;
    if (typeof done === "function") {
      queueMicrotask(done);
    }
    return true;
  };

  const stream = (isError, fd) => {
    const isTTY = ops.op_thinpack_io_isatty(fd);
    const sink = write(isError);
    const result = {
      fd,
      isTTY,
      writable: true,
      destroyed: false,
      writableEnded: false,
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
    installEmitter(result);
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
    ops.op_thinpack_io_write(
      "(node:" + pid + ") " + prefix + name + ": " + details.message + "\n",
      true,
    );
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
      if (entries === undefined || entries.length === 0) return false;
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
    versions: {
      node: "26.13.1",
      thinpack: "0.8.11",
      acorn: "8.19.0",
      ada: "4.0.0",
      amaro: "1.1.11",
      ares: "1.34.9",
      brotli: "1.2.1",
      cldr: "48.0",
      icu: "78.3",
      lief: "1.0.0",
      llhttp: "9.4.4",
      merve: "1.2.2",
      modules: "147",
      napi: "10",
      nbytes: "0.1.4",
      nghttp2: "1.70.0",
      nghttp3: "",
      ngtcp2: "",
      simdjson: "5.0.3",
      simdutf: "7.7.0",
      tz: "2026e",
      unicode: "17.0",
      uv: "1.52.1",
      uvwasi: "0.0.23",
      v8: "14.6.202.34-node.40",
      zlib: "1.3.2.1-motley-456ae73",
      zstd: "1.5.7",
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
    features: {
      inspector: false,
      debug: false,
      uv: true,
      ipv6: true,
      tls: true,
      tls_alpn: true,
      tls_sni: true,
      tls_ocsp: false,
      tls_openssl: false,
      sea: false,
      cached_builtins: false,
    },
    getBuiltinModule: (id) => {
      const specifier = String(id);
      return globalThis.__thinpack_require__(
        specifier.startsWith("node:") ? specifier : "node:" + specifier,
      );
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
        nextTick(() => emit("end"));
      };
      const drain = () => {
        while (flowing && queueHead < queue.length) {
          const chunk = popQueue();
          queuedLength -= chunk.length;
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
            emit("error", error);
          },
        );
      };
      const result = {
        fd: 0,
        isTTY: ops.op_thinpack_io_isatty(0),
        readable: true,
        setEncoding(encoding) {
          // Node's StringDecoder keeps a leading BOM, unlike a default
          // TextDecoder.
          decoder = new TextDecoder(String(encoding), { ignoreBOM: true });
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
      if (exiting) return;
      exiting = true;
      if (code !== undefined) exitCode = code | 0;
      const resolved = exitCode === undefined ? 0 : exitCode | 0;
      process.emit("exit", resolved);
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
      const flags = loadAllowedNodeEnvironmentFlags();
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

  // Node's `process.report` diagnostic report surface. Reports are assembled
  // from runtime state and one host metadata op, so the `process` capability
  // needs neither `fs` nor `path`; file output goes through the process layer.
  let loadedProcessReport;
  let writeUncaughtExceptionReport;
  const createProcessReport = () => {
    const {
      validateBoolean,
      validateObject,
      validateString,
    } = internalValidators();
    let directory = "";
    let filename = "";
    let compact = false;
    let excludeNetwork = false;
    let excludeEnv = false;
    let signal = "SIGUSR2";
    let reportOnFatalError = false;
    let reportOnSignal = false;
    let reportOnUncaughtException = false;
    let reportSequence = 0;
    let signalListener;
    let watchedSignal;

    const pad = (value, width) => String(value).padStart(width, "0");
    const eventTime = (date) =>
      date.getFullYear() + "-" + pad(date.getMonth() + 1, 2) + "-" +
      pad(date.getDate(), 2) + "T" + pad(date.getHours(), 2) + ":" +
      pad(date.getMinutes(), 2) + ":" + pad(date.getSeconds(), 2) + "Z";
    const generatedFilename = (date) => {
      reportSequence += 1;
      return "report." + date.getFullYear() + pad(date.getMonth() + 1, 2) +
        pad(date.getDate(), 2) + "." + pad(date.getHours(), 2) +
        pad(date.getMinutes(), 2) + pad(date.getSeconds(), 2) + "." +
        pid + ".0." + pad(reportSequence, 3) + ".json";
    };
    const makeSyntheticError = () => {
      const error = new Error("JavaScript Callstack");
      error.code = "ERR_SYNTHETIC";
      return error;
    };
    const errorProperties = (error) => {
      const properties = {};
      let names;
      try {
        names = Object.getOwnPropertyNames(error);
      } catch {
        return properties;
      }
      for (const name of names) {
        if (name === "stack" || name === "message") continue;
        let value;
        try {
          value = error[name];
        } catch {
          continue;
        }
        if (typeof value === "symbol") continue;
        try {
          properties[name] = String(value);
        } catch {
          continue;
        }
      }
      return properties;
    };
    const emptyStackReport = () => ({
      message: "No stack.",
      stack: ["Unavailable."],
      errorProperties: {},
    });
    const stackLines = (text) =>
      text.slice(text.indexOf("\n") + 1)
        .split("\n")
        .map((line) => line.trimStart())
        .filter((line) => line.length > 0);
    const buildJavaScriptStack = (error, synthetic) => {
      if (synthetic) {
        let stackText = "";
        try {
          stackText = error.stack;
        } catch {
          // Keep the fixed synthetic message when reading the stack fails.
        }
        const newline = typeof stackText === "string" ? stackText.indexOf("\n") : -1;
        return {
          message: "Error [ERR_SYNTHETIC]: JavaScript Callstack",
          stack: newline === -1 ? [] : stackLines(stackText),
          errorProperties: errorProperties(error),
        };
      }
      let stackText;
      try {
        stackText = error.stack;
      } catch {
        return emptyStackReport();
      }
      if (typeof stackText !== "string") return emptyStackReport();
      const properties = errorProperties(error);
      const newline = stackText.indexOf("\n");
      if (newline === -1) {
        return { message: stackText, errorProperties: properties };
      }
      return {
        message: stackText.slice(0, newline),
        stack: stackLines(stackText),
        errorProperties: properties,
      };
    };
    const reportMetadata = () => {
      const value = ops.op_process_report_metadata();
      return value !== null && typeof value === "object" ? value : {};
    };
    const buildHeap = (meta) => {
      const usage = core.memoryUsage();
      const heapTotal = Number(usage.heapTotal) || 0;
      const heapUsed = Number(usage.heapUsed) || 0;
      const external = Number(usage.external) || 0;
      const configuredLimit = Number(usage.mallocLimit) || 0;
      const hostTotal = Number(meta.totalMemory) || 0;
      let memoryLimit = configuredLimit;
      if (memoryLimit <= 0) {
        memoryLimit = hostTotal > 0 ? hostTotal : Math.max(heapTotal, heapUsed);
      }
      const availableMemory = Math.max(0, memoryLimit - heapTotal);
      return {
        totalMemory: heapTotal,
        executableMemory: 0,
        totalCommittedMemory: heapTotal,
        availableMemory,
        totalGlobalHandlesMemory: 0,
        usedGlobalHandlesMemory: 0,
        usedMemory: heapUsed,
        memoryLimit,
        mallocedMemory: heapTotal,
        externalMemory: external,
        peakMallocedMemory: 0,
        nativeContextCount: 1,
        detachedContextCount: 0,
        doesZapGarbage: 0,
        heapSpaces: {
          quickjs: {
            memorySize: heapTotal,
            committedMemory: heapTotal,
            capacity: memoryLimit,
            used: heapUsed,
            available: availableMemory,
          },
        },
      };
    };
    const buildResourceUsage = (meta) => {
      const resource = process.resourceUsage();
      const uptime = Math.max(1, Math.floor(process.uptime()));
      const user = resource.userCPUTime / 1e6;
      const kernel = resource.systemCPUTime / 1e6;
      const percent = (value) => (value / uptime) * 100;
      return {
        free_memory: Number(meta.freeMemory) || 0,
        total_memory: Number(meta.totalMemory) || ops.op_process_total_memory(),
        rss: ops.op_process_rss(),
        available_memory: Number(meta.availableMemory) || 0,
        userCpuSeconds: user,
        kernelCpuSeconds: kernel,
        cpuConsumptionPercent: percent(user + kernel),
        userCpuConsumptionPercent: percent(user),
        kernelCpuConsumptionPercent: percent(kernel),
        maxRss: resource.maxRSS * 1024,
        pageFaults: {
          IORequired: resource.majorPageFault,
          IONotRequired: resource.minorPageFault,
        },
        fsActivity: {
          reads: resource.fsRead,
          writes: resource.fsWrite,
        },
      };
    };
    const buildReport = ({
      event,
      trigger,
      reportFilename,
      error,
      synthetic,
      now,
    }) => {
      const meta = reportMetadata();
      const timestamp = now ?? new Date();
      const header = {
        reportVersion: 5,
        event,
        trigger,
        filename: reportFilename,
        dumpEventTime: eventTime(timestamp),
        dumpEventTimeStamp: String(timestamp.getTime()),
        processId: pid,
        threadId: 0,
        cwd: process.cwd(),
        commandLine: argv.slice(),
        nodejsVersion: process.version,
      };
      if (typeof meta.glibcVersionRuntime === "string") {
        header.glibcVersionRuntime = meta.glibcVersionRuntime;
      }
      if (typeof meta.glibcVersionCompiler === "string") {
        header.glibcVersionCompiler = meta.glibcVersionCompiler;
      }
      header.wordSize = typeof meta.wordSize === "number" ? meta.wordSize : 64;
      header.arch = arch;
      header.platform = platform;
      header.componentVersions = { ...process.versions };
      header.release = { ...process.release };
      if (typeof meta.osName === "string") header.osName = meta.osName;
      if (typeof meta.osRelease === "string") header.osRelease = meta.osRelease;
      if (typeof meta.osVersion === "string") header.osVersion = meta.osVersion;
      if (typeof meta.osMachine === "string") header.osMachine = meta.osMachine;
      header.cpus = Array.isArray(meta.cpus) ? meta.cpus : [];
      if (!excludeNetwork) {
        header.networkInterfaces = Array.isArray(meta.networkInterfaces)
          ? meta.networkInterfaces
          : [];
      }
      if (typeof meta.host === "string") header.host = meta.host;

      const resourceUsage = buildResourceUsage(meta);
      const report = {
        header,
        javascriptStack: buildJavaScriptStack(error, synthetic),
        javascriptHeap: buildHeap(meta),
        nativeStack: [],
        resourceUsage,
        uvthreadResourceUsage: {
          userCpuSeconds: resourceUsage.userCpuSeconds,
          kernelCpuSeconds: resourceUsage.kernelCpuSeconds,
          cpuConsumptionPercent: resourceUsage.cpuConsumptionPercent,
          userCpuConsumptionPercent: resourceUsage.userCpuConsumptionPercent,
          kernelCpuConsumptionPercent: resourceUsage.kernelCpuConsumptionPercent,
          fsActivity: { ...resourceUsage.fsActivity },
        },
        libuv: [],
        workers: [],
      };
      if (!excludeEnv) {
        const environmentVariables = {};
        const environment = process.env;
        for (const key of Object.keys(environment)) {
          environmentVariables[key] = environment[key];
        }
        report.environmentVariables = environmentVariables;
      }
      report.userLimits = meta.userLimits !== null &&
          typeof meta.userLimits === "object"
        ? meta.userLimits
        : {};
      report.sharedObjects = Array.isArray(meta.sharedObjects)
        ? meta.sharedObjects
        : [];
      return report;
    };
    const writeReportFile = (targetFilename, contents) => {
      if (targetFilename === "stdout" || targetFilename === "stderr") {
        const isError = targetFilename === "stderr";
        ops.op_thinpack_io_write(contents, isError);
        if (!isError) {
          ops.op_thinpack_io_write("\nNode.js report completed\n", true);
        }
        return true;
      }
      const separator = platform === "win32" ? "\\" : "/";
      const pathname = directory.length > 0
        ? directory + separator + targetFilename
        : targetFilename;
      const errno = ops.op_process_report_write(pathname, contents);
      if (errno !== 0) {
        const directoryText = directory.length > 0
          ? " directory: " + directory
          : "";
        ops.op_thinpack_io_write(
          "\nFailed to open Node.js report file: " + targetFilename +
            directoryText + " (errno: " + errno + ")\n",
          true,
        );
        return false;
      }
      ops.op_thinpack_io_write(
        "\nWriting Node.js report to file: " + targetFilename +
          "\nNode.js report completed\n",
        true,
      );
      return true;
    };
    const writeReportFor = (event, trigger, error, synthetic, requestedFile) => {
      const now = new Date();
      let targetFilename = typeof requestedFile === "string" &&
          requestedFile.length > 0
        ? requestedFile
        : filename.length > 0 ? filename : generatedFilename(now);
      const report = buildReport({
        event,
        trigger,
        reportFilename: targetFilename,
        error,
        synthetic,
        now,
      });
      const contents = JSON.stringify(report, null, compact ? 0 : 2) + "\n";
      return writeReportFile(targetFilename, contents) ? targetFilename : "";
    };
    const reportSignal = () => {
      if (signalListener !== undefined) {
        process.removeListener(watchedSignal, signalListener);
        signalListener = undefined;
      }
      if (!reportOnSignal) return;
      watchedSignal = signal;
      signalListener = (name) => {
        writeReportFor(name, "Signal", makeSyntheticError(), true, undefined);
      };
      process.on(watchedSignal, signalListener);
    };

    writeUncaughtExceptionReport = (error) => {
      writeReportFor("Exception", "Exception", error, false, undefined);
    };

    return {
      writeReport(file, err) {
        let synthetic = false;
        if (typeof file === "object" && file !== null) {
          err = file;
          file = undefined;
        } else if (file !== undefined) {
          validateString(file, "file");
        }
        if (err === undefined) {
          err = makeSyntheticError();
          synthetic = true;
        } else {
          validateObject(err, "err");
        }
        return writeReportFor("JavaScript API", "API", err, synthetic, file);
      },
      getReport(err) {
        let synthetic = false;
        if (err === undefined) {
          err = makeSyntheticError();
          synthetic = true;
        } else {
          validateObject(err, "err");
        }
        return buildReport({
          event: "JavaScript API",
          trigger: "GetReport",
          reportFilename: null,
          error: err,
          synthetic,
        });
      },
      get directory() { return directory; },
      set directory(value) {
        validateString(value, "directory");
        directory = value;
      },
      get filename() { return filename; },
      set filename(value) {
        validateString(value, "filename");
        filename = value;
      },
      get compact() { return compact; },
      set compact(value) {
        validateBoolean(value, "compact");
        compact = value;
      },
      get excludeNetwork() { return excludeNetwork; },
      set excludeNetwork(value) {
        validateBoolean(value, "excludeNetwork");
        excludeNetwork = value;
      },
      get signal() { return signal; },
      set signal(value) {
        validateString(value, "signal");
        if (loadSignals()[value] === undefined) {
          const { codes } = internalErrors();
          throw new codes.ERR_UNKNOWN_SIGNAL(value);
        }
        signal = value;
        reportSignal();
      },
      get reportOnFatalError() { return reportOnFatalError; },
      set reportOnFatalError(value) {
        validateBoolean(value, "trigger");
        reportOnFatalError = value;
      },
      get reportOnSignal() { return reportOnSignal; },
      set reportOnSignal(value) {
        validateBoolean(value, "trigger");
        reportOnSignal = value;
        reportSignal();
      },
      get reportOnUncaughtException() { return reportOnUncaughtException; },
      set reportOnUncaughtException(value) {
        validateBoolean(value, "trigger");
        reportOnUncaughtException = value;
      },
      get excludeEnv() { return excludeEnv; },
      set excludeEnv(value) {
        validateBoolean(value, "excludeEnv");
        excludeEnv = value;
      },
    };
  };
  Object.defineProperty(process, "report", {
    enumerable: true,
    configurable: true,
    get() {
      loadedProcessReport ??= createProcessReport();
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
  // Node reports toolchain/library versions from its build configuration and
  // omits features that were compiled out (`NODE_VERSIONS_KEYS` in
  // src/node_metadata.h). Mirror that for Thinpack's capability-selected
  // builtins: the metadata stays lazy because this startup script can run
  // before the loader's op state carries the selected builtin list.
  const defineGatedVersion = (name, builtin, value) => {
    let availableBuiltins;
    try {
      availableBuiltins = globalThis.__thinpack_builtin_modules;
    } catch {
      // The loader installs the builtin list after some custom extension orders.
    }
    if (Array.isArray(availableBuiltins) && !availableBuiltins.includes(builtin)) {
      return;
    }
    Object.defineProperty(process.versions, name, {
      enumerable: true,
      configurable: true,
      get() {
        if (!(globalThis.__thinpack_builtin_modules ?? []).includes(builtin)) {
          delete process.versions[name];
          return undefined;
        }
        Object.defineProperty(process.versions, name, {
          value,
          enumerable: true,
        });
        return value;
      },
    });
  };
  // Compat markers only present when the build includes `node:crypto`: values
  // are the OpenSSL and ncrypto versions bundled with Node 26.13.1. This
  // runtime's crypto is Rust crates (ring/aes), not OpenSSL, but consumers such
  // as `util.isKeyObject` gate on the field being set.
  defineGatedVersion("openssl", "node:crypto", "3.5.9");
  defineGatedVersion("ncrypto", "node:crypto", "0.0.1");
  // The vendored undici bundle belongs to the fetch capability.
  defineGatedVersion(
    "undici",
    "node:thinpack/internal/undici",
    "8.12.4",
  );
  // Optional native-backed capabilities advertise their bundled library only
  // when the corresponding builtin is part of this template.
  defineGatedVersion("libffi", "node:ffi", "3.8.0");
  defineGatedVersion("sqlite", "node:sqlite", "3.54.1");
  // Node's process is an EventEmitter instance. When the events builtin is in
  // the template, put EventEmitter.prototype in the prototype chain so
  // `instanceof` and constructor identity match Node. Keep the listener methods
  // above: they own signal-watch installation and the process listener map,
  // and work when events is omitted.
  if (globalThis.__thinpack_builtin_modules.includes("node:events")) {
    const EventEmitter = globalThis.__thinpack_require__("node:events");
    Object.setPrototypeOf(processPrototype, EventEmitter.prototype);
  }
  __thinpack_on_finish(restoreTerminal);
  __thinpack_on_finish(() => {
    if (exiting) return;
    exiting = true;
    process.emit("exit", exitCode === undefined ? 0 : exitCode | 0);
    if (exitCode !== undefined) {
      ops.op_process_exit(exitCode | 0);
    }
  });
})();
