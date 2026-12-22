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

  const outOfRange = (message) => {
    const error = new RangeError(message);
    error.code = "ERR_OUT_OF_RANGE";
    return error;
  };

  const invalidArgument = (name, expected, actual) => {
    const error = new TypeError(
      `The "${name}" argument must be of type ${expected}. Received ${typeof actual}`,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };

  const HISTOGRAM_EMPTY_MIN = 9223372036854776000;

  class RecordableHistogram {
    #values = [];
    #sorted = null;
    #min = HISTOGRAM_EMPTY_MIN;
    #max = 0;
    #sum = 0;
    #highest;

    constructor(options = {}) {
      this.#highest = options?.highest ?? Number.MAX_SAFE_INTEGER;
    }

    #sort() {
      if (this.#sorted === null) {
        this.#sorted = this.#values.slice().sort((left, right) => left - right);
      }
      return this.#sorted;
    }

    record(value) {
      if (typeof value !== "number") {
        throw invalidArgument("val", "number", value);
      }
      if (!Number.isInteger(value) || value < 0 || value > Number.MAX_SAFE_INTEGER) {
        throw outOfRange(
          `The value of "val" is out of range. It must be >= 0 && <= ${Number.MAX_SAFE_INTEGER}. Received ${value}`,
        );
      }
      this.#values.push(value);
      if (value < this.#min) this.#min = value;
      if (value > this.#max) this.#max = value;
      this.#sum += value;
      this.#sorted = null;
    }

    #lastDelta = now();

    recordDelta() {
      const current = now();
      const elapsed = Math.max(0, Math.round((current - this.#lastDelta) * 1e6));
      this.#lastDelta = current;
      this.record(elapsed);
    }

    recordCorrected(value, expected, margin = 0) {
      this.record(Math.max(0, value - expected - margin));
    }

    add(other) {
      if (!(other instanceof RecordableHistogram)) {
        throw invalidArgument("histogram", "RecordableHistogram", other);
      }
      this.#values.push(...other.#values);
      if (other.#values.length > 0) {
        if (other.#min < this.#min) this.#min = other.#min;
        if (other.#max > this.#max) this.#max = other.#max;
        this.#sum += other.#sum;
      }
      this.#sorted = null;
    }

    subtract(other) {
      if (!(other instanceof RecordableHistogram)) {
        throw invalidArgument("histogram", "RecordableHistogram", other);
      }
      const removing = new Map();
      for (const value of other.#values) {
        removing.set(value, (removing.get(value) ?? 0) + 1);
      }
      let min = HISTOGRAM_EMPTY_MIN;
      let max = 0;
      let sum = 0;
      this.#values = this.#values.filter((value) => {
        const count = removing.get(value) ?? 0;
        if (count > 0) {
          removing.set(value, count - 1);
          return false;
        }
        if (value < min) min = value;
        if (value > max) max = value;
        sum += value;
        return true;
      });
      this.#min = min;
      this.#max = max;
      this.#sum = sum;
      this.#sorted = null;
    }

    reset() {
      this.#values = [];
      this.#sorted = null;
      this.#min = HISTOGRAM_EMPTY_MIN;
      this.#max = 0;
      this.#sum = 0;
    }

    get count() {
      return this.#values.length;
    }

    get min() {
      return this.#min;
    }

    get max() {
      return this.#max;
    }

    get mean() {
      if (this.#values.length === 0) return NaN;
      return this.#sum / this.#values.length;
    }

    get stddev() {
      if (this.#values.length === 0) return NaN;
      const mean = this.mean;
      let squares = 0;
      for (const value of this.#values) {
        const difference = value - mean;
        squares += difference * difference;
      }
      return Math.sqrt(squares / this.#values.length);
    }

    get exceeds() {
      return 0;
    }

    percentile(percentile) {
      if (
        typeof percentile !== "number" ||
        !Number.isFinite(percentile) ||
        percentile <= 0 ||
        percentile > 100
      ) {
        throw outOfRange(
          `The value of "percentile" is out of range. It must be > 0 && <= 100. Received ${percentile}`,
        );
      }
      if (this.#values.length === 0) return 0;
      const sorted = this.#sort();
      const index = Math.min(
        sorted.length - 1,
        Math.max(0, Math.ceil((percentile / 100) * sorted.length) - 1),
      );
      return sorted[index];
    }

    get percentiles() {
      const result = new Map();
      result.set(0, this.count === 0 ? 0 : this.percentile(1));
      if (this.count > 0) result.set(50, this.percentile(50));
      result.set(100, this.percentile(100));
      return result;
    }
  }

  const timerify = (fn, options = {}) => {
    if (typeof fn !== "function") {
      throw invalidArgument("fn", "Function", fn);
    }
    const histogram = options?.histogram ?? new RecordableHistogram();
    if (!(histogram instanceof RecordableHistogram)) {
      throw invalidArgument("options.histogram", "RecordableHistogram", histogram);
    }
    const wrapped = function (...args) {
      const start = now() * 1e6;
      const result = fn.apply(this, args);
      const finish = () => {
        histogram.record(Math.max(0, Math.round(now() * 1e6 - start)));
      };
      if (result !== null && typeof result === "object" && typeof result.then === "function") {
        result.then(finish, finish);
      } else {
        finish();
      }
      return result;
    };
    Object.defineProperty(wrapped, "name", {
      value: `timerified ${fn.name}`,
      configurable: true,
    });
    return wrapped;
  };

  const performance = {
    timeOrigin,
    now,
    timerify,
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
    createHistogram: (options) => new RecordableHistogram(options),
    timerify,
    monitorEventLoopDelay() {
      const { codes } = require("node:thinpack/internal/errors");
      throw new codes.ERR_NOT_IMPLEMENTED("perf_hooks.monitorEventLoopDelay");
    },
  };
})();
