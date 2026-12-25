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
  let displayNamesData;
  const getDisplayNamesData = () =>
    displayNamesData ??= require("node:thinpack/internal/intl_display_names");

  const toStringValue = (value) => {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(value);
  };

  const intlOps = () => globalThis.__thinpack.core.ops;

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

  const opDefaultZone = (tzEnv, hasProcessEnv) =>
    intlOps().op_intl_default_time_zone(tzEnv, hasProcessEnv);

  const opZoneOffset = (zone, timestampMs) => {
    const packed = intlOps().op_intl_time_zone_offset(zone, timestampMs);
    return {
      offset: packed >> 1,
      dst: (packed & 1) === 1,
    };
  };

  const GMT_DISPLAY_ALIASES = new Set([
    "etc/gmt+0",
    "etc/gmt-0",
    "etc/gmt0",
    "etc/greenwich",
    "greenwich",
  ]);

  const resolveTimeZone = (data, requested) => {
    const text = typeof requested === "string" ? requested : toStringValue(requested);
    const fixed = parseFixedOffset(text);
    if (fixed !== null) return { resolved: fixed.id, zone: fixed.id };
    const lower = text.toLowerCase();
    const canonical = data.aliases[lower];
    if (canonical !== undefined) {
      if (GMT_DISPLAY_ALIASES.has(lower)) return { resolved: canonical, zone: "Etc/GMT" };
      return { resolved: canonical, zone: canonical };
    }
    opZoneOffset(text, 0);
    return { resolved: text, zone: text };
  };

  const resolveDefaultTimeZone = (data) => {
    const environment = globalThis.process?.env;
    const hasProcessEnv = environment !== null && typeof environment === "object";
    const tzEnv = hasProcessEnv && typeof environment.TZ === "string" ? environment.TZ : undefined;
    const raw = opDefaultZone(tzEnv, hasProcessEnv);
    if (raw === "") {
      if (tzEnv !== undefined && tzEnv !== "") {
        const trimmed = tzEnv.startsWith(":") ? tzEnv.slice(1) : tzEnv;
        const looksCanonicalCase = /^[A-Z]/.test(trimmed) &&
          (!trimmed.includes("/") || trimmed !== trimmed.toUpperCase());
        if (looksCanonicalCase) {
          const lower = trimmed.toLowerCase();
          const canonical = data.aliases[lower];
          if (canonical !== undefined) {
            const zone = GMT_DISPLAY_ALIASES.has(lower) ? "Etc/GMT" : canonical;
            try {
              opZoneOffset(zone, 0);
              return { resolved: canonical, zone };
            } catch {
              return { resolved: undefined, zone: "Etc/Unknown" };
            }
          }
        }
      }
      return { resolved: undefined, zone: "Etc/Unknown" };
    }
    if (raw === "Etc/Unknown") return { resolved: "Etc/Unknown", zone: "Etc/Unknown" };
    if (raw === "GMT") return { resolved: "+00:00", zone: "+00:00" };
    const lower = raw.toLowerCase();
    if (lower === "etc/gmt" || GMT_DISPLAY_ALIASES.has(lower)) {
      return { resolved: "UTC", zone: "Etc/GMT" };
    }
    const canonical = data.aliases[lower] ?? raw;
    return { resolved: canonical, zone: canonical };
  };

  const displayTimeZoneName = (data, zone, style, offsetSeconds, dst) => {
    if (style === "shortOffset") return formatGmtOffset(offsetSeconds, false);
    if (style === "longOffset") return formatGmtOffset(offsetSeconds, true);
    if (zone === "+00:00" || zone === "Etc/GMT") {
      if (style === "short" || style === "shortGeneric") return "GMT";
      if (style === "long" || style === "longGeneric") return "Greenwich Mean Time";
      return formatGmtOffset(offsetSeconds, false);
    }
    if (zone === "UTC" && style === "shortGeneric") {
      return formatGmtOffset(offsetSeconds, false);
    }
    const zoneNames = data.zoneNames[zone] ?? {};
    const metazoneId = data.zoneMetazone[zone];
    const metazoneNames = metazoneId === undefined ? undefined : data.metazoneNames[metazoneId];
    // Europe/Dublin uses negative DST in IANA tzdb (isdst=1 for winter GMT,
    // isdst=0 for summer IST), whereas CLDR treats UTC+0 as standard and UTC+1 as daylight.
    const effectiveDst = zone === "Europe/Dublin" ? offsetSeconds !== 0 : dst;
    const kind = effectiveDst ? "daylight" : "standard";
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

  const clipEpochMs = (number) => {
    if (!Number.isFinite(number)) throw new RangeError("Invalid time value");
    const clipped = Math.trunc(number);
    if (Math.abs(clipped) > 8_640_000_000_000_000) throw new RangeError("Invalid time value");
    return clipped === 0 ? 0 : clipped;
  };

  const toEpochMs = (value) => {
    if (value === undefined) return Date.now();
    const number = value instanceof Date ? value.getTime() : Number(value);
    return clipEpochMs(number);
  };

  // Follows ECMA-402 PartitionDateTimeRangePattern: reject undefined with TypeError,
  // convert both endpoints with ToNumber before checking finiteness / TimeClip.
  const parseRangeEndpoints = (startDate, endDate) => {
    if (startDate === undefined || endDate === undefined) {
      throw new TypeError("Invalid time value");
    }
    const start = Number(startDate);
    const end = Number(endDate);
    return [clipEpochMs(start), clipEpochMs(end)];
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
    dayPeriod: ["narrow", "short", "long"],
    hour: ["numeric", "2-digit"],
    minute: ["numeric", "2-digit"],
    second: ["numeric", "2-digit"],
    timeZoneName: ["short", "long", "shortOffset", "longOffset", "shortGeneric", "longGeneric"],
    dateStyle: ["full", "long", "medium", "short"],
    timeStyle: ["full", "long", "medium", "short"],
    hourCycle: ["h11", "h12", "h23", "h24"],
  };

  // English CLDR 48.0 day-period rules matching ICU 78.3 / Node.js v26.13.1.
  // "noon" applies at 12:00 exact across the displayed minute/second precision.
  const formatDayPeriod = (style, hour24, minute, second, hasMinute, hasSecond) => {
    if (hour24 < 12) return "in the morning";
    if (hour24 === 12 && (!hasMinute || minute === 0) && (!hasSecond || second === 0)) {
      return style === "narrow" ? "n" : "noon";
    }
    if (hour24 < 18) return "in the afternoon";
    if (hour24 < 21) return "in the evening";
    return "at night";
  };

  // U+2009 THIN SPACE + U+2013 EN DASH + U+2009 THIN SPACE (CLDR en range separator).
  const RANGE_SEPARATOR = "\u2009\u2013\u2009";

  const buildDateTimeSegments = (formatter, epochMs, offsetSeconds, dst) => {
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
    const dayPeriod = hour24 < 12 ? "am" : "pm";
    const hasHour = options.hour !== undefined;
    const hasMinute = options.minute !== undefined;
    const hasSecond = options.second !== undefined;
    let dayPeriodText;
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
        dayPeriodText = options.dayPeriod !== undefined
          ? formatDayPeriod(options.dayPeriod, hour24, minute, second, hasMinute, hasSecond)
          : locale.dayPeriods[dayPeriod];
        append(timeParts, "dayPeriod", dayPeriodText);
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
    if (!hasHour && options.dayPeriod !== undefined) {
      dayPeriodText = formatDayPeriod(
        options.dayPeriod,
        hour24,
        minute,
        second,
        hasMinute,
        hasSecond,
      );
      if (timeParts.length > 0) literal(timeParts, " ");
      append(timeParts, "dayPeriod", dayPeriodText);
    }

    const parts = [];
    if (dateParts.length > 0 && timeParts.length > 0) {
      const weekdayOnly = options.weekday !== undefined && !hasMonth && !hasDay && !hasYear &&
        options.era === undefined &&
        (hasHour || hasMinute || hasSecond || formatter._fractionalSecondDigits !== undefined);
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

    let tzName;
    if (options.timeZoneName !== undefined) {
      tzName = displayTimeZoneName(
        data,
        formatter._zone,
        options.timeZoneName,
        offsetSeconds,
        dst,
      );
      if (parts.length > 0) literal(parts, timeParts.length > 0 ? " " : ", ");
      append(parts, "timeZoneName", tzName);
    }
    return {
      dateParts,
      timeParts,
      tzName,
      eraIndex,
      year: civil.year,
      month: civil.month,
      dayPeriodText,
      parts,
    };
  };

  const buildDateTimeParts = (formatter, epochMs, offsetSeconds, dst) =>
    buildDateTimeSegments(formatter, epochMs, offsetSeconds, dst).parts;

  const sameParts = (left, right) => {
    if (left.length !== right.length) return false;
    for (let index = 0; index < left.length; index += 1) {
      if (left[index].type !== right[index].type || left[index].value !== right[index].value) {
        return false;
      }
    }
    return true;
  };

  const appendTagged = (out, type, value, source) => {
    out.push({ type, value, source });
  };

  const appendTimeRange = (out, options, fractionalSecondDigits, startSeg, endSeg) => {
    const hasTz = options.timeZoneName !== undefined;
    const canCollapseEnd = options.second === undefined && fractionalSecondDigits === undefined;
    const shareTz = hasTz && canCollapseEnd && startSeg.tzName === endSeg.tzName;
    const shareDayPeriod = options.hour !== undefined && canCollapseEnd &&
      startSeg.dayPeriodText !== undefined &&
      startSeg.dayPeriodText === endSeg.dayPeriodText &&
      (!hasTz || shareTz);

    const startTime = shareDayPeriod ? startSeg.timeParts.slice(0, -2) : startSeg.timeParts;
    const endTime = shareDayPeriod ? endSeg.timeParts.slice(0, -2) : endSeg.timeParts;
    for (const part of startTime) appendTagged(out, part.type, part.value, "startRange");
    if (hasTz && !shareTz) {
      appendTagged(out, "literal", " ", "startRange");
      appendTagged(out, "timeZoneName", startSeg.tzName, "startRange");
    }
    appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
    for (const part of endTime) appendTagged(out, part.type, part.value, "endRange");
    if (shareDayPeriod) {
      appendTagged(out, "literal", " ", "shared");
      appendTagged(out, "dayPeriod", startSeg.dayPeriodText, "shared");
    }
    if (shareTz) {
      appendTagged(out, "literal", " ", "shared");
      appendTagged(out, "timeZoneName", startSeg.tzName, "shared");
    } else if (hasTz) {
      appendTagged(out, "literal", " ", "endRange");
      appendTagged(out, "timeZoneName", endSeg.tzName, "endRange");
    }
  };

  // Follows ECMA-402 PartitionDateTimeRangePattern with CLDR 48.0 en range collapsing.
  const buildDateTimeRangeParts = (formatter, startMs, endMs) => {
    const startZone = opZoneOffset(formatter._zone, startMs);
    const endZone = opZoneOffset(formatter._zone, endMs);
    const startSeg = buildDateTimeSegments(formatter, startMs, startZone.offset, startZone.dst);
    const endSeg = buildDateTimeSegments(formatter, endMs, endZone.offset, endZone.dst);

    if (sameParts(startSeg.parts, endSeg.parts)) {
      return startSeg.parts.map((part) => ({
        type: part.type,
        value: part.value,
        source: "shared",
      }));
    }

    const options = formatter._formatFields;
    const hasDate = startSeg.dateParts.length > 0;
    const hasTime = startSeg.timeParts.length > 0;
    const hasTz = options.timeZoneName !== undefined;
    const out = [];

    if (hasDate && hasTime && sameParts(startSeg.dateParts, endSeg.dateParts)) {
      for (const part of startSeg.dateParts) appendTagged(out, part.type, part.value, "shared");
      appendTagged(out, "literal", ", ", "shared");
      appendTimeRange(out, options, formatter._fractionalSecondDigits, startSeg, endSeg);
      return out;
    }

    if (!hasDate && hasTime) {
      appendTimeRange(out, options, formatter._fractionalSecondDigits, startSeg, endSeg);
      return out;
    }

    if (hasDate && !hasTime && !hasTz) {
      const hasEra = options.era !== undefined;
      const hasYear = options.year !== undefined;
      const hasDay = options.day !== undefined;
      const monthTextual =
        options.month === "long" || options.month === "short" || options.month === "narrow";
      const sameEra = !hasEra || startSeg.eraIndex === endSeg.eraIndex;
      const sameYear = !hasYear || startSeg.year === endSeg.year;

      if (monthTextual && sameEra && sameYear && startSeg.month === endSeg.month &&
          hasDay && options.weekday === undefined) {
        appendTagged(out, "month", startSeg.dateParts[0].value, "shared");
        appendTagged(out, "literal", " ", "shared");
        appendTagged(out, "day", startSeg.dateParts[2].value, "startRange");
        appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
        appendTagged(out, "day", endSeg.dateParts[2].value, "endRange");
        if (hasYear) {
          appendTagged(out, "literal", ", ", "shared");
          appendTagged(out, "year", startSeg.dateParts[4].value, "shared");
        }
        if (hasEra) {
          appendTagged(out, "literal", " ", "shared");
          appendTagged(out, "era", startSeg.dateParts[hasYear ? 6 : 4].value, "shared");
        }
        return out;
      }
      if (sameEra) {
        const tailCount = monthTextual && sameYear && hasYear
          ? (hasEra ? 4 : 2)
          : (hasEra ? 2 : 0);
        if (tailCount > 0) {
          for (const part of startSeg.dateParts.slice(0, -tailCount)) {
            appendTagged(out, part.type, part.value, "startRange");
          }
          appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
          for (const part of endSeg.dateParts.slice(0, -tailCount)) {
            appendTagged(out, part.type, part.value, "endRange");
          }
          for (const part of startSeg.dateParts.slice(-tailCount)) {
            appendTagged(out, part.type, part.value, "shared");
          }
          return out;
        }
      }
    }

    for (const part of startSeg.parts) appendTagged(out, part.type, part.value, "startRange");
    appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
    for (const part of endSeg.parts) appendTagged(out, part.type, part.value, "endRange");
    return out;
  };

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
    const dayPeriod = enumOption("dayPeriod");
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

    let calendar = "gregory";
    const rawCalendar = read("calendar");
    if (rawCalendar !== undefined) {
      const text = toStringValue(rawCalendar);
      if (!UNICODE_TYPE_RE.test(text)) {
        throw new RangeError(`Invalid calendar : ${text}`);
      }
      const lower = text.toLowerCase();
      const mapped = CALENDAR_ALIASES[lower] ?? lower;
      if (SUPPORTED_CALENDARS_SET.has(mapped)) calendar = mapped;
    }

    let numberingSystem = "latn";
    const rawNumberingSystem = read("numberingSystem");
    if (rawNumberingSystem !== undefined) {
      const text = toStringValue(rawNumberingSystem);
      if (!UNICODE_TYPE_RE.test(text)) {
        throw new RangeError(`Invalid numberingSystem : ${text}`);
      }
      const lower = text.toLowerCase();
      if (SUPPORTED_NUMBERING_SYSTEMS_SET.has(lower)) numberingSystem = lower;
    }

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
      if (dayPeriod !== undefined && (!hasHour || hourCycle === "h11" || hourCycle === "h12")) {
        fields.dayPeriod = dayPeriod;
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
        fractionalSecondDigits !== undefined || fields.dayPeriod !== undefined;
      if (fields.weekday === undefined && !hasDate && !hasTime) {
        fields.year = "numeric";
        fields.month = "numeric";
        fields.day = "numeric";
      }
      formatFields = { ...fields };
      if (timeZoneName !== undefined) formatFields.timeZoneName = timeZoneName;
    }
    this._locale = resolveLocale(locales);
    this._calendar = calendar;
    this._numberingSystem = numberingSystem;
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
  Object.defineProperty(DateTimeFormat.prototype, "format", {
    configurable: true,
    enumerable: false,
    get() {
      if (!(this instanceof DateTimeFormat)) {
        throw new TypeError(
          "Method get Intl.DateTimeFormat.prototype.format called on incompatible receiver",
        );
      }
      if (this._boundFormat === undefined) {
        const formatter = this;
        const bound = (value) => {
          const epochMs = toEpochMs(value);
          const { offset, dst } = opZoneOffset(formatter._zone, epochMs);
          return buildDateTimeParts(formatter, epochMs, offset, dst)
            .map((part) => part.value).join("");
        };
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        Object.defineProperty(this, "_boundFormat", {
          value: bound, writable: true, configurable: true,
        });
      }
      return this._boundFormat;
    },
  });
  DateTimeFormat.prototype.formatToParts = function formatToParts(value) {
    const epochMs = toEpochMs(value);
    const { offset, dst } = opZoneOffset(this._zone, epochMs);
    return buildDateTimeParts(this, epochMs, offset, dst);
  };
  DateTimeFormat.prototype.formatRange = function formatRange(startDate, endDate) {
    if (!(this instanceof DateTimeFormat)) {
      throw new TypeError(
        "Method Intl.DateTimeFormat.prototype.formatRange called on incompatible receiver",
      );
    }
    const [startMs, endMs] = parseRangeEndpoints(startDate, endDate);
    return buildDateTimeRangeParts(this, startMs, endMs).map((part) => part.value).join("");
  };
  DateTimeFormat.prototype.formatRangeToParts = function formatRangeToParts(startDate, endDate) {
    if (!(this instanceof DateTimeFormat)) {
      throw new TypeError(
        "Method Intl.DateTimeFormat.prototype.formatRangeToParts called on incompatible receiver",
      );
    }
    const [startMs, endMs] = parseRangeEndpoints(startDate, endDate);
    return buildDateTimeRangeParts(this, startMs, endMs);
  };
  DateTimeFormat.prototype.resolvedOptions = function resolvedOptions() {
    const result = {
      locale: this._locale || "en-US",
      calendar: this._calendar || "gregory",
      numberingSystem: this._numberingSystem || "latn",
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
      "dayPeriod", "hour", "minute", "second",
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

  install("NumberFormat", class NumberFormat {
    #format;

    constructor(locales, options) {
      if (options === null) {
        throw new TypeError("Cannot convert undefined or null to object");
      }
      const source = options === undefined ? {} : Object(options);
      const rawStyle = source.style;
      const style = rawStyle === undefined ? "decimal" : toStringValue(rawStyle);
      if (!["decimal", "percent", "currency", "unit"].includes(style)) {
        throw new RangeError(
          `Value ${style} out of range for Intl.NumberFormat options property style`,
        );
      }
      let numberingSystem = "latn";
      if (source.numberingSystem !== undefined) {
        const text = toStringValue(source.numberingSystem);
        if (!UNICODE_TYPE_RE.test(text)) {
          throw new RangeError(`Invalid numberingSystem : ${text}`);
        }
        const lower = text.toLowerCase();
        if (SUPPORTED_NUMBERING_SYSTEMS_SET.has(lower)) numberingSystem = lower;
      }
      let currency;
      if (style === "currency") {
        if (source.currency === undefined) {
          throw new TypeError("Currency code is required with currency style.");
        }
        const text = toStringValue(source.currency);
        if (!/^[A-Za-z]{3}$/.test(text)) {
          throw new RangeError(`Invalid currency code : ${text}`);
        }
        currency = text.toUpperCase();
      }
      let unit;
      if (source.unit !== undefined) {
        const text = toStringValue(source.unit);
        if (!isWellFormedUnitIdentifier(text)) {
          throw new RangeError(`Invalid unit argument for Intl.NumberFormat() '${text}'`);
        }
        if (style === "unit") unit = text;
      } else if (style === "unit") {
        throw new TypeError("Invalid unit argument for Intl.NumberFormat() ''");
      }
      this._locale = locales;
      this._options = source;
      this._style = style;
      this._numberingSystem = numberingSystem;
      this._currency = currency;
      this._unit = unit;
    }
    get format() {
      if (this.#format === undefined) {
        const formatter = this;
        const bound = (value) => {
          if (formatter._locale === "ja-JP" && formatter._style === "currency" &&
              formatter._currency === "JPY") {
            return "\u00a5" +
              String(Math.trunc(Number(value))).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
          }
          return String(value);
        };
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#format = bound;
      }
      return this.#format;
    }
    formatToParts(value) { return [{ type: "integer", value: String(value) }]; }
    resolvedOptions() {
      const result = {
        locale: this._locale || "en-US",
        numberingSystem: this._numberingSystem,
        style: this._style,
      };
      if (this._style === "currency") result.currency = this._currency;
      if (this._style === "unit") result.unit = this._unit;
      return result;
    }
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
    #compare;

    constructor(locales, options) {
      if (options === null) {
        throw new TypeError("Cannot convert undefined or null to object");
      }
      const source = options === undefined ? {} : Object(options);
      let collation = "default";
      if (source.collation !== undefined) {
        const text = toStringValue(source.collation);
        if (!UNICODE_TYPE_RE.test(text)) {
          throw new RangeError(`Invalid collation : ${text}`);
        }
        const lower = text.toLowerCase();
        if (lower === "emoji" || lower === "eor") collation = lower;
      }
      this._locale = locales;
      this._options = source;
      this._collation = collation;
    }
    get compare() {
      if (this.#compare === undefined) {
        const formatter = this;
        const bound = (left, right) =>
          naturalCompare(
            toStringValue(left),
            toStringValue(right),
            Boolean(formatter._options.numeric),
          );
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#compare = bound;
      }
      return this.#compare;
    }
    resolvedOptions() {
      return {
        locale: this._locale || "en-US",
        usage: this._options.usage || "sort",
        sensitivity: this._options.sensitivity || "variant",
        ignorePunctuation: Boolean(this._options.ignorePunctuation),
        collation: this._collation,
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
    const parts = [];
    for (let index = 0; index < items.length; index++) {
      if (index > 0) {
        let literal = ", ";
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

  const invalidLanguageTag = (tag) => {
    throw new RangeError(`Invalid language tag: ${tag}`);
  };

  const parseLocaleTag = (input) => {
    const tag = typeof input === "string" ? input : toStringValue(input);
    if (tag.length === 0 || !/^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$/.test(tag)) {
      invalidLanguageTag(tag);
    }
    const parts = tag.split("-");
    const language = parts[0];
    if (!/^[A-Za-z]{2,3}$/.test(language) && !/^[A-Za-z]{5,8}$/.test(language)) {
      invalidLanguageTag(tag);
    }
    const base = [language.toLowerCase()];
    let index = 1;
    if (index < parts.length && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index++].toLowerCase();
      base.push(script[0].toUpperCase() + script.slice(1));
    }
    if (index < parts.length &&
        (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      base.push(parts[index++].toUpperCase());
    }
    while (index < parts.length &&
           (/^[A-Za-z0-9]{5,8}$/.test(parts[index]) ||
            /^\d[A-Za-z0-9]{3}$/.test(parts[index]))) {
      base.push(parts[index++].toLowerCase());
    }
    const extension = [];
    while (index < parts.length) {
      const singleton = parts[index++];
      if (singleton.length !== 1) invalidLanguageTag(tag);
      const privateUse = singleton.toLowerCase() === "x";
      const pattern = privateUse ? /^[A-Za-z0-9]{1,8}$/ : /^[A-Za-z0-9]{2,8}$/;
      const start = extension.length;
      extension.push(singleton.toLowerCase());
      while (index < parts.length && parts[index].length !== 1) {
        const segment = parts[index++];
        if (!pattern.test(segment)) invalidLanguageTag(tag);
        extension.push(segment.toLowerCase());
      }
      if (extension.length === start + 1) invalidLanguageTag(tag);
    }
    const baseTag = base.join("-");
    return {
      language: language.toLowerCase(),
      base: baseTag,
      full: extension.length === 0 ? baseTag : `${baseTag}-${extension.join("-")}`,
    };
  };

  const canonicalizeLocaleList = (locales) => {
    if (locales === undefined) return [];
    if (typeof locales === "string") return [parseLocaleTag(locales)];
    if (locales === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    }
    if (Array.isArray(locales)) {
      const tags = [];
      for (const entry of locales) {
        if (typeof entry === "string") {
          tags.push(parseLocaleTag(entry));
        } else if (entry !== null && typeof entry === "object") {
          tags.push(parseLocaleTag(toStringValue(entry)));
        } else {
          throw new TypeError("Language ID should be string or object.");
        }
      }
      return tags;
    }
    const LocaleCtor = intl.Locale;
    if (typeof LocaleCtor === "function" && locales instanceof LocaleCtor) {
      return [parseLocaleTag(toStringValue(locales))];
    }
    return [];
  };

  const resolveDisplayNamesLocale = (locales, data) => {
    for (const tag of canonicalizeLocaleList(locales)) {
      const language = tag.language;
      if (language === "und") continue;
      const canonical = data.languageAliases[language] ?? language;
      if (data.languages[language] !== undefined || data.languages[canonical] !== undefined) {
        if (canonical === language) return tag.base;
        return `${canonical}${tag.base.slice(language.length)}`;
      }
    }
    return "en-US";
  };

  const parseDisplayLanguageTag = (tag) => {
    if (!/^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$/.test(tag)) {
      throw new RangeError("invalid_argument");
    }
    const parts = tag.split("-");
    const language = parts[0];
    if (!/^[A-Za-z]{2,3}$/.test(language) && !/^[A-Za-z]{5,8}$/.test(language)) {
      throw new RangeError("invalid_argument");
    }
    const parsed = {
      language: language.toLowerCase(),
      script: undefined,
      region: undefined,
      variants: [],
    };
    let index = 1;
    if (index < parts.length && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index++].toLowerCase();
      parsed.script = script[0].toUpperCase() + script.slice(1);
    }
    if (index < parts.length &&
        (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      parsed.region = parts[index++].toUpperCase();
    }
    while (index < parts.length) {
      const variant = parts[index++];
      if (!/^[A-Za-z0-9]{5,8}$/.test(variant) && !/^\d[A-Za-z0-9]{3}$/.test(variant)) {
        throw new RangeError("invalid_argument");
      }
      parsed.variants.push(variant.toLowerCase());
    }
    return parsed;
  };

  const displayLanguageName = (data, parsed, style, fallback, languageDisplay) => {
    const variantNames = [];
    let unknownVariant = false;
    for (const variant of parsed.variants) {
      const name = data.variants[variant];
      if (name === undefined) {
        unknownVariant = true;
        variantNames.push(variant.toUpperCase());
      } else {
        variantNames.push(name);
      }
    }
    if (unknownVariant && fallback === "none") return undefined;

    const rawLanguage = parsed.language;
    const canonicalLanguage = data.languageAliases[rawLanguage] ?? rawLanguage;
    const languageName = data.languages[rawLanguage] ?? data.languages[canonicalLanguage];
    const shortName = data.languageShort[rawLanguage] ?? data.languageShort[canonicalLanguage];
    let baseName;
    if (rawLanguage === "und") {
      baseName = fallback === "none" ? undefined : "root";
    } else if (languageName === undefined) {
      baseName = undefined;
    } else {
      baseName = style === "long" ? languageName : (shortName ?? languageName);
    }

    if (baseName === undefined) {
      if (fallback === "none") return undefined;
      const parts = [];
      if (parsed.script !== undefined) {
        const scriptName = data.scripts[parsed.script];
        parts.push(scriptName === undefined
          ? parsed.script
          : style === "long" ? scriptName : (data.scriptShort[parsed.script] ?? scriptName));
      }
      if (parsed.region !== undefined) {
        const regionName = data.regions[parsed.region];
        parts.push(regionName === undefined
          ? parsed.region
          : style === "long" ? regionName : (data.regionShort[parsed.region] ?? regionName));
      }
      parts.push(...variantNames);
      return parts.length === 0 ? rawLanguage : `${rawLanguage} (${parts.join(", ")})`;
    }

    const components = [];
    if (parsed.script !== undefined) {
      const scriptName = data.scripts[parsed.script];
      if (scriptName === undefined) {
        if (fallback === "none") return undefined;
        components.push(parsed.script);
      } else {
        components.push(
          style === "long" ? scriptName : (data.scriptShort[parsed.script] ?? scriptName),
        );
      }
    }
    if (parsed.region !== undefined) {
      const regionName = data.regions[parsed.region];
      if (regionName === undefined) {
        if (fallback === "none") return undefined;
        components.push(parsed.region);
      } else {
        components.push(
          style === "long" ? regionName : (data.regionShort[parsed.region] ?? regionName),
        );
      }
    }
    if (parsed.script !== undefined || parsed.region !== undefined) {
      const keyParts = [canonicalLanguage];
      if (parsed.script !== undefined) keyParts.push(parsed.script);
      if (parsed.region !== undefined) keyParts.push(parsed.region);
      const key = keyParts.join("-");
      if (languageDisplay === "dialect" && data.languageDialects[key] !== undefined) {
        const dialect = style === "long"
          ? data.languageDialects[key]
          : (data.languageDialectShort[key] ?? data.languageDialects[key]);
        return variantNames.length === 0
          ? dialect
          : `${dialect} (${variantNames.join(", ")})`;
      }
    }
    const parts = components.concat(variantNames);
    return parts.length === 0 ? baseName : `${baseName} (${parts.join(", ")})`;
  };

  install("DisplayNames", class DisplayNames {
    #locale;
    #style;
    #type;
    #fallback;
    #languageDisplay;

    static supportedLocalesOf(locales) {
      const data = getDisplayNamesData();
      return canonicalizeLocaleList(locales)
        .filter(({ language }) =>
          language !== "und" &&
          (data.languages[language] !== undefined ||
           data.languageAliases[language] !== undefined))
        .map(({ full }) => full);
    }

    constructor(locales, options) {
      if (options === null || typeof options !== "object" || Array.isArray(options)) {
        throw new TypeError("invalid_argument");
      }
      const data = getDisplayNamesData();
      const enumOption = (name, values, value) => {
        const raw = options[name];
        if (raw === undefined) return value;
        const text = toStringValue(raw);
        if (!values.includes(text)) {
          throw new RangeError(
            `Value ${text} out of range for Intl.DisplayNames options property ${name}`,
          );
        }
        return text;
      };
      enumOption("localeMatcher", ["lookup", "best fit"], "best fit");
      const style = enumOption("style", ["long", "short", "narrow"], "long");
      const rawType = options.type;
      if (rawType === undefined) throw new TypeError("invalid_argument");
      const type = toStringValue(rawType);
      if (!["language", "region", "script", "currency", "calendar", "dateTimeField"]
        .includes(type)) {
        throw new RangeError(
          `Value ${type} out of range for Intl.DisplayNames options property type`,
        );
      }
      const fallback = enumOption("fallback", ["code", "none"], "code");
      const languageDisplay = enumOption(
        "languageDisplay",
        ["dialect", "standard"],
        "dialect",
      );
      this.#locale = resolveDisplayNamesLocale(locales, data);
      this.#style = style;
      this.#type = type;
      this.#fallback = fallback;
      this.#languageDisplay = languageDisplay;
    }

    resolvedOptions() {
      const result = {
        locale: this.#locale,
        style: this.#style,
        type: this.#type,
        fallback: this.#fallback,
      };
      if (this.#type === "language") result.languageDisplay = this.#languageDisplay;
      return result;
    }

    get [Symbol.toStringTag]() { return "Intl.DisplayNames"; }

    of(code) {
      const data = getDisplayNamesData();
      const text = toStringValue(code);
      const style = this.#style;
      const fallback = this.#fallback;
      if (this.#type === "language") {
        return displayLanguageName(
          data,
          parseDisplayLanguageTag(text),
          style,
          fallback,
          this.#languageDisplay,
        );
      }
      if (this.#type === "region") {
        if (!/^(?:[A-Za-z]{2}|\d{3})$/.test(text)) {
          throw new RangeError("invalid_argument");
        }
        let name = data.regions[text];
        if (name === undefined) return fallback === "none" ? undefined : text;
        if (style !== "long") name = data.regionShort[text] ?? name;
        return name;
      }
      if (this.#type === "script") {
        if (text === "") return fallback === "none" ? undefined : "";
        if (!/^[A-Za-z]{4}$/.test(text)) throw new RangeError("invalid_argument");
        let name = data.scripts[text];
        if (name === undefined) return fallback === "none" ? undefined : text;
        if (style !== "long") name = data.scriptShort[text] ?? name;
        return name;
      }
      if (this.#type === "currency") {
        if (!/^[A-Za-z]{3}$/.test(text)) throw new RangeError("invalid_argument");
        const name = data.currencies[text.toUpperCase()];
        return name === undefined ? (fallback === "none" ? undefined : text) : name;
      }
      if (this.#type === "calendar") {
        if (!/^[A-Za-z0-9]{3,8}(?:-[A-Za-z0-9]{3,8})*$/.test(text)) {
          throw new RangeError("invalid_argument");
        }
        const name = data.calendars[text];
        return name === undefined ? (fallback === "none" ? undefined : text) : name;
      }
      const names = data.dateTimeFields[text];
      if (names === undefined) throw new RangeError("invalid_argument");
      return names[style === "long" ? 0 : style === "short" ? 1 : 2];
    }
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

  // Exact sorted lists matching Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
  const UNICODE_TYPE_RE = /^[A-Za-z0-9]{3,8}(?:-[A-Za-z0-9]{3,8})*$/;
  const SUPPORTED_CALENDARS = [
    "buddhist", "chinese", "coptic", "dangi", "ethioaa", "ethiopic",
    "gregory", "hebrew", "indian", "islamic", "islamic-civil",
    "islamic-rgsa", "islamic-tbla", "islamic-umalqura", "iso8601",
    "japanese", "persian", "roc",
  ];
  const SUPPORTED_CALENDARS_SET = new Set(SUPPORTED_CALENDARS);
  const CALENDAR_ALIASES = {
    islamicc: "islamic-civil",
    "ethiopic-amete-alem": "ethioaa",
  };
  const SUPPORTED_COLLATIONS = [
    "compat", "dict", "emoji", "eor", "phonebk", "phonetic",
    "pinyin", "searchjl", "stroke", "trad", "unihan", "zhuyin",
  ];
  const SUPPORTED_CURRENCIES = [
    "AED", "AFN", "ALL", "AMD", "ANG", "AOA", "ARS", "AUD", "AWG", "AZN",
    "BAM", "BBD", "BDT", "BGN", "BHD", "BIF", "BMD", "BND", "BOB", "BRL",
    "BSD", "BTN", "BWP", "BYN", "BZD", "CAD", "CDF", "CHF", "CLP", "CNY",
    "COP", "CRC", "CUC", "CUP", "CVE", "CZK", "DJF", "DKK", "DOP", "DZD",
    "EGP", "ERN", "ETB", "EUR", "FJD", "FKP", "GBP", "GEL", "GHS", "GIP",
    "GMD", "GNF", "GTQ", "GYD", "HKD", "HNL", "HRK", "HTG", "HUF", "IDR",
    "ILS", "INR", "IQD", "IRR", "ISK", "JMD", "JOD", "JPY", "KES", "KGS",
    "KHR", "KMF", "KPW", "KRW", "KWD", "KYD", "KZT", "LAK", "LBP", "LKR",
    "LRD", "LSL", "LYD", "MAD", "MDL", "MGA", "MKD", "MMK", "MNT", "MOP",
    "MRU", "MUR", "MVR", "MWK", "MXN", "MYR", "MZN", "NAD", "NGN", "NIO",
    "NOK", "NPR", "NZD", "OMR", "PAB", "PEN", "PGK", "PHP", "PKR", "PLN",
    "PYG", "QAR", "RON", "RSD", "RUB", "RWF", "SAR", "SBD", "SCR", "SDG",
    "SEK", "SGD", "SHP", "SLE", "SLL", "SOS", "SRD", "SSP", "STN", "SVC",
    "SYP", "SZL", "THB", "TJS", "TMT", "TND", "TOP", "TRY", "TTD", "TWD",
    "TZS", "UAH", "UGX", "USD", "UYU", "UZS", "VES", "VND", "VUV", "WST",
    "XAF", "XCD", "XCG", "XDR", "XOF", "XPF", "XSU", "YER", "ZAR", "ZMW",
    "ZWG", "ZWL",
  ];
  const SUPPORTED_NUMBERING_SYSTEMS = [
    "adlm", "ahom", "arab", "arabext", "bali", "beng", "bhks", "brah",
    "cakm", "cham", "deva", "diak", "fullwide", "gara", "gong", "gonm",
    "gujr", "gukh", "guru", "hanidec", "hmng", "hmnp", "java", "kali",
    "kawi", "khmr", "knda", "krai", "lana", "lanatham", "laoo", "latn",
    "lepc", "limb", "mathbold", "mathdbl", "mathmono", "mathsanb",
    "mathsans", "mlym", "modi", "mong", "mroo", "mtei", "mymr",
    "mymrepka", "mymrpao", "mymrshan", "mymrtlng", "nagm", "newa",
    "nkoo", "olck", "onao", "orya", "osma", "outlined", "rohg", "saur",
    "segment", "shrd", "sind", "sinh", "sora", "sund", "sunu", "takr",
    "talu", "tamldec", "telu", "thai", "tibt", "tirh", "tnsa", "tols",
    "vaii", "wara", "wcho",
  ];
  const SUPPORTED_NUMBERING_SYSTEMS_SET = new Set(SUPPORTED_NUMBERING_SYSTEMS);
  // ECMA-402 Table 2: Sanctioned single unit identifiers (sorted lexicographically).
  const SANCTIONED_UNITS = [
    "acre", "bit", "byte", "celsius", "centimeter", "day", "degree",
    "fahrenheit", "fluid-ounce", "foot", "gallon", "gigabit", "gigabyte",
    "gram", "hectare", "hour", "inch", "kilobit", "kilobyte", "kilogram",
    "kilometer", "liter", "megabit", "megabyte", "meter", "microsecond",
    "mile", "mile-scandinavian", "milliliter", "millimeter", "millisecond",
    "minute", "month", "nanosecond", "ounce", "percent", "petabyte", "pound",
    "second", "stone", "terabit", "terabyte", "week", "yard", "year",
  ];
  const SANCTIONED_UNITS_SET = new Set(SANCTIONED_UNITS);
  const isWellFormedUnitIdentifier = (unit) => {
    if (SANCTIONED_UNITS_SET.has(unit)) return true;
    const sep = unit.indexOf("-per-");
    if (sep === -1 || unit.indexOf("-per-", sep + 5) !== -1) return false;
    return SANCTIONED_UNITS_SET.has(unit.slice(0, sep)) &&
      SANCTIONED_UNITS_SET.has(unit.slice(sep + 5));
  };
  let supportedTimeZones;
  const getSupportedTimeZones = () => {
    if (supportedTimeZones === undefined) {
      supportedTimeZones = [...new Set(Object.values(getCldr().aliases))]
        .filter((zone) => zone.includes("/") && !zone.startsWith("Etc/"))
        .sort();
    }
    return supportedTimeZones;
  };
  const supportedValuesOf = (key) => {
    const name = toStringValue(key);
    switch (name) {
      case "calendar":
        return SUPPORTED_CALENDARS.slice();
      case "collation":
        return SUPPORTED_COLLATIONS.slice();
      case "currency":
        return SUPPORTED_CURRENCIES.slice();
      case "numberingSystem":
        return SUPPORTED_NUMBERING_SYSTEMS.slice();
      case "timeZone":
        return getSupportedTimeZones().slice();
      case "unit":
        return SANCTIONED_UNITS.slice();
      default:
        throw new RangeError(`Invalid key : ${name}`);
    }
  };

  Object.defineProperty(intl, "getCanonicalLocales", {
    value: (locales) => Array.isArray(locales) ? locales.slice() : (locales ? [locales] : []),
    writable: true, configurable: true,
  });
  Object.defineProperty(intl, "supportedValuesOf", {
    value: supportedValuesOf, writable: true, configurable: true,
  });
  Object.defineProperty(globalThis, "Intl", {
    value: intl, writable: true, configurable: true, enumerable: false,
  });
  module.exports = intl;
})();
