(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { EventEmitter } = require("node:events");
  const { Buffer } = require("node:buffer");
  const { UVException } = require("node:thinpack/internal/errors");
  const { setInterval } = require("node:timers");
  const {
    validateAbortSignal,
    validateIgnoreOption,
  } = require("node:thinpack/internal/validators");

  const kFSWatchStart = Symbol("kFSWatchStart");
  const kFSStatWatcherStart = Symbol("kFSStatWatcherStart");
  const kFSStatWatcherAddOrCleanRef = Symbol("kFSStatWatcherAddOrCleanRef");
  const ENOENT = globalThis.process?.platform === "win32" ? -4058 : -2;

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const toPath = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Uint8Array) {
      return isSharedBuffer(value.buffer) ? value.slice() : value;
    }
    if (ArrayBuffer.isView(value)) {
      const view = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
      return isSharedBuffer(view.buffer) ? view.slice() : view;
    }
    return String(value);
  };

  const watchError = (errno, path) => {
    const error = new UVException({ errno, syscall: "watch", path });
    error.filename = path;
    return error;
  };

  class FSWatcher extends EventEmitter {
    #id = null;
    #pending = null;
    #encoding = "utf8";
    #closed = false;
    #started = false;
    #persistent = true;
    #queue = [];
    #head = 0;
    #iterating = false;
    #waiters = [];
    #waiterHead = 0;
    #ignoreMatcher = null;

    [kFSWatchStart](path, persistent = true, recursive = false, encoding = "utf8",
                    ignore, throwIfNoEntry = true) {
      validateIgnoreOption(ignore, "options.ignore");
      this.#ignoreMatcher = createIgnoreMatcher(ignore);
      this.#encoding = encoding;
      const target = toPath(path);
      try {
        this.#id = ops.op_fs_watch_start(target, Boolean(recursive));
      } catch (error) {
        if (error?.name !== "FsError") throw error;
        const errno = Number(error.message);
        if (!throwIfNoEntry && errno === ENOENT) {
          return this;
        }
        const pathString = path instanceof Uint8Array
          ? Buffer.from(path.buffer, path.byteOffset, path.byteLength).toString("utf8")
          : String(path);
        throw watchError(errno, pathString);
      }
      this.#started = true;
      this.#persistent = persistent;
      this.#drain();
      return this;
    }

    async #drain() {
      while (!this.#closed) {
        const pending = ops.op_fs_watch_wait(this.#id);
        this.#pending = pending;
        if (!this.#persistent) core.unrefOpPromise(pending);
        const payload = await pending;
        this.#pending = null;
        if (this.#closed || payload === "") return;
        this.#deliver(payload);
      }
    }

    #deliver(payload) {
      const parts = payload.split("\0");
      for (let index = 0; index + 1 < parts.length; index += 2) {
        if (this.#closed) break;
        const eventType = parts[index];
        const filename = this.#encoding === "buffer"
          ? Buffer.from(parts[index + 1])
          : this.#encoding && this.#encoding !== "utf8" && this.#encoding !== "utf-8"
            ? Buffer.from(parts[index + 1]).toString(this.#encoding)
            : parts[index + 1];
        if (this.#ignoreMatcher?.(filename)) continue;
        this.emit("change", eventType, filename);
        if (!this.#closed && (this.#iterating || this.#waiterHead < this.#waiters.length)) {
          this.#queue.push({ eventType, filename });
        }
      }
      this.#flush();
    }

    #take() {
      const value = this.#queue[this.#head];
      this.#queue[this.#head++] = undefined;
      if (this.#head * 2 >= this.#queue.length) {
        this.#queue = this.#queue.slice(this.#head);
        this.#head = 0;
      }
      return { value, done: false };
    }

    #flush() {
      while (this.#waiterHead < this.#waiters.length) {
        let result;
        if (this.#head < this.#queue.length) result = this.#take();
        else if (this.#closed) result = { value: undefined, done: true };
        else break;
        const resolve = this.#waiters[this.#waiterHead];
        this.#waiters[this.#waiterHead++] = undefined;
        resolve(result);
      }
      if (this.#waiterHead > 0 && this.#waiterHead * 2 >= this.#waiters.length) {
        this.#waiters = this.#waiters.slice(this.#waiterHead);
        this.#waiterHead = 0;
      }
    }

    next() {
      this.#iterating = true;
      if (this.#head < this.#queue.length) {
        return Promise.resolve(this.#take());
      }
      if (this.#closed) {
        return Promise.resolve({ value: undefined, done: true });
      }
      return new Promise((resolve) => this.#waiters.push(resolve));
    }

    return() {
      this.close();
      return Promise.resolve({ value: undefined, done: true });
    }

    [Symbol.asyncIterator]() {
      this.#iterating = true;
      return this;
    }

    // Mirrors Node's FSWatcher.close(): a watcher that never initialized is a
    // no-op, and an initialized watcher emits close on the next tick.
    close() {
      if (this.#closed || !this.#started) return;
      this.#closed = true;
      if (this.#id !== null) {
        ops.op_fs_watch_close(this.#id);
        this.#id = null;
      }
      this.#flush();
      process.nextTick(() => this.emit("close"));
    }

    ref() {
      this.#persistent = true;
      if (this.#pending !== null) core.refOpPromise(this.#pending);
      return this;
    }

    unref() {
      this.#persistent = false;
      if (this.#pending !== null) core.unrefOpPromise(this.#pending);
      return this;
    }
  }

  class StatWatcher extends EventEmitter {
    #bigint;
    #filename;
    #interval = 5007;
    #timer = null;
    #previous = null;
    #refs = 1;
    #closed = false;

    constructor(bigint) {
      super();
      this.#bigint = Boolean(bigint);
    }

    [kFSStatWatcherStart](filename, persistent = true, interval = 5007) {
      this.#filename = filename;
      this.#interval = interval;
      this.#previous = this.#stat();
      this.#timer = setInterval(() => this.#poll(), interval);
      if (!persistent) this.#timer.unref();
    }

    #stat() {
      const fs = require("node:fs");
      try {
        return fs.statSync(this.#filename, { bigint: this.#bigint });
      } catch (error) {
        if (error.code === "ENOENT") return null;
        throw error;
      }
    }

    #poll() {
      if (this.#closed) return;
      let current;
      try {
        current = this.#stat();
      } catch {
        return;
      }
      if (!this.#changed(this.#previous, current)) return;
      const previous = this.#previous;
      this.#previous = current;
      this.emit("change", current, previous);
    }

    #changed(previous, current) {
      if (previous === null || current === null) return previous !== current;
      if (this.#bigint) {
        return previous.mtimeNs !== current.mtimeNs ||
          previous.ctimeNs !== current.ctimeNs ||
          previous.size !== current.size ||
          previous.ino !== current.ino ||
          previous.mode !== current.mode;
      }
      return previous.mtimeMs !== current.mtimeMs ||
        previous.ctimeMs !== current.ctimeMs ||
        previous.size !== current.size ||
        previous.ino !== current.ino ||
        previous.mode !== current.mode;
    }

    [kFSStatWatcherAddOrCleanRef](operation) {
      if (operation === "add") {
        this.#refs += 1;
        this.#timer?.ref();
      } else if (operation === "clean") {
        this.#refs = Math.max(0, this.#refs - 1);
        if (this.#refs === 0) this.#timer?.unref();
      } else if (operation === "cleanAll") {
        this.#refs = 0;
        this.#timer?.unref();
      }
    }

    stop() {
      if (this.#closed) return;
      this.#closed = true;
      if (this.#timer !== null) {
        clearInterval(this.#timer);
        this.#timer = null;
      }
      this.emit("stop");
    }

    close() {
      this.stop();
    }

    ref() {
      this.#timer?.ref();
    }

    unref() {
      this.#timer?.unref();
    }
  }
  let createMatcher;
  const createIgnoreMatcher = (ignore) => {
    if (ignore === undefined) return null;
    const entries = Array.isArray(ignore) ? ignore : [ignore];
    const matchers = entries.map((entry) => {
      if (typeof entry === "string") {
        // Node matches ignore patterns with its glob engine's match-base flag.
        createMatcher ??= require("node:thinpack/internal/path/glob").createMatcher;
        const pattern = createMatcher(entry, { matchBase: true });
        return (filename) => pattern.match(filename);
      }
      if (entry instanceof RegExp) {
        return (filename) => entry.test(filename);
      }
      return entry;
    });
    return (filename) => matchers.some((matcher) => matcher(filename));
  };

  const { AbortError } = require("node:thinpack/internal/errors");
  const { getValidatedPath } = require("node:thinpack/internal/fs/utils");
  async function* watch(filename, options = {}) {
    const path = getValidatedPath(filename);
    const signal = options.signal;
    if (signal != null) {
      validateAbortSignal(signal, "options.signal");
    }
    if (signal?.aborted) {
      throw new AbortError(undefined, { cause: signal.reason });
    }
    const watcher = new FSWatcher();
    watcher[kFSWatchStart](
      path,
      options.persistent ?? true,
      options.recursive ?? false,
      options.encoding ?? "utf8",
      options.ignore,
      options.throwIfNoEntry ?? true,
    );
    const onAbort = () => watcher.close();
    signal?.addEventListener("abort", onAbort, { once: true });
    try {
      for await (const event of watcher) {
        if (signal?.aborted) {
          throw new AbortError(undefined, { cause: signal.reason });
        }
        yield event;
      }
      if (signal?.aborted) {
        throw new AbortError(undefined, { cause: signal.reason });
      }
    } finally {
      signal?.removeEventListener("abort", onAbort);
      watcher.close();
    }
  }

  module.exports = {
    FSWatcher,
    StatWatcher,
    createIgnoreMatcher,
    watch,
    kFSWatchStart,
    kFSStatWatcherStart,
    kFSStatWatcherAddOrCleanRef,
  };
})();
