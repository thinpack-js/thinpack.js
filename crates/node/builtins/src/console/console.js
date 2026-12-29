(() => {
  const write = (text, isError) => globalThis.__thinpack.core.ops.op_thinpack_io_write(text, isError);

  let util;
  const format = (values) => {
    const first = values[0];
    if (values.length === 1 && typeof first === "string") return first;
    if (typeof first !== "string" || !/%[sdifjoOc%]/.test(first)) {
      let text = "";
      let simple = true;
      for (let index = 0; index < values.length; index++) {
        const value = values[index];
        if (
          value !== null && value !== undefined && typeof value !== "string" &&
          typeof value !== "number" && typeof value !== "boolean"
        ) {
          simple = false;
          break;
        }
        if (index !== 0) text += " ";
        text += Object.is(value, -0) ? "-0" : String(value);
      }
      if (simple) return text;
    }

    if (util === undefined) {
      try {
        util = globalThis.__thinpack_require__("node:util");
      } catch (error) {
        if (error.code !== "ERR_UNKNOWN_BUILTIN_MODULE") throw error;
        util = null;
      }
    }
    if (util !== null) return util.format(...values);
    return values.map((value) => {
      if (typeof value === "string") return value;
      if (typeof value === "bigint") return `${value}n`;
      try {
        return JSON.stringify(value) ?? String(value);
      } catch {
        return String(value);
      }
    }).join(" ");
  };

  const ignoreStreamError = () => {};
  function writeToStream(stream, body, ignoreErrors) {
    if (!ignoreErrors) return stream.write(body);
    let errorSeen = false;
    const onSyncError = () => {
      errorSeen = true;
    };
    try {
      if (stream.listenerCount?.("error") === 0) {
        stream.once("error", onSyncError);
      }
      stream.write(body, (error) => {
        if (
          error && !errorSeen && stream._writableState &&
          !stream._writableState.errorEmitted &&
          stream.listenerCount?.("error") === 0
        ) {
          stream.once("error", ignoreStreamError);
        }
      });
    } catch (error) {
      if (error instanceof RangeError && error.message === "Maximum call stack size exceeded") {
        throw error;
      }
    } finally {
      stream.removeListener?.("error", onSyncError);
    }
  }

  class Console {
    #stdout;
    #stderr;
    #ignoreErrors;
    #counts = new Map();
    #times = new Map();
    #groups = 0;

    constructor(options = {}, stderr, ignoreErrors) {
      if (typeof options?.write === "function") {
        options = { stdout: options, stderr, ignoreErrors };
      }
      this.#stdout = options?.stdout ?? null;
      this.#stderr = options?.stderr ?? this.#stdout;
      this.#ignoreErrors = options?.ignoreErrors === undefined || Boolean(options.ignoreErrors);
      // Node binds console methods to the instance, so destructuring and
      // `promise.then(console.log)` keep working.
      for (const name of Object.getOwnPropertyNames(Console.prototype)) {
        if (name === "constructor") continue;
        const desc = Object.getOwnPropertyDescriptor(Console.prototype, name);
        if (typeof desc?.value === "function") this[name] = desc.value.bind(this);
      }
    }

    #write(isError, values) {
      const text = format(values) + "\n";
      const indent = "  ".repeat(this.#groups);
      const body = indent === "" ? text : text.split("\n").map((line, index, lines) =>
        line === "" && index === lines.length - 1 ? line : indent + line).join("\n");
      const stream = isError ? this.#stderr : this.#stdout;
      if (stream !== null && typeof stream.write === "function") {
        writeToStream(stream, body, this.#ignoreErrors);
      } else {
        const std = isError ? globalThis.process?.stderr : globalThis.process?.stdout;
        if (std && typeof std.write === "function") {
          writeToStream(std, body, this.#ignoreErrors);
        } else if (this.#ignoreErrors) {
          try {
            write(body, isError);
          } catch {}
        } else {
          write(body, isError);
        }
      }
    }

    get _stdout() { return this.#stdout ?? globalThis.process?.stdout; }
    set _stdout(value) { this.#stdout = value; }
    get _stderr() { return this.#stderr ?? globalThis.process?.stderr; }
    set _stderr(value) { this.#stderr = value; }

    #publish(method, values) {
      if (this.#stdout !== null) return;
      const ch = globalThis.__thinpack_console_channels?.[method];
      if (ch?.hasSubscribers) ch.publish(values);
    }

    log(...values) { this.#publish("log", values); this.#write(false, values); }
    info(...values) { this.#publish("info", values); this.#write(false, values); }
    debug(...values) { this.#publish("debug", values); this.#write(false, values); }
    warn(...values) { this.#publish("warn", values); this.#write(true, values); }
    error(...values) { this.#publish("error", values); this.#write(true, values); }
    dir(value) { this.#write(false, [value]); }
    trace(...values) {
      // Node renders a synthetic error's default stack, which formats as
      // "Trace: <formatted args>" followed by the captured frames.
      const error = { name: "Trace", message: format(values) };
      Error.captureStackTrace(error, this.trace);
      this.error(error.stack);
    }

    assert(condition, ...values) {
      if (!condition) this.#write(true, ["Assertion failed:", ...values]);
    }

    count(label = "default") {
      const count = (this.#counts.get(label) ?? 0) + 1;
      this.#counts.set(label, count);
      this.log(`${label}: ${count}`);
    }

    countReset(label = "default") {
      if (!this.#counts.has(label)) {
        process.emitWarning(`Count for '${label}' does not exist`);
        return;
      }
      this.#counts.delete(label);
    }

    time(label = "default") { this.#times.set(label, Date.now()); }

    timeEnd(label = "default") {
      const start = this.#times.get(label);
      if (start === undefined) {
        process.emitWarning(`No such label '${label}' for console.timeEnd()`);
        return;
      }
      this.#times.delete(label);
      this.log(`${label}: ${Date.now() - start}ms`);
    }

    timeLog(label = "default", ...values) {
      const start = this.#times.get(label);
      if (start === undefined) {
        process.emitWarning(`No such label '${label}' for console.timeLog()`);
        return;
      }
      this.log(`${label}: ${Date.now() - start}ms`, ...values);
    }

    group(...values) {
      if (values.length > 0) this.log(...values);
      this.#groups += 1;
    }

    groupCollapsed(...values) { this.group(...values); }
    groupEnd() { this.#groups = Math.max(0, this.#groups - 1); }

    // Deviation from Node: table() prints plain formatted output instead of
    // Node's ASCII table, whose renderer (internal/cli_table plus
    // getStringWidth) is not vendored here.
    table(data) { this.#write(false, [data]); }
    clear() { this.#write(false, ["\x1b[2J\x1b[H"]); }
  }

  const console = new Console();
  console.Console = Console;
  globalThis.console = console;
})();
