(() => {
  const { ops } = globalThis.__thinpack.core;
  const timeOrigin = ops.op_thinpack_time_origin_ms();
  const marks = new Map();
  const observers = new Set();

  const now = () => ops.op_thinpack_monotonic_now_ms();

  const entries = [];

  const removeEntries = (entryType, name) => {
    let write = 0;
    for (let read = 0; read < entries.length; read += 1) {
      const entry = entries[read];
      if (entry.entryType === entryType && (name === undefined || entry.name === name)) {
        continue;
      }
      entries[write++] = entry;
    }
    entries.length = write;
  };

  const entryList = (items) => ({
    getEntries: () => items.slice(),
    getEntriesByName: (name, type) =>
      items.filter((entry) => entry.name === name && (type === undefined || entry.entryType === type)),
    getEntriesByType: (type) => items.filter((entry) => entry.entryType === type),
  });

  const deliver = (entry) => {
    for (const observer of observers) observer._deliver(entry);
  };

  const timestamp = (value) => {
    if (typeof value === "number") {
      if (value < 0) {
        const error = new TypeError(`${value} is not a valid timestamp`);
        error.code = "ERR_PERFORMANCE_INVALID_TIMESTAMP";
        throw error;
      }
      return value;
    }
    const name = `${value}`;
    if (!marks.has(name)) {
      throw new DOMException(`The "${name}" performance mark has not been set`, "SyntaxError");
    }
    return marks.get(name);
  };

  const cloneDetail = (detail) => detail == null ? null : structuredClone(detail);

  const performance = {
    timeOrigin,
    now,
    mark(name, options) {
      name = String(name);
      const startTime = options?.startTime ?? now();
      if (typeof startTime !== "number") throw new TypeError("startTime must be a number");
      const entry = {
        name,
        entryType: "mark",
        startTime: timestamp(startTime),
        duration: 0,
        detail: cloneDetail(options?.detail),
      };
      marks.set(name, startTime);
      entries.push(entry);
      deliver(entry);
      return entry;
    },
    measure(name, startOrOptions, endMark) {
      const options = startOrOptions !== null && typeof startOrOptions === "object"
        ? startOrOptions
        : undefined;
      const start = typeof startOrOptions === "string" ? startOrOptions : options?.start;
      const end = options?.end;
      const duration = options?.duration;
      if (
        options !== undefined &&
        (start !== undefined || end !== undefined) &&
        (endMark !== undefined || (
          start !== undefined && end !== undefined && duration !== undefined
        ))
      ) {
        const error = new TypeError(endMark === undefined
          ? "Must not have options.start, options.end, and options.duration specified"
          : "endMark must not be specified");
        error.code = "ERR_PERFORMANCE_MEASURE_INVALID_OPTIONS";
        throw error;
      }

      const endPoint = endMark === undefined ? end : endMark;
      let endTime = endPoint === undefined ? undefined : timestamp(endPoint);
      let startTime = start === undefined ? undefined : timestamp(start);
      if (duration !== undefined) {
        if (startTime !== undefined) endTime = startTime + timestamp(duration);
        else if (end !== undefined) startTime = endTime - timestamp(duration);
      }
      startTime ??= 0;
      endTime ??= now();
      const entry = {
        name: String(name),
        entryType: "measure",
        startTime,
        duration: endTime - startTime,
        detail: cloneDetail(options?.detail),
      };
      entries.push(entry);
      deliver(entry);
      return entry;
    },
    getEntries: () => entries.slice(),
    getEntriesByName: (name, type) =>
      entries.filter((entry) => entry.name === name && (type === undefined || entry.entryType === type)),
    getEntriesByType: (type) => entries.filter((entry) => entry.entryType === type),
    clearMarks(name) {
      if (name === undefined) marks.clear();
      else {
        name = String(name);
        marks.delete(name);
      }
      removeEntries("mark", name);
    },
    clearMeasures(name) {
      removeEntries("measure", name === undefined ? undefined : String(name));
    },
    eventLoopUtilization: () => ({ idle: 0, active: now(), utilization: 0 }),
    markResourceTiming() {},
  };

  class PerformanceObserver {
    #callback;
    #types = new Set();
    #records = [];
    #scheduled = false;

    constructor(callback) {
      if (typeof callback !== "function") {
        const { codes } = require("node:thinpack/internal/errors");
        throw new codes.ERR_INVALID_ARG_TYPE("callback", "Function", callback);
      }
      this.#callback = callback;
    }

    observe(options = {}) {
      const types = options.entryTypes ?? (options.type === undefined ? [] : [options.type]);
      this.#types = new Set(types);
      observers.add(this);
    }

    disconnect() {
      observers.delete(this);
      this.#types.clear();
      this.#records = [];
    }

    takeRecords() {
      const records = this.#records;
      this.#records = [];
      return records;
    }

    _deliver(entry) {
      if (!this.#types.has(entry.entryType)) return;
      this.#records.push(entry);
      if (this.#scheduled) return;
      this.#scheduled = true;
      queueMicrotask(() => {
        this.#scheduled = false;
        if (!observers.has(this) || this.#records.length === 0) return;
        const batch = this.takeRecords();
        this.#callback(entryList(batch), this);
      });
    }
  }

  module.exports = {
    performance,
    PerformanceObserver,
    PerformanceEntry: class PerformanceEntry {},
    PerformanceMark: class PerformanceMark {},
    PerformanceMeasure: class PerformanceMeasure {},
    constants: { NODE_PERFORMANCE_GC_MAJOR: 4 },
    monitorEventLoopDelay() {
      const { codes } = require("node:thinpack/internal/errors");
      throw new codes.ERR_NOT_IMPLEMENTED("perf_hooks.monitorEventLoopDelay");
    },
  };
})();
