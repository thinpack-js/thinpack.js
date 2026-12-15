(() => {
  const timeOrigin = Date.now();
  const marks = new Map();
  const observers = new Set();

  const now = () => globalThis.__thinpack.core.ops.op_perf_now();

  const entries = [];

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
    getEntriesByName: (name) => entries.filter((entry) => entry.name === name),
    getEntriesByType: (type) => entries.filter((entry) => entry.entryType === type),
    clearMarks(name) {
      if (name === undefined) marks.clear();
      else {
        name = String(name);
        marks.delete(name);
      }
      for (let index = entries.length - 1; index >= 0; index -= 1) {
        if (entries[index].entryType === "mark" && (name === undefined || entries[index].name === name)) {
          entries.splice(index, 1);
        }
      }
    },
    clearMeasures(name) {
      for (let index = entries.length - 1; index >= 0; index -= 1) {
        if (entries[index].entryType === "measure" && (name === undefined || entries[index].name === name)) {
          entries.splice(index, 1);
        }
      }
    },
    eventLoopUtilization: () => ({ idle: 0, active: now(), utilization: 0 }),
    markResourceTiming() {},
  };

  class PerformanceObserver {
    #callback;
    #types = null;
    #records = [];

    constructor(callback) {
      this.#callback = callback;
      observers.add(this);
    }

    observe(options = {}) {
      const types = options.entryTypes ?? (options.type === undefined ? [] : [options.type]);
      this.#types = new Set(types);
    }

    disconnect() {
      observers.delete(this);
    }

    takeRecords() {
      const records = this.#records;
      this.#records = [];
      return records;
    }

    _deliver(entry) {
      if (this.#types !== null && !this.#types.has(entry.entryType)) return;
      queueMicrotask(() => {
        if (!observers.has(this)) return;
        const list = {
          getEntries: () => [entry],
          getEntriesByName: (name) => (entry.name === name ? [entry] : []),
          getEntriesByType: (type) => (entry.entryType === type ? [entry] : []),
        };
        this.#callback(list, this);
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
