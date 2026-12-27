(() => {
  const intl = {};
  const RE_TAG = /^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$/;
  const RE_LANG = /^(?:[A-Za-z]{2,3}|[A-Za-z]{5,8})$/;
  const RE_SCRIPT = /^[A-Za-z]{4}$/;
  const RE_REGION = /^(?:[A-Za-z]{2}|\d{3})$/;
  const RE_VARIANT = /^(?:[A-Za-z0-9]{5,8}|\d[A-Za-z0-9]{3})$/;
  const UNICODE_TYPE_RE = /^[A-Za-z0-9]{3,8}(?:-[A-Za-z0-9]{3,8})*$/;
  const LSN = ["long", "short", "narrow"];
  const N2 = ["numeric", "2-digit"];
  const FLMS = ["full", "long", "medium", "short"];
  const MATCHER = ["lookup", "best fit"];

  const toStr = (value) => {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(value);
  };
  const coerceOpts = (options) => {
    if (options === undefined) return Object.create(null);
    if (options === null) throw new TypeError("Cannot convert undefined or null to object");
    return Object(options);
  };
  const readEnum = (source, prop, values, fallback, ctorName) => {
    const raw = source[prop];
    if (raw === undefined) return fallback;
    const text = toStr(raw);
    if (!values.includes(text)) {
      throw new RangeError(`Value ${text} out of range for ${ctorName} options property ${prop}`);
    }
    return text;
  };
  const readNum = (source, prop, min, max, fallback) => {
    const raw = source[prop];
    if (raw === undefined) return fallback;
    const value = +raw;
    if (Number.isNaN(value) || value < min || value > max) {
      throw new RangeError(`${prop} value is out of range.`);
    }
    return Math.floor(value);
  };
  const readUnicodeType = (raw, label, allowed, fallback, aliases) => {
    if (raw === undefined) return fallback;
    const text = toStr(raw);
    if (!UNICODE_TYPE_RE.test(text)) throw new RangeError(`Invalid ${label} : ${text}`);
    const lower = text.toLowerCase();
    const mapped = aliases?.[lower] ?? lower;
    return allowed.has(mapped) ? mapped : fallback;
  };
  const joinParts = (parts) => parts.map((part) => part.value).join("");
  const sameParts = (left, right) =>
    left.length === right.length &&
    left.every((part, i) => part.type === right[i].type && part.value === right[i].value);
  const pad2 = (value) => String(value).padStart(2, "0");

  // QuickJS-NG ships without ICU. Provide ECMA-402 constructors backed by our
  // embedded CLDR tables, with honest §9.2 ResolveLocale / supportedLocalesOf
  // filtering against each constructor's actual supported-locale set.
  const EN_LOCALES = new Set(["en"]);
  const parseSubtags = (parts, start) => {
    let i = start;
    let script;
    let region;
    if (i < parts.length && RE_SCRIPT.test(parts[i])) {
      const s = parts[i++];
      script = s[0].toUpperCase() + s.slice(1).toLowerCase();
    }
    if (i < parts.length && RE_REGION.test(parts[i])) region = parts[i++].toUpperCase();
    return { script, region, next: i };
  };
  const parseLocaleTag = (input) => {
    const tag = typeof input === "string" ? input : toStr(input);
    const bad = () => { throw new RangeError(`Invalid language tag: ${tag}`); };
    if (tag.length === 0 || !RE_TAG.test(tag)) bad();
    const parts = tag.split("-");
    const language = parts[0];
    if (!RE_LANG.test(language)) bad();
    const { script, region, next } = parseSubtags(parts, 1);
    const base = [language.toLowerCase()];
    if (script) base.push(script);
    if (region) base.push(region);
    let i = next;
    while (i < parts.length && RE_VARIANT.test(parts[i])) base.push(parts[i++].toLowerCase());
    const ext = [];
    while (i < parts.length) {
      const singleton = parts[i++];
      if (singleton.length !== 1) bad();
      const pattern = singleton.toLowerCase() === "x" ? /^[A-Za-z0-9]{1,8}$/ : /^[A-Za-z0-9]{2,8}$/;
      const start = ext.length;
      ext.push(singleton.toLowerCase());
      while (i < parts.length && parts[i].length !== 1) {
        const seg = parts[i++];
        if (!pattern.test(seg)) bad();
        ext.push(seg.toLowerCase());
      }
      if (ext.length === start + 1) bad();
    }
    const baseTag = base.join("-");
    return { language: language.toLowerCase(), base: baseTag, full: ext.length === 0 ? baseTag : `${baseTag}-${ext.join("-")}` };
  };
  const canonicalizeLocaleList = (locales) => {
    if (locales === undefined) return [];
    const raw = [];
    if (typeof locales === "string") {
      raw.push(parseLocaleTag(locales));
    } else if (locales === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    } else if (typeof intl.Locale === "function" && locales instanceof intl.Locale) {
      raw.push(parseLocaleTag(toStr(locales)));
    } else {
      const obj = Object(locales);
      const len = Number(obj.length);
      if (Number.isFinite(len) && len > 0) {
        for (let i = 0; i < len; i += 1) {
          if (!(i in obj)) continue;
          const entry = obj[i];
          if (typeof entry === "string") raw.push(parseLocaleTag(entry));
          else if (entry !== null && typeof entry === "object") raw.push(parseLocaleTag(toStr(entry)));
          else throw new TypeError("Language ID should be string or object.");
        }
      }
    }
    const seen = new Set();
    const tags = [];
    for (const tag of raw) {
      if (!seen.has(tag.full)) {
        seen.add(tag.full);
        tags.push(tag);
      }
    }
    return tags;
  };
  const matchLocale = (supportedLangs, locales) => {
    for (const tag of canonicalizeLocaleList(locales)) {
      if (supportedLangs.has(tag.language)) return tag;
    }
    return undefined;
  };
  const resolveSupportedLocale = (supportedLangs, locales) =>
    matchLocale(supportedLangs, locales)?.base ?? "en-US";
  const localeParts = (locale) => {
    const parts = locale.split("-");
    const lang = (parts[0] || "en").toLowerCase();
    let script;
    let region;
    for (let i = 1; i < parts.length; i += 1) {
      const p = parts[i];
      if (!script && p.length === 4) script = p;
      else if (!region && (p.length === 2 || /^\d{3}$/.test(p))) region = p.toUpperCase();
    }
    return { lang, script, region };
  };
  const lookupLocale = (table, locale, fallbackKey = "en") => {
    const { lang, script, region } = localeParts(locale);
    return (script && region && table[`${lang}-${script}-${region}`]) ??
      (region && table[`${lang}-${region}`]) ??
      (script && table[`${lang}-${script}`]) ??
      table[lang] ??
      table[fallbackKey];
  };
  const makeSupportedLocalesOf = (supportedLangs, ctorName) => {
    function supportedLocalesOf(locales, options = undefined) {
      if (options !== undefined) {
        readEnum(coerceOpts(options), "localeMatcher", MATCHER, "best fit", ctorName);
      }
      return canonicalizeLocaleList(locales)
        .filter(({ language }) => supportedLangs.has(language))
        .map(({ full }) => full);
    }
    return supportedLocalesOf;
  };
  const install = (name, Impl, callWithoutNew = false, supportedLangs = null) => {
    let value = Impl;
    if (callWithoutNew) {
      function Constructor(...args) {
        return Reflect.construct(Impl, args, new.target || Constructor);
      }
      Object.defineProperty(Constructor, "name", { value: name });
      Constructor.prototype = Impl.prototype;
      Object.defineProperty(Impl.prototype, "constructor", {
        value: Constructor, writable: true, configurable: true,
      });
      value = Constructor;
    }
    Object.defineProperty(intl, name, { value, writable: true, configurable: true });
    if (supportedLangs !== null && typeof value.supportedLocalesOf !== "function") {
      Object.defineProperty(value, "supportedLocalesOf", {
        value: makeSupportedLocalesOf(supportedLangs, `Intl.${name}`),
        writable: true,
        configurable: true,
      });
    }
  };

  let cldr;
  let dnData;
  const getCldr = () => cldr ??= require("node:thinpack/internal/intl_cldr");
  const getDnData = () => dnData ??= require("node:thinpack/internal/intl_display_names");

  // UAX #29 Unicode ranges for Intl.Segmenter, delta-encoded in base-36 from previous range end:
  // "gap" encodes [cur + gap, cur + gap]; "gap-len" encodes [cur + gap, cur + gap + len].
  const SEG_RANGE_SPECS = {
    space: "9-4 j 2t r 4bk 1vk-a u-1 6 1c 335",
    ctrl: "0-9 2-1 2-h 2o-w e 12n 3jm 1kt 3-1 p-6 1e-f 17yo 6y-2 119h-3 440-7 h406-v 2p-327",
    prep: "16o-5 60 1e ap-1 29 1g4b g",
    ext: "lc-33 7o-6 7c-18 2 2-1 2-1 2 21-a 1d-k h 2u-6 3-5 3-1 2-3 er-2 1k 2 5-7 5 4-6 b-1 u 1n 5-3 9 l-1 2h 5-c 33 5-7 5 33 h 3k 3k 3k 3k 6c 3-6 d-7 2g2-27 jl-1r el 5g-1b 2zv-3 30-1 14km-f h-f a7-1 1c9o-4 gx7l-2n 3l-6n",
    spacing: "1s3 1k 3-2 9-3 2-1 1f-1 1n-2 7-1 3-1 b 6f-2 9 2-1 o7 3k",
    extPict: "4p 5 68e d 61 n 2j-5 g-1 a8-1 d 4n q-a 5-2 5k 6g-1 b a 1n-3 2-cf ad-1 cw-2 k-1 1g 5 yj d gq 2 2fzb-73 35-16 2u-73 1-6y 6-1dr",
    indicLink: "1u5 3k 74 3k 74 74",
    indicCons: "1sl-10 v-7 1i-10 64-10 2k-10 64-10 64-11",
    wordLet: "1t-p 7-p 1y-m 2-u 2-9j 81-cf 2p-a7 e9-zj v7l-8mb",
    sSep: "a 3 3c 68z-1",
    sATerm: "1a 6ba 17vy 58",
    sSTerm: "x u 11m 46 51 i8-1 4if-1 a-2 33t 14vz u 1u",
    sClose: "y 5-2 1e 2 u 2 1a g 671-1 3-1 358 2 2 2 2 14vs",
  };
  let segRanges;
  const SEGMENTS_DATA = new WeakMap();
  const SegmentsPrototype = {
    containing(codeUnitIndex) {
      const data = SEGMENTS_DATA.get(this);
      if (data === undefined) throw new TypeError("Incompatible receiver");
      const text = data.text;
      let index = +codeUnitIndex;
      if (Number.isNaN(index) || index === 0) index = 0;
      else if (!Number.isFinite(index)) return undefined;
      else index = Math.trunc(index);
      if (index < 0 || index >= text.length) return undefined;
      const bounds = data.bounds;
      let lo = 0;
      let hi = bounds.length - 2;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (index < bounds[mid]) hi = mid - 1;
        else if (index >= bounds[mid + 1]) lo = mid + 1;
        else {
          const start = bounds[mid];
          const entry = { segment: text.slice(start, bounds[mid + 1]), index: start, input: text };
          if (data.wordLike !== null) entry.isWordLike = data.wordLike[mid];
          return entry;
        }
      }
      return undefined;
    },
    [Symbol.iterator]() {
      const data = SEGMENTS_DATA.get(this);
      if (data === undefined) throw new TypeError("Incompatible receiver");
      const { text, bounds, wordLike } = data;
      const count = bounds.length - 1;
      let cursor = 0;
      return {
        next() {
          if (cursor >= count) return { value: undefined, done: true };
          const start = bounds[cursor];
          const value = { segment: text.slice(start, bounds[cursor + 1]), index: start, input: text };
          if (wordLike !== null) value.isWordLike = wordLike[cursor];
          cursor += 1;
          return { value, done: false };
        },
        [Symbol.iterator]() { return this; },
      };
    },
  };

  class Segmenter {
    #locale;
    #granularity;
    #cache = new Map();
    #cacheChars = 0;

    static #ranges() {
      return segRanges ??= Object.fromEntries(
        Object.entries(SEG_RANGE_SPECS).map(([key, spec]) => {
          const out = [];
          let cur = 0;
          for (const part of spec.split(" ")) {
            const dash = part.indexOf("-");
            const lo = cur + parseInt(dash === -1 ? part : part.slice(0, dash), 36);
            cur = dash === -1 ? lo : lo + parseInt(part.slice(dash + 1), 36);
            out.push(lo, cur);
          }
          return [key, out];
        }),
      );
    }

    static #inR(code, ranges) {
      let lo = 0;
      let hi = (ranges.length >> 1) - 1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        const i = mid << 1;
        if (code < ranges[i]) hi = mid - 1;
        else if (code > ranges[i + 1]) lo = mid + 1;
        else return true;
      }
      return false;
    }

    static #gbClass(code, r) {
      if (code === 0x0d) return 1;
      if (code === 0x0a) return 2;
      if (code === 0x200d) return 5;
      if (this.#inR(code, r.ctrl)) return 3;
      if (this.#inR(code, r.ext)) return 4;
      if (code >= 0x1f1e6 && code <= 0x1f1ff) return 6;
      if (this.#inR(code, r.prep)) return 7;
      if (this.#inR(code, r.spacing)) return 8;
      if ((code >= 0x1100 && code <= 0x115f) || (code >= 0xa960 && code <= 0xa97c)) return 9;
      if ((code >= 0x1160 && code <= 0x11a7) || (code >= 0xd7b0 && code <= 0xd7c6)) return 10;
      if ((code >= 0x11a8 && code <= 0x11ff) || (code >= 0xd7cb && code <= 0xd7fb)) return 11;
      if (code >= 0xac00 && code <= 0xd7a3) return (code - 0xac00) % 28 === 0 ? 12 : 13;
      return 0;
    }

    static #codePoints(text) {
      const cps = [];
      const offs = [];
      for (let i = 0; i < text.length; ) {
        const cp = text.codePointAt(i);
        cps.push(cp);
        offs.push(i);
        i += cp > 0xffff ? 2 : 1;
      }
      return { cps, offs };
    }

    // Advances `start` past one full UAX #29 grapheme cluster in `cps`.
    static #advGrapheme(cps, start, r) {
      const n = cps.length;
      let prev = this.#gbClass(cps[start], r);
      let ri = prev === 6 ? 1 : 0;
      let ep = this.#inR(cps[start], r.extPict) ? 1 : 0;
      let ic = this.#inR(cps[start], r.indicCons) ? 1 : 0;
      let i = start + 1;

      while (i < n) {
        const code = cps[i];
        const cls = this.#gbClass(code, r);
        const extPict = this.#inR(code, r.extPict);
        const indicCons = this.#inR(code, r.indicCons);
        const noBreak =
          (prev === 1 && cls === 2) ||
          (!(prev >= 1 && prev <= 3 || cls >= 1 && cls <= 3) && (
            (prev === 9 && (cls === 9 || cls === 10 || cls === 12 || cls === 13)) ||
            ((prev === 12 || prev === 10) && (cls === 10 || cls === 11)) ||
            ((prev === 13 || prev === 11) && cls === 11) ||
            cls === 4 || cls === 5 || cls === 8 || prev === 7 ||
            (ic === 2 && indicCons) || (ep === 2 && extPict) ||
            (prev === 6 && cls === 6 && (ri & 1) === 1)
          ));
        if (!noBreak) break;

        ri = cls === 6 ? (prev === 6 ? ri + 1 : 1) : 0;
        ep = extPict ? 1 : (cls === 4 && ep === 1) ? 1 : (cls === 5 && ep === 1) ? 2 : 0;
        if (indicCons) ic = 1;
        else if (this.#inR(code, r.indicLink) && ic > 0) ic = 2;
        else if (!((cls === 4 || cls === 5) && ic > 0)) ic = 0;

        prev = cls;
        i += 1;
      }
      return i;
    }

    static #graphemeBounds(text) {
      const len = text.length;
      if (len === 0) return [0];
      let ascii = true;
      for (let i = 0; i < len; i += 1) {
        if (text.charCodeAt(i) > 0x7f) {
          ascii = false;
          break;
        }
      }
      const bounds = [0];
      if (ascii) {
        for (let i = 0; i < len; i += 1) {
          if (text.charCodeAt(i) === 0x0d && i + 1 < len && text.charCodeAt(i + 1) === 0x0a) i += 1;
          bounds.push(i + 1);
        }
        return bounds;
      }
      const r = this.#ranges();
      const { cps, offs } = this.#codePoints(text);
      for (let i = 0; i < cps.length; ) {
        i = this.#advGrapheme(cps, i, r);
        bounds.push(i < cps.length ? offs[i] : len);
      }
      return bounds;
    }

    static #wordKind(code, r) {
      if (this.#inR(code, r.space)) return 1;
      if (this.#inR(code, r.wordLet)) return 2;
      if (code >= 0x30 && code <= 0x39) return 3;
      if (code === 0x5f) return 4;
      if ((code >= 0x3041 && code <= 0x3096) || code === 0x30fc) return 5;
      if (code >= 0x30a1 && code <= 0x30fa) return 6;
      if ((code >= 0x4e00 && code <= 0x9fff) ||
          (code >= 0x3400 && code <= 0x4dbf) ||
          (code >= 0x20000 && code <= 0x2a6df)) return 7;
      return 8;
    }

    static #wordSegs(text) {
      const len = text.length;
      const bounds = [0];
      const wordLike = [];
      if (len === 0) return { bounds, wordLike };
      const r = this.#ranges();
      const { cps, offs } = this.#codePoints(text);
      const n = cps.length;
      let i = 0;
      while (i < n) {
        const cp = cps[i];
        const k = this.#wordKind(cp, r);
        if (k === 1) {
          if (cp === 0x0d && i + 1 < n && cps[i + 1] === 0x0a) i += 2;
          else if (cp === 0x0a || cp === 0x0d) i += 1;
          else {
            i += 1;
            while (i < n && this.#wordKind(cps[i], r) === 1 && cps[i] !== 0x0a && cps[i] !== 0x0d) i += 1;
          }
          bounds.push(i < n ? offs[i] : len);
          wordLike.push(false);
        } else if (k >= 2 && k <= 4) {
          let last = k;
          i += 1;
          while (i < n) {
            const next = cps[i];
            if (this.#inR(next, r.ext) || next === 0x200d) {
              i += 1;
              continue;
            }
            const nk = this.#wordKind(next, r);
            if (nk >= 2 && nk <= 4) {
              last = nk;
              i += 1;
              continue;
            }
            if ((next === 0x27 || next === 0x2019) && last === 2 &&
                i + 1 < n && this.#wordKind(cps[i + 1], r) === 2) {
              i += 2;
              last = 2;
              continue;
            }
            if ((next === 0x2e || next === 0x2c) && last === 3 &&
                i + 1 < n && this.#wordKind(cps[i + 1], r) === 3) {
              i += 2;
              last = 3;
              continue;
            }
            break;
          }
          bounds.push(i < n ? offs[i] : len);
          wordLike.push(true);
        } else if (k === 5 || k === 6) {
          i += 1;
          while (i < n && (this.#wordKind(cps[i], r) === k || this.#inR(cps[i], r.ext))) i += 1;
          bounds.push(i < n ? offs[i] : len);
          wordLike.push(true);
        } else if (k === 7) {
          i += 1;
          while (i < n && (this.#inR(cps[i], r.ext) || cps[i] === 0x200d)) i += 1;
          bounds.push(i < n ? offs[i] : len);
          wordLike.push(true);
        } else {
          i = this.#advGrapheme(cps, i, r);
          bounds.push(i < n ? offs[i] : len);
          wordLike.push(false);
        }
      }
      return { bounds, wordLike };
    }

    static #sentenceBounds(text) {
      const len = text.length;
      if (len === 0) return [0];
      const r = this.#ranges();
      const { cps, offs } = this.#codePoints(text);
      const n = cps.length;
      const bounds = [0];
      let i = 0;
      while (i < n) {
        const cp = cps[i];
        if (this.#inR(cp, r.sSep)) {
          i += (cp === 0x0d && i + 1 < n && cps[i + 1] === 0x0a) ? 2 : 1;
          if (i < n) bounds.push(offs[i]);
          continue;
        }
        const isSTerm = this.#inR(cp, r.sSTerm);
        if (isSTerm || this.#inR(cp, r.sATerm)) {
          let sawS = isSTerm;
          let j = i + 1;
          while (j < n && (this.#inR(cps[j], r.sATerm) || this.#inR(cps[j], r.sSTerm))) {
            if (this.#inR(cps[j], r.sSTerm)) sawS = true;
            j += 1;
          }
          const termEnd = j;
          if (!sawS && termEnd < n) {
            const next = cps[termEnd];
            if ((next >= 0x30 && next <= 0x39) || this.#inR(next, r.wordLet)) {
              i = termEnd;
              continue;
            }
          }
          while (j < n && this.#inR(cps[j], r.sClose)) j += 1;
          const afterClose = j;
          while (j < n && this.#inR(cps[j], r.space) && !this.#inR(cps[j], r.sSep)) j += 1;
          if (!sawS && j < n) {
            const c = cps[j];
            if ((c >= 0x61 && c <= 0x7a) || (c >= 0xdf && c <= 0xff && c !== 0xf7)) {
              i = afterClose;
              continue;
            }
          }
          if (j < n && this.#inR(cps[j], r.sSep)) {
            j += (cps[j] === 0x0d && j + 1 < n && cps[j + 1] === 0x0a) ? 2 : 1;
          }
          i = j;
          if (i < n) bounds.push(offs[i]);
          continue;
        }
        i += 1;
      }
      if (bounds[bounds.length - 1] !== len) bounds.push(len);
      return bounds;
    }

    constructor(locales, options) {
      this.#locale = resolveSupportedLocale(EN_LOCALES, locales);
      if (options !== undefined && (options === null || (typeof options !== "object" && typeof options !== "function"))) {
        throw new TypeError("Options must be an object");
      }
      const source = options ?? Object.create(null);
      readEnum(source, "localeMatcher", MATCHER, "best fit", "Intl.Segmenter");
      this.#granularity = readEnum(
        source, "granularity", ["grapheme", "word", "sentence"], "grapheme", "Intl.Segmenter",
      );
    }

    get [Symbol.toStringTag]() { return "Intl.Segmenter"; }
    resolvedOptions() { return { locale: this.#locale, granularity: this.#granularity }; }

    segment(input) {
      const text = toStr(input);
      const g = this.#granularity;
      let cached = text.length >= 32 ? this.#cache.get(text) : undefined;
      if (cached === undefined) {
        cached = g === "word"
          ? Segmenter.#wordSegs(text)
          : {
            bounds: g === "sentence" ? Segmenter.#sentenceBounds(text) : Segmenter.#graphemeBounds(text),
            wordLike: null,
          };
        if (text.length >= 32 && text.length <= (1 << 18)) {
          while (this.#cache.size > 0 && this.#cacheChars + text.length > (1 << 18)) {
            const oldest = this.#cache.keys().next().value;
            this.#cache.delete(oldest);
            this.#cacheChars -= oldest.length;
          }
          this.#cache.set(text, cached);
          this.#cacheChars += text.length;
        }
      }
      const segments = Object.create(SegmentsPrototype);
      SEGMENTS_DATA.set(segments, { text, bounds: cached.bounds, wordLike: cached.wordLike });
      return segments;
    }
  }
  install("Segmenter", Segmenter, false, EN_LOCALES);

  // DateTimeFormat configuration tables and implementation.
  const GMT_ALIASES = new Set("etc/gmt+0 etc/gmt-0 etc/gmt0 etc/greenwich greenwich".split(" "));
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
  const DTF_ENUMS = {
    weekday: LSN, era: LSN, year: N2, month: [...N2, ...LSN], day: N2,
    dayPeriod: LSN, hour: N2, minute: N2, second: N2,
    timeZoneName: "short long shortOffset longOffset shortGeneric longGeneric".split(" "),
    dateStyle: FLMS, timeStyle: FLMS, hourCycle: "h11 h12 h23 h24".split(" "),
  };
  const RANGE_SEP = "\u2009\u2013\u2009";

  // Compact CLDR 48.0 DateTimeFormat locale data matching Node.js v26.13.1.
  const CJK_MONTH_NUMS = "\u4e00 \u4e8c \u4e09 \u56db \u4e94 \u516d \u4e03 \u516b \u4e5d \u5341 \u5341\u4e00 \u5341\u4e8c".split(" ");
  const DTF_LOCALES = {
    en: { useEn: true, ord: "mdy", sep: "/", hc: "h12", ampm: ["AM", "PM"] },
    "en-GB": {
      useEn: true, ms9: "Sept", ord: "dmy", sep: "/", hc: "h23",
      def2d: true, short2d: true, shortY: "numeric", ampm: ["am", "pm"],
    },
    zh: {
      cjkWd: ["\u65e5\u4e00\u4e8c\u4e09\u56db\u4e94\u516d", "\u661f\u671f", "", "\u5468"],
      zhMo: true, cjk: ["\u5e74", "\u6708", "\u65e5"], cjkSpace: "", wdPre: "",
      ord: "ymd", sep: "/", hc: "h23", shortY: "numeric", dtSep: " ", dtAt: " ",
      ampm: ["\u4e0a\u5348", "\u4e0b\u5348"], dpPre: "", era: [["\u516c\u5143\u524d", "\u516c\u5143"]],
    },
    "zh-TW": {
      cjkWd: ["\u65e5\u4e00\u4e8c\u4e09\u56db\u4e94\u516d", "\u661f\u671f", "", "\u9031"],
      cjk: ["\u5e74", "\u6708", "\u65e5"], cjkSpace: "", wdPre: " ",
      ord: "ymd", sep: "/", hc: "h12", shortY: "numeric", dtSep: " ", dtAt: " ",
      ampm: ["\u4e0a\u5348", "\u4e0b\u5348"], dpPre: "", era: [["\u897f\u5143\u524d", "\u897f\u5143"]],
    },
    ja: {
      cjkWd: ["\u65e5\u6708\u706b\u6c34\u6728\u91d1\u571f", "", "\u66dc\u65e5", ""],
      jaMo: true, cjk: ["\u5e74", "\u6708", "\u65e5"], cjkSpace: "", wdPre: "",
      ord: "ymd", sep: "/", hc: "h23", h23NoPad: true, short2d: true, shortY: "numeric", medNum: "2d",
      dtSep: " ", dtAt: " ", ampm: ["\u5348\u524d", "\u5348\u5f8c"], dpPre: "",
      era: [["\u7d00\u5143\u524d", "\u897f\u66a6"], null, ["BC", "AD"]],
    },
    ko: {
      cjkWd: ["\uc77c\uc6d4\ud654\uc218\ubaa9\uae08\ud1a0", "", "\uc694\uc77c", ""],
      cjk: ["\ub144", "", "\uc77c"], cjkSpace: " ", wdPre: " ",
      ord: "ymd", sep: ". ", numEnd: ".", hc: "h12", medNum: "num",
      dtSep: " ", dtAt: " ", ampm: ["\uc624\uc804", "\uc624\ud6c4"], dpPre: " ",
      era: [["\uae30\uc6d0\uc804", "\uc11c\uae30"], ["BC", "AD"]],
    },
    de: {
      wd: ["Sonntag Montag Dienstag Mittwoch Donnerstag Freitag Samstag", "So Mo Di Mi Do Fr Sa", "S M D M D F S"],
      mo: [
        "Januar Februar M\u00e4rz April Mai Juni Juli August September Oktober November Dezember",
        "Jan Feb M\u00e4r Apr Mai Jun Jul Aug Sep Okt Nov Dez",
        "J F M A M J J A S O N D",
      ],
      moF: [null, "Jan. Feb. M\u00e4rz Apr. Mai Juni Juli Aug. Sept. Okt. Nov. Dez."],
      era: [["v. Chr.", "n. Chr."]],
      ord: "dmy", sep: ".", hc: "h23", short2d: true, medNum: "2d", dmSep: ". ", dtAt: " um ", ampm: ["AM", "PM"],
    },
    fr: {
      wd: ["dimanche lundi mardi mercredi jeudi vendredi samedi", "dim. lun. mar. mer. jeu. ven. sam.", "D L M M J V S"],
      mo: [
        "janvier f\u00e9vrier mars avril mai juin juillet ao\u00fbt septembre octobre novembre d\u00e9cembre",
        "janv. f\u00e9vr. mars avr. mai juin juil. ao\u00fbt sept. oct. nov. d\u00e9c.",
        "J F M A M J J A S O N D",
      ],
      era: [["avant J\u00e9sus-Christ", "apr\u00e8s J\u00e9sus-Christ"], ["av. J.-C.", "ap. J.-C."]],
      ord: "dmy", sep: "/", hc: "h23", def2d: true, short2d: true, shortY: "numeric",
      wdSep: " ", dtSep: " ", dtAt: " \u00e0 ", ampm: ["AM", "PM"],
    },
    es: {
      wd: ["domingo lunes martes mi\u00e9rcoles jueves viernes s\u00e1bado", "dom lun mar mi\u00e9 jue vie s\u00e1b", "D L M X J V S"],
      mo: [
        "enero febrero marzo abril mayo junio julio agosto septiembre octubre noviembre diciembre",
        "ene feb mar abr may jun jul ago sept oct nov dic",
        "E F M A M J J A S O N D",
      ],
      era: [["antes de Cristo", "despu\u00e9s de Cristo"], ["a. C.", "d. C."]],
      ord: "dmy", sep: "/", hc: "h23", h23NoPad: true,
      dmSep: " de ", mySep: " de ", longDe: true, dtAt: " a las ", ampm: ["a. m.", "p. m."],
    },
    pt: {
      wd: ["domingo segunda-feira ter\u00e7a-feira quarta-feira quinta-feira sexta-feira s\u00e1bado", "dom. seg. ter. qua. qui. sex. s\u00e1b.", "D S T Q Q S S"],
      mo: [
        "janeiro fevereiro mar\u00e7o abril maio junho julho agosto setembro outubro novembro dezembro",
        "jan. fev. mar. abr. mai. jun. jul. ago. set. out. nov. dez.",
        "J F M A M J J A S O N D",
      ],
      era: [["antes de Cristo", "depois de Cristo"], ["a.C.", "d.C."]],
      ord: "dmy", sep: "/", hc: "h23", def2d: true, short2d: true, shortY: "numeric",
      dmSep: " de ", mySep: " de ", dtAt: " \u00e0s ", ampm: ["AM", "PM"],
    },
    it: {
      wd: ["domenica luned\u00ec marted\u00ec mercoled\u00ec gioved\u00ec venerd\u00ec sabato", "dom lun mar mer gio ven sab", "D L M M G V S"],
      mo: [
        "gennaio febbraio marzo aprile maggio giugno luglio agosto settembre ottobre novembre dicembre",
        "gen feb mar apr mag giu lug ago set ott nov dic",
        "G F M A M G L A S O N D",
      ],
      era: [["avanti Cristo", "dopo Cristo"], ["a.C.", "d.C."], ["aC", "dC"]],
      ord: "dmy", sep: "/", hc: "h23", def2d: true, short2d: true,
      wdSep: " ", dtAt: " alle ore ", ampm: ["AM", "PM"],
    },
    ru: {
      wd: [
        "\u0432\u043e\u0441\u043a\u0440\u0435\u0441\u0435\u043d\u044c\u0435 \u043f\u043e\u043d\u0435\u0434\u0435\u043b\u044c\u043d\u0438\u043a \u0432\u0442\u043e\u0440\u043d\u0438\u043a \u0441\u0440\u0435\u0434\u0430 \u0447\u0435\u0442\u0432\u0435\u0440\u0433 \u043f\u044f\u0442\u043d\u0438\u0446\u0430 \u0441\u0443\u0431\u0431\u043e\u0442\u0430",
        "\u0432\u0441 \u043f\u043d \u0432\u0442 \u0441\u0440 \u0447\u0442 \u043f\u0442 \u0441\u0431",
        "\u0412 \u041f \u0412 \u0421 \u0427 \u041f \u0421",
      ],
      mo: [
        "\u044f\u043d\u0432\u0430\u0440\u044c \u0444\u0435\u0432\u0440\u0430\u043b\u044c \u043c\u0430\u0440\u0442 \u0430\u043f\u0440\u0435\u043b\u044c \u043c\u0430\u0439 \u0438\u044e\u043d\u044c \u0438\u044e\u043b\u044c \u0430\u0432\u0433\u0443\u0441\u0442 \u0441\u0435\u043d\u0442\u044f\u0431\u0440\u044c \u043e\u043a\u0442\u044f\u0431\u0440\u044c \u043d\u043e\u044f\u0431\u0440\u044c \u0434\u0435\u043a\u0430\u0431\u0440\u044c",
        "\u044f\u043d\u0432. \u0444\u0435\u0432\u0440. \u043c\u0430\u0440\u0442 \u0430\u043f\u0440. \u043c\u0430\u0439 \u0438\u044e\u043d\u044c \u0438\u044e\u043b\u044c \u0430\u0432\u0433. \u0441\u0435\u043d\u0442. \u043e\u043a\u0442. \u043d\u043e\u044f\u0431. \u0434\u0435\u043a.",
        "\u042f \u0424 \u041c \u0410 \u041c \u0418 \u0418 \u0410 \u0421 \u041e \u041d \u0414",
      ],
      moF: [
        "\u044f\u043d\u0432\u0430\u0440\u044f \u0444\u0435\u0432\u0440\u0430\u043b\u044f \u043c\u0430\u0440\u0442\u0430 \u0430\u043f\u0440\u0435\u043b\u044f \u043c\u0430\u044f \u0438\u044e\u043d\u044f \u0438\u044e\u043b\u044f \u0430\u0432\u0433\u0443\u0441\u0442\u0430 \u0441\u0435\u043d\u0442\u044f\u0431\u0440\u044f \u043e\u043a\u0442\u044f\u0431\u0440\u044f \u043d\u043e\u044f\u0431\u0440\u044f \u0434\u0435\u043a\u0430\u0431\u0440\u044f",
        "\u044f\u043d\u0432. \u0444\u0435\u0432\u0440. \u043c\u0430\u0440. \u0430\u043f\u0440. \u043c\u0430\u044f \u0438\u044e\u043d. \u0438\u044e\u043b. \u0430\u0432\u0433. \u0441\u0435\u043d\u0442. \u043e\u043a\u0442. \u043d\u043e\u044f\u0431. \u0434\u0435\u043a.",
      ],
      era: [
        ["\u0434\u043e \u0420\u043e\u0436\u0434\u0435\u0441\u0442\u0432\u0430 \u0425\u0440\u0438\u0441\u0442\u043e\u0432\u0430", "\u043e\u0442 \u0420\u043e\u0436\u0434\u0435\u0441\u0442\u0432\u0430 \u0425\u0440\u0438\u0441\u0442\u043e\u0432\u0430"],
        ["\u0434\u043e \u043d. \u044d.", "\u043d. \u044d."],
        ["\u0434\u043e \u043d.\u044d.", "\u043d.\u044d."],
      ],
      ord: "dmy", sep: ".", hc: "h23", def2d: true, short2d: true, shortY: "numeric",
      ySuf: " \u0433.", dtAt: " \u0432 ", ampm: ["AM", "PM"],
    },
  };
  DTF_LOCALES["zh-Hant"] = DTF_LOCALES["zh-HK"] = DTF_LOCALES["zh-TW"];
  const DTF_SUPPORTED_LOCALES = new Set(Object.keys(DTF_LOCALES).map((k) => k.split("-")[0]));

  const dtfNames = (loc, data) => {
    if (loc._n) return loc._n;
    if (loc.useEn) {
      const en = data.locale;
      const ms = loc.ms9 ? en.months.short.map((m, i) => (i === 8 ? loc.ms9 : m)) : en.months.short;
      return (loc._n = {
        wd: en.weekdays,
        mo: { long: en.months.long, short: ms, narrow: en.months.narrow },
        moF: { long: en.months.long, short: ms, narrow: en.months.narrow },
        era: en.eras,
      });
    }
    const sp = (s) => s.split(" ");
    let wd;
    let mo;
    let moF;
    if (loc.cjkWd) {
      const [chars, pre, suf, sPre] = loc.cjkWd;
      const arr = [...chars];
      wd = {
        long: arr.map((c) => `${pre}${c}${suf}`),
        short: sPre ? arr.map((c) => `${sPre}${c}`) : arr,
        narrow: arr,
      };
      const nums = Array.from({ length: 12 }, (_, i) => String(i + 1));
      const mSuf = loc.cjk[1] || "\uc6d4";
      const withUnit = nums.map((n) => `${n}${mSuf}`);
      mo = {
        long: loc.zhMo ? CJK_MONTH_NUMS.map((n) => `${n}\u6708`) : withUnit,
        short: withUnit,
        narrow: loc.cjk[1] && !loc.jaMo ? nums : withUnit,
      };
      const fmt = loc.cjk[1] ? nums : withUnit;
      moF = { long: fmt, short: fmt, narrow: fmt };
    } else {
      wd = { long: sp(loc.wd[0]), short: sp(loc.wd[1]), narrow: sp(loc.wd[2]) };
      const ml = sp(loc.mo[0]);
      const ms = sp(loc.mo[1]);
      const mn = sp(loc.mo[2]);
      mo = { long: ml, short: ms, narrow: mn };
      moF = {
        long: loc.moF?.[0] ? sp(loc.moF[0]) : ml,
        short: loc.moF?.[1] ? sp(loc.moF[1]) : ms,
        narrow: mn,
      };
    }
    const eraL = loc.era[0];
    const eraS = loc.era[1] ?? eraL;
    const eraN = loc.era[2] ?? eraS;
    return (loc._n = { wd, mo, moF, era: { long: eraL, short: eraS, narrow: eraN } });
  };

  install("DateTimeFormat", class DateTimeFormat {
    #locale;
    #locData;
    #calendar;
    #numberingSystem;
    #fields;
    #formatFields;
    #fracDigits;
    #dateStyle;
    #timeStyle;
    #timeZone;
    #zone;
    #hourCycle;
    #boundFormat;

    static #zoneOffset(zone, ms) {
      const packed = globalThis.__thinpack.core.ops.op_intl_time_zone_offset(zone, ms);
      return { offset: packed >> 1, dst: (packed & 1) === 1 };
    }

    static #fmtGmt(seconds, long) {
      const sign = seconds < 0 ? "-" : "+";
      const total = Math.abs(seconds);
      const hours = Math.floor(total / 3600);
      const minutes = Math.floor((total % 3600) / 60);
      const rem = total % 60;
      const h = long ? pad2(hours) : String(hours);
      const m = pad2(minutes);
      if (rem !== 0) return `GMT${sign}${h}:${m}:${pad2(rem)}`;
      return minutes === 0 && !long ? `GMT${sign}${h}` : `GMT${sign}${h}:${m}`;
    }

    static #resolveZone(data, requested) {
      const text = typeof requested === "string" ? requested : toStr(requested);
      const m = /^([+-])(\d{2})(?::?(\d{2}))?$/.exec(text);
      if (m !== null) {
        const h = Number(m[2]);
        const min = m[3] === undefined ? 0 : Number(m[3]);
        if (h <= 23 && min <= 59) {
          const id = `${m[1] === "-" && (h || min) ? "-" : "+"}${pad2(h)}:${pad2(min)}`;
          return { resolved: id, zone: id };
        }
      }
      const lower = text.toLowerCase();
      const canonical = data.aliases[lower];
      if (canonical !== undefined) {
        return { resolved: canonical, zone: GMT_ALIASES.has(lower) ? "Etc/GMT" : canonical };
      }
      this.#zoneOffset(text, 0);
      return { resolved: text, zone: text };
    }

    static #defaultZone(data) {
      const env = globalThis.process?.env;
      const hasEnv = env !== null && typeof env === "object";
      const tzEnv = hasEnv && typeof env.TZ === "string" ? env.TZ : undefined;
      const raw = globalThis.__thinpack.core.ops.op_intl_default_time_zone(tzEnv, hasEnv);
      if (raw === "") {
        if (tzEnv) {
          const trimmed = tzEnv.startsWith(":") ? tzEnv.slice(1) : tzEnv;
          if (/^[A-Z]/.test(trimmed) && (!trimmed.includes("/") || trimmed !== trimmed.toUpperCase())) {
            const lower = trimmed.toLowerCase();
            const canonical = data.aliases[lower];
            if (canonical !== undefined) {
              const zone = GMT_ALIASES.has(lower) ? "Etc/GMT" : canonical;
              try {
                this.#zoneOffset(zone, 0);
                return { resolved: canonical, zone };
              } catch {
                return { resolved: undefined, zone: "Etc/Unknown" };
              }
            }
          }
        }
        return { resolved: undefined, zone: "Etc/Unknown" };
      }
      if (raw === "Etc/Unknown") return { resolved: raw, zone: raw };
      if (raw === "GMT") return { resolved: "+00:00", zone: "+00:00" };
      const lower = raw.toLowerCase();
      if (lower === "etc/gmt" || GMT_ALIASES.has(lower)) return { resolved: "UTC", zone: "Etc/GMT" };
      const canonical = data.aliases[lower] ?? raw;
      return { resolved: canonical, zone: canonical };
    }

    static #tzName(data, zone, style, offsetSeconds, dst) {
      if (style === "shortOffset" || style === "longOffset") {
        return this.#fmtGmt(offsetSeconds, style === "longOffset");
      }
      if (zone === "+00:00" || zone === "Etc/GMT") {
        if (style === "short" || style === "shortGeneric") return "GMT";
        if (style === "long" || style === "longGeneric") return "Greenwich Mean Time";
        return this.#fmtGmt(offsetSeconds, false);
      }
      if (zone === "UTC" && style === "shortGeneric") return this.#fmtGmt(offsetSeconds, false);
      const zn = data.zoneNames[zone] ?? {};
      const mzId = data.zoneMetazone[zone];
      const mn = mzId === undefined ? undefined : data.metazoneNames[mzId];
      // Europe/Dublin uses negative DST in IANA tzdb (isdst=1 for winter GMT).
      const kind = (zone === "Europe/Dublin" ? offsetSeconds !== 0 : dst) ? "daylight" : "standard";
      const name = style === "short" || style === "long"
        ? (zn[style]?.[kind] ?? mn?.[style]?.[kind])
        : style === "shortGeneric"
        ? (zn.short?.generic ?? mn?.short?.generic ?? mn?.short?.standard ??
          mn?.short?.daylight ?? zn.long?.generic ?? mn?.long?.generic)
        : style === "longGeneric"
        ? (zn.long?.generic ?? mn?.long?.generic)
        : undefined;
      return typeof name === "string"
        ? name
        : this.#fmtGmt(offsetSeconds, style === "long" || style === "longGeneric");
    }

    static #clipMs(number) {
      if (!Number.isFinite(number)) throw new RangeError("Invalid time value");
      const clipped = Math.trunc(number);
      if (Math.abs(clipped) > 8_640_000_000_000_000) throw new RangeError("Invalid time value");
      return clipped === 0 ? 0 : clipped;
    }

    static #dayPeriod(style, hour24, minute, second, hasMinute, hasSecond) {
      if (hour24 < 12) return "in the morning";
      if (hour24 === 12 && (!hasMinute || minute === 0) && (!hasSecond || second === 0)) {
        return style === "narrow" ? "n" : "noon";
      }
      return hour24 < 18 ? "in the afternoon" : (hour24 < 21 ? "in the evening" : "at night");
    }

    #buildSegs(epochMs, offsetSeconds, dst) {
      const data = getCldr();
      const locData = this.#locData;
      const names = dtfNames(locData, data);
      const options = this.#formatFields;
      const localMs = epochMs + offsetSeconds * 1000;
      const days = Math.floor(localMs / 86_400_000);
      const msOfDay = localMs - days * 86_400_000;
      const shifted = days + 719468;
      const era = Math.floor(shifted / 146097);
      const doe = shifted - era * 146097;
      const yoe = Math.floor(
        (doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365,
      );
      let year = yoe + era * 400;
      const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
      const mp = Math.floor((5 * doy + 2) / 153);
      const day = doy - Math.floor((153 * mp + 2) / 5) + 1;
      const month = mp + (mp < 10 ? 3 : -9);
      if (month <= 2) year += 1;
      const weekday = (((days + 4) % 7) + 7) % 7;
      const hour24 = Math.floor(msOfDay / 3_600_000);
      const minute = Math.floor((msOfDay % 3_600_000) / 60_000);
      const second = Math.floor((msOfDay % 60_000) / 1000);
      const ms = msOfDay % 1000;
      const eraIndex = year <= 0 ? 0 : 1;
      const eraYear = eraIndex === 0 ? 1 - year : year;

      const add = (parts, type, value) => parts.push({ type, value: String(value) });
      const lit = (parts, text) => {
        if (text === "") return;
        const last = parts[parts.length - 1];
        if (last !== undefined && last.type === "literal") last.value += text;
        else parts.push({ type: "literal", value: text });
      };

      const dateParts = [];
      const hasWeekday = options.weekday !== undefined;
      const hasMonth = options.month !== undefined;
      const hasDay = options.day !== undefined;
      const hasYear = options.year !== undefined;
      const monthTextual = LSN.includes(options.month);
      const monthNumStr = options.month === "2-digit" ? pad2(month) : String(month);
      const dayStr = options.day === "2-digit" ? pad2(day) : String(day);
      const yearStr = options.year === "2-digit" ? pad2(eraYear % 100) : String(eraYear);

      if (locData.ord === "ymd") {
        if (!hasYear && !hasMonth && !hasDay) {
          if (hasWeekday) add(dateParts, "weekday", names.wd[options.weekday][weekday]);
        } else if (!hasYear && !hasDay && hasMonth) {
          add(
            dateParts,
            "month",
            monthTextual ? names.mo[options.month][month - 1] : `${monthNumStr}${locData.cjk[1] || "\uc6d4"}`,
          );
          if (hasWeekday) {
            lit(dateParts, locData.wdPre);
            add(dateParts, "weekday", names.wd[options.weekday][weekday]);
          }
        } else if (monthTextual || (!hasMonth && (!hasYear || !hasDay))) {
          const [yUnit, mUnit, dUnit] = locData.cjk;
          const sp = locData.cjkSpace;
          if (hasYear) {
            add(dateParts, "year", yearStr);
            lit(dateParts, yUnit);
          }
          if (hasMonth) {
            if (dateParts.length > 0 && sp) lit(dateParts, sp);
            add(dateParts, "month", names.moF[options.month][month - 1]);
            if (mUnit) lit(dateParts, mUnit);
          }
          if (hasDay) {
            if (dateParts.length > 0 && sp) lit(dateParts, sp);
            add(dateParts, "day", dayStr);
            lit(dateParts, dUnit);
          }
          if (hasWeekday) {
            if (dateParts.length > 0 && locData.wdPre) lit(dateParts, locData.wdPre);
            add(dateParts, "weekday", names.wd[options.weekday][weekday]);
          }
        } else {
          if (hasYear) add(dateParts, "year", yearStr);
          if (hasMonth) {
            if (dateParts.length > 0) lit(dateParts, locData.sep);
            add(dateParts, "month", monthNumStr);
          }
          if (hasDay) {
            if (dateParts.length > 0) lit(dateParts, locData.sep);
            add(dateParts, "day", dayStr);
          }
          if (locData.numEnd) lit(dateParts, locData.numEnd);
          if (hasWeekday) {
            if (locData.wdPre) lit(dateParts, locData.wdPre);
            add(dateParts, "weekday", names.wd[options.weekday][weekday]);
          }
        }
        if (options.era !== undefined) {
          const eraParts = [{ type: "era", value: names.era[options.era][eraIndex] }];
          if (dateParts.length > 0 && locData.cjkSpace) eraParts.push({ type: "literal", value: locData.cjkSpace });
          dateParts.unshift(...eraParts);
        }
      } else if (locData.ord === "dmy") {
        if (hasWeekday) add(dateParts, "weekday", names.wd[options.weekday][weekday]);
        if (hasMonth || hasDay || hasYear) {
          if (hasWeekday) lit(dateParts, locData.wdSep ?? ", ");
          if (monthTextual) {
            const mName = (hasDay ? names.moF : names.mo)[options.month][month - 1];
            const useDe = !locData.longDe || options.month === "long";
            const dmSep = useDe ? (locData.dmSep ?? " ") : " ";
            const mySep = useDe ? (locData.mySep ?? " ") : " ";
            if (hasDay) {
              add(dateParts, "day", dayStr);
              lit(dateParts, dmSep);
            }
            add(dateParts, "month", mName);
            if (hasYear) {
              lit(dateParts, mySep);
              add(dateParts, "year", yearStr);
              if (locData.ySuf) lit(dateParts, locData.ySuf);
            }
          } else {
            const nStart = dateParts.length;
            if (hasDay) add(dateParts, "day", dayStr);
            if (hasMonth) {
              if (dateParts.length > nStart) lit(dateParts, locData.sep);
              add(dateParts, "month", monthNumStr);
            }
            if (hasYear) {
              if (dateParts.length > nStart) lit(dateParts, locData.sep);
              add(dateParts, "year", yearStr);
            }
          }
        }
        if (options.era !== undefined) {
          if (dateParts.length > 0) lit(dateParts, " ");
          add(dateParts, "era", names.era[options.era][eraIndex]);
        }
      } else {
        if (hasWeekday) add(dateParts, "weekday", names.wd[options.weekday][weekday]);
        if (hasMonth) {
          if (hasWeekday) lit(dateParts, ", ");
          add(dateParts, "month", monthTextual ? names.mo[options.month][month - 1] : monthNumStr);
          if (hasDay) {
            lit(dateParts, monthTextual ? " " : "/");
            add(dateParts, "day", dayStr);
          }
          if (hasYear) {
            lit(dateParts, monthTextual ? (hasDay ? ", " : " ") : "/");
            add(dateParts, "year", yearStr);
          }
        } else if (hasDay || hasYear) {
          if (hasWeekday) lit(dateParts, ", ");
          if (hasDay) {
            add(dateParts, "day", dayStr);
            if (hasYear) lit(dateParts, "/");
          }
          if (hasYear) add(dateParts, "year", yearStr);
        }
        if (options.era !== undefined) {
          if (dateParts.length > 0) lit(dateParts, " ");
          add(dateParts, "era", names.era[options.era][eraIndex]);
        }
      }

      const timeParts = [];
      const hc = this.#hourCycle;
      const hour12Mode = hc === "h11" || hc === "h12";
      const hasHour = options.hour !== undefined;
      const hasMinute = options.minute !== undefined;
      const hasSecond = options.second !== undefined;
      const fracDigits = this.#fracDigits;
      let dayPeriodText;
      let shownHour = hour24;
      if (hc === "h11") shownHour = hour24 % 12;
      else if (hc === "h12") shownHour = hour24 % 12 === 0 ? 12 : hour24 % 12;
      else if (hc === "h24") shownHour = hour24 === 0 ? 24 : hour24;

      if (hasHour) {
        const padHour = options.hour === "2-digit" || ((hc === "h23" || hc === "h24") && !locData.h23NoPad);
        add(timeParts, "hour", padHour ? pad2(shownHour) : shownHour);
      }
      if (hasMinute) {
        if (timeParts.length > 0) lit(timeParts, ":");
        add(timeParts, "minute", options.minute === "2-digit" ? pad2(minute) : minute);
      }
      if (hasSecond) {
        if (timeParts.length > 0) lit(timeParts, ":");
        add(timeParts, "second", options.second === "2-digit" ? pad2(second) : second);
      }
      if (fracDigits !== undefined) {
        if (hasSecond || (hasHour && hasMinute)) lit(timeParts, ".");
        add(timeParts, "fractionalSecond", String(ms).padStart(3, "0").slice(0, fracDigits));
      }
      if ((hasHour && hour12Mode) || (!hasHour && options.dayPeriod !== undefined)) {
        dayPeriodText = options.dayPeriod !== undefined
          ? DateTimeFormat.#dayPeriod(options.dayPeriod, hour24, minute, second, hasMinute, hasSecond)
          : locData.ampm[hour24 < 12 ? 0 : 1];
        if (locData.dpPre !== undefined && options.dayPeriod === undefined) {
          const pre = [{ type: "dayPeriod", value: dayPeriodText }];
          if (timeParts.length > 0 && locData.dpPre !== "") pre.push({ type: "literal", value: locData.dpPre });
          timeParts.unshift(...pre);
        } else {
          if (timeParts.length > 0) lit(timeParts, " ");
          add(timeParts, "dayPeriod", dayPeriodText);
        }
      }

      const parts = [];
      if (dateParts.length > 0) parts.push(...dateParts);
      if (dateParts.length > 0 && timeParts.length > 0) {
        const weekdayOnly = hasWeekday && !hasMonth && !hasDay && !hasYear &&
          options.era === undefined && (hasHour || hasMinute || hasSecond || fracDigits !== undefined);
        const useAt = options.month === "long" || this.#dateStyle === "full" || this.#dateStyle === "long";
        lit(parts, weekdayOnly ? " " : useAt ? (locData.dtAt ?? " at ") : (locData.dtSep ?? ", "));
      }
      if (timeParts.length > 0) parts.push(...timeParts);

      let tzName;
      if (options.timeZoneName !== undefined) {
        tzName = DateTimeFormat.#tzName(data, this.#zone, options.timeZoneName, offsetSeconds, dst);
        if (parts.length > 0) lit(parts, timeParts.length > 0 ? " " : ", ");
        add(parts, "timeZoneName", tzName);
      }
      return { dateParts, timeParts, tzName, eraIndex, year, month, dayPeriodText, parts };
    }

    #appendTimeRange(out, sSeg, eSeg) {
      const options = this.#formatFields;
      const hasTz = options.timeZoneName !== undefined;
      const canCollapse = options.second === undefined && this.#fracDigits === undefined;
      const shareTz = hasTz && canCollapse && sSeg.tzName === eSeg.tzName;
      const shareDp = this.#locData.dpPre === undefined && options.hour !== undefined && canCollapse &&
        sSeg.dayPeriodText !== undefined && sSeg.dayPeriodText === eSeg.dayPeriodText &&
        (!hasTz || shareTz);

      for (const p of (shareDp ? sSeg.timeParts.slice(0, -2) : sSeg.timeParts)) {
        out.push({ type: p.type, value: p.value, source: "startRange" });
      }
      if (hasTz && !shareTz) {
        out.push({ type: "literal", value: " ", source: "startRange" }, { type: "timeZoneName", value: sSeg.tzName, source: "startRange" });
      }
      out.push({ type: "literal", value: RANGE_SEP, source: "shared" });
      for (const p of (shareDp ? eSeg.timeParts.slice(0, -2) : eSeg.timeParts)) {
        out.push({ type: p.type, value: p.value, source: "endRange" });
      }
      if (shareDp) {
        out.push({ type: "literal", value: " ", source: "shared" }, { type: "dayPeriod", value: sSeg.dayPeriodText, source: "shared" });
      }
      if (hasTz) {
        const src = shareTz ? "shared" : "endRange";
        out.push({ type: "literal", value: " ", source: src }, { type: "timeZoneName", value: shareTz ? sSeg.tzName : eSeg.tzName, source: src });
      }
    }

    #buildRange(startDate, endDate) {
      const zone = this.#zone;
      if (startDate === undefined || endDate === undefined) throw new TypeError("Invalid time value");
      const startMs = DateTimeFormat.#clipMs(Number(startDate));
      const endMs = DateTimeFormat.#clipMs(Number(endDate));
      const sZone = DateTimeFormat.#zoneOffset(zone, startMs);
      const eZone = DateTimeFormat.#zoneOffset(zone, endMs);
      const sSeg = this.#buildSegs(startMs, sZone.offset, sZone.dst);
      const eSeg = this.#buildSegs(endMs, eZone.offset, eZone.dst);

      if (sameParts(sSeg.parts, eSeg.parts)) {
        return sSeg.parts.map((p) => ({ type: p.type, value: p.value, source: "shared" }));
      }

      const options = this.#formatFields;
      const hasDate = sSeg.dateParts.length > 0;
      const hasTime = sSeg.timeParts.length > 0;
      const hasTz = options.timeZoneName !== undefined;
      const out = [];
      const pushAll = (parts, source) => {
        for (const p of parts) out.push({ type: p.type, value: p.value, source });
      };

      if (hasDate && hasTime && sameParts(sSeg.dateParts, eSeg.dateParts)) {
        pushAll(sSeg.dateParts, "shared");
        out.push({ type: "literal", value: this.#locData.dtSep ?? ", ", source: "shared" });
        this.#appendTimeRange(out, sSeg, eSeg);
        return out;
      }
      if (!hasDate && hasTime) {
        this.#appendTimeRange(out, sSeg, eSeg);
        return out;
      }
      if (this.#locData.ord === "mdy" && hasDate && !hasTime && !hasTz) {
        const hasEra = options.era !== undefined;
        const hasYear = options.year !== undefined;
        const monthTextual = LSN.includes(options.month);
        const sameEra = !hasEra || sSeg.eraIndex === eSeg.eraIndex;
        const sameYear = !hasYear || sSeg.year === eSeg.year;
        if (monthTextual && sameEra && sameYear && sSeg.month === eSeg.month &&
            options.day !== undefined && options.weekday === undefined) {
          out.push(
            { type: "month", value: sSeg.dateParts[0].value, source: "shared" },
            { type: "literal", value: " ", source: "shared" },
            { type: "day", value: sSeg.dateParts[2].value, source: "startRange" },
            { type: "literal", value: RANGE_SEP, source: "shared" },
            { type: "day", value: eSeg.dateParts[2].value, source: "endRange" },
          );
          if (hasYear) {
            out.push({ type: "literal", value: ", ", source: "shared" }, { type: "year", value: sSeg.dateParts[4].value, source: "shared" });
          }
          if (hasEra) {
            out.push({ type: "literal", value: " ", source: "shared" }, { type: "era", value: sSeg.dateParts[hasYear ? 6 : 4].value, source: "shared" });
          }
          return out;
        }
        if (sameEra) {
          const tail = monthTextual && sameYear && hasYear ? (hasEra ? 4 : 2) : (hasEra ? 2 : 0);
          if (tail > 0) {
            pushAll(sSeg.dateParts.slice(0, -tail), "startRange");
            out.push({ type: "literal", value: RANGE_SEP, source: "shared" });
            pushAll(eSeg.dateParts.slice(0, -tail), "endRange");
            pushAll(sSeg.dateParts.slice(-tail), "shared");
            return out;
          }
        }
      }

      pushAll(sSeg.parts, "startRange");
      out.push({ type: "literal", value: RANGE_SEP, source: "shared" });
      pushAll(eSeg.parts, "endRange");
      return out;
    }

    constructor(locales, options) {
      const data = getCldr();
      const resolvedLoc = resolveSupportedLocale(DTF_SUPPORTED_LOCALES, locales);
      const locData = lookupLocale(DTF_LOCALES, resolvedLoc, "en");
      const source = coerceOpts(options);
      const dtf = "Intl.DateTimeFormat";
      readEnum(source, "localeMatcher", MATCHER, "best fit", dtf);
      const dateStyle = readEnum(source, "dateStyle", FLMS, undefined, dtf);
      const timeStyle = readEnum(source, "timeStyle", FLMS, undefined, dtf);
      const timeZoneName = readEnum(source, "timeZoneName", DTF_ENUMS.timeZoneName, undefined, dtf);
      const hcOpt = readEnum(source, "hourCycle", DTF_ENUMS.hourCycle, undefined, dtf);
      const dayPeriod = readEnum(source, "dayPeriod", LSN, undefined, dtf);
      const hour12 = source.hour12 === undefined ? undefined : Boolean(source.hour12);
      let fracDigits = source.fractionalSecondDigits;
      if (fracDigits !== undefined) {
        fracDigits = Number(fracDigits);
        if (!Number.isInteger(fracDigits) || fracDigits < 1 || fracDigits > 3) {
          throw new RangeError(`Value out of range for ${dtf} options property fractionalSecondDigits`);
        }
      }
      const timeZone = source.timeZone === undefined
        ? DateTimeFormat.#defaultZone(data)
        : DateTimeFormat.#resolveZone(data, source.timeZone);
      const calendar = readUnicodeType(
        source.calendar, "calendar", SUPPORTED_CALENDARS_SET, "gregory", CALENDAR_ALIASES,
      );
      const numberingSystem = readUnicodeType(
        source.numberingSystem, "numberingSystem", SUPPORTED_NUMBERING_SYSTEMS_SET, "latn",
      );

      let fields = {};
      let formatFields = {};
      let hourCycle;
      const hc = hour12 !== undefined ? (hour12 ? "h12" : "h23") : (hcOpt ?? locData.hc);
      if (dateStyle !== undefined || timeStyle !== undefined) {
        for (const name of "weekday era year month day hour minute second timeZoneName fractionalSecondDigits dayPeriod".split(" ")) {
          if (source[name] !== undefined) throw new TypeError("Invalid option : option");
        }
        if (dateStyle === "short") {
          const md = locData.short2d ? "2-digit" : "numeric";
          Object.assign(formatFields, { month: md, day: md, year: locData.shortY ?? "2-digit" });
        } else if (dateStyle === "medium" && locData.medNum) {
          const md = locData.medNum === "2d" ? "2-digit" : "numeric";
          Object.assign(formatFields, { month: md, day: md, year: "numeric" });
        } else if (dateStyle !== undefined) {
          Object.assign(formatFields, DATE_STYLES[dateStyle]);
        }
        if (timeStyle !== undefined) {
          Object.assign(formatFields, TIME_STYLES[timeStyle]);
          hourCycle = hc;
        }
      } else {
        for (const name of "weekday era year month day hour minute second".split(" ")) {
          fields[name] = readEnum(source, name, DTF_ENUMS[name], undefined, dtf);
        }
        const hasHour = fields.hour !== undefined;
        if (hasHour) {
          hourCycle = hc;
          if ((hourCycle === "h23" || hourCycle === "h24") && !locData.h23NoPad) fields.hour = "2-digit";
        }
        if (dayPeriod !== undefined && (!hasHour || hourCycle === "h11" || hourCycle === "h12")) {
          fields.dayPeriod = dayPeriod;
        }
        if (fracDigits !== undefined && fields.second === undefined && (hasHour || fields.minute !== undefined)) {
          fields.second = "2-digit";
        }
        const hasMinute = fields.minute !== undefined;
        const hasSecond = fields.second !== undefined;
        const paired = hasHour || (hasMinute && hasSecond);
        if (hasMinute) fields.minute = paired ? "2-digit" : "numeric";
        if (hasSecond) fields.second = paired ? "2-digit" : "numeric";
        const hasDate = fields.year !== undefined || fields.month !== undefined || fields.day !== undefined;
        const hasTime = hasHour || hasMinute || hasSecond || fracDigits !== undefined || fields.dayPeriod !== undefined;
        if (fields.weekday === undefined && !hasDate && !hasTime) {
          fields.year = "numeric";
          fields.month = fields.day = locData.def2d ? "2-digit" : "numeric";
        } else if (locData.def2d && fields.year !== undefined && fields.month === "numeric" && fields.day === "numeric") {
          fields.month = fields.day = "2-digit";
        }
        formatFields = { ...fields };
        if (timeZoneName !== undefined) formatFields.timeZoneName = timeZoneName;
      }

      this.#locale = resolvedLoc;
      this.#locData = locData;
      this.#calendar = calendar;
      this.#numberingSystem = numberingSystem;
      this.#fields = fields;
      this.#formatFields = formatFields;
      this.#fracDigits = dateStyle === undefined && timeStyle === undefined ? fracDigits : undefined;
      this.#dateStyle = dateStyle;
      this.#timeStyle = timeStyle;
      this.#timeZone = timeZone.resolved;
      this.#zone = timeZone.zone;
      this.#hourCycle = hourCycle;
    }

    get [Symbol.toStringTag]() { return "Intl.DateTimeFormat"; }

    get format() {
      if (this.#boundFormat === undefined) {
        const bound = (value) => joinParts(this.formatToParts(value));
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#boundFormat = bound;
      }
      return this.#boundFormat;
    }

    formatToParts(value) {
      const zone = this.#zone;
      const epochMs = value === undefined
        ? Date.now()
        : DateTimeFormat.#clipMs(value instanceof Date ? value.getTime() : Number(value));
      const { offset, dst } = DateTimeFormat.#zoneOffset(zone, epochMs);
      return this.#buildSegs(epochMs, offset, dst).parts;
    }

    formatRange(startDate, endDate) { return joinParts(this.#buildRange(startDate, endDate)); }
    formatRangeToParts(startDate, endDate) { return this.#buildRange(startDate, endDate); }

    resolvedOptions() {
      const result = {
        locale: this.#locale,
        calendar: this.#calendar,
        numberingSystem: this.#numberingSystem,
      };
      if (this.#timeZone !== undefined) result.timeZone = this.#timeZone;
      if (this.#hourCycle !== undefined) {
        result.hourCycle = this.#hourCycle;
        result.hour12 = this.#hourCycle === "h11" || this.#hourCycle === "h12";
      }
      if (this.#dateStyle !== undefined || this.#timeStyle !== undefined) {
        if (this.#dateStyle !== undefined) result.dateStyle = this.#dateStyle;
        if (this.#timeStyle !== undefined) result.timeStyle = this.#timeStyle;
        return result;
      }
      const fields = this.#fields;
      for (const name of "weekday era year month day dayPeriod hour minute second".split(" ")) {
        if (fields[name] !== undefined) result[name] = fields[name];
      }
      if (this.#fracDigits !== undefined) result.fractionalSecondDigits = this.#fracDigits;
      if (this.#formatFields.timeZoneName !== undefined) result.timeZoneName = this.#formatFields.timeZoneName;
      return result;
    }
  }, true, DTF_SUPPORTED_LOCALES);

  // Shared numbering system resolution.
  const resolveNu = (tag, source) => {
    let nu = "latn";
    if (tag) {
      const m = /-u-(?:[a-z0-9-]+-)?nu-([a-z0-9]{3,8})(?:-|$)/i.exec(tag.full);
      if (m && SUPPORTED_NUMBERING_SYSTEMS_SET.has(m[1].toLowerCase())) nu = m[1].toLowerCase();
    }
    return readUnicodeType(source.numberingSystem, "numberingSystem", SUPPORTED_NUMBERING_SYSTEMS_SET, nu);
  };

  // Exact base-10 decimal math & rounding shared by NumberFormat and PluralRules.
  const parseDec = (text, negative) => {
    let str = text;
    let exp = 0;
    const eIdx = str.search(/[eE]/);
    if (eIdx !== -1) {
      exp = Number(str.slice(eIdx + 1));
      str = str.slice(0, eIdx);
      if (!Number.isFinite(exp)) {
        return exp > 0 ? { kind: "infinity", negative } : { kind: "finite", negative, digits: "0", mag: 0 };
      }
    }
    const dot = str.indexOf(".");
    const intPart = (dot === -1 ? str : str.slice(0, dot)).replace(/^0+/, "");
    const combined = intPart + (dot === -1 ? "" : str.slice(dot + 1));
    const first = combined.search(/[1-9]/);
    if (first === -1) return { kind: "finite", negative, digits: "0", mag: 0 };
    return {
      kind: "finite",
      negative,
      digits: combined.slice(first).replace(/0+$/, ""),
      mag: intPart.length - 1 - first + exp,
    };
  };

  const toMathVal = (input) => {
    if (typeof input === "symbol") throw new TypeError("Cannot convert a Symbol value to a number");
    let val = input;
    if (val !== null && typeof val === "object") {
      const prim = val[Symbol.toPrimitive];
      if (prim !== undefined) {
        val = prim.call(val, "number");
      } else {
        const vOf = val.valueOf;
        val = typeof vOf === "function" ? vOf.call(val) : val;
        if (val !== null && typeof val === "object") {
          const toS = val.toString;
          val = typeof toS === "function" ? toS.call(val) : String(val);
        }
      }
      if (typeof val === "symbol") throw new TypeError("Cannot convert a Symbol value to a number");
    }
    if (typeof val === "bigint") {
      const negative = val < 0n;
      const abs = (negative ? -val : val).toString();
      if (abs === "0") return { kind: "finite", negative: false, digits: "0", mag: 0 };
      return { kind: "finite", negative, digits: abs.replace(/0+$/, ""), mag: abs.length - 1 };
    }
    if (typeof val === "string") {
      const t = val.trim();
      if (t === "") return { kind: "finite", negative: false, digits: "0", mag: 0 };
      if (t === "Infinity" || t === "+Infinity") return { kind: "infinity", negative: false };
      if (t === "-Infinity") return { kind: "infinity", negative: true };
      const m = /^([+-]?)(?:(\d+(?:\.\d*)?|\.\d+)(?:[eE]([+-]?\d+))?)$/.exec(t);
      if (m !== null) {
        const negative = m[1] === "-";
        if (!Number.isFinite(Number(t))) return { kind: "infinity", negative };
        return parseDec(m[3] !== undefined ? `${m[2]}e${m[3]}` : m[2], negative);
      }
    }
    const num = Number(val);
    if (Number.isNaN(num)) return { kind: "nan", negative: false };
    if (!Number.isFinite(num)) return { kind: "infinity", negative: num < 0 };
    if (num === 0) return { kind: "finite", negative: Object.is(num, -0), digits: "0", mag: 0 };
    return parseDec(String(num < 0 ? -num : num), num < 0);
  };

  const roundScale = (dec, scale, mode, increment) => {
    const { negative, digits, mag } = dec;
    const fracLen = scale < 0 ? -scale : 0;
    if (digits === "0") {
      return { intDigits: "0", fracDigits: "0".repeat(fracLen), mag: 0, isZero: true };
    }

    const keepLen = mag - scale + 1;
    let kept;
    let remState;
    if (keepLen <= 0) {
      kept = "0";
      const d0 = keepLen === 0 ? digits.charCodeAt(0) - 48 : 0;
      remState = keepLen < 0 || d0 < 5 ? 1 : (d0 === 5 && digits.length === 1 ? 2 : 3);
    } else if (keepLen >= digits.length) {
      kept = digits + "0".repeat(keepLen - digits.length);
      remState = 0;
    } else {
      kept = digits.slice(0, keepLen);
      const d0 = digits.charCodeAt(keepLen) - 48;
      remState = d0 < 5 ? 1 : (d0 === 5 && keepLen + 1 === digits.length ? 2 : 3);
    }

    const roundUp = (rem, isOdd) => {
      if (rem === 0) return false;
      switch (mode) {
        case "expand": return true;
        case "trunc": return false;
        case "ceil": return !negative;
        case "floor": return negative;
        case "halfTrunc": return rem === 3;
        case "halfCeil": return rem === 3 || (rem === 2 && !negative);
        case "halfFloor": return rem === 3 || (rem === 2 && negative);
        case "halfEven": return rem === 3 || (rem === 2 && isOdd);
        default: return rem >= 2;
      }
    };

    let rounded;
    if (increment === 1) {
      if (roundUp(remState, ((kept.charCodeAt(kept.length - 1) - 48) & 1) === 1)) {
        if (kept === "0") {
          rounded = "1";
        } else {
          const chars = kept.split("");
          let carried = true;
          for (let i = chars.length - 1; i >= 0; i -= 1) {
            const d = chars[i].charCodeAt(0) - 48;
            if (d < 9) {
              chars[i] = String(d + 1);
              carried = false;
              break;
            }
            chars[i] = "0";
          }
          rounded = (carried ? "1" : "") + chars.join("");
        }
      } else {
        rounded = kept;
      }
    } else {
      const inc = BigInt(increment);
      const nVal = BigInt(kept);
      const q = nVal / inc;
      const r = nVal % inc;
      const twice = r * 2n;
      const effRem = r === 0n && remState === 0
        ? 0
        : twice + 1n < inc
        ? 1
        : twice + 1n === inc
        ? (remState === 0 ? 1 : remState)
        : twice === inc
        ? (remState === 0 ? 2 : 3)
        : 3;
      rounded = ((roundUp(effRem, (q & 1n) === 1n) ? q + 1n : q) * inc).toString();
    }

    if (rounded === "0") {
      return { intDigits: "0", fracDigits: "0".repeat(fracLen), mag: 0, isZero: true };
    }
    const newMag = rounded.length - 1 + scale;
    if (scale >= 0) {
      return { intDigits: rounded + "0".repeat(scale), fracDigits: "", mag: newMag, isZero: false };
    }
    if (rounded.length <= fracLen) {
      return {
        intDigits: "0",
        fracDigits: "0".repeat(fracLen - rounded.length) + rounded,
        mag: newMag,
        isZero: false,
      };
    }
    const split = rounded.length - fracLen;
    return { intDigits: rounded.slice(0, split), fracDigits: rounded.slice(split), mag: newMag, isZero: false };
  };

  const fmtNumeric = (cfg, dec) => {
    const rawFixed = () => {
      const res = roundScale(dec, -cfg.maxFrac, cfg.roundingMode, cfg.roundingIncrement);
      let frac = res.fracDigits;
      while (frac.length > cfg.minFrac && frac.endsWith("0")) frac = frac.slice(0, -1);
      return { ...res, fracDigits: frac, roundingMagnitude: -cfg.maxFrac };
    };
    const rawPrec = () => {
      if (dec.digits === "0") {
        return {
          intDigits: "0",
          fracDigits: cfg.minSig > 1 ? "0".repeat(cfg.minSig - 1) : "",
          mag: 0,
          isZero: true,
          roundingMagnitude: -(cfg.maxSig - 1),
        };
      }
      let res = roundScale(dec, dec.mag - cfg.maxSig + 1, cfg.roundingMode, 1);
      if (!res.isZero && res.mag > dec.mag) {
        res = roundScale(dec, res.mag - cfg.maxSig + 1, cfg.roundingMode, 1);
      }
      const effMag = res.isZero ? 0 : res.mag;
      const minFracNeeded = Math.max(0, cfg.minSig - (effMag + 1));
      let frac = res.fracDigits;
      if (frac.length < minFracNeeded) frac += "0".repeat(minFracNeeded - frac.length);
      else while (frac.length > minFracNeeded && frac.endsWith("0")) frac = frac.slice(0, -1);
      return {
        intDigits: res.intDigits, fracDigits: frac, mag: effMag,
        isZero: res.isZero, roundingMagnitude: effMag - cfg.maxSig + 1,
      };
    };

    let result;
    if (cfg.roundingType === "significantDigits") result = rawPrec();
    else if (cfg.roundingType === "fractionDigits") result = rawFixed();
    else {
      const sRes = rawPrec();
      const fRes = rawFixed();
      const sMore = sRes.roundingMagnitude <= fRes.roundingMagnitude;
      result = cfg.roundingType === "morePrecision" ? (sMore ? sRes : fRes) : (sMore ? fRes : sRes);
    }
    let fracDigits = result.fracDigits;
    if (cfg.trailingZeroDisplay === "stripIfInteger" && fracDigits.length > 0 && /^0+$/.test(fracDigits)) {
      fracDigits = "";
    }
    let intDigits = result.intDigits;
    if (intDigits.length < cfg.minInt) intDigits = "0".repeat(cfg.minInt - intDigits.length) + intDigits;
    return { intDigits, fracDigits, mag: result.mag, isZero: result.isZero };
  };

  const VALID_ROUNDING_INCREMENTS = new Set([
    1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
  ]);
  const VALID_ROUNDING_MODES = "ceil floor expand trunc halfCeil halfFloor halfExpand halfTrunc halfEven".split(" ");

  // Implements ECMA-402 SetNumberFormatDigitOptions (shared by NumberFormat and PluralRules).
  const resolveDigits = (source, mnfdDefault, mxfdDefault, notation, ctorName) => {
    const minInt = readNum(source, "minimumIntegerDigits", 1, 21, 1);
    const hasFd = source.minimumFractionDigits !== undefined || source.maximumFractionDigits !== undefined;
    const hasSd = source.minimumSignificantDigits !== undefined || source.maximumSignificantDigits !== undefined;
    const roundingIncrement = readNum(source, "roundingIncrement", 1, 5000, 1);
    if (!VALID_ROUNDING_INCREMENTS.has(roundingIncrement)) {
      throw new RangeError(
        `Value ${roundingIncrement} out of range for ${ctorName} options property roundingIncrement`,
      );
    }
    const roundingMode = readEnum(source, "roundingMode", VALID_ROUNDING_MODES, "halfExpand", ctorName);
    const roundingPriority = readEnum(
      source, "roundingPriority", ["auto", "morePrecision", "lessPrecision"], "auto", ctorName,
    );
    const trailingZeroDisplay = readEnum(
      source, "trailingZeroDisplay", ["auto", "stripIfInteger"], "auto", ctorName,
    );

    const compactDefault = !hasSd && !hasFd && notation === "compact" && roundingPriority === "auto";
    const needSd = hasSd || roundingPriority !== "auto" || compactDefault;
    const needFd = hasFd || roundingPriority !== "auto" || compactDefault || (!hasSd && !hasFd);
    const resolvedPriority = compactDefault ? "morePrecision" : roundingPriority;

    let minSig;
    let maxSig;
    if (needSd) {
      minSig = compactDefault ? 1 : (hasSd ? readNum(source, "minimumSignificantDigits", 1, 21, 1) : 1);
      maxSig = compactDefault ? 2 : (hasSd ? readNum(source, "maximumSignificantDigits", minSig, 21, 21) : 21);
    }
    let minFrac;
    let maxFrac;
    if (needFd) {
      if (compactDefault) {
        minFrac = maxFrac = 0;
      } else if (hasFd) {
        const parsedMnfd = readNum(source, "minimumFractionDigits", 0, 100, undefined);
        const parsedMxfd = readNum(source, "maximumFractionDigits", 0, 100, undefined);
        if (parsedMnfd === undefined) {
          minFrac = Math.min(mnfdDefault, parsedMxfd);
          maxFrac = parsedMxfd;
        } else if (parsedMxfd === undefined) {
          minFrac = parsedMnfd;
          maxFrac = Math.max(mxfdDefault, parsedMnfd);
        } else {
          if (parsedMnfd > parsedMxfd) throw new RangeError("maximumFractionDigits value is out of range.");
          minFrac = parsedMnfd;
          maxFrac = parsedMxfd;
        }
      } else {
        minFrac = mnfdDefault;
        maxFrac = mxfdDefault;
      }
    }

    let roundingType;
    if (needSd && needFd) {
      if (resolvedPriority === "auto") {
        roundingType = "significantDigits";
        minFrac = maxFrac = undefined;
      } else {
        roundingType = resolvedPriority;
      }
    } else {
      roundingType = needSd ? "significantDigits" : "fractionDigits";
    }
    if (roundingIncrement !== 1) {
      if (roundingType !== "fractionDigits") throw new TypeError("RoundingType is not fractionDigits");
      if (minFrac !== maxFrac) throw new RangeError("maximumFractionDigits value is out of range.");
    }
    return {
      minInt, minFrac, maxFrac, minSig, maxSig,
      roundingIncrement, roundingMode, roundingPriority: resolvedPriority,
      roundingType, trailingZeroDisplay,
    };
  };

  // Shared compact-notation tier scaling and carry re-evaluation (NumberFormat & PluralRules).
  const fmtCompactNum = (digitsCfg, locData, compactDisplay, dec) => {
    if (dec.digits === "0") return { formatted: fmtNumeric(digitsCfg, dec), tier: null, divExp: 0 };
    const tiers = compactDisplay === "long" ? (locData.cL ?? locData.cS) : locData.cS;
    const pick = (mag) => {
      let chosen = null;
      for (const tier of tiers) {
        if (mag >= tier[0]) chosen = tier;
        else break;
      }
      return chosen;
    };
    let tier = pick(dec.mag);
    let divExp = tier ? tier[0] : 0;
    let formatted = fmtNumeric(digitsCfg, { ...dec, mag: dec.mag - divExp });
    if (!formatted.isZero) {
      const next = pick(formatted.mag + divExp);
      if (next !== tier) {
        tier = next;
        divExp = tier ? tier[0] : 0;
        formatted = fmtNumeric(digitsCfg, { ...dec, mag: dec.mag - divExp });
      }
    }
    return { formatted, tier, divExp };
  };

  // ISO 4217 minor-unit currency digits, symbols, and display names.
  const CURRENCY_DIGITS_0 = new Set(
    "AFN ALL BIF CLP COP DJF GNF HUF IDR IQD IRR ISK JPY KMF KPW KRW LAK LBP MGA MMK PKR PYG RWF SLL SOS SYP UGX VND VUV XAF XOF XPF YER".split(" "),
  );
  const CURRENCY_DIGITS_3 = new Set("BHD JOD KWD LYD OMR TND".split(" "));
  const BASE_CUR_SYMS = {
    USD: "$", EUR: "\u20ac", GBP: "\u00a3", JPY: "\u00a5", CNY: "CN\u00a5", KRW: "\u20a9",
    CAD: "CA$", AUD: "A$", HKD: "HK$", INR: "\u20b9", BRL: "R$", MXN: "MX$",
    TWD: "NT$", VND: "\u20ab", ILS: "\u20aa", PHP: "\u20b1", NGN: "\u20a6", UAH: "\u20b4",
  };
  const NARROW_CUR_SYMS = {
    CNY: "\u00a5", RUB: "\u20bd", PLN: "z\u0142", TRY: "\u20ba", THB: "\u0e3f",
    HUF: "Ft", CZK: "K\u010d", ZAR: "R", MYR: "RM", IDR: "Rp",
  };
  for (const code of "CAD AUD HKD MXN TWD CLP SGD NZD ARS COP".split(" ")) NARROW_CUR_SYMS[code] = "$";
  for (const code of "SEK NOK DKK".split(" ")) NARROW_CUR_SYMS[code] = "kr";
  const INVARIANT_CURRENCY_NOUNS = new Set(
    "yen yuan won dong baht rand zloty forint ringgit rupiah taka kip kyat riel birr cedi naira kwacha pula kwanza tenge som manat dram lari leu lek vatu tala kina kuna lev".split(" "),
  );
  const IRREGULAR_CURRENCY_PLURALS = { real: "reais", krona: "kronor", krone: "kroner", penny: "pence" };

  // Helper for inflected stem specs: "stem+suffix" -> [stem, stem+suffix],
  // or Slavic 4-form "stem|one|few|many|other".
  const inflect = (spec, pluralCat) => {
    if (typeof spec !== "string") return spec[pluralCat] ?? spec.other;
    const bar = spec.indexOf("|");
    if (bar !== -1) {
      const parts = spec.split("|");
      if (parts.length === 2) return pluralCat === "one" ? parts[0] : parts[1];
      const idx = pluralCat === "one" ? 1 : pluralCat === "few" ? 2 : pluralCat === "many" ? 3 : 4;
      const tail = parts[5] ?? "";
      return parts[0] + parts[idx] + tail;
    }
    const plus = spec.indexOf("+");
    if (plus !== -1) {
      const stem = spec.slice(0, plus);
      const rest = spec.slice(plus + 1);
      const sp = rest.indexOf(" ");
      const suf = sp === -1 ? (rest || "s") : rest.slice(0, sp);
      const tail = sp === -1 ? "" : rest.slice(sp);
      return stem + (pluralCat === "one" ? "" : suf) + tail;
    }
    return spec;
  };

  // Localized currency display names (invariant, stem+suffix, one|other, or Slavic 4-form).
  const LOCALE_CURRENCY_NAMES = {
    de: {
      USD: "US-Dollar", EUR: "Euro", GBP: "Britische Pfund", JPY: "Japanische Yen",
      CNY: "Renminbi Yuan", CHF: "Schweizer Franken",
    },
    fr: {
      USD: "dollar+s des \u00c9tats-Unis", EUR: "euro+", GBP: "livre+s sterling",
      JPY: "yen+s japonais", CNY: "yuan+s renminbi chinois",
    },
    ja: {
      USD: "\u7c73\u30c9\u30eb", EUR: "\u30e6\u30fc\u30ed", GBP: "\u82f1\u30dd\u30f3\u30c9",
      JPY: "\u5186", CNY: "\u4e2d\u56fd\u4eba\u6c11\u5143", KRW: "\u97d3\u56fd\u30a6\u30a9\u30f3",
    },
    zh: {
      USD: "\u7f8e\u5143", EUR: "\u6b27\u5143", GBP: "\u82f1\u9551",
      JPY: "\u65e5\u5143", CNY: "\u4eba\u6c11\u5e01", KRW: "\u97e9\u5143",
    },
    "zh-TW": {
      USD: "\u7f8e\u5143", EUR: "\u6b50\u5143", GBP: "\u82f1\u938a",
      JPY: "\u65e5\u5713", CNY: "\u4eba\u6c11\u5e63", KRW: "\u97d3\u5143",
    },
    es: {
      USD: "d\u00f3lar estadounidense|d\u00f3lares estadounidenses", EUR: "euro+",
      GBP: "libra esterlina|libras esterlinas", JPY: "yen+es", CNY: "yuan+es",
    },
    pt: {
      USD: "D\u00f3lar americano|D\u00f3lares americanos", EUR: "Euro+",
      GBP: "Libra esterlina|Libras esterlinas", JPY: "Iene japon\u00eas|Ienes japoneses",
      CNY: "Yuan chin\u00eas|Yuans chineses",
    },
    it: {
      USD: "dollaro statunitense|dollari statunitensi", EUR: "euro",
      GBP: "sterlina britannica|sterline britanniche",
      JPY: "yen giapponese|yen giapponesi", CNY: "renminbi cinese|renminbi cinesi",
    },
    ru: {
      USD: "\u0434\u043e\u043b\u043b\u0430\u0440||\u0430|\u043e\u0432|\u0430| \u0421\u0428\u0410",
      EUR: "\u0435\u0432\u0440\u043e",
      JPY: "\u044f\u043f\u043e\u043d\u0441\u043a|\u0430\u044f \u0438\u0435\u043d\u0430|\u0438\u0435 \u0438\u0435\u043d\u044b|\u0438\u0445 \u0438\u0435\u043d|\u043e\u0439 \u0438\u0435\u043d\u044b",
      RUB: "\u0440\u043e\u0441\u0441\u0438\u0439\u0441\u043a|\u0438\u0439 \u0440\u0443\u0431\u043b\u044c|\u0438\u0445 \u0440\u0443\u0431\u043b\u044f|\u0438\u0445 \u0440\u0443\u0431\u043b\u0435\u0439|\u043e\u0433\u043e \u0440\u0443\u0431\u043b\u044f",
    },
    ko: {
      USD: "\ubbf8\uad6d \ub2ec\ub7ec", EUR: "\uc720\ub85c", GBP: "\uc601\uad6d \ud30c\uc6b4\ub4dc",
      JPY: "\uc77c\ubcf8 \uc5d4\ud654", CNY: "\uc911\uad6d \uc704\uc548\ud654", KRW: "\ub300\ud55c\ubbfc\uad6d \uc6d0",
    },
    nl: { USD: "Amerikaanse dollar", EUR: "euro" },
    sv: { USD: "amerikansk+a dollar", EUR: "euro" },
    pl: {
      USD: "dolar| ameryka\u0144ski|y ameryka\u0144skie|\u00f3w ameryka\u0144skich|a ameryka\u0144skiego",
      EUR: "euro",
    },
    tr: { USD: "ABD dolar\u0131", EUR: "Euro", TRY: "T\u00fcrk liras\u0131" },
  };

  // Compact tiers: [exp, sep, labelSpec, omitOne?].
  const COMPACT_EN_L = [[3, " ", "thousand"], [6, " ", "million"], [9, " ", "billion"], [12, " ", "trillion"]];
  const DEF_NUM_LOC = {
    dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
    curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: " ",
    approx: "~", range: "\u2013", rangeCollapse: "none", curSym: {},
  };
  const numLoc = (o, codeSyms) => {
    const loc = { ...DEF_NUM_LOC, ...o };
    if (codeSyms) {
      loc.curSym = { ...loc.curSym };
      for (const code of codeSyms.split(" ")) loc.curSym[code] = code;
    }
    return loc;
  };

  // Locale number-formatting configurations matching Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
  const NUMBER_LOCALES = {
    en: numLoc({
      cS: [[3, "", "K"], [6, "", "M"], [9, "", "B"], [12, "", "T"]],
      cL: COMPACT_EN_L,
    }),
    "en-GB": numLoc({
      cS: [[3, "", "k"], [6, "", "m"], [9, "", "bn"], [12, "", "tn"]],
      cL: COMPACT_EN_L,
      curSym: { USD: "US$", JPY: "JP\u00a5" },
    }),
    de: numLoc({
      dec: ",", grp: ".", pct: ["", "\u00a0%"], curPos: "post", curSpace: "\u00a0",
      acc: false, approx: "\u2248", rangeCollapse: "post",
      cS: [[6, "\u00a0", "Mio."], [9, "\u00a0", "Mrd."], [12, "\u00a0", "Bio."]],
      cL: [[3, " ", "Tausend"], [6, " ", "Million+en"], [9, " ", "Milliarde+n"], [12, " ", "Billion+en"]],
      curSym: { AUD: "AU$" },
    }),
    fr: numLoc({
      dec: ",", grp: "\u202f", pct: ["", "\u00a0%"], curPos: "post", curSpace: "\u00a0",
      approx: "\u2248", rangeCollapse: "post",
      cS: [[3, "\u00a0", "k"], [6, "\u00a0", "M"], [9, "\u00a0", "Md"], [12, "\u00a0", "Bn"]],
      cL: [
        [3, " ", { one: "millier", other: "mille", exact1: "mille" }, "pos"],
        [6, " ", "million+"], [9, " ", "milliard+"], [12, " ", "billion+"],
      ],
      curSym: { USD: "$US", GBP: "\u00a3GB", CAD: "$CA", AUD: "$AU", MXN: "$MX", CLP: "$CL" },
    }, "JPY CNY HKD TWD"),
    ja: numLoc({
      nameSpace: "", approx: "\u7d04", range: "\uff5e",
      cS: [[4, "", "\u4e07"], [8, "", "\u5104"], [12, "", "\u5146"]],
      curSym: { JPY: "\uffe5", CNY: "\u5143" },
    }),
    zh: numLoc({
      nameSpace: "", range: "-", rangeCollapse: "pre",
      cS: [[4, "", "\u4e07"], [8, "", "\u4ebf"], [12, "", "\u4e07\u4ebf"]],
      curSym: { USD: "US$", JPY: "JP\u00a5", CNY: "\u00a5", AUD: "AU$" },
    }),
    "zh-TW": numLoc({
      nan: "\u975e\u6578\u503c", range: "-", rangeCollapse: "pre",
      cS: [[4, "", "\u842c"], [8, "", "\u5104"], [12, "", "\u5146"]],
      curSym: { USD: "US$", JPY: "\u00a5", CNY: "CN\u00a5", KRW: "\uffe6", AUD: "AU$" },
    }),
    es: numLoc({
      dec: ",", grp: ".", minGrp: 2, pct: ["", "\u00a0%"], curPos: "post", curSpace: "\u00a0",
      acc: false, range: "-", rangeCollapse: "post",
      cS: [[3, "\u00a0", "mil"], [6, "\u00a0", "M"], [12, "\u00a0", "B"]],
      cL: [
        [3, " ", "mil"], [6, " ", "mill\u00f3n|millones"],
        [9, " ", "mil millones"], [12, " ", "bill\u00f3n|billones"],
      ],
      curSym: { USD: "US$" },
    }, "GBP JPY CNY KRW CAD AUD HKD INR BRL MXN TWD"),
    pt: numLoc({
      dec: ",", grp: ".", curSpace: "\u00a0", acc: false,
      cS: [[3, "\u00a0", "mil"], [6, "\u00a0", "mi"], [9, "\u00a0", "bi"], [12, "\u00a0", "tri"]],
      cL: [
        [3, " ", "mil"], [6, " ", "milh\u00e3o|milh\u00f5es"],
        [9, " ", "bilh\u00e3o|bilh\u00f5es"], [12, " ", "trilh\u00e3o|trilh\u00f5es"],
      ],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    }),
    it: numLoc({
      dec: ",", grp: ".", minGrp: 2, curPos: "post", curSpace: "\u00a0",
      acc: false, range: "-", rangeCollapse: "post",
      cS: [[3, "", "K"], [6, "\u00a0", "Mln"], [9, "\u00a0", "Mld"], [12, "\u00a0", "Bln"]],
      cL: [
        [3, " ", "mille|mila", true], [6, " ", "milione|milioni"],
        [9, " ", "miliardo|miliardi"], [12, " ", "mille miliardi|mila miliardi"],
      ],
    }, "USD JPY KRW HKD INR BRL MXN TWD VND"),
    ru: numLoc({
      dec: ",", grp: "\u00a0", nan: "\u043d\u0435\u00a0\u0447\u0438\u0441\u043b\u043e",
      pct: ["", "\u00a0%"], curPos: "post", curSpace: "\u00a0", acc: false,
      approx: "\u2248", rangeCollapse: "post",
      cS: [
        [3, "\u00a0", "\u0442\u044b\u0441."], [6, "\u00a0", "\u043c\u043b\u043d"],
        [9, "\u00a0", "\u043c\u043b\u0440\u0434"], [12, "\u00a0", "\u0442\u0440\u043b\u043d"],
      ],
      cL: [
        [3, " ", "\u0442\u044b\u0441\u044f\u0447|\u0430|\u0438||\u0438"],
        [6, " ", "\u043c\u0438\u043b\u043b\u0438\u043e\u043d||\u0430|\u043e\u0432|\u0430"],
        [9, " ", "\u043c\u0438\u043b\u043b\u0438\u0430\u0440\u0434||\u0430|\u043e\u0432|\u0430"],
        [12, " ", "\u0442\u0440\u0438\u043b\u043b\u0438\u043e\u043d||\u0430|\u043e\u0432|\u0430"],
      ],
      curSym: { RUB: "\u20bd" },
    }),
    ko: numLoc({
      range: "~",
      cS: [[3, "", "\ucc9c"], [4, "", "\ub9cc"], [8, "", "\uc5b5"], [12, "", "\uc870"]],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    }),
    nl: numLoc({
      dec: ",", grp: ".", curSpace: "\u00a0", curNeg: "curSign", range: "-",
      cS: [[3, "", "K"], [6, "\u00a0", "mln."], [9, "\u00a0", "mld."], [12, "\u00a0", "bln."]],
      cL: [[3, " ", "duizend"], [6, " ", "miljoen"], [9, " ", "miljard"], [12, " ", "biljoen"]],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    }),
    sv: numLoc({
      dec: ",", grp: "\u00a0", minus: "\u2212", pct: ["", "\u00a0%"],
      curPos: "post", curSpace: "\u00a0", acc: false, rangeCollapse: "post",
      cS: [[3, "\u00a0", "tn"], [6, "\u00a0", "mn"], [9, "\u00a0", "md"], [12, "\u00a0", "bn"]],
      cL: [[3, " ", "tusen"], [6, " ", "miljon+er"], [9, " ", "miljard+er"], [12, " ", "biljon+er"]],
      curSym: { USD: "US$" },
    }, "GBP JPY CNY KRW VND"),
    pl: numLoc({
      dec: ",", grp: "\u00a0", minGrp: 2, curPos: "post", curSpace: "\u00a0", rangeCollapse: "post",
      cS: [[3, "\u00a0", "tys."], [6, "\u00a0", "mln"], [9, "\u00a0", "mld"], [12, "\u00a0", "bln"]],
      cL: [
        [3, " ", "tysi|\u0105c|\u0105ce|\u0119cy|\u0105ca"],
        [6, " ", "milion||y|\u00f3w|a"],
        [9, " ", "miliard||y|\u00f3w|a"],
        [12, " ", "bilion||y|\u00f3w|a"],
      ],
      curSym: { PLN: "z\u0142" },
    }, "USD GBP JPY CNY KRW VND"),
    tr: numLoc({
      dec: ",", grp: ".", pct: ["%", ""], acc: false, nameWithSym: true, range: "-",
      cS: [[3, "\u00a0", "B"], [6, "\u00a0", "Mn"], [9, "\u00a0", "Mr"], [12, "\u00a0", "Tn"]],
      cL: [[3, " ", "bin"], [6, " ", "milyon"], [9, " ", "milyar"], [12, " ", "trilyon"]],
      curSym: { TRY: "\u20ba" },
    }),
  };
  NUMBER_LOCALES["zh-Hant"] = NUMBER_LOCALES["zh-HK"] = NUMBER_LOCALES["zh-TW"];
  const NUMBER_SUPPORTED_LOCALES = new Set(Object.keys(NUMBER_LOCALES).map((k) => k.split("-")[0]));

  // Sorted ECMA-402 Table 2 sanctioned units (Object.keys(EN_UNITS) === SANCTIONED_UNITS).
  // String: short=narrow=val, long=[key, key+"s"].
  // Array:  [shortOne, narrow?, shortOther?, longOne?, longOther?, shortSep?].
  const EN_UNITS = {
    acre: "ac", bit: "bit", byte: ["byte", "B"],
    celsius: ["\u00b0C", , , "degree Celsius", "degrees Celsius", ""],
    centimeter: "cm", day: ["day", "d", "days"], degree: ["deg", "\u00b0"],
    fahrenheit: ["\u00b0F", "\u00b0", , "degree Fahrenheit", "degrees Fahrenheit", ""],
    "fluid-ounce": ["fl oz", , , "fluid ounce", "fluid ounces"],
    foot: ["ft", "\u2032", , , "feet"], gallon: "gal", gigabit: "Gb", gigabyte: "GB",
    gram: "g", hectare: "ha", hour: ["hr", "h"], inch: ["in", "\u2033", , , "inches"],
    kilobit: "kb", kilobyte: "kB", kilogram: "kg", kilometer: "km", liter: "L",
    megabit: "Mb", megabyte: "MB", meter: "m", microsecond: "\u03bcs", mile: "mi",
    "mile-scandinavian": ["smi", , , , "miles-scandinavian"],
    milliliter: "mL", millimeter: "mm", millisecond: "ms",
    minute: ["min", "m"], month: ["mth", "m", "mths"], nanosecond: "ns", ounce: "oz",
    percent: ["%", , , , "percent", ""], petabyte: "PB", pound: ["lb", "#"],
    second: ["sec", "s"], stone: "st", terabit: "Tb", terabyte: "TB",
    week: ["wk", "w", "wks"], yard: "yd", year: ["yr", "y", "yrs"],
  };
  const SANCTIONED_UNITS = Object.keys(EN_UNITS);
  const SANCTIONED_UNITS_SET = new Set(SANCTIONED_UNITS);

  // Localized common units (de, fr, ja, zh, es), indexed by LOCALE_UNIT_KEYS.
  const LOCALE_UNIT_KEYS =
    "byte kilobyte megabyte gigabyte second millisecond minute hour day meter kilometer centimeter gram kilogram celsius fahrenheit percent".split(" ");
  const LOCALE_UNITS = {
    de: [
      [" ", " ", " "],
      ["\u00a0Byte| Byte", "Byte", "B"], ["\u00a0Kilobyte| Kilobyte", "kB"],
      ["\u00a0Megabyte| Megabyte", "MB"], ["\u00a0Gigabyte| Gigabyte", "\u00a0GB"],
      ["Sekunde+n", "Sek."], ["Millisekunde+n", "ms"], ["Minute+n", "Min."],
      ["Stunde+n", "Std.", "|h"], ["Tag+e", "Tg.", "T"], ["Meter", "m"],
      ["Kilometer", "km"], ["Zentimeter", "cm"], ["Gramm", "g"], ["Kilogramm", "kg"],
      ["Grad Celsius", "\u00b0C"], ["Grad Fahrenheit", "\u00b0F", "|\u00b0F"], ["Prozent", "\u00a0%"],
    ],
    fr: [
      ["\u00a0", "\u202f", ""],
      ["octet+", "o"], ["kilooctet+", "ko"], ["m\u00e9gaoctet+", "Mo"], ["gigaoctet+", "Go"],
      ["seconde+", "s"], ["milliseconde+", "ms"], [" minute+", "\u00a0min", "min"],
      ["heure+", "h"], ["jour+", "j"], ["m\u00e8tre+", "m"], ["kilom\u00e8tre+", "km"],
      ["centim\u00e8tre+", "cm"], ["gramme+", "g"], ["kilogramme+", "kg"],
      ["degr\u00e9+s Celsius", "\u00b0C"], ["degr\u00e9+s Fahrenheit", "\u00b0F"],
      [" pour cent", "\u00a0%", "\u00a0%"],
    ],
    ja: [
      [" ", " ", ""],
      ["\u30d0\u30a4\u30c8", "byte", "B"], ["\u30ad\u30ed\u30d0\u30a4\u30c8", "KB"],
      ["\u30e1\u30ac\u30d0\u30a4\u30c8", "MB"], ["\u30ae\u30ac\u30d0\u30a4\u30c8", "GB"],
      ["\u79d2", "\u79d2", "s"], ["\u30df\u30ea\u79d2", "ms"], ["\u5206", "\u5206", "m"],
      ["\u6642\u9593", "\u6642\u9593", "h"], ["\u65e5", "\u65e5", "d"],
      ["\u30e1\u30fc\u30c8\u30eb", "m"], ["\u30ad\u30ed\u30e1\u30fc\u30c8\u30eb", "km"],
      ["\u30bb\u30f3\u30c1\u30e1\u30fc\u30c8\u30eb", "cm"], ["\u30b0\u30e9\u30e0", "g"],
      ["\u30ad\u30ed\u30b0\u30e9\u30e0", "kg"], ["\u6442\u6c0f ~\u5ea6", "|\u00b0C", "\u00b0C"],
      ["\u83ef\u6c0f ~\u5ea6", "|\u00b0F", "\u00b0F"], ["\u30d1\u30fc\u30bb\u30f3\u30c8", "|%", "%"],
    ],
    zh: [
      ["", "", ""],
      ["\u5b57\u8282", " B", " B"], ["\u5343\u5b57\u8282", " kB", " kB"],
      ["\u5146\u5b57\u8282", " MB", " MB"], ["\u5409\u5b57\u8282", " GB", " GB"],
      ["\u79d2\u949f", "\u79d2"], ["\u6beb\u79d2", "\u6beb\u79d2", "ms"],
      ["\u5206\u949f", "\u5206\u949f"], ["\u5c0f\u65f6", "\u5c0f\u65f6"],
      ["\u5929", "\u5929"], ["\u7c73", "\u7c73"], ["\u516c\u91cc", "\u516c\u91cc"],
      ["\u5398\u7c73", "\u5398\u7c73"], ["\u514b", " g", "g"], ["\u5343\u514b", " kg", "kg"],
      ["\u6444\u6c0f\u5ea6", "\u00b0C"], ["\u534e\u6c0f\u5ea6", "\u00b0F"], ["%", "%"],
    ],
    es: [
      [" ", " ", ""],
      ["byte+", "B"], ["kilobyte+", "kB"], ["megabyte+", "MB"], ["gigabyte+", "GB"],
      ["segundo+", "s"], ["milisegundo+", "ms"], ["minuto+", "min"], ["hora+", "h"],
      ["d\u00eda+", "d"], ["metro+", "m"], ["kil\u00f3metro+", "km"], ["cent\u00edmetro+", "cm"],
      ["gramo+", "g"], ["kilogramo+", "kg"], ["grado+s Celsius", "\u00b0C"],
      ["grado+s Fahrenheit", "\u00b0F"], ["por ciento", "\u00a0%", "\u00a0%"],
    ],
  };

  install("NumberFormat", class NumberFormat {
    #locale;
    #locData;
    #numberingSystem;
    #style;
    #currency;
    #currencyDisplay;
    #currencySign;
    #unit;
    #unitDisplay;
    #notation;
    #compactDisplay;
    #useGrouping;
    #signDisplay;
    #digits;
    #format;

    static #enUnit(key) {
      const e = EN_UNITS[key];
      if (e === undefined) return undefined;
      if (typeof e === "string") return [key, `${key}s`, e, e, e, " "];
      const l1 = e[3] ?? key;
      return [l1, e[4] ?? `${l1}s`, e[0], e[2] ?? e[0], e[1] ?? e[0], e[5] ?? " "];
    }

    static #unitAffix(locale, unit, unitDisplay, pluralCat) {
      const perIdx = unit.indexOf("-per-");
      if (perIdx !== -1) {
        const numUnit = unit.slice(0, perIdx);
        const denUnit = unit.slice(perIdx + 5);
        const numEn = this.#enUnit(numUnit);
        const denEn = this.#enUnit(denUnit);
        if (numEn && denEn) {
          if (unitDisplay === "long") {
            return { pre: "", sep: " ", label: `${pluralCat === "one" ? numEn[0] : numEn[1]} per ${denEn[0]}` };
          }
          const sep = unitDisplay === "narrow" ? "" : " ";
          if (unit === "mile-per-hour") return { pre: "", sep, label: "mph" };
          const denShort = denUnit === "hour" ? "h" : denUnit === "second" ? "s" : denEn[2];
          return {
            pre: "",
            sep,
            label: `${unitDisplay === "narrow" ? numEn[4] : numEn[2]}/${unitDisplay === "narrow" ? denEn[4] : denShort}`,
          };
        }
      }
      const splitSep = (raw, defSep) => {
        if (raw[0] === "|") return { sep: "", label: raw.slice(1) };
        if (raw[0] === " " || raw[0] === "\u00a0" || raw[0] === "\u202f") {
          return { sep: raw[0], label: raw.slice(1) };
        }
        return { sep: defSep, label: raw };
      };
      const locTable = LOCALE_UNITS[localeParts(locale).lang];
      const uIdx = locTable ? LOCALE_UNIT_KEYS.indexOf(unit) : -1;
      if (uIdx !== -1) {
        const [seps] = locTable;
        const entry = locTable[uIdx + 1];
        if (unitDisplay === "long") {
          let raw = entry[0];
          let pre = "";
          const tilde = raw.indexOf("~");
          if (tilde !== -1) {
            pre = raw.slice(0, tilde);
            raw = raw.slice(tilde + 1);
          }
          return { pre, ...splitSep(inflect(raw, pluralCat), seps[0]) };
        }
        const isNarrow = unitDisplay === "narrow";
        return { pre: "", ...splitSep(isNarrow ? (entry[2] ?? entry[1]) : entry[1], seps[isNarrow ? 2 : 1]) };
      }
      const en = this.#enUnit(unit);
      if (en === undefined) return { pre: "", sep: " ", label: unit };
      if (unitDisplay === "long") return { pre: "", sep: " ", label: pluralCat === "one" ? en[0] : en[1] };
      if (unitDisplay === "short") return { pre: "", sep: en[5], label: pluralCat === "one" ? en[2] : en[3] };
      return { pre: "", sep: "", label: en[4] };
    }

    static #currencyText(locale, locData, currency, display, pluralCat) {
      if (display === "code") return currency;
      if (display === "narrowSymbol") return NARROW_CUR_SYMS[currency] ?? BASE_CUR_SYMS[currency] ?? currency;
      if (display === "name") {
        const entry = lookupLocale(LOCALE_CURRENCY_NAMES, locale, "")?.[currency];
        if (entry !== undefined) return inflect(entry, pluralCat);
        const raw = getDnData().currencies[currency];
        if (raw === undefined) return currency;
        const parts = raw.split(" ");
        const lastIdx = parts.length - 1;
        const lower = parts[lastIdx].toLowerCase();
        parts[lastIdx] = pluralCat !== "one" && !INVARIANT_CURRENCY_NOUNS.has(lower)
          ? (IRREGULAR_CURRENCY_PLURALS[lower] ?? (lower.endsWith("s") ? lower : `${lower}s`))
          : lower;
        return parts.join(" ");
      }
      return locData.curSym[currency] ?? BASE_CUR_SYMS[currency] ?? currency;
    }

    #groupInt(intDigits) {
      const len = intDigits.length;
      const ug = this.#useGrouping;
      const minDigits = ug === false ? Infinity : ug === "always" ? 4 : ug === "min2" ? 5 : this.#locData.minGrp === 2 ? 5 : 4;
      if (len < minDigits) return [{ type: "integer", value: intDigits }];
      const first = len % 3 || 3;
      const parts = [{ type: "integer", value: intDigits.slice(0, first) }];
      for (let i = first; i < len; i += 3) {
        parts.push({ type: "group", value: this.#locData.grp }, { type: "integer", value: intDigits.slice(i, i + 3) });
      }
      return parts;
    }

    #fmtParts(dec) {
      const locData = this.#locData;
      const style = this.#style;
      const notation = this.#notation;
      const sd = this.#signDisplay;
      const lang = localeParts(this.#locale).lang;
      const signOf = (neg, isZero, isNan) => {
        if (sd === "never") return 0;
        if (isNan) return sd === "always" ? 1 : 0;
        if (sd === "always") return neg ? -1 : 1;
        if (sd === "exceptZero") return isZero ? 0 : (neg ? -1 : 1);
        if (sd === "negative") return (neg && !isZero) ? -1 : 0;
        return neg ? -1 : 0;
      };

      let coreParts;
      let signKind;
      let pluralCat = "other";

      if (dec.kind === "nan") {
        signKind = signOf(false, false, true);
        coreParts = [{ type: "nan", value: locData.nan }];
      } else if (dec.kind === "infinity") {
        signKind = signOf(dec.negative, false, false);
        coreParts = [{ type: "infinity", value: "\u221e" }];
      } else {
        const scaled = style === "percent" && dec.digits !== "0" ? { ...dec, mag: dec.mag + 2 } : dec;
        let formatted;
        if (notation === "scientific" || notation === "engineering") {
          let exponent = 0;
          if (scaled.digits === "0") {
            formatted = fmtNumeric(this.#digits, scaled);
          } else {
            const step = notation === "engineering" ? 3 : 1;
            exponent = notation === "engineering" ? Math.floor(scaled.mag / 3) * 3 : scaled.mag;
            formatted = fmtNumeric(this.#digits, { ...scaled, mag: scaled.mag - exponent });
            if (!formatted.isZero && formatted.mag >= step) {
              exponent += step;
              formatted = fmtNumeric(this.#digits, { ...scaled, mag: scaled.mag - exponent });
            }
          }
          signKind = signOf(scaled.negative, formatted.isZero, false);
          coreParts = [{ type: "integer", value: formatted.intDigits }];
          if (formatted.fracDigits.length > 0) {
            coreParts.push({ type: "decimal", value: locData.dec }, { type: "fraction", value: formatted.fracDigits });
          }
          coreParts.push({ type: "exponentSeparator", value: "E" });
          if (exponent < 0) coreParts.push({ type: "exponentMinusSign", value: locData.minus });
          coreParts.push({ type: "exponentInteger", value: String(Math.abs(exponent)) });
        } else if (notation === "compact") {
          const res = fmtCompactNum(this.#digits, locData, this.#compactDisplay, scaled);
          formatted = res.formatted;
          const tier = res.tier;
          signKind = signOf(scaled.negative, formatted.isZero, false);
          pluralCat = selectPlural(lang, "cardinal", formatted.intDigits, formatted.fracDigits, 0);
          const omitNum = Boolean(
            tier && tier[3] && formatted.intDigits === "1" && formatted.fracDigits === "" &&
            (tier[3] === true || !scaled.negative),
          );
          if (omitNum) {
            coreParts = [];
          } else {
            coreParts = this.#groupInt(formatted.intDigits);
            if (formatted.fracDigits.length > 0) {
              coreParts.push({ type: "decimal", value: locData.dec }, { type: "fraction", value: formatted.fracDigits });
            }
          }
          if (tier) {
            const spec = tier[2];
            const label = omitNum && spec.exact1 !== undefined ? spec.exact1 : inflect(spec, pluralCat);
            if (!omitNum && tier[1] !== "") coreParts.push({ type: "literal", value: tier[1] });
            coreParts.push({ type: "compact", value: label });
          }
        } else {
          formatted = fmtNumeric(this.#digits, scaled);
          signKind = signOf(scaled.negative, formatted.isZero, false);
          coreParts = this.#groupInt(formatted.intDigits);
          if (formatted.fracDigits.length > 0) {
            coreParts.push({ type: "decimal", value: locData.dec }, { type: "fraction", value: formatted.fracDigits });
          }
        }
        if (notation !== "compact") {
          pluralCat = selectPlural(lang, "cardinal", formatted.intDigits, formatted.fracDigits, 0);
        }
      }

      const signPart = signKind < 0
        ? { type: "minusSign", value: locData.minus }
        : signKind > 0
        ? { type: "plusSign", value: "+" }
        : null;

      if (style === "decimal") return signPart ? [signPart, ...coreParts] : coreParts;

      const out = [];
      if (style === "percent") {
        const [pctPre, pctPost] = locData.pct;
        if (signPart) out.push(signPart);
        if (pctPre !== "") out.push({ type: "percentSign", value: pctPre });
        out.push(...coreParts);
        if (pctPost !== "") {
          if (pctPost.length > 1) out.push({ type: "literal", value: pctPost.slice(0, -1) });
          out.push({ type: "percentSign", value: pctPost.slice(-1) });
        }
        return out;
      }
      if (style === "unit") {
        const { pre, sep, label } = NumberFormat.#unitAffix(this.#locale, this.#unit, this.#unitDisplay, pluralCat);
        if (pre !== "") {
          out.push({ type: "unit", value: pre.trimEnd() });
          if (pre.endsWith(" ")) out.push({ type: "literal", value: " " });
        }
        if (signPart) out.push(signPart);
        out.push(...coreParts);
        if (sep !== "") out.push({ type: "literal", value: sep });
        out.push({ type: "unit", value: label });
        return out;
      }

      const curText = NumberFormat.#currencyText(this.#locale, locData, this.#currency, this.#currencyDisplay, pluralCat);
      const curPart = { type: "currency", value: curText };
      const needsSpace = (text) => /[A-Za-z\u4e00-\u9fff]$/.test(text);
      if (this.#currencyDisplay === "name") {
        if (signPart) out.push(signPart);
        if (locData.nameWithSym) {
          const symText = NumberFormat.#currencyText(this.#locale, locData, this.#currency, "symbol", pluralCat);
          out.push({ type: "currency", value: symText });
          if (needsSpace(symText)) out.push({ type: "literal", value: "\u00a0" });
        }
        out.push(...coreParts);
        if (locData.nameSpace !== "") out.push({ type: "literal", value: locData.nameSpace });
        out.push(curPart);
        return out;
      }

      const useAcc = signKind < 0 && this.#currencySign === "accounting" && locData.acc;
      if (locData.curPos === "post") {
        if (useAcc) out.push({ type: "literal", value: "(" });
        else if (signPart) out.push(signPart);
        out.push(...coreParts);
        if (locData.curSpace !== "") out.push({ type: "literal", value: locData.curSpace });
        out.push(curPart);
        if (useAcc) out.push({ type: "literal", value: ")" });
        return out;
      }
      const preSpace = locData.curSpace !== "" ? locData.curSpace : (needsSpace(curText) ? "\u00a0" : "");
      if (useAcc) out.push({ type: "literal", value: "(" });
      else if (locData.curNeg !== "curSign" && signPart) out.push(signPart);
      out.push(curPart);
      if (preSpace !== "") out.push({ type: "literal", value: preSpace });
      if (!useAcc && locData.curNeg === "curSign" && signPart) out.push(signPart);
      out.push(...coreParts);
      if (useAcc) out.push({ type: "literal", value: ")" });
      return out;
    }

    #fmtRange(start, end) {
      const locData = this.#locData;
      if (start === undefined) throw new TypeError("Invalid start : undefined");
      if (end === undefined) throw new TypeError("Invalid end : undefined");
      const sDec = toMathVal(start);
      if (sDec.kind === "nan") throw new RangeError("Invalid start : NaN");
      const eDec = toMathVal(end);
      if (eDec.kind === "nan") throw new RangeError("Invalid end : NaN");

      const startParts = this.#fmtParts(sDec);
      const endParts = this.#fmtParts(eDec);
      if (sameParts(startParts, endParts)) {
        return [
          { type: "approximatelySign", value: locData.approx, source: "shared" },
          ...startParts.map((p) => ({ type: p.type, value: p.value, source: "shared" })),
        ];
      }

      const isNum = (t) => t === "integer" || t === "group" || t === "decimal" || t === "fraction";
      let sSlice = startParts;
      let eSlice = endParts;
      let sharedPre = [];
      let sharedPost = [];
      if (locData.rangeCollapse === "post" && this.#style !== "decimal") {
        let tail = 0;
        while (tail < sSlice.length && tail < eSlice.length) {
          const sp = sSlice[sSlice.length - 1 - tail];
          const ep = eSlice[eSlice.length - 1 - tail];
          if (sp.type === ep.type && sp.value === ep.value && !isNum(sp.type) &&
              sp.type !== "minusSign" && sp.type !== "plusSign" && sp.type !== "infinity") {
            tail += 1;
          } else break;
        }
        if (tail > 0) {
          sharedPost = sSlice.slice(sSlice.length - tail);
          sSlice = sSlice.slice(0, sSlice.length - tail);
          eSlice = eSlice.slice(0, eSlice.length - tail);
        }
      } else if (locData.rangeCollapse === "pre" && this.#style === "currency" && this.#currencyDisplay !== "name") {
        let head = 0;
        while (head < sSlice.length && head < eSlice.length) {
          const sp = sSlice[head];
          const ep = eSlice[head];
          if (sp.type === ep.type && sp.value === ep.value && (sp.type === "currency" || sp.type === "literal")) head += 1;
          else break;
        }
        if (head > 0) {
          sharedPre = sSlice.slice(0, head);
          sSlice = sSlice.slice(head);
          eSlice = eSlice.slice(head);
        }
      }

      const pure = (parts) => parts.length > 0 && isNum(parts[0].type) && isNum(parts[parts.length - 1].type);
      const sep = pure(sSlice) && pure(eSlice) ? locData.range : ` ${locData.range} `;
      const out = [];
      for (const [arr, src] of [[sharedPre, "shared"], [sSlice, "startRange"], [[{ type: "literal", value: sep }], "shared"], [eSlice, "endRange"], [sharedPost, "shared"]]) {
        for (const p of arr) out.push({ type: p.type, value: p.value, source: src });
      }
      return out;
    }

    constructor(locales, options) {
      const matched = matchLocale(NUMBER_SUPPORTED_LOCALES, locales);
      const locale = matched?.base ?? "en-US";
      const source = coerceOpts(options);
      const nf = "Intl.NumberFormat";
      readEnum(source, "localeMatcher", MATCHER, "best fit", nf);
      const numberingSystem = resolveNu(matched, source);
      const style = readEnum(source, "style", "decimal percent currency unit".split(" "), "decimal", nf);

      let currency;
      if (source.currency !== undefined) {
        const text = toStr(source.currency);
        if (!/^[A-Za-z]{3}$/.test(text)) throw new RangeError(`Invalid currency code : ${text}`);
        currency = text.toUpperCase();
      }
      if (style === "currency" && currency === undefined) {
        throw new TypeError("Currency code is required with currency style.");
      }
      const currencyDisplay = readEnum(source, "currencyDisplay", "code symbol narrowSymbol name".split(" "), "symbol", nf);
      const currencySign = readEnum(source, "currencySign", ["standard", "accounting"], "standard", nf);

      let unit;
      if (source.unit !== undefined) {
        const text = toStr(source.unit);
        const sep = text.indexOf("-per-");
        const valid = SANCTIONED_UNITS_SET.has(text) || (
          sep !== -1 && text.indexOf("-per-", sep + 5) === -1 &&
          SANCTIONED_UNITS_SET.has(text.slice(0, sep)) &&
          SANCTIONED_UNITS_SET.has(text.slice(sep + 5))
        );
        if (!valid) throw new RangeError(`Invalid unit argument for Intl.NumberFormat() '${text}'`);
        if (style === "unit") unit = text;
      } else if (style === "unit") {
        throw new TypeError("Invalid unit argument for Intl.NumberFormat() ''");
      }
      const unitDisplay = readEnum(source, "unitDisplay", LSN, "short", nf);
      const notation = readEnum(source, "notation", "standard scientific engineering compact".split(" "), "standard", nf);

      const cDigits = style === "currency" && notation === "standard"
        ? (CURRENCY_DIGITS_0.has(currency) ? 0 : CURRENCY_DIGITS_3.has(currency) ? 3 : 2)
        : undefined;
      const digits = resolveDigits(source, cDigits ?? 0, cDigits ?? (style === "percent" ? 0 : 3), notation, nf);
      const compactDisplay = readEnum(source, "compactDisplay", ["short", "long"], "short", nf);

      const defGrp = notation === "compact" ? "min2" : "auto";
      const rawGrp = source.useGrouping;
      let useGrouping;
      if (rawGrp === undefined) useGrouping = defGrp;
      else if (rawGrp === true) useGrouping = "always";
      else if (!rawGrp) useGrouping = false;
      else {
        const text = toStr(rawGrp);
        if (text === "true" || text === "false") useGrouping = defGrp;
        else if (text === "auto" || text === "always" || text === "min2") useGrouping = text;
        else throw new RangeError(`Value ${text} out of range for ${nf} options property useGrouping`);
      }
      const signDisplay = readEnum(source, "signDisplay", "auto never always exceptZero negative".split(" "), "auto", nf);

      this.#locale = locale;
      this.#locData = lookupLocale(NUMBER_LOCALES, locale, "en");
      this.#numberingSystem = numberingSystem;
      this.#style = style;
      this.#currency = style === "currency" ? currency : undefined;
      this.#currencyDisplay = style === "currency" ? currencyDisplay : undefined;
      this.#currencySign = style === "currency" ? currencySign : undefined;
      this.#unit = style === "unit" ? unit : undefined;
      this.#unitDisplay = style === "unit" ? unitDisplay : undefined;
      this.#notation = notation;
      this.#compactDisplay = notation === "compact" ? compactDisplay : undefined;
      this.#useGrouping = useGrouping;
      this.#signDisplay = signDisplay;
      this.#digits = digits;
    }

    get [Symbol.toStringTag]() { return "Intl.NumberFormat"; }

    get format() {
      if (this.#format === undefined) {
        const bound = (value) => joinParts(this.#fmtParts(toMathVal(value)));
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#format = bound;
      }
      return this.#format;
    }

    formatToParts(value) { return this.#fmtParts(toMathVal(value)); }
    formatRange(start, end) { return joinParts(this.#fmtRange(start, end)); }
    formatRangeToParts(start, end) { return this.#fmtRange(start, end); }

    resolvedOptions() {
      const d = this.#digits;
      const result = { locale: this.#locale, numberingSystem: this.#numberingSystem, style: this.#style };
      if (this.#style === "currency") {
        result.currency = this.#currency;
        result.currencyDisplay = this.#currencyDisplay;
        result.currencySign = this.#currencySign;
      }
      if (this.#style === "unit") {
        result.unit = this.#unit;
        result.unitDisplay = this.#unitDisplay;
      }
      result.minimumIntegerDigits = d.minInt;
      if (d.minFrac !== undefined) {
        result.minimumFractionDigits = d.minFrac;
        result.maximumFractionDigits = d.maxFrac;
      }
      if (d.minSig !== undefined) {
        result.minimumSignificantDigits = d.minSig;
        result.maximumSignificantDigits = d.maxSig;
      }
      result.useGrouping = this.#useGrouping;
      result.notation = this.#notation;
      if (this.#notation === "compact") result.compactDisplay = this.#compactDisplay;
      result.signDisplay = this.#signDisplay;
      result.roundingIncrement = d.roundingIncrement;
      result.roundingMode = d.roundingMode;
      result.roundingPriority = d.roundingPriority;
      result.trailingZeroDisplay = d.trailingZeroDisplay;
      return result;
    }
  }, true, NUMBER_SUPPORTED_LOCALES);

  const COLLATOR_COLLATIONS = new Set(["emoji", "eor"]);
  const COLLATOR_USAGE = ["sort", "search"];
  const COLLATOR_SENSITIVITY = ["base", "accent", "case", "variant"];
  const COLLATOR_CASE_FIRST = ["upper", "lower", "false"];

  // DUCET / UCA-aligned collation weights for English/Latin and general Unicode.
  // Primary weight classes: control < whitespace < punctuation < symbol < digit < Latin < other.
  const COLL_BASE_SEC = 1;
  const COLL_NUM_PRIMARY = 0x00400000;
  const COLL_ASCII_WS = "\t\n\x0b\x0c\r ";
  const COLL_ASCII_PUNCT = "_-,;:!?.'\"()[]{}@*/\\&#%";
  const COLL_ASCII_SYM = "`^+<=>|~$";
  const COLL_MARK_ORDER = [
    0x0301, 0x0300, 0x0306, 0x0302, 0x030c, 0x030a, 0x0308, 0x030b,
    0x0303, 0x0307, 0x0327, 0x0328, 0x0304, 0x0323, 0x0331,
  ];
  const COLL_MARK_WEIGHT = new Map(COLL_MARK_ORDER.map((cp, idx) => [cp, idx + 2]));
  // Non-NFD Latin letters & expansions: [baseLetters, secondaryMark, isUpper].
  // Secondary mark weights sit above common combining diacritics (500+) so e.g.
  // "ae" < "áe" < "æ" < "af", "o" < "ø" < "p", "l" < "ł" < "m", "ss" < "ß" < "st".
  const COLL_LATIN_SPECIAL = new Map([
    [0x00e6, ["ae", 501, false]], [0x00c6, ["ae", 501, true]],   // æ Æ
    [0x0153, ["oe", 502, false]], [0x0152, ["oe", 502, true]],   // œ Œ
    [0x00df, ["ss", 503, false]], [0x1e9e, ["ss", 503, true]],   // ß ẞ
    [0x00fe, ["th", 504, false]], [0x00de, ["th", 504, true]],   // þ Þ
    [0x0133, ["ij", 505, false]], [0x0132, ["ij", 505, true]],   // ĳ Ĳ
    [0x00f8, ["o", 510, false]],  [0x00d8, ["o", 510, true]],    // ø Ø
    [0x0142, ["l", 511, false]],  [0x0141, ["l", 511, true]],    // ł Ł
    [0x0111, ["d", 512, false]],  [0x0110, ["d", 512, true]],    // đ Đ
    [0x00f0, ["d", 513, false]],  [0x00d0, ["d", 513, true]],    // ð Ð
    [0x0127, ["h", 514, false]],  [0x0126, ["h", 514, true]],    // ħ Ħ
    [0x0167, ["t", 515, false]],  [0x0166, ["t", 515, true]],    // ŧ Ŧ
    [0x0131, ["i", 516, false]],                                  // ı
    [0x014b, ["n", 517, false]],  [0x014a, ["n", 517, true]],    // ŋ Ŋ
    [0x017f, ["s", 518, false]],                                  // ſ
    [0x0138, ["k", 519, false]],                                  // ĸ
    [0xfb00, ["ff", 520, false]], [0xfb01, ["fi", 521, false]],
    [0xfb02, ["fl", 522, false]], [0xfb03, ["ffi", 523, false]],
    [0xfb04, ["ffl", 524, false]],
  ]);
  const RE_COLL_MARK = /^\p{M}$/u;
  const RE_COLL_PUNCT = /^\p{P}$/u;
  const RE_COLL_SPACE = /^\s$/u;
  const RE_COLL_SYMBOL = /^\p{S}$/u;

  const parseUnicodeExt = (tag) => {
    const out = Object.create(null);
    if (!tag) return out;
    const parts = tag.full.split("-");
    const uIdx = parts.indexOf("u");
    if (uIdx === -1) return out;
    let i = uIdx + 1;
    // Skip attributes (3-8 chars before first 2-char key).
    while (i < parts.length && parts[i].length > 2) i += 1;
    while (i < parts.length && parts[i].length === 2) {
      const key = parts[i++];
      const vals = [];
      while (i < parts.length && parts[i].length > 2) vals.push(parts[i++]);
      if (out[key] === undefined) out[key] = vals.join("-");
    }
    return out;
  };

  const buildCollationKeys = (text, numeric, ignorePunctuation, upperFirst) => {
    const nfd = text.normalize("NFD");
    const prim = [];
    const sec = [];
    const tert = [];
    const lowerW = upperFirst ? 2 : 1;
    const upperW = upperFirst ? 1 : 2;
    const len = nfd.length;

    for (let i = 0; i < len;) {
      const cp = nfd.codePointAt(i);
      const step = cp > 0xffff ? 2 : 1;

      // Numeric collation: coalesce contiguous ASCII digit runs into one numeric element.
      if (numeric && cp >= 0x30 && cp <= 0x39) {
        let j = i + 1;
        while (j < len) {
          const d = nfd.charCodeAt(j);
          if (d < 0x30 || d > 0x39) break;
          j += 1;
        }
        let k = i;
        while (k < j - 1 && nfd.charCodeAt(k) === 0x30) k += 1;
        prim.push(nfd.slice(k, j));
        sec.push(COLL_BASE_SEC);
        tert.push(0);
        i = j;
        continue;
      }

      i += step;

      // ASCII fast path.
      if (cp < 0x80) {
        if (cp >= 0x61 && cp <= 0x7a) {
          prim.push(0x00500000 + (cp - 0x61));
          sec.push(COLL_BASE_SEC);
          tert.push(lowerW);
        } else if (cp >= 0x41 && cp <= 0x5a) {
          prim.push(0x00500000 + (cp - 0x41));
          sec.push(COLL_BASE_SEC);
          tert.push(upperW);
        } else if (cp >= 0x30 && cp <= 0x39) {
          prim.push(COLL_NUM_PRIMARY + (cp - 0x30));
          sec.push(COLL_BASE_SEC);
          tert.push(0);
        } else {
          const ch = String.fromCharCode(cp);
          const wsIdx = COLL_ASCII_WS.indexOf(ch);
          if (wsIdx !== -1) {
            if (!ignorePunctuation) {
              prim.push(0x00100000 + wsIdx);
              sec.push(COLL_BASE_SEC);
              tert.push(0);
            }
          } else {
            const pIdx = COLL_ASCII_PUNCT.indexOf(ch);
            if (pIdx !== -1) {
              if (!ignorePunctuation) {
                prim.push(0x00200000 + pIdx);
                sec.push(COLL_BASE_SEC);
                tert.push(0);
              }
            } else {
              const sIdx = COLL_ASCII_SYM.indexOf(ch);
              if (sIdx !== -1) {
                prim.push(0x00300000 + sIdx);
                sec.push(COLL_BASE_SEC);
                tert.push(0);
              } else {
                prim.push(0x00010000 + cp);
                sec.push(COLL_BASE_SEC);
                tert.push(0);
              }
            }
          }
        }
        continue;
      }

      // Non-NFD special Latin letters and expansions.
      const special = COLL_LATIN_SPECIAL.get(cp);
      if (special !== undefined) {
        const [letters, mark, isUpper] = special;
        const caseW = isUpper ? upperW : lowerW;
        for (let k = 0; k < letters.length; k += 1) {
          prim.push(0x00500000 + (letters.charCodeAt(k) - 0x61));
          sec.push(COLL_BASE_SEC);
          if (k === 0) sec.push(mark);
          tert.push(caseW);
        }
        continue;
      }

      const ch = String.fromCodePoint(cp);

      // Combining marks contribute only to secondary weights.
      if (RE_COLL_MARK.test(ch)) {
        sec.push(COLL_MARK_WEIGHT.get(cp) ?? (0x1000 + cp));
        continue;
      }

      if (RE_COLL_SPACE.test(ch)) {
        if (!ignorePunctuation) {
          prim.push(0x00100100 + cp);
          sec.push(COLL_BASE_SEC);
          tert.push(0);
        }
        continue;
      }

      if (RE_COLL_PUNCT.test(ch)) {
        if (!ignorePunctuation) {
          prim.push(0x00200100 + cp);
          sec.push(COLL_BASE_SEC);
          tert.push(0);
        }
        continue;
      }

      if (RE_COLL_SYMBOL.test(ch)) {
        prim.push(0x00300100 + cp);
        sec.push(COLL_BASE_SEC);
        tert.push(0);
        continue;
      }

      // General Unicode letter / ideograph / other script (case-folded primary).
      const lower = ch.toLowerCase();
      const upper = ch.toUpperCase();
      const lowerCp = lower.codePointAt(0);
      const isUpper = ch !== lower;
      const isLower = !isUpper && ch !== upper;
      prim.push(
        lowerCp >= 0x61 && lowerCp <= 0x7a
          ? 0x00500000 + (lowerCp - 0x61)
          : 0x00600000 + lowerCp,
      );
      sec.push(COLL_BASE_SEC);
      tert.push(isUpper ? upperW : isLower ? lowerW : 0);
    }

    return { prim, sec, tert };
  };

  const comparePrimary = (left, right) => {
    const count = Math.min(left.length, right.length);
    for (let i = 0; i < count; i += 1) {
      const a = left[i];
      const b = right[i];
      if (a === b) continue;
      const aNum = typeof a === "string";
      const bNum = typeof b === "string";
      if (aNum && bNum) {
        if (a.length !== b.length) return a.length < b.length ? -1 : 1;
        return a < b ? -1 : 1;
      }
      const av = aNum ? COLL_NUM_PRIMARY : a;
      const bv = bNum ? COLL_NUM_PRIMARY : b;
      if (av !== bv) return av < bv ? -1 : 1;
    }
    return left.length < right.length ? -1 : left.length > right.length ? 1 : 0;
  };

  const compareLevel = (left, right) => {
    const count = Math.min(left.length, right.length);
    for (let i = 0; i < count; i += 1) {
      if (left[i] !== right[i]) return left[i] < right[i] ? -1 : 1;
    }
    return left.length < right.length ? -1 : left.length > right.length ? 1 : 0;
  };

  install("Collator", class Collator {
    #locale;
    #usage;
    #sensitivity;
    #ignorePunctuation;
    #collation;
    #numeric;
    #caseFirst;
    #compare;

    constructor(locales, options) {
      const matched = matchLocale(EN_LOCALES, locales);
      const baseLocale = matched?.base ?? "en-US";
      const uExt = parseUnicodeExt(matched);
      const source = coerceOpts(options);
      this.#usage = readEnum(source, "usage", COLLATOR_USAGE, "sort", "Intl.Collator");
      readEnum(source, "localeMatcher", MATCHER, "best fit", "Intl.Collator");

      // Collation option overrides -u-co; "search" usage always resolves to "default".
      const extParts = [];
      let extCo;
      if (this.#usage === "sort" && uExt.co !== undefined &&
          uExt.co !== "standard" && uExt.co !== "search" &&
          COLLATOR_COLLATIONS.has(uExt.co)) {
        extCo = uExt.co;
      }
      const optCo = source.collation !== undefined
        ? readUnicodeType(source.collation, "collation", COLLATOR_COLLATIONS, "default")
        : undefined;
      if (this.#usage === "search") {
        this.#collation = "default";
      } else if (optCo !== undefined) {
        this.#collation = optCo;
      } else if (extCo !== undefined) {
        this.#collation = extCo;
        extParts.push(`co-${extCo}`);
      } else {
        this.#collation = "default";
      }

      // Numeric option overrides -u-kn.
      const extKn = uExt.kn === "" || uExt.kn === "true"
        ? true
        : uExt.kn === "false"
          ? false
          : undefined;
      if (source.numeric !== undefined) {
        this.#numeric = Boolean(source.numeric);
      } else if (extKn !== undefined) {
        this.#numeric = extKn;
        extParts.push(extKn ? "kn" : "kn-false");
      } else {
        this.#numeric = false;
      }

      // caseFirst option overrides -u-kf.
      const extKf = COLLATOR_CASE_FIRST.includes(uExt.kf) ? uExt.kf : undefined;
      if (source.caseFirst !== undefined) {
        this.#caseFirst = readEnum(source, "caseFirst", COLLATOR_CASE_FIRST, "false", "Intl.Collator");
      } else if (extKf !== undefined) {
        this.#caseFirst = extKf;
        extParts.push(`kf-${extKf}`);
      } else {
        this.#caseFirst = "false";
      }

      extParts.sort();
      this.#locale = extParts.length > 0 ? `${baseLocale}-u-${extParts.join("-")}` : baseLocale;
      this.#sensitivity = readEnum(source, "sensitivity", COLLATOR_SENSITIVITY, "variant", "Intl.Collator");
      this.#ignorePunctuation = Boolean(source.ignorePunctuation);
    }

    #compareStrings(left, right) {
      if (left === right) return 0;
      const upperFirst = this.#caseFirst === "upper";
      const a = buildCollationKeys(left, this.#numeric, this.#ignorePunctuation, upperFirst);
      const b = buildCollationKeys(right, this.#numeric, this.#ignorePunctuation, upperFirst);
      const pDiff = comparePrimary(a.prim, b.prim);
      if (pDiff !== 0) return pDiff;
      const sens = this.#sensitivity;
      if (sens === "base") return 0;
      if (sens === "accent" || sens === "variant") {
        const sDiff = compareLevel(a.sec, b.sec);
        if (sDiff !== 0) return sDiff;
      }
      if (sens === "case" || sens === "variant") {
        const tDiff = compareLevel(a.tert, b.tert);
        if (tDiff !== 0) return tDiff;
      }
      return 0;
    }

    get compare() {
      if (this.#compare === undefined) {
        const bound = (left, right) => this.#compareStrings(toStr(left), toStr(right));
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#compare = bound;
      }
      return this.#compare;
    }

    resolvedOptions() {
      return {
        locale: this.#locale,
        usage: this.#usage,
        sensitivity: this.#sensitivity,
        ignorePunctuation: this.#ignorePunctuation,
        collation: this.#collation,
        numeric: this.#numeric,
        caseFirst: this.#caseFirst,
      };
    }
  }, true, EN_LOCALES);

  // CLDR 48.0 cardinal & ordinal plural rules covering major language families.
  const PLURAL_SUPPORTED_LOCALES = new Set(
    "en de nl sv nb no da es it pt fr ja zh ko vi th id ru uk pl cs sk ar he tr hi".split(" "),
  );
  const PLURAL_CARDINAL_CATS = { ar: "zero one two few many other".split(" "), he: "one two other".split(" ") };
  for (const l of "es it pt fr".split(" ")) PLURAL_CARDINAL_CATS[l] = "one many other".split(" ");
  for (const l of "ja zh ko vi th id".split(" ")) PLURAL_CARDINAL_CATS[l] = ["other"];
  for (const l of "ru uk pl cs sk".split(" ")) PLURAL_CARDINAL_CATS[l] = "one few many other".split(" ");
  const PLURAL_ORDINAL_CATS = {
    en: "one two few other".split(" "), sv: ["one", "other"], fr: ["one", "other"],
    vi: ["one", "other"], it: ["many", "other"], uk: ["few", "other"],
    hi: "one two few many other".split(" "),
  };

  const selectPlural = (lang, type, intDigits, fracDigits, compactExp) => {
    const c = compactExp || 0;
    let effInt = intDigits;
    let effFrac = fracDigits;
    if (c > 0) {
      if (effFrac.length >= c) {
        effInt += effFrac.slice(0, c);
        effFrac = effFrac.slice(c);
      } else {
        effInt += effFrac + "0".repeat(c - effFrac.length);
        effFrac = "";
      }
    }
    const isInt = effFrac.length === 0;
    const iBig = BigInt(effInt);
    const isExactInt = effFrac.replace(/0+$/, "").length === 0;
    const i10 = Number(iBig % 10n);
    const i100 = Number(iBig % 100n);

    if (type === "ordinal") {
      if (!isExactInt) return "other";
      switch (lang) {
        case "en":
          return i10 === 1 && i100 !== 11 ? "one" : i10 === 2 && i100 !== 12 ? "two" : i10 === 3 && i100 !== 13 ? "few" : "other";
        case "sv":
          return (i10 === 1 || i10 === 2) && i100 !== 11 && i100 !== 12 ? "one" : "other";
        case "fr": case "vi": return iBig === 1n ? "one" : "other";
        case "it": return iBig === 11n || iBig === 8n || iBig === 80n || iBig === 800n ? "many" : "other";
        case "uk": return i10 === 3 && i100 !== 13 ? "few" : "other";
        case "hi":
          return iBig === 1n ? "one" : (iBig === 2n || iBig === 3n) ? "two" : iBig === 4n ? "few" : iBig === 6n ? "many" : "other";
        default: return "other";
      }
    }

    const rMany = (c === 0 && iBig !== 0n && iBig % 1000000n === 0n && isInt) || c < 0 || c > 5;
    switch (lang) {
      case "ja": case "zh": case "ko": case "vi": case "th": case "id": return "other";
      case "da": return (iBig === 1n && isExactInt) || (!isExactInt && (iBig === 0n || iBig === 1n)) ? "one" : "other";
      case "es": return iBig === 1n && isExactInt ? "one" : rMany ? "many" : "other";
      case "it": return iBig === 1n && isInt ? "one" : rMany ? "many" : "other";
      case "pt": case "fr": return iBig === 0n || iBig === 1n ? "one" : rMany ? "many" : "other";
      case "ru": case "uk":
        if (isInt) {
          if (i10 === 1 && i100 !== 11) return "one";
          if (i10 >= 2 && i10 <= 4 && (i100 < 12 || i100 > 14)) return "few";
          if (i10 === 0 || (i10 >= 5 && i10 <= 9) || (i100 >= 11 && i100 <= 14)) return "many";
        }
        return "other";
      case "pl":
        if (isInt) {
          if (iBig === 1n) return "one";
          if (i10 >= 2 && i10 <= 4 && (i100 < 12 || i100 > 14)) return "few";
          if ((iBig !== 1n && (i10 === 0 || i10 === 1)) ||
              (i10 >= 5 && i10 <= 9) || (i100 >= 12 && i100 <= 14)) return "many";
        }
        return "other";
      case "cs": case "sk": return isInt ? (iBig === 1n ? "one" : (iBig >= 2n && iBig <= 4n ? "few" : "other")) : "many";
      case "ar":
        if (!isExactInt) return "other";
        if (iBig === 0n) return "zero";
        if (iBig === 1n) return "one";
        if (iBig === 2n) return "two";
        return i100 >= 3 && i100 <= 10 ? "few" : (i100 >= 11 && i100 <= 99 ? "many" : "other");
      case "he": return (iBig === 1n && isInt) || (iBig === 0n && !isInt) ? "one" : (iBig === 2n && isInt ? "two" : "other");
      case "tr": return iBig === 1n && isExactInt ? "one" : "other";
      case "hi": return iBig === 0n || (iBig === 1n && isExactInt) ? "one" : "other";
      default: return iBig === 1n && isInt ? "one" : "other";
    }
  };

  install("PluralRules", class PluralRules {
    #locale;
    #lang;
    #type;
    #notation;
    #compactDisplay;
    #digits;

    constructor(locales, options) {
      this.#locale = resolveSupportedLocale(PLURAL_SUPPORTED_LOCALES, locales);
      this.#lang = localeParts(this.#locale).lang;
      const source = coerceOpts(options);
      const pr = "Intl.PluralRules";
      readEnum(source, "localeMatcher", MATCHER, "best fit", pr);
      this.#type = readEnum(source, "type", ["cardinal", "ordinal"], "cardinal", pr);
      this.#notation = readEnum(source, "notation", "standard scientific engineering compact".split(" "), "standard", pr);
      const compactDisplay = readEnum(source, "compactDisplay", ["short", "long"], "short", pr);
      if (this.#notation === "compact") this.#compactDisplay = compactDisplay;
      this.#digits = resolveDigits(source, 0, 3, this.#notation, pr);
    }

    get [Symbol.toStringTag]() { return "Intl.PluralRules"; }

    select(value) {
      const num = +value;
      if (!Number.isFinite(num)) return "other";
      const dec = toMathVal(num);
      let compactExp = 0;
      let formatted;
      if (this.#notation === "compact" && dec.digits !== "0") {
        const res = fmtCompactNum(this.#digits, lookupLocale(NUMBER_LOCALES, this.#locale, "en"), this.#compactDisplay, dec);
        formatted = res.formatted;
        compactExp = res.divExp;
      } else {
        formatted = fmtNumeric(this.#digits, dec);
      }
      return selectPlural(this.#lang, this.#type, formatted.intDigits, formatted.fracDigits, compactExp);
    }

    selectRange(start, end) {
      const lang = this.#lang;
      if (start === undefined) throw new TypeError("Invalid startRange : undefined");
      if (end === undefined) throw new TypeError("Invalid endRange : undefined");
      const s = +start;
      const e = +end;
      if (Number.isNaN(s)) throw new RangeError("Invalid startRange : NaN");
      if (Number.isNaN(e)) throw new RangeError("Invalid endRange : NaN");
      const c1 = this.select(s);
      const c2 = this.select(e);
      if (this.#type === "ordinal") return c2;
      switch (lang) {
        case "en": case "sv": case "nb": case "no":
          return c2 === "one" && (c1 === "one" || c1 === "other") ? "other" : c2;
        case "de": case "nl": case "tr": return c1 === "one" && c2 === "one" ? "other" : c2;
        case "es": return c2 === "one" || c2 === "many" ? "other" : c2;
        case "it": return c2 === "many" || (c2 === "one" && c1 !== "other") ? "other" : c2;
        case "pt": case "fr": return c2 === "many" || (c2 === "one" && c1 !== "one") ? "other" : c2;
        case "pl": case "cs": case "sk": return c2 === "one" && (c1 === "one" || c1 === "few") ? "other" : c2;
        case "ar":
          if (c1 === "zero" && (c2 === "one" || c2 === "two")) return "zero";
          return c2 === "zero" || c2 === "one" || c2 === "two" ? "other" : c2;
        case "he": return c2 === "one" || c2 === "two" ? "other" : c2;
        case "hi": return c1 === "other" && c2 === "one" ? "other" : c2;
        default: return c2;
      }
    }

    resolvedOptions() {
      const d = this.#digits;
      const cats = this.#type === "ordinal"
        ? (PLURAL_ORDINAL_CATS[this.#lang] ?? ["other"])
        : (PLURAL_CARDINAL_CATS[this.#lang] ?? ["one", "other"]);
      const result = { locale: this.#locale, type: this.#type, notation: this.#notation, minimumIntegerDigits: d.minInt };
      if (d.minFrac !== undefined) {
        result.minimumFractionDigits = d.minFrac;
        result.maximumFractionDigits = d.maxFrac;
      }
      if (d.minSig !== undefined) {
        result.minimumSignificantDigits = d.minSig;
        result.maximumSignificantDigits = d.maxSig;
      }
      result.pluralCategories = cats.slice();
      result.roundingIncrement = d.roundingIncrement;
      result.roundingMode = d.roundingMode;
      result.roundingPriority = d.roundingPriority;
      result.trailingZeroDisplay = d.trailingZeroDisplay;
      if (this.#notation === "compact") result.compactDisplay = this.#compactDisplay;
      return result;
    }
  }, false, PLURAL_SUPPORTED_LOCALES);

  // CLDR 48.0 ListFormat patterns (string `x` -> [x, ", ", x]; 1-elem `[x]` -> [x, x, x]).
  const LIST_PATTERNS = {
    en: { c: [" and ", ", ", ", and "], cs: [" & ", ", ", ", & "], cn: [", "], d: [" or ", ", ", ", or "], u: [", "], un: [" "] },
    "en-GB": { c: " and ", cn: [", "], d: " or ", u: [", "], un: [" "] },
    zh: { c: ["\u548c", "\u3001", "\u548c"], cn: ["\u3001"], d: ["\u6216", "\u3001", "\u6216"], u: [""] },
    "zh-TW": { c: ["\u548c", "\u3001", "\u548c"], cn: ["\u3001", "\u3001", "\u548c"], d: ["\u6216", "\u3001", "\u6216"], u: [" "], un: [""] },
    ja: { c: ["\u3001"], d: ["\u307e\u305f\u306f", "\u3001", "\u3001\u307e\u305f\u306f"], u: [" "], un: [""] },
    de: { c: " und ", d: " oder ", u: [", ", ", ", " und "] },
    fr: { c: " et ", cn: [", "], d: " ou ", u: " et ", un: [" "] },
    es: { c: " y ", d: " o ", u: " y ", us: [" y ", ", ", ", "], un: [" "] },
    ko: { c: " \ubc0f ", d: " \ub610\ub294 ", u: [" "] },
    pt: { c: " e ", cn: [", "], d: " ou ", u: " e ", un: [" "] },
    it: { c: " e ", d: " o ", u: " e ", un: [" "] },
    ru: { c: " \u0438 ", cn: [", "], d: " \u0438\u043b\u0438 ", u: [" "] },
  };
  LIST_PATTERNS["zh-Hant"] = LIST_PATTERNS["zh-HK"] = LIST_PATTERNS["zh-TW"];
  const LIST_SUPPORTED_LOCALES = new Set(Object.keys(LIST_PATTERNS).map((k) => k.split("-")[0]));

  install("ListFormat", class ListFormat {
    #locale;
    #type;
    #style;
    #pattern;

    constructor(locales, options) {
      this.#locale = resolveSupportedLocale(LIST_SUPPORTED_LOCALES, locales);
      if (options !== undefined && (options === null || (typeof options !== "object" && typeof options !== "function"))) {
        throw new TypeError("Options must be an object");
      }
      const source = options ?? Object.create(null);
      const lf = "Intl.ListFormat";
      readEnum(source, "localeMatcher", MATCHER, "best fit", lf);
      this.#type = readEnum(source, "type", "conjunction disjunction unit".split(" "), "conjunction", lf);
      this.#style = readEnum(source, "style", LSN, "long", lf);
      const entry = lookupLocale(LIST_PATTERNS, this.#locale, "en");
      const k = this.#type[0];
      const spec = this.#style === "narrow"
        ? (entry[`${k}n`] ?? entry[`${k}s`] ?? entry[k])
        : this.#style === "short"
        ? (entry[`${k}s`] ?? entry[k])
        : entry[k];
      this.#pattern = typeof spec === "string"
        ? [spec, ", ", spec]
        : (spec.length === 1 ? [spec[0], spec[0], spec[0]] : spec);
    }

    get [Symbol.toStringTag]() { return "Intl.ListFormat"; }

    formatToParts(values) {
      const [pairSep, midSep, endSep] = this.#pattern;
      const items = [];
      if (values !== undefined) {
        for (const value of values) {
          if (typeof value !== "string") {
            throw new TypeError(`Iterable yielded ${String(value)} which is not a string`);
          }
          items.push(value);
        }
      }
      const parts = [];
      for (let i = 0; i < items.length; i += 1) {
        if (i > 0) {
          const sep = items.length === 2 ? pairSep : (i === items.length - 1 ? endSep : midSep);
          if (sep !== "") parts.push({ type: "literal", value: sep });
        }
        parts.push({ type: "element", value: items[i] });
      }
      return parts;
    }

    format(values) { return joinParts(this.formatToParts(values)); }
    resolvedOptions() { return { locale: this.#locale, type: this.#type, style: this.#style }; }
  }, false, LIST_SUPPORTED_LOCALES);

  install("Locale", class Locale {
    constructor(tag, options) {
      const parts = String(tag).split("-");
      const language = (parts[0] || "und").toLowerCase();
      const { script, region, next } = parseSubtags(parts, 1);
      const variants = [];
      for (let i = next; i < parts.length && parts[i].length !== 1; i += 1) variants.push(parts[i].toLowerCase());
      const opts = options || {};
      this.language = language;
      this.script = script;
      this.region = region;
      this.variants = variants.length ? variants.join("-") : undefined;
      this.calendar = opts.calendar;
      this.caseFirst = opts.caseFirst;
      this.collation = opts.collation;
      this.hourCycle = opts.hourCycle;
      this.numberingSystem = opts.numberingSystem;
      this.numeric = Boolean(opts.numeric);
      this.baseName = [language, script, region, this.variants].filter(Boolean).join("-");
    }
    toString() { return this.baseName; }
    get [Symbol.toStringTag]() { return "Intl.Locale"; }
  });

  install("DisplayNames", class DisplayNames {
    #locale;
    #style;
    #type;
    #fallback;
    #languageDisplay;

    static #pick(full, shortMap, key, style) {
      const name = full[key];
      return name === undefined ? undefined : (style === "long" ? name : (shortMap[key] ?? name));
    }

    #langName(data, tag) {
      if (!RE_TAG.test(tag)) throw new RangeError("invalid_argument");
      const parts = tag.split("-");
      if (!RE_LANG.test(parts[0])) throw new RangeError("invalid_argument");
      const rawLang = parts[0].toLowerCase();
      const { script, region, next } = parseSubtags(parts, 1);
      const variants = [];
      for (let i = next; i < parts.length; i += 1) {
        if (!RE_VARIANT.test(parts[i])) throw new RangeError("invalid_argument");
        variants.push(parts[i].toLowerCase());
      }
      const style = this.#style;
      const fallback = this.#fallback;
      const varNames = [];
      for (const variant of variants) {
        const name = data.variants[variant];
        if (name === undefined) {
          if (fallback === "none") return undefined;
          varNames.push(variant.toUpperCase());
        } else {
          varNames.push(name);
        }
      }

      const canonical = data.languageAliases[rawLang] ?? rawLang;
      const langName = data.languages[rawLang] ?? data.languages[canonical];
      const shortName = data.languageShort[rawLang] ?? data.languageShort[canonical];
      const baseName = rawLang === "und"
        ? (fallback === "none" ? undefined : "root")
        : langName === undefined
        ? undefined
        : (style === "long" ? langName : (shortName ?? langName));
      if (baseName === undefined && fallback === "none") return undefined;

      const comps = [];
      for (const [val, fullMap, shortMap] of [
        [script, data.scripts, data.scriptShort],
        [region, data.regions, data.regionShort],
      ]) {
        if (val === undefined) continue;
        const resolved = DisplayNames.#pick(fullMap, shortMap, val, style);
        if (resolved === undefined) {
          if (baseName !== undefined && fallback === "none") return undefined;
          comps.push(val);
        } else {
          comps.push(resolved);
        }
      }
      if (baseName === undefined) {
        const all = comps.concat(varNames);
        return all.length === 0 ? rawLang : `${rawLang} (${all.join(", ")})`;
      }
      if (script !== undefined || region !== undefined) {
        const key = [canonical, script, region].filter(Boolean).join("-");
        if (this.#languageDisplay === "dialect" && data.languageDialects[key] !== undefined) {
          const dialect = DisplayNames.#pick(data.languageDialects, data.languageDialectShort, key, style);
          return varNames.length === 0 ? dialect : `${dialect} (${varNames.join(", ")})`;
        }
      }
      const all = comps.concat(varNames);
      return all.length === 0 ? baseName : `${baseName} (${all.join(", ")})`;
    }

    constructor(locales, options) {
      if (options === null || typeof options !== "object" || Array.isArray(options)) {
        throw new TypeError("invalid_argument");
      }
      const dn = "Intl.DisplayNames";
      readEnum(options, "localeMatcher", MATCHER, "best fit", dn);
      const style = readEnum(options, "style", LSN, "long", dn);
      if (options.type === undefined) throw new TypeError("invalid_argument");
      const type = readEnum(
        options, "type", "language region script currency calendar dateTimeField".split(" "), undefined, dn,
      );
      const fallback = readEnum(options, "fallback", ["code", "none"], "code", dn);
      const languageDisplay = readEnum(options, "languageDisplay", ["dialect", "standard"], "dialect", dn);
      this.#locale = resolveSupportedLocale(EN_LOCALES, locales);
      this.#style = style;
      this.#type = type;
      this.#fallback = fallback;
      this.#languageDisplay = languageDisplay;
    }

    resolvedOptions() {
      const result = {
        locale: this.#locale, style: this.#style, type: this.#type, fallback: this.#fallback,
      };
      if (this.#type === "language") result.languageDisplay = this.#languageDisplay;
      return result;
    }

    get [Symbol.toStringTag]() { return "Intl.DisplayNames"; }

    of(code) {
      const data = getDnData();
      const text = toStr(code);
      const style = this.#style;
      const missing = (raw) => (this.#fallback === "none" ? undefined : raw);
      switch (this.#type) {
        case "language": return this.#langName(data, text);
        case "region":
          if (!RE_REGION.test(text)) throw new RangeError("invalid_argument");
          return DisplayNames.#pick(data.regions, data.regionShort, text, style) ?? missing(text);
        case "script":
          if (text === "") return missing("");
          if (!RE_SCRIPT.test(text)) throw new RangeError("invalid_argument");
          return DisplayNames.#pick(data.scripts, data.scriptShort, text, style) ?? missing(text);
        case "currency":
          if (!/^[A-Za-z]{3}$/.test(text)) throw new RangeError("invalid_argument");
          return data.currencies[text.toUpperCase()] ?? missing(text);
        case "calendar":
          if (!UNICODE_TYPE_RE.test(text)) throw new RangeError("invalid_argument");
          return data.calendars[text] ?? missing(text);
        default: {
          const names = data.dateTimeFields[text];
          if (names === undefined) throw new RangeError("invalid_argument");
          return names[style === "long" ? 0 : style === "short" ? 1 : 2];
        }
      }
    }
  }, false, EN_LOCALES);

  // CLDR 48.0 RelativeTimeFormat data (en, zh, ja, de, fr, es, ko).
  // `auto` encodes "0|1|-1|2|-2" strings (or `[t0, t1, tm1]` template with `%` replaced by stem).
  const RTF_UNIT_LIST = "year quarter month week day hour minute second".split(" ");
  const RTF_AUTO_KEYS = ["0", "1", "-1", "2", "-2"];
  const rtfTri = (tpl, stem) => tpl.replace(/%/g, stem);
  const RTF_DATA = {
    en: {
      long: [["in {0} ", "", "{0} ", " ago"], RTF_UNIT_LIST.map((u) => `${u}+`)],
      short: [["in {0} ", "", "{0} ", " ago"], ["yr.", "qtr.|qtrs.", "mo.", "wk.", "day+", "hr.", "min.", "sec."]],
      narrow: [["in {0}", "", "{0}", " ago"], "y q mo w d h m s".split(" ")],
      auto: [
        ..."year quarter month week".split(" ").map((u) => rtfTri("this %|next %|last %", u)),
        "today|tomorrow|yesterday", "this hour", "this minute", "now",
      ],
      autoShort: "yr. qtr. mo. wk.".split(" ").map((u) => rtfTri("this %|next %|last %", u)),
    },
    zh: {
      long: [["{0}", "\u540e", "{0}", "\u524d"], "\u5e74 \u4e2a\u5b63\u5ea6 \u4e2a\u6708 \u5468 \u5929 \u5c0f\u65f6 \u5206\u949f \u79d2\u949f".split(" ")],
      short: [null, { 7: "\u79d2" }],
      auto: [
        "\u4eca\u5e74|\u660e\u5e74|\u53bb\u5e74",
        rtfTri("\u672c%|\u4e0b%|\u4e0a%", "\u5b63\u5ea6"),
        "\u672c\u6708|\u4e0b\u4e2a\u6708|\u4e0a\u4e2a\u6708",
        rtfTri("\u672c%|\u4e0b%|\u4e0a%", "\u5468"),
        "\u4eca\u5929|\u660e\u5929|\u6628\u5929|\u540e\u5929|\u524d\u5929",
        "\u8fd9\u4e00\u65f6\u95f4 / \u6b64\u65f6", "\u6b64\u523b", "\u73b0\u5728",
      ],
    },
    ja: {
      long: [["{0} ", "\u5f8c", "{0} ", "\u524d"], "\u5e74 \u56db\u534a\u671f \u304b\u6708 \u9031\u9593 \u65e5 \u6642\u9593 \u5206 \u79d2".split(" ")],
      narrow: [["{0}", "\u5f8c", "{0}", "\u524d"]],
      auto: [
        "\u4eca\u5e74|\u6765\u5e74|\u6628\u5e74",
        rtfTri("\u4eca%|\u7fcc%|\u524d%", "\u56db\u534a\u671f"),
        rtfTri("\u4eca%|\u6765%|\u5148%", "\u6708"),
        rtfTri("\u4eca%|\u6765%|\u5148%", "\u9031"),
        "\u4eca\u65e5|\u660e\u65e5|\u6628\u65e5|\u660e\u5f8c\u65e5|\u4e00\u6628\u65e5",
        "1 \u6642\u9593\u4ee5\u5185", "1 \u5206\u4ee5\u5185", "\u4eca",
      ],
    },
    de: {
      long: [["in {0} ", "", "vor {0} ", ""], "Jahr+en Quartal+en Monat+en Woche+n Tag+en Stunde+n Minute+n Sekunde+n".split(" ")],
      short: [null, {
        1: "Quart.",
        2: { f: "in {0} Monat+en", p: "vor {0} Monat|vor {0}\u00a0Monaten" },
        5: "Std.", 6: "Min.", 7: "Sek.",
      }],
      narrow: [null, {
        1: "Q",
        2: { f: "in {0} Monat+en", p: "vor {0}\u00a0Monat|vor {0} Monaten" },
        3: "Wo.", 5: "Std.", 6: "m", 7: "s",
      }],
      auto: [
        rtfTri("dieses %|n\u00e4chstes %|letztes %", "Jahr"),
        rtfTri("dieses %|n\u00e4chstes %|letztes %", "Quartal"),
        rtfTri("diesen %|n\u00e4chsten %|letzten %", "Monat"),
        rtfTri("diese %|n\u00e4chste %|letzte %", "Woche"),
        "heute|morgen|gestern|\u00fcbermorgen|vorgestern",
        "in dieser Stunde", "in dieser Minute", "jetzt",
      ],
    },
    fr: {
      long: [["dans {0} ", "", "il y a {0} ", ""], "an+ trimestre+ mois semaine+ jour+ heure+ minute+ seconde+".split(" ")],
      short: [["dans {0}", "", "il y a {0}", ""], [" a", " trim.", " m.", " sem.", "\u00a0j", "\u00a0h", "\u00a0min", "\u00a0s"]],
      narrow: [["+{0} ", "", "-{0} ", ""], "a trim. m. sem. j h min s".split(" ")],
      auto: [
        "cette ann\u00e9e|l\u2019ann\u00e9e prochaine|l\u2019ann\u00e9e derni\u00e8re",
        rtfTri("ce %|le % prochain|le % dernier", "trimestre"),
        "ce mois-ci|le mois prochain|le mois dernier",
        rtfTri("cette %|la % prochaine|la % derni\u00e8re", "semaine"),
        "aujourd\u2019hui|demain|hier|apr\u00e8s-demain|avant-hier",
        "cette heure-ci", "cette minute-ci", "maintenant",
      ],
      autoShort: ["cette ann\u00e9e|l\u2019an prochain|l\u2019an dernier"],
    },
    es: {
      long: [["dentro de {0} ", "", "hace {0} ", ""], "a\u00f1o+ trimestre+ mes+es semana+ d\u00eda+ hora+ minuto+ segundo+".split(" ")],
      short: [null, "a trim. m sem. d h min s".split(" ")],
      auto: [
        ..."a\u00f1o trimestre mes".split(" ").map((u) => rtfTri("este %|el pr\u00f3ximo %|el % pasado", u)),
        rtfTri("esta %|la pr\u00f3xima %|la % pasada", "semana"),
        "hoy|ma\u00f1ana|ayer|pasado ma\u00f1ana|anteayer",
        "esta hora", "este minuto", "ahora",
      ],
      autoShort: { 3: "esta sem.|pr\u00f3x. sem.|sem. ant." },
    },
    ko: {
      long: [["{0}", " \ud6c4", "{0}", " \uc804"], "\ub144 \ubd84\uae30 \uac1c\uc6d4 \uc8fc \uc77c \uc2dc\uac04 \ubd84 \ucd08".split(" ")],
      auto: [
        "\uc62c\ud574|\ub0b4\ub144|\uc791\ub144",
        rtfTri("\uc774\ubc88 %|\ub2e4\uc74c %|\uc9c0\ub09c %", "\ubd84\uae30"),
        "\uc774\ubc88 \ub2ec|\ub2e4\uc74c \ub2ec|\uc9c0\ub09c\ub2ec",
        "\uc774\ubc88 \uc8fc|\ub2e4\uc74c \uc8fc|\uc9c0\ub09c\uc8fc",
        "\uc624\ub298|\ub0b4\uc77c|\uc5b4\uc81c|\ubaa8\ub808|\uadf8\uc800\uaed8",
        "\ud604\uc7ac \uc2dc\uac04", "\ud604\uc7ac \ubd84", "\uc9c0\uae08",
      ],
    },
  };

  const RTF_SUPPORTED_LOCALES = new Set(Object.keys(RTF_DATA));

  install("RelativeTimeFormat", class RelativeTimeFormat {
    #locale;
    #style;
    #numeric;
    #numberingSystem;
    #nf;
    #pr;

    constructor(locales, options) {
      const matched = matchLocale(RTF_SUPPORTED_LOCALES, locales);
      this.#locale = matched?.base ?? "en-US";
      const source = coerceOpts(options);
      const rtf = "Intl.RelativeTimeFormat";
      readEnum(source, "localeMatcher", MATCHER, "best fit", rtf);
      this.#numberingSystem = resolveNu(matched, source);
      this.#style = readEnum(source, "style", LSN, "long", rtf);
      this.#numeric = readEnum(source, "numeric", ["always", "auto"], "always", rtf);
      this.#nf = new intl.NumberFormat(this.#locale, { numberingSystem: this.#numberingSystem });
      this.#pr = new intl.PluralRules(this.#locale);
    }

    get [Symbol.toStringTag]() { return "Intl.RelativeTimeFormat"; }

    #partition(value, unit) {
      const style = this.#style;
      const num = +value;
      if (!Number.isFinite(num)) {
        throw new RangeError("Value need to be finite number for Intl.RelativeTimeFormat.prototype.format()");
      }
      const unitText = toStr(unit);
      const singular = unitText.endsWith("s") ? unitText.slice(0, -1) : unitText;
      const uIdx = RTF_UNIT_LIST.indexOf(singular);
      if (uIdx === -1) {
        throw new RangeError(`Invalid unit argument for Intl.RelativeTimeFormat.prototype.format() '${unitText}'`);
      }
      const loc = lookupLocale(RTF_DATA, this.#locale, "en");
      if (this.#numeric === "auto") {
        const kIdx = RTF_AUTO_KEYS.indexOf(String(num === 0 ? 0 : num));
        if (kIdx !== -1) {
          const autoSpec = (style !== "long" ? loc.autoShort?.[uIdx] : undefined) ?? loc.auto[uIdx];
          const autoStr = autoSpec.split("|")[kIdx];
          if (autoStr !== undefined) return [{ type: "literal", value: autoStr }];
        }
      }
      const isPast = num < 0 || Object.is(num, -0);
      const absNum = Math.abs(num);
      const styleSpec = loc[style];
      const shortSpec = style === "narrow" ? loc.short : undefined;
      const stem = styleSpec?.[1]?.[uIdx] ?? shortSpec?.[1]?.[uIdx] ?? loc.long[1][uIdx];
      const wrap = styleSpec?.[0] ?? shortSpec?.[0] ?? loc.long[0];
      const template = typeof stem === "object"
        ? inflect(isPast ? stem.p : stem.f, this.#pr.select(absNum))
        : `${isPast ? wrap[2] : wrap[0]}${inflect(stem, this.#pr.select(absNum))}${isPast ? wrap[3] : wrap[1]}`;
      const parts = [];
      const ph = template.indexOf("{0}");
      if (ph > 0) parts.push({ type: "literal", value: template.slice(0, ph) });
      for (const part of this.#nf.formatToParts(absNum)) {
        parts.push({ type: part.type, value: part.value, unit: singular });
      }
      const suffix = template.slice(ph + 3);
      if (suffix !== "") parts.push({ type: "literal", value: suffix });
      return parts;
    }

    format(value, unit) { return joinParts(this.#partition(value, unit)); }
    formatToParts(value, unit) { return this.#partition(value, unit); }
    resolvedOptions() {
      return {
        locale: this.#locale, style: this.#style,
        numeric: this.#numeric, numberingSystem: this.#numberingSystem,
      };
    }
  }, false, RTF_SUPPORTED_LOCALES);

  install("DurationFormat", class DurationFormat {
    constructor(locales, options) {
      this._locale = resolveSupportedLocale(EN_LOCALES, locales);
      const source = coerceOpts(options);
      readEnum(source, "localeMatcher", MATCHER, "best fit", "Intl.DurationFormat");
      this._options = source;
    }
    format(duration) {
      const style = this._options.style || "short";
      const out = [];
      for (const pair of "years:yr months:mo weeks:wk days:day hours:hr minutes:min seconds:sec milliseconds:ms microseconds:us nanoseconds:ns".split(" ")) {
        const [field, shortLabel] = pair.split(":");
        const value = Number(duration[field] || 0);
        if (!value) continue;
        const label = style === "long" ? `${field.slice(0, -1)}${Math.abs(value) === 1 ? "" : "s"}` : shortLabel;
        out.push(`${value} ${label}`);
      }
      return out.length ? out.join(", ") : "0 sec";
    }
    resolvedOptions() {
      return { locale: this._locale, style: this._options.style || "short" };
    }
  }, false, EN_LOCALES);

  // Exact sorted lists matching Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
  const SUPPORTED_CALENDARS =
    "buddhist chinese coptic dangi ethioaa ethiopic gregory hebrew indian islamic islamic-civil islamic-rgsa islamic-tbla islamic-umalqura iso8601 japanese persian roc".split(" ");
  const SUPPORTED_CALENDARS_SET = new Set(SUPPORTED_CALENDARS);
  const CALENDAR_ALIASES = { islamicc: "islamic-civil", "ethiopic-amete-alem": "ethioaa" };
  const SUPPORTED_COLLATIONS =
    "compat dict emoji eor phonebk phonetic pinyin searchjl stroke trad unihan zhuyin".split(" ");
  const SUPPORTED_CURRENCIES =
    "AED AFN ALL AMD ANG AOA ARS AUD AWG AZN BAM BBD BDT BGN BHD BIF BMD BND BOB BRL BSD BTN BWP BYN BZD CAD CDF CHF CLP CNY COP CRC CUC CUP CVE CZK DJF DKK DOP DZD EGP ERN ETB EUR FJD FKP GBP GEL GHS GIP GMD GNF GTQ GYD HKD HNL HRK HTG HUF IDR ILS INR IQD IRR ISK JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK LBP LKR LRD LSL LYD MAD MDL MGA MKD MMK MNT MOP MRU MUR MVR MWK MXN MYR MZN NAD NGN NIO NOK NPR NZD OMR PAB PEN PGK PHP PKR PLN PYG QAR RON RSD RUB RWF SAR SBD SCR SDG SEK SGD SHP SLE SLL SOS SRD SSP STN SVC SYP SZL THB TJS TMT TND TOP TRY TTD TWD TZS UAH UGX USD UYU UZS VES VND VUV WST XAF XCD XCG XDR XOF XPF XSU YER ZAR ZMW ZWG ZWL".split(" ");
  const SUPPORTED_NUMBERING_SYSTEMS =
    "adlm ahom arab arabext bali beng bhks brah cakm cham deva diak fullwide gara gong gonm gujr gukh guru hanidec hmng hmnp java kali kawi khmr knda krai lana lanatham laoo latn lepc limb mathbold mathdbl mathmono mathsanb mathsans mlym modi mong mroo mtei mymr mymrepka mymrpao mymrshan mymrtlng nagm newa nkoo olck onao orya osma outlined rohg saur segment shrd sind sinh sora sund sunu takr talu tamldec telu thai tibt tirh tnsa tols vaii wara wcho".split(" ");
  const SUPPORTED_NUMBERING_SYSTEMS_SET = new Set(SUPPORTED_NUMBERING_SYSTEMS);
  let supportedTimeZones;
  const supportedValuesOf = (key) => {
    const name = toStr(key);
    switch (name) {
      case "calendar": return SUPPORTED_CALENDARS.slice();
      case "collation": return SUPPORTED_COLLATIONS.slice();
      case "currency": return SUPPORTED_CURRENCIES.slice();
      case "numberingSystem": return SUPPORTED_NUMBERING_SYSTEMS.slice();
      case "timeZone":
        return (supportedTimeZones ??= [...new Set(Object.values(getCldr().aliases))]
          .filter((zone) => zone.includes("/") && !zone.startsWith("Etc/"))
          .sort()).slice();
      case "unit": return SANCTIONED_UNITS.slice();
      default: throw new RangeError(`Invalid key : ${name}`);
    }
  };

  Object.defineProperty(intl, "getCanonicalLocales", {
    value: (locales) => canonicalizeLocaleList(locales).map(({ full }) => full),
    writable: true, configurable: true,
  });
  Object.defineProperty(intl, "supportedValuesOf", {
    value: supportedValuesOf, writable: true, configurable: true,
  });
  if (!Object.prototype.hasOwnProperty.call(globalThis, "Intl")) {
    Object.defineProperty(globalThis, "Intl", {
      value: intl, writable: true, configurable: true, enumerable: false,
    });
  }
  module.exports = intl;
})();
