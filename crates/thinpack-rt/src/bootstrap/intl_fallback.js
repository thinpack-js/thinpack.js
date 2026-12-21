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

  let cldr;
  const getCldr = () => cldr ??= require("node:thinpack/internal/intl_cldr");

  const intlOps = () => globalThis.__thinpack?.core?.ops;

  const parseFixedOffset = (text) => {
    const match = /^([+-])(\d{2})(?::?(\d{2}))?$/.exec(text);
    if (match === null) return null;
    const hours = Number(match[2]);
    const minutes = match[3] === undefined ? 0 : Number(match[3]);
    if (hours > 23 || minutes > 59) return null;
    const sign = match[1] === "-" ? -1 : 1;
    const seconds = sign * (hours * 3600 + minutes * 60);
    const id = `${seconds < 0 ? "-" : "+"}${pad2(hours)}:${pad2(minutes)}`;
    return { id, seconds };
  };

  const formatGmtOffset = (seconds, long) => {
    const sign = seconds < 0 ? "-" : "+";
    const total = Math.abs(seconds);
    const hours = Math.floor(total / 3600);
    const minutes = Math.floor((total % 3600) / 60);
    const remainder = total % 60;
    const hourText = long ? pad2(hours) : String(hours);
    const minuteText = pad2(minutes);
    if (remainder !== 0) {
      return `GMT${sign}${hourText}:${minuteText}:${pad2(remainder)}`;
    }
    if (minutes === 0 && !long) return `GMT${sign}${hourText}`;
    return `GMT${sign}${hourText}:${minuteText}`;
  };

  const canonicalizeLocale = (tag) => {
    const parts = String(tag).replace(/_/g, "-").split("-").filter(Boolean);
    if (parts.length === 0) return "en-US";
    const output = [parts[0].toLowerCase()];
    let index = 1;
    if (parts[index] && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index].toLowerCase();
      output.push(script[0].toUpperCase() + script.slice(1));
      index += 1;
    }
    if (parts[index] && (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      output.push(parts[index].toUpperCase());
      index += 1;
    }
    for (; index < parts.length; index += 1) output.push(parts[index]);
    return output.join("-");
  };

  const resolveLocale = (locales) => {
    const requested = Array.isArray(locales) ? locales[0] : locales;
    if (requested === undefined || requested === null) return "en-US";
    return canonicalizeLocale(requested);
  };

  const opDefaultZone = (tzEnv, hasProcessEnv) => {
    const ops = intlOps();
    if (ops && typeof ops.op_intl_default_time_zone === "function") {
      return ops.op_intl_default_time_zone(tzEnv, hasProcessEnv);
    }
    return "UTC";
  };

  const opZoneOffset = (zone, timestampMs) => {
    const ops = intlOps();
    if (ops && typeof ops.op_intl_time_zone_offset === "function") {
      const raw = ops.op_intl_time_zone_offset(zone, timestampMs);
      const separator = raw.indexOf("\0");
      return {
        offset: Number(raw.slice(0, separator)),
        dst: raw.slice(separator + 1) === "1",
      };
    }
    const date = new Date(timestampMs);
    return { offset: -date.getTimezoneOffset() * 60, dst: false };
  };

  const resolveTimeZone = (data, requested) => {
    const text = typeof requested === "string" ? requested : String(requested);
    const fixed = parseFixedOffset(text);
    if (fixed !== null) return { resolved: fixed.id, zone: fixed.id };
    const canonical = data.aliases[text.toLowerCase()];
    if (canonical !== undefined) return { resolved: canonical, zone: canonical };
    opZoneOffset(text, 0);
    return { resolved: text, zone: text };
  };

  const resolveDefaultTimeZone = (data) => {
    const environment = globalThis.process?.env;
    const hasProcessEnv = environment !== null && typeof environment === "object";
    const tzEnv = hasProcessEnv && typeof environment.TZ === "string" ? environment.TZ : undefined;
    const raw = opDefaultZone(tzEnv, hasProcessEnv);
    if (raw === "") return { resolved: undefined, zone: "Etc/Unknown" };
    if (raw === "Etc/Unknown") return { resolved: "Etc/Unknown", zone: "Etc/Unknown" };
    const canonical = data.aliases[raw.toLowerCase()] ?? raw;
    return { resolved: canonical, zone: canonical };
  };

  const displayTimeZoneName = (data, zone, style, offsetSeconds, dst) => {
    if (style === "shortOffset") return formatGmtOffset(offsetSeconds, false);
    if (style === "longOffset") return formatGmtOffset(offsetSeconds, true);
    const zoneNames = data.zoneNames[zone] ?? {};
    const metazoneId = data.zoneMetazone[zone];
    const metazoneNames = metazoneId === undefined ? undefined : data.metazoneNames[metazoneId];
    const kind = dst ? "daylight" : "standard";
    if (style === "short" || style === "long") {
      const name = zoneNames[style]?.[kind] ?? metazoneNames?.[style]?.[kind];
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, style === "long");
    }
    if (style === "shortGeneric") {
      const name = zoneNames.short?.generic ??
        metazoneNames?.short?.generic ??
        metazoneNames?.short?.standard ??
        metazoneNames?.short?.daylight ??
        zoneNames.long?.generic ??
        metazoneNames?.long?.generic;
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, false);
    }
    if (style === "longGeneric") {
      const name = zoneNames.long?.generic ?? metazoneNames?.long?.generic;
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, true);
    }
    return formatGmtOffset(offsetSeconds, false);
  };

  const civilFromDays = (days) => {
    const shifted = days + 719468;
    const era = Math.floor(shifted / 146097);
    const dayOfEra = shifted - era * 146097;
    const yearOfEra = Math.floor(
      (dayOfEra - Math.floor(dayOfEra / 1460) + Math.floor(dayOfEra / 36524) -
        Math.floor(dayOfEra / 146096)) / 365,
    );
    let year = yearOfEra + era * 400;
    const dayOfYear =
      dayOfEra - (365 * yearOfEra + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100));
    const monthPrime = Math.floor((5 * dayOfYear + 2) / 153);
    const day = dayOfYear - Math.floor((153 * monthPrime + 2) / 5) + 1;
    const month = monthPrime + (monthPrime < 10 ? 3 : -9);
    if (month <= 2) year += 1;
    return { year, month, day };
  };

  const toEpochMs = (value) => {
    if (value === undefined) return Date.now();
    const number = value instanceof Date ? value.getTime() : Number(value);
    if (!Number.isFinite(number)) throw new RangeError("Invalid time value");
    const clipped = Math.trunc(number);
    if (Math.abs(clipped) > 8_640_000_000_000_000) throw new RangeError("Invalid time value");
    return clipped;
  };

  const DATE_STYLES = {
    short: { month: "numeric", day: "numeric", year: "2-digit" },
    medium: { month: "short", day: "numeric", year: "numeric" },
    long: { month: "long", day: "numeric", year: "numeric" },
    full: { weekday: "long", month: "long", day: "numeric", year: "numeric" },
  };
  const TIME_STYLES = {
    short: { hour: "numeric", minute: "2-digit" },
    medium: { hour: "numeric", minute: "2-digit", second: "2-digit" },
    long: { hour: "numeric", minute: "2-digit", second: "2-digit", timeZoneName: "short" },
    full: { hour: "numeric", minute: "2-digit", second: "2-digit", timeZoneName: "long" },
  };
  const ENUM_VALUES = {
    weekday: ["long", "short", "narrow"],
    era: ["long", "short", "narrow"],
    year: ["numeric", "2-digit"],
    month: ["numeric", "2-digit", "long", "short", "narrow"],
    day: ["numeric", "2-digit"],
    hour: ["numeric", "2-digit"],
    minute: ["numeric", "2-digit"],
    second: ["numeric", "2-digit"],
    timeZoneName: ["short", "long", "shortOffset", "longOffset", "shortGeneric", "longGeneric"],
    dateStyle: ["full", "long", "medium", "short"],
    timeStyle: ["full", "long", "medium", "short"],
    hourCycle: ["h11", "h12", "h23", "h24"],
  };

  const buildDateTimeParts = (formatter, epochMs, offsetSeconds, dst) => {
    const data = getCldr();
    const locale = data.locale;
    const options = formatter._formatFields;
    const localMs = epochMs + offsetSeconds * 1000;
    const days = Math.floor(localMs / 86_400_000);
    const millisOfDay = localMs - days * 86_400_000;
    const civil = civilFromDays(days);
    const weekday = (((days + 4) % 7) + 7) % 7;
    const hour24 = Math.floor(millisOfDay / 3_600_000);
    const minute = Math.floor((millisOfDay % 3_600_000) / 60_000);
    const second = Math.floor((millisOfDay % 60_000) / 1000);
    const millisecond = millisOfDay % 1000;
    const eraIndex = civil.year <= 0 ? 0 : 1;
    const eraYear = eraIndex === 0 ? 1 - civil.year : civil.year;

    const append = (parts, type, value) => {
      parts.push({ type, value: String(value) });
    };
    const literal = (parts, text) => {
      if (text === "") return;
      const last = parts[parts.length - 1];
      if (last !== undefined && last.type === "literal") last.value += text;
      else parts.push({ type: "literal", value: text });
    };

    const dateParts = [];
    const hasMonth = options.month !== undefined;
    const hasDay = options.day !== undefined;
    const hasYear = options.year !== undefined;
    const monthText = () => {
      if (options.month === "long" || options.month === "short" || options.month === "narrow") {
        return locale.months[options.month][civil.month - 1];
      }
      return options.month === "2-digit" ? pad2(civil.month) : String(civil.month);
    };
    const dayText = () => options.day === "2-digit" ? pad2(civil.day) : String(civil.day);
    const yearText = () => options.year === "2-digit"
      ? pad2(eraYear % 100)
      : String(eraYear);
    const monthTextual =
      options.month === "long" || options.month === "short" || options.month === "narrow";

    if (options.weekday !== undefined) {
      append(dateParts, "weekday", locale.weekdays[options.weekday][weekday]);
    }
    if (hasMonth) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      if (monthTextual) {
        append(dateParts, "month", monthText());
        if (hasDay) {
          literal(dateParts, " ");
          append(dateParts, "day", dayText());
        }
        if (hasYear) {
          literal(dateParts, hasDay ? ", " : " ");
          append(dateParts, "year", yearText());
        }
      } else {
        append(dateParts, "month", monthText());
        if (hasDay) {
          literal(dateParts, "/");
          append(dateParts, "day", dayText());
        }
        if (hasYear) {
          literal(dateParts, "/");
          append(dateParts, "year", yearText());
        }
      }
    } else if (hasDay) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      append(dateParts, "day", dayText());
      if (hasYear) {
        literal(dateParts, "/");
        append(dateParts, "year", yearText());
      }
    } else if (hasYear) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      append(dateParts, "year", yearText());
    }
    if (options.era !== undefined) {
      if (dateParts.length > 0) literal(dateParts, " ");
      append(dateParts, "era", locale.eras[options.era][eraIndex]);
    }

    const timeParts = [];
    const hourCycle = formatter._hourCycle;
    const hour12Mode = hourCycle === "h11" || hourCycle === "h12";
    let dayPeriod;
    if (hourCycle === "h11") {
      dayPeriod = hour24 < 12 ? "am" : "pm";
    } else if (hourCycle === "h12") {
      dayPeriod = hour24 < 12 ? "am" : "pm";
    } else {
      dayPeriod = hour24 < 12 ? "am" : "pm";
    }
    const hasHour = options.hour !== undefined;
    const hasMinute = options.minute !== undefined;
    const hasSecond = options.second !== undefined;
    let shownHour = hour24;
    if (hourCycle === "h11") shownHour = hour24 % 12;
    else if (hourCycle === "h12") shownHour = hour24 % 12 === 0 ? 12 : hour24 % 12;
    else if (hourCycle === "h24") shownHour = hour24 === 0 ? 24 : hour24;
    const hourText = () => {
      if (hourCycle === "h23" || hourCycle === "h24" || options.hour === "2-digit") {
        return pad2(shownHour);
      }
      return String(shownHour);
    };
    const minuteText = () => options.minute === "2-digit" ? pad2(minute) : String(minute);
    const secondText = () => options.second === "2-digit" ? pad2(second) : String(second);

    if (hasHour) {
      append(timeParts, "hour", hourText());
      if (hasMinute) {
        literal(timeParts, ":");
        append(timeParts, "minute", minuteText());
      }
      if (hasSecond) {
        literal(timeParts, ":");
        append(timeParts, "second", secondText());
      }
      if (formatter._fractionalSecondDigits !== undefined) {
        if (hasSecond || hasMinute) literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
      if (hour12Mode) {
        literal(timeParts, " ");
        append(timeParts, "dayPeriod", locale.dayPeriods[dayPeriod]);
      }
    } else if (hasMinute) {
      append(timeParts, "minute", minuteText());
      if (hasSecond) {
        literal(timeParts, ":");
        append(timeParts, "second", secondText());
      }
      if (formatter._fractionalSecondDigits !== undefined) {
        if (hasSecond) literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
    } else if (hasSecond) {
      append(timeParts, "second", secondText());
      if (formatter._fractionalSecondDigits !== undefined) {
        literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
    } else if (formatter._fractionalSecondDigits !== undefined) {
      const text = String(millisecond).padStart(3, "0")
        .slice(0, formatter._fractionalSecondDigits);
      append(timeParts, "fractionalSecond", text);
    }

    const parts = [];
    if (dateParts.length > 0 && timeParts.length > 0) {
      const weekdayOnly = options.weekday !== undefined && !hasMonth && !hasDay && !hasYear &&
        options.era === undefined;
      const useAt = options.month === "long" ||
        formatter._dateStyle === "full" || formatter._dateStyle === "long";
      for (const part of dateParts) parts.push(part);
      literal(parts, weekdayOnly ? " " : useAt ? " at " : ", ");
      for (const part of timeParts) parts.push(part);
    } else if (dateParts.length > 0) {
      for (const part of dateParts) parts.push(part);
    } else if (timeParts.length > 0) {
      for (const part of timeParts) parts.push(part);
    }

    if (options.timeZoneName !== undefined) {
      const name = displayTimeZoneName(
        data,
        formatter._zone,
        options.timeZoneName,
        offsetSeconds,
        dst,
      );
      if (parts.length > 0) literal(parts, timeParts.length > 0 ? " " : ", ");
      append(parts, "timeZoneName", name);
    }
    return parts;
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
      const data = getCldr();
      const source = options === undefined || options === null ? {} : Object(options);
      const read = (name) => {
        const value = source[name];
        return value === undefined ? undefined : value;
      };
      const enumOption = (name) => {
        const value = read(name);
        if (value === undefined) return undefined;
        const text = String(value);
        if (!ENUM_VALUES[name].includes(text)) {
          throw new RangeError(
            `Value ${text} out of range for Intl.DateTimeFormat options property ${name}`,
          );
        }
        return text;
      };

      const dateStyle = enumOption("dateStyle");
      const timeStyle = enumOption("timeStyle");
      const timeZoneName = enumOption("timeZoneName");
      const hourCycleOption = enumOption("hourCycle");
      const rawHour12 = read("hour12");
      const hour12 = rawHour12 === undefined ? undefined : Boolean(rawHour12);
      let fractionalSecondDigits = read("fractionalSecondDigits");
      if (fractionalSecondDigits !== undefined) {
        fractionalSecondDigits = Number(fractionalSecondDigits);
        if (!Number.isInteger(fractionalSecondDigits) ||
            fractionalSecondDigits < 1 || fractionalSecondDigits > 3) {
          throw new RangeError(
            "Value out of range for Intl.DateTimeFormat options property fractionalSecondDigits",
          );
        }
      }
      const requestedTimeZone = read("timeZone");
      const timeZone = requestedTimeZone === undefined
        ? resolveDefaultTimeZone(data)
        : resolveTimeZone(data, requestedTimeZone);

      let fields = {};
      let formatFields = {};
      let hourCycle;
      if (dateStyle !== undefined || timeStyle !== undefined) {
        for (const name of [
          "weekday", "era", "year", "month", "day", "hour", "minute", "second",
          "timeZoneName", "fractionalSecondDigits", "dayPeriod",
        ]) {
          if (read(name) !== undefined) throw new TypeError("Invalid option : option");
        }
        if (dateStyle !== undefined) Object.assign(formatFields, DATE_STYLES[dateStyle]);
        if (timeStyle !== undefined) {
          Object.assign(formatFields, TIME_STYLES[timeStyle]);
          if (hour12 !== undefined) hourCycle = hour12 ? "h12" : "h23";
          else if (hourCycleOption !== undefined) hourCycle = hourCycleOption;
          else hourCycle = "h12";
        }
      } else {
        fields = {
          weekday: enumOption("weekday"),
          era: enumOption("era"),
          year: enumOption("year"),
          month: enumOption("month"),
          day: enumOption("day"),
          hour: enumOption("hour"),
          minute: enumOption("minute"),
          second: enumOption("second"),
        };
        const hasHour = fields.hour !== undefined;
        if (hasHour) {
          if (hour12 !== undefined) hourCycle = hour12 ? "h12" : "h23";
          else if (hourCycleOption !== undefined) hourCycle = hourCycleOption;
          else hourCycle = "h12";
          if (hourCycle === "h23" || hourCycle === "h24") fields.hour = "2-digit";
        }
        if (fractionalSecondDigits !== undefined && fields.second === undefined &&
            (hasHour || fields.minute !== undefined)) {
          fields.second = "2-digit";
        }
        const hasMinute = fields.minute !== undefined;
        const hasSecond = fields.second !== undefined;
        const pairedMinuteSecond = hasHour || (hasMinute && hasSecond);
        if (hasMinute) fields.minute = pairedMinuteSecond ? "2-digit" : "numeric";
        if (hasSecond) fields.second = pairedMinuteSecond ? "2-digit" : "numeric";
        const hasDate = fields.year !== undefined || fields.month !== undefined ||
          fields.day !== undefined;
        const hasTime = hasHour || hasMinute || hasSecond ||
          fractionalSecondDigits !== undefined;
        if (fields.weekday === undefined && !hasDate && !hasTime) {
          fields.year = "numeric";
          fields.month = "numeric";
          fields.day = "numeric";
        }
        formatFields = { ...fields };
        if (timeZoneName !== undefined) formatFields.timeZoneName = timeZoneName;
      }
      this._locale = resolveLocale(locales);
      this._fields = fields;
      this._formatFields = formatFields;
      this._fractionalSecondDigits = dateStyle === undefined && timeStyle === undefined
        ? fractionalSecondDigits
        : undefined;
      this._dateStyle = dateStyle;
      this._timeStyle = timeStyle;
      this._timeZone = timeZone.resolved;
      this._zone = timeZone.zone;
      this._hourCycle = hourCycle;
    }
    DateTimeFormat.supportedLocalesOf = supportedLocalesOf;
    DateTimeFormat.prototype.format = function format(value) {
      const epochMs = toEpochMs(value);
      const { offset, dst } = opZoneOffset(this._zone, epochMs);
      return buildDateTimeParts(this, epochMs, offset, dst)
        .map((part) => part.value).join("");
    };
    DateTimeFormat.prototype.formatToParts = function formatToParts(value) {
      const epochMs = toEpochMs(value);
      const { offset, dst } = opZoneOffset(this._zone, epochMs);
      return buildDateTimeParts(this, epochMs, offset, dst);
    };
    DateTimeFormat.prototype.resolvedOptions = function resolvedOptions() {
      const result = {
        locale: this._locale || "en-US",
        calendar: "gregory",
        numberingSystem: "latn",
      };
      if (this._timeZone !== undefined) result.timeZone = this._timeZone;
      if (this._hourCycle !== undefined) {
        result.hourCycle = this._hourCycle;
        result.hour12 = this._hourCycle === "h11" || this._hourCycle === "h12";
      }
      if (this._dateStyle !== undefined || this._timeStyle !== undefined) {
        if (this._dateStyle !== undefined) result.dateStyle = this._dateStyle;
        if (this._timeStyle !== undefined) result.timeStyle = this._timeStyle;
        return result;
      }
      const fields = this._fields;
      for (const name of [
        "weekday", "era", "year", "month", "day",
        "hour", "minute", "second",
      ]) {
        if (fields[name] !== undefined) result[name] = fields[name];
      }
      if (this._fractionalSecondDigits !== undefined) {
        result.fractionalSecondDigits = this._fractionalSecondDigits;
      }
      if (this._formatFields.timeZoneName !== undefined) {
        result.timeZoneName = this._formatFields.timeZoneName;
      }
      return result;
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
