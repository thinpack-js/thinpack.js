(() => {
  "use strict";
  if (typeof globalThis.Intl !== "undefined") return;

  let intrinsicIntl;
  const getIntrinsicIntl = () => {
    if (intrinsicIntl === undefined) {
      intrinsicIntl = globalThis.__thinpack_require__("node:thinpack/internal/intl_fallback");
    }
    return intrinsicIntl;
  };
  const install = (value) => {
    Object.defineProperty(globalThis, "Intl", {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  };
  const getIntl = () => {
    const value = getIntrinsicIntl();
    install(value);
    return value;
  };

  Object.defineProperty(globalThis, "Intl", {
    configurable: true,
    enumerable: false,
    get: getIntl,
    set: install,
  });

  const defineMethod = (proto, name, fn) => {
    Object.defineProperty(proto, name, {
      value: fn,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  };

  const toStr = (value) => {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(value);
  };

  const numberValueOf = Number.prototype.valueOf;
  const bigIntValueOf = BigInt.prototype.valueOf;
  const dateGetTime = Date.prototype.getTime;
  const TypedArrayProto = Object.getPrototypeOf(Int8Array.prototype);
  const typedArrayLen = Object.getOwnPropertyDescriptor(TypedArrayProto, "length").get;

  const DATE_FIELDS = ["weekday", "year", "month", "day"];
  const TIME_FIELDS = ["dayPeriod", "hour", "minute", "second", "fractionalSecondDigits"];
  const setDefault = (obj, prop) => {
    Object.defineProperty(obj, prop, {
      value: "numeric",
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };

  const toDateTimeOptions = (options, required, defaults) => {
    if (options === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    }
    const opts = options === undefined ? Object.create(null) : Object.create(Object(options));
    let needDefaults = true;
    if (required === "date" || required === "any") {
      for (const prop of DATE_FIELDS) {
        if (opts[prop] !== undefined) needDefaults = false;
      }
    }
    if (required === "time" || required === "any") {
      for (const prop of TIME_FIELDS) {
        if (opts[prop] !== undefined) needDefaults = false;
      }
    }
    if (opts.dateStyle !== undefined || opts.timeStyle !== undefined) {
      needDefaults = false;
    }
    if (required === "date" && opts.timeStyle !== undefined) {
      throw new TypeError("Invalid option : timeStyle");
    }
    if (required === "time" && opts.dateStyle !== undefined) {
      throw new TypeError("Invalid option : dateStyle");
    }
    if (needDefaults) {
      if (defaults === "date" || defaults === "all") {
        setDefault(opts, "year");
        setDefault(opts, "month");
        setDefault(opts, "day");
      }
      if (defaults === "time" || defaults === "all") {
        setDefault(opts, "hour");
        setDefault(opts, "minute");
        setDefault(opts, "second");
      }
    }
    return opts;
  };

  const formatDate = (receiver, locales, options, required, defaults) => {
    const x = dateGetTime.call(receiver);
    if (Number.isNaN(x)) return "Invalid Date";
    const opts = toDateTimeOptions(options, required, defaults);
    return new (getIntrinsicIntl().DateTimeFormat)(locales, opts).format(x);
  };

  const seenArrays = new Set();

  defineMethod(Number.prototype, "toLocaleString", {
    toLocaleString(...args) {
      const x = numberValueOf.call(this);
      return new (getIntrinsicIntl().NumberFormat)(args[0], args[1]).format(x);
    },
  }.toLocaleString);

  defineMethod(BigInt.prototype, "toLocaleString", {
    toLocaleString(...args) {
      const x = bigIntValueOf.call(this);
      return new (getIntrinsicIntl().NumberFormat)(args[0], args[1]).format(x);
    },
  }.toLocaleString);

  defineMethod(Date.prototype, "toLocaleString", {
    toLocaleString(...args) {
      return formatDate(this, args[0], args[1], "any", "all");
    },
  }.toLocaleString);

  defineMethod(Date.prototype, "toLocaleDateString", {
    toLocaleDateString(...args) {
      return formatDate(this, args[0], args[1], "date", "date");
    },
  }.toLocaleDateString);

  defineMethod(Date.prototype, "toLocaleTimeString", {
    toLocaleTimeString(...args) {
      return formatDate(this, args[0], args[1], "time", "time");
    },
  }.toLocaleTimeString);

  defineMethod(String.prototype, "localeCompare", {
    localeCompare(that, ...args) {
      if (this === null || this === undefined) {
        throw new TypeError("String.prototype.localeCompare called on null or undefined");
      }
      const s = toStr(this);
      const t = toStr(that);
      return new (getIntrinsicIntl().Collator)(args[0], args[1]).compare(s, t);
    },
  }.localeCompare);

  defineMethod(Array.prototype, "toLocaleString", {
    toLocaleString(...args) {
      if (this === null || this === undefined) {
        throw new TypeError("Cannot convert undefined or null to object");
      }
      const array = Object(this);
      const rawLen = Number(array.length);
      const len = rawLen > 0 ? Math.min(Math.trunc(rawLen), 9007199254740991) : 0;
      if (len === 0 || seenArrays.has(array)) return "";
      seenArrays.add(array);
      try {
        let out = "";
        for (let i = 0; i < len; i += 1) {
          if (i > 0) out += ",";
          const elem = array[i];
          if (elem !== undefined && elem !== null) {
            out += toStr(elem.toLocaleString(args[0], args[1]));
          }
        }
        return out;
      } finally {
        seenArrays.delete(array);
      }
    },
  }.toLocaleString);

  defineMethod(TypedArrayProto, "toLocaleString", {
    toLocaleString(...args) {
      const len = typedArrayLen.call(this);
      if (len === 0) return "";
      let out = "";
      for (let i = 0; i < len; i += 1) {
        if (i > 0) out += ",";
        out += toStr(this[i].toLocaleString(args[0], args[1]));
      }
      return out;
    },
  }.toLocaleString);
})();
