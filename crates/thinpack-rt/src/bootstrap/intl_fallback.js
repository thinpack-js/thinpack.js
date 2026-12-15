(() => {
  const intl = {};

  const isMark = (code) =>
    (code >= 0x0300 && code <= 0x036f) ||
    (code >= 0x1ab0 && code <= 0x1aff) ||
    (code >= 0x1dc0 && code <= 0x1dff) ||
    (code >= 0x20d0 && code <= 0x20ff) ||
    (code >= 0xfe20 && code <= 0xfe2f) ||
    (code >= 0x1f3fb && code <= 0x1f3ff) ||
    code === 0xfe0f;

  const isAsciiWord = (code) =>
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    code === 0x5f;

  const isSpace = (code) =>
    code === 0x20 ||
    (code >= 0x09 && code <= 0x0d) ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000;

  const isWordLike = (text) => {
    for (let index = 0; index < text.length; index += 1) {
      const code = text.codePointAt(index);
      if (!isAsciiWord(code)) return false;
      if (code > 0xffff) index += 1;
    }
    return true;
  };
  function* graphemeSegments(text) {
    let ascii = true;
    for (let index = 0; index < text.length; index += 1) {
      if (text.charCodeAt(index) > 0x7f) {
        ascii = false;
        break;
      }
    }
    if (ascii) {
      for (let index = 0; index < text.length; index += 1) {
        const code = text.charCodeAt(index);
        yield {
          segment: text[index],
          index,
          input: text,
          isWordLike: isAsciiWord(code),
        };
      }
      return;
    }
    let start = 0;
    let index = 0;
    let afterJoiner = false;
    while (index < text.length) {
      const code = text.codePointAt(index);
      const joins = index > start && (isMark(code) || afterJoiner || code === 0x200d);
      if (!joins && index > start) {
        const segment = text.slice(start, index);
        yield { segment, index: start, input: text, isWordLike: isWordLike(segment) };
        start = index;
      }
      afterJoiner = code === 0x200d;
      index += code > 0xffff ? 2 : 1;
    }
    if (start < text.length) {
      const segment = text.slice(start);
      yield { segment, index: start, input: text, isWordLike: isWordLike(segment) };
    }
  }

  function* wordSegments(text) {
    let start = 0;
    let kind = 0;
    for (let index = 0; index < text.length; ) {
      const code = text.codePointAt(index);
      const nextKind = isSpace(code) ? 1 : isAsciiWord(code) ? 2 : 3;
      if (index > start && nextKind !== kind && !(kind === 3 && nextKind === 3)) {
        const segment = text.slice(start, index);
        yield { segment, index: start, input: text, isWordLike: isWordLike(segment) };
        start = index;
      }
      kind = nextKind;
      index += code > 0xffff ? 2 : 1;
    }
    if (start < text.length) {
      const segment = text.slice(start);
      yield { segment, index: start, input: text, isWordLike: isWordLike(segment) };
    }
  }

  class Segmenter {
    #granularity;
    #cache = new Map();
    #cacheCharacters = 0;

    constructor(_locales, options = {}) {
      this.#granularity = options?.granularity ?? "grapheme";
    }

    segment(input) {
      const text = String(input);
      const granularity = this.#granularity;
      let entries = text.length >= 32 ? this.#cache.get(text) : undefined;
      if (entries === undefined) {
        entries = [...(granularity === "word" ? wordSegments(text) : graphemeSegments(text))];
        if (text.length >= 32) {
          const limit = 1 << 18;
          while (this.#cache.size > 0 && this.#cacheCharacters + text.length > limit) {
            const oldest = this.#cache.keys().next().value;
            this.#cache.delete(oldest);
            this.#cacheCharacters -= oldest.length;
          }
          this.#cache.set(text, entries);
          this.#cacheCharacters += text.length;
        }
      }
      return {
        [Symbol.iterator]() {
          return entries[Symbol.iterator]();
        },
      };
    }
  }

  // QuickJS-NG ships without the v8x Intl stubs that Node applications rely on.
  // Provide small, deterministic fallbacks only for constructors the engine does
  // not provide; native implementations, when present, stay authoritative.
  const supportedLocalesOf = (locales) =>
    Array.isArray(locales) ? locales : (locales ? [locales] : []);
  const callable = (name, Impl) => {
    function Constructor(...args) {
      return new Impl(...args);
    }
    Object.defineProperty(Constructor, "name", { value: name });
    Constructor.prototype = Impl.prototype;
    Object.defineProperty(Impl.prototype, "constructor", {
      value: Constructor, writable: true, configurable: true,
    });
    return Constructor;
  };
  // Only Collator, DateTimeFormat and NumberFormat may be called without `new`;
  // the other constructors require it, matching ECMA-402/Node.
  const install = (name, Impl, callWithoutNew = false) => {
    if (typeof intl[name] === "function") return;
    const value = callWithoutNew ? callable(name, Impl) : Impl;
    Object.defineProperty(intl, name, {
      value, writable: true, configurable: true,
    });
    if (typeof value.supportedLocalesOf !== "function") {
      Object.defineProperty(value, "supportedLocalesOf", {
        value: supportedLocalesOf, writable: true, configurable: true,
      });
    }
  };

  install("Segmenter", Segmenter);

  const pad2 = (value) => String(value).padStart(2, "0");
  const dateParts = (value) => {
    const date = value === undefined ? new Date() : new Date(Number(value));
    const year = date.getUTCFullYear();
    return {
      month: date.getUTCMonth() + 1,
      day: date.getUTCDate(),
      year: Math.abs(year),
      era: year < 0 ? "BC" : "AD",
      hour: date.getUTCHours(),
      minute: date.getUTCMinutes(),
      second: date.getUTCSeconds(),
    };
  };
  const formatDate = (value) => {
    const part = dateParts(value);
    return `${part.month}/${part.day}/${part.year} ${part.era}, ` +
      `${pad2(part.hour)}:${pad2(part.minute)}:${pad2(part.second)}`;
  };

  let nativeDateTimeFormat = false;
  if (typeof intl.DateTimeFormat === "function") {
    try {
      nativeDateTimeFormat =
        new intl.DateTimeFormat("en-US", { dateStyle: "full" })
          .resolvedOptions().dateStyle === "full";
    } catch {
      nativeDateTimeFormat = false;
    }
  }
  if (!nativeDateTimeFormat) {
    function DateTimeFormat(locales, options) {
      if (!(this instanceof DateTimeFormat)) return new DateTimeFormat(locales, options);
      this._locale = typeof locales === "string"
        ? locales
        : Array.isArray(locales) && locales.length > 0
          ? String(locales[0])
          : (locales != null ? String(locales) : "en-US");
      this._options = options && typeof options === "object" ? options : {};
    }
    DateTimeFormat.supportedLocalesOf = supportedLocalesOf;
    DateTimeFormat.prototype.format = function format(value) { return formatDate(value); };
    DateTimeFormat.prototype.formatToParts = function formatToParts(value) {
      const part = dateParts(value);
      return [
        { type: "month", value: String(part.month) },
        { type: "literal", value: "/" },
        { type: "day", value: String(part.day) },
        { type: "literal", value: "/" },
        { type: "year", value: String(part.year) },
        { type: "literal", value: " " },
        { type: "era", value: part.era },
        { type: "literal", value: ", " },
        { type: "hour", value: pad2(part.hour) },
        { type: "literal", value: ":" },
        { type: "minute", value: pad2(part.minute) },
        { type: "literal", value: ":" },
        { type: "second", value: pad2(part.second) },
      ];
    };
    DateTimeFormat.prototype.resolvedOptions = function resolvedOptions() {
      const options = this._options || {};
      return {
        locale: this._locale || "en-US",
        calendar: options.calendar || "iso8601",
        numberingSystem: options.numberingSystem || "latn",
        timeZone: options.timeZone || "UTC",
        hourCycle: options.hourCycle || "h23",
        hour12: options.hour12 !== undefined ? Boolean(options.hour12) : false,
      };
    };
    Object.defineProperty(intl, "DateTimeFormat", {
      value: DateTimeFormat, writable: true, configurable: true,
    });
  }

  install("NumberFormat", class NumberFormat {
    constructor(locales, options) {
      this._locale = locales;
      this._options = options || {};
    }
    format(value) {
      if (this._locale === "ja-JP" && this._options.style === "currency" &&
          this._options.currency === "JPY") {
        return "\u00a5" +
          String(Math.trunc(Number(value))).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
      }
      return String(value);
    }
    formatToParts(value) { return [{ type: "integer", value: String(value) }]; }
    resolvedOptions() { return { locale: this._locale || "en-US" }; }
  }, true);

  const naturalCompare = (left, right, numeric) => {
    if (!numeric) return left < right ? -1 : left > right ? 1 : 0;
    const a = left.match(/\d+|\D+/g) || [];
    const b = right.match(/\d+|\D+/g) || [];
    const count = Math.min(a.length, b.length);
    for (let index = 0; index < count; index++) {
      if (a[index] === b[index]) continue;
      const an = /^\d+$/.test(a[index]);
      const bn = /^\d+$/.test(b[index]);
      if (an && bn) {
        const difference = Number(a[index]) - Number(b[index]);
        if (difference !== 0) return difference < 0 ? -1 : 1;
        if (a[index].length !== b[index].length) return a[index].length < b[index].length ? -1 : 1;
      } else {
        return a[index] < b[index] ? -1 : 1;
      }
    }
    return a.length < b.length ? -1 : a.length > b.length ? 1 : 0;
  };
  install("Collator", class Collator {
    constructor(locales, options) {
      this._locale = locales;
      this._options = options || {};
    }
    compare(left, right) {
      return naturalCompare(String(left), String(right), Boolean(this._options.numeric));
    }
    resolvedOptions() {
      return {
        locale: this._locale || "en-US",
        usage: this._options.usage || "sort",
        sensitivity: this._options.sensitivity || "variant",
        ignorePunctuation: Boolean(this._options.ignorePunctuation),
        collation: "default",
        numeric: Boolean(this._options.numeric),
        caseFirst: this._options.caseFirst || "false",
      };
    }
  }, true);

  install("PluralRules", class PluralRules {
    constructor(locales) { this._locale = locales; }
    select() { return "other"; }
    resolvedOptions() { return { locale: this._locale || "en-US" }; }
  });

  const listParts = (formatter, values) => {
    const items = Array.from(values, (value) => String(value));
    const type = formatter._options.type || "conjunction";
    const style = formatter._options.style || "long";
    const parts = [];
    for (let index = 0; index < items.length; index++) {
      if (index > 0) {
        let literal = ", ";
        if (style === "narrow" || style === "short") literal = ", ";
        if (items.length === 2) {
          literal = type === "disjunction" ? " or " : type === "unit" ? ", " : " and ";
        } else if (index === items.length - 1) {
          literal = type === "disjunction" ? ", or " : type === "unit" ? ", " : ", and ";
        }
        parts.push({ type: "literal", value: literal });
      }
      parts.push({ type: "element", value: items[index] });
    }
    return parts;
  };
  install("ListFormat", class ListFormat {
    constructor(locales, options) {
      this._locale = locales;
      this._options = options || {};
    }
    formatToParts(values) { return listParts(this, values); }
    format(values) { return listParts(this, values).map((part) => part.value).join(""); }
    resolvedOptions() {
      return {
        locale: this._locale || "en-US",
        type: this._options.type || "conjunction",
        style: this._options.style || "long",
      };
    }
  });

  install("Locale", class Locale {
    constructor(tag, options) {
      const parts = String(tag).split("-");
      let index = 0;
      const language = (parts[index++] || "und").toLowerCase();
      let script;
      let region;
      if (parts[index] && /^[A-Za-z]{4}$/.test(parts[index])) {
        const value = parts[index++].toLowerCase();
        script = value[0].toUpperCase() + value.slice(1);
      }
      if (parts[index] && (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
        region = parts[index++].toUpperCase();
      }
      const variants = [];
      while (parts[index] && parts[index].length !== 1) {
        variants.push(parts[index++].toLowerCase());
      }
      const optionsObject = options || {};
      this.language = language;
      this.script = script;
      this.region = region;
      this.variants = variants.length ? variants.join("-") : undefined;
      this.calendar = optionsObject.calendar;
      this.caseFirst = optionsObject.caseFirst;
      this.collation = optionsObject.collation;
      this.hourCycle = optionsObject.hourCycle;
      this.numberingSystem = optionsObject.numberingSystem;
      this.numeric = Boolean(optionsObject.numeric);
      this.baseName = [language, script, region, this.variants].filter(Boolean).join("-");
    }
    toString() { return this.baseName; }
    get [Symbol.toStringTag]() { return "Intl.Locale"; }
  });

  install("RelativeTimeFormat", class RelativeTimeFormat {
    constructor(locales) { this._locale = locales; }
    format(value, unit) { return `${value} ${unit}`; }
    resolvedOptions() { return { locale: this._locale || "en-US" }; }
  });

  install("DurationFormat", class DurationFormat {
    constructor(locales, options) {
      this._locale = locales;
      this._options = options || {};
    }
    format(duration) {
      const style = this._options.style || "short";
      const units = [
        ["years", "yr", "year"], ["months", "mo", "month"], ["weeks", "wk", "week"],
        ["days", "day", "day"], ["hours", "hr", "hour"], ["minutes", "min", "minute"],
        ["seconds", "sec", "second"], ["milliseconds", "ms", "millisecond"],
        ["microseconds", "us", "microsecond"], ["nanoseconds", "ns", "nanosecond"],
      ];
      const output = [];
      for (const [field, shortLabel, longLabel] of units) {
        const value = Number(duration[field] || 0);
        if (!value) continue;
        const label = style === "long"
          ? `${longLabel}${Math.abs(value) === 1 ? "" : "s"}`
          : shortLabel;
        output.push(`${value} ${label}`);
      }
      return output.length ? output.join(", ") : "0 sec";
    }
    resolvedOptions() {
      return { locale: this._locale || "en-US", style: this._options.style || "short" };
    }
  });

  if (typeof intl.getCanonicalLocales !== "function") {
    Object.defineProperty(intl, "getCanonicalLocales", {
      value: (locales) => Array.isArray(locales) ? locales.slice() : (locales ? [locales] : []),
      writable: true, configurable: true,
    });
  }
  Object.defineProperty(globalThis, "Intl", {
    value: intl, writable: true, configurable: true, enumerable: false,
  });
  module.exports = intl;
})();
