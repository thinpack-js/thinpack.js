(() => {
  const { ops } = globalThis.__thinpack.core;

  const invalidFd = (fd) => {
    const error = new RangeError('"fd" must be a positive integer: ' + fd);
    error.code = "ERR_INVALID_FD";
    return error;
  };
  const ttyInitFailed = (fd) => {
    const error = new Error("TTY initialization failed");
    error.code = "ERR_TTY_INIT_FAILED";
    error.errno = -25;
    error.syscall = "uv_tty_init";
    error.fd = fd;
    return error;
  };

  const isatty = (fd) =>
    typeof fd === "number" &&
    Number.isInteger(fd) &&
    fd >= 0 &&
    fd <= 2147483647 &&
    ops.op_thinpack_io_isatty(fd);

  const stdio = (fd) => {
    if (fd === 0) return process.stdin;
    if (fd === 1) return process.stdout;
    if (fd === 2) return process.stderr;
    return null;
  };
  const ttyTarget = (fd) => {
    if (!Number.isInteger(fd) || fd < 0) throw invalidFd(fd);
    const target = stdio(fd);
    if (target === null || !target.isTTY) throw ttyInitFailed(fd);
    return target;
  };
  const ansi = (name) => (...args) => require("node:readline")[name](...args);

  const queryWindowSize = (fd) => {
    if (
      typeof ops.op_process_tty_size !== "function" ||
      !Number.isInteger(fd) ||
      fd < 0
    ) {
      return null;
    }
    const raw = ops.op_process_tty_size(fd);
    const separator = raw.indexOf("\0");
    if (separator === -1) return null;
    const columns = Number(raw.slice(0, separator));
    const rows = Number(raw.slice(separator + 1));
    return Number.isFinite(columns) && Number.isFinite(rows) ? [columns, rows] : null;
  };

  const targets = new WeakMap();
  const withListeners = (target) => {
    const listeners = new Map();
    const on = (event, listener) => {
      let entries = listeners.get(event);
      if (entries === undefined) {
        entries = [];
        listeners.set(event, entries);
      }
      entries.push(listener);
      return target;
    };
    const off = (event, listener) => {
      const entries = listeners.get(event);
      if (entries !== undefined) {
        for (let i = entries.length - 1; i >= 0; i -= 1) {
          if (entries[i] === listener) entries.splice(i, 1);
        }
        if (entries.length === 0) listeners.delete(event);
      }
      return target;
    };
    return Object.assign(target, {
      on,
      once(event, listener) {
        const wrapper = (...args) => {
          off(event, wrapper);
          listener(...args);
        };
        return on(event, wrapper);
      },
      off,
      removeListener: off,
    });
  };


  // Node's color methods read only the environment and their arguments, never
  // the stream. The shared implementation loads on first use so loading node:tty
  // neither duplicates it nor pulls in the color tables for unrelated APIs.
  let ttyColors;
  const ttyColorSupport = () =>
    ttyColors ??= require("node:thinpack/internal/tty");
  const getColorDepth = (environment = process.env) =>
    ttyColorSupport().getColorDepth(environment);
  const hasColors = (count, environment) =>
    ttyColorSupport().hasColors(count, environment);

  class WriteStream {
    constructor(fd = 1) {
      if (!Number.isInteger(fd) || fd < 0) throw invalidFd(fd);
      let target = stdio(fd);
      if (target !== null) {
        if (!target.isTTY) throw ttyInitFailed(fd);
      } else if (isatty(fd)) {
        target = withListeners({
          columns: process.stdout.columns ?? 80,
          rows: process.stdout.rows ?? 24,
          write(chunk, encoding, callback) {
            if (typeof encoding === "function") {
              callback = encoding;
              encoding = undefined;
            }
            const fs = require("node:fs");
            if (typeof chunk === "string") {
              fs.writeSync(fd, chunk, undefined, encoding);
            } else {
              fs.writeSync(fd, chunk);
            }
            if (typeof callback === "function") queueMicrotask(callback);
            return true;
          },
        });
      } else {
        throw ttyInitFailed(fd);
      }
      targets.set(this, target);
      this.fd = fd;
      this.isTTY = true;
      this.columns = target.columns;
      this.rows = target.rows;
    }

    write(chunk, encoding, callback) {
      return targets.get(this).write(chunk, encoding, callback);
    }

    end(chunk, encoding, callback) {
      if (typeof chunk === "function") {
        callback = chunk;
        chunk = undefined;
      } else if (typeof encoding === "function") {
        callback = encoding;
        encoding = undefined;
      }
      if (chunk !== undefined && chunk !== null) this.write(chunk, encoding);
      if (typeof callback === "function") queueMicrotask(callback);
      return this;
    }

    getWindowSize() {
      const size = queryWindowSize(this.fd);
      if (size !== null) {
        [this.columns, this.rows] = size;
        return size;
      }
      return [this.columns, this.rows];
    }

    cursorTo(x, y, callback) {
      return ansi("cursorTo")(this, x, y, callback);
    }

    moveCursor(dx, dy, callback) {
      return ansi("moveCursor")(this, dx, dy, callback);
    }

    clearLine(dir, callback) {
      return ansi("clearLine")(this, dir, callback);
    }

    clearScreenDown(callback) {
      return ansi("clearScreenDown")(this, callback);
    }
  }

  // Node's color methods read only the environment and their arguments, never
  // the stream, so the prototype exposes them without touching one.
  WriteStream.prototype.getColorDepth = getColorDepth;
  WriteStream.prototype.hasColors = hasColors;

  class ReadStream {
    constructor(fd = 0) {
      if (!Number.isInteger(fd) || fd < 0) throw invalidFd(fd);
      if (fd !== 0) throw ttyInitFailed(fd);
      targets.set(this, ttyTarget(fd));
      this.fd = 0;
      this.isTTY = true;
    }

    get isRaw() {
      return targets.get(this).isRaw;
    }

    setRawMode(mode) {
      targets.get(this).setRawMode(mode);
      return this;
    }

    setEncoding(encoding) {
      targets.get(this).setEncoding(encoding);
      return this;
    }

    pause() {
      targets.get(this).pause();
      return this;
    }

    resume() {
      targets.get(this).resume();
      return this;
    }
  }

  const streamListeners = {
    on(event, listener) {
      targets.get(this).on(event, listener);
      return this;
    },
    once(event, listener) {
      targets.get(this).once(event, listener);
      return this;
    },
    off(event, listener) {
      targets.get(this).off(event, listener);
      return this;
    },
    removeListener(event, listener) {
      targets.get(this).removeListener(event, listener);
      return this;
    },
  };
  for (const prototype of [WriteStream.prototype, ReadStream.prototype]) {
    for (const [name, value] of Object.entries(streamListeners)) {
      Object.defineProperty(prototype, name, { value, writable: true, configurable: true });
    }
  }
  Object.defineProperty(WriteStream.prototype, "addListener", {
    value: streamListeners.on, writable: true, configurable: true,
  });

  module.exports = { isatty, WriteStream, ReadStream };
})();
