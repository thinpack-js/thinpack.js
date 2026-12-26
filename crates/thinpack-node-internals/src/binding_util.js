(() => {
  const core = globalThis.__thinpack.core;
  const types = require("node:thinpack/internal/binding/types");
  const ALL_PROPERTIES = 0;
  const ONLY_ENUMERABLE = 2;
  const SKIP_SYMBOLS = 8;
  const kPending = 0;
  const kFulfilled = 1;
  const kRejected = 2;

  const getOwnNonIndexProperties = (object, filter) =>
    core.getOwnNonIndexProperties(object, filter);
  const getConstructorName = (object) => {
    let current = object;
    while (current !== null) {
      const descriptor = Object.getOwnPropertyDescriptor(current, "constructor");
      if (
        descriptor !== undefined &&
        typeof descriptor.value === "function" &&
        descriptor.value.name !== ""
      ) {
        return descriptor.value.name;
      }
      current = Object.getPrototypeOf(current);
    }
    return "";
  };
  // `core.getPromiseDetails` returns the engine's real
  // promise state (0 pending, 1 fulfilled, 2 rejected) and settlement value.
  const getPromiseDetails = (value) =>
    types.isPromise(value) ? core.getPromiseDetails(value) : undefined;
  const getProxyDetails = () => undefined;
  const getExternalValue = () => undefined;
  const previewEntries = (value, withIsKeyValue) => {
    let entries;
    let isKeyValue = false;
    if (types.isMap(value)) {
      entries = [];
      for (const [key, entryValue] of value) entries.push(key, entryValue);
      isKeyValue = true;
    } else if (types.isSet(value)) {
      entries = [...value];
    } else if (types.isMapIterator(value)) {
      entries = [];
      isKeyValue = true;
    } else if (types.isSetIterator(value)) {
      entries = [];
    } else {
      return undefined;
    }
    return withIsKeyValue === true ? [entries, isKeyValue] : entries;
  };
  const getCallSites = (frameCount) => {
    const stackTraceLimit = Error.stackTraceLimit;
    const prepareStackTrace = Error.prepareStackTrace;
    let frames;
    try {
      Error.stackTraceLimit = frameCount + 1;
      Error.prepareStackTrace = (_, frames) => frames;
      const error = new Error();
      Error.captureStackTrace(error, getCallSites);
      frames = error.stack;
    } finally {
      Error.stackTraceLimit = stackTraceLimit;
      Error.prepareStackTrace = prepareStackTrace;
    }

    return frames.map((frame) => ({
      __proto__: null,
      functionName: frame.getFunctionName() ?? "",
      scriptName: frame.getFileName() ?? "",
      lineNumber: frame.getLineNumber() ?? 0,
      columnNumber: frame.getColumnNumber() ?? 0,
      column: frame.getColumnNumber() ?? 0,
    }));
  };
  const isInsideNodeModules = () => false;
  const isHorizontalSpace = (code) => code === 32 || code === 9;
  const trimHorizontal = (text, start, end) => {
    while (start < end && isHorizontalSpace(text.charCodeAt(start))) start += 1;
    while (end > start && isHorizontalSpace(text.charCodeAt(end - 1))) end -= 1;
    return text.slice(start, end);
  };
  // Matches Node's `src/node_dotenv.cc` (`Dotenv::ParseContent`).
  const parseEnv = (content) => {
    const result = Object.create(null);
    const lines = content.includes("\r") ? content.replace(/\r/g, "") : content;
    let start = 0;
    let end = lines.length;
    while (
      end > start &&
      (isHorizontalSpace(lines.charCodeAt(end - 1)) || lines.charCodeAt(end - 1) === 10)
    ) {
      end -= 1;
    }

    while (start < end) {
      while (
        start < end &&
        (isHorizontalSpace(lines.charCodeAt(start)) || lines.charCodeAt(start) === 10)
      ) {
        start += 1;
      }
      if (start >= end) break;

      const nextNewline = lines.indexOf("\n", start);
      const lineEnd = nextNewline === -1 || nextNewline > end ? end : nextNewline;
      const afterLine = lineEnd < end ? lineEnd + 1 : end;

      if (lines.charCodeAt(start) === 35 /* # */) {
        start = afterLine;
        continue;
      }

      const eq = lines.indexOf("=", start);
      if (eq === -1 || eq >= lineEnd) {
        start = afterLine;
        continue;
      }

      let key = trimHorizontal(lines, start, eq);
      if (key.startsWith("export ")) {
        key = trimHorizontal(key, 7, key.length);
      }
      if (key.length === 0) {
        start = afterLine;
        continue;
      }

      let pos = eq + 1;
      while (pos < lineEnd && isHorizontalSpace(lines.charCodeAt(pos))) pos += 1;

      if (pos >= lineEnd) {
        result[key] = "";
        start = afterLine;
        continue;
      }

      const first = lines.charCodeAt(pos);
      if (first === 34 /* " */ || first === 39 /* ' */ || first === 96 /* ` */) {
        const quote = lines[pos];
        const close = lines.indexOf(quote, pos + 1);
        if (close !== -1 && close < end) {
          let value = lines.slice(pos + 1, close);
          if (first === 34) {
            value = value.replace(/\\n/g, "\n");
          }
          result[key] = value;
          const postQuoteNewline = lines.indexOf("\n", close + 1);
          start = postQuoteNewline === -1 || postQuoteNewline >= end
            ? end
            : postQuoteNewline + 1;
          continue;
        }
        result[key] = lines.slice(pos, lineEnd);
        start = afterLine;
        continue;
      }

      const hash = lines.indexOf("#", pos);
      const valueEnd = hash !== -1 && hash < lineEnd ? hash : lineEnd;
      result[key] = trimHorizontal(lines, pos, valueEnd);
      start = afterLine;
    }

    return result;
  };
  const getSharedArrayBufferGrowable = (buffer) =>
    Boolean(buffer && buffer.growable === true);

  module.exports = {
    getSharedArrayBufferGrowable,
    markPromiseAsHandled: () => false,
    constants: { ALL_PROPERTIES, ONLY_ENUMERABLE, SKIP_SYMBOLS, kPending, kFulfilled, kRejected },
    getCallSites,
    getConstructorName,
    getExternalValue,
    getOwnNonIndexProperties,
    getPromiseDetails,
    getProxyDetails,
    isInsideNodeModules,
    parseEnv,
    privateSymbols: {
      untransferable_object_private_symbol: Symbol(
        "untransferable_object_private_symbol",
      ),
    },
    previewEntries,
  };
})();
