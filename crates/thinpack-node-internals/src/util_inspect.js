(() => {
  const IMPLEMENTATION = "node:thinpack/internal/util/inspect/impl";

  const fallback = {
    inspect: (value, options) => {
      const engineInspect = globalThis.__engineCore?.inspectFallback;
      if (typeof engineInspect === "function") {
        return engineInspect(value, options);
      }
      if (typeof value === "string") return "'" + value + "'";
      if (value instanceof Error) {
        return value.stack || value.name + ": " + value.message;
      }
      if (options !== undefined && options !== null && options.depth === -1) {
        const name = value && value.constructor && value.constructor.name;
        return "[" + (name || "Object") + "]";
      }
      try {
        return JSON.stringify(value) ?? String(value);
      } catch {
        return String(value);
      }
    },
    format: (...values) => values.map((value) =>
      typeof value === "string" ? value : fallback.inspect(value)
    ).join(" "),
    formatWithOptions: (_options, ...values) => fallback.format(...values),
    stripVTControlCharacters: (value) => value.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, ""),
    identicalSequenceRange: () => ({ len: 0, offset: 0 }),
  };

  let implementation;
  const load = () => {
    if (implementation !== undefined) return implementation;
    try {
      return implementation = require(IMPLEMENTATION);
    } catch (error) {
      const missingImplementation = error.code === "ERR_UNKNOWN_BUILTIN_MODULE" &&
        String(error.message).includes(IMPLEMENTATION);
      if (!missingImplementation) throw error;
      return implementation = fallback;
    }
  };

  function inspect(value, options, ...legacyOptions) {
    return load().inspect(value, options, ...legacyOptions);
  }

  Object.defineProperty(inspect, "custom", {
    value: Symbol.for("nodejs.util.inspect.custom"),
    enumerable: true,
    writable: true,
    configurable: true,
  });
  for (const name of ["defaultOptions", "styles", "colors", "replDefaults"]) {
    Object.defineProperty(inspect, name, {
      configurable: true,
      enumerable: name !== "replDefaults",
      get() { return load().inspect[name]; },
      set(value) { load().inspect[name] = value; },
    });
  }

  module.exports = {
    inspect,
    format: (...args) => load().format(...args),
    formatWithOptions: (...args) => load().formatWithOptions(...args),
    stripVTControlCharacters: (...args) => load().stripVTControlCharacters(...args),
    identicalSequenceRange: (...args) => load().identicalSequenceRange(...args),
  };
})();
