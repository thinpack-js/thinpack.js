
(() => {
  "use strict";
  const timerCallbacks = new Map();
  const promiseIdSymbol = Symbol("thinpack.promiseId");
  const timerIdSymbol = Symbol("thinpack.timerId");
  const timerKindSymbol = Symbol("thinpack.timerKind");
  const TIMEOUT = 0, INTERVAL = 1, IMMEDIATE = 2;
  const BigIntCtor = BigInt, NumberCtor = Number, StringCtor = String;
  const TypeErrorCtor = TypeError, Uint8ArrayCtor = Uint8Array;
  const PromiseCtor = Promise;
  const objectDefineProperty = Object.defineProperty;
  const objectToString = Object.prototype.toString;
  const arrayBufferIsView = ArrayBuffer.isView;
  const numberIsFinite = Number.isFinite, mathFloor = Math.floor;
  const errorAdditionalPropertyKeysSymbol =
    Symbol.for("errorAdditionalPropertyKeys");
  const errorClasses = new Map([
    ["Error", Error], ["EvalError", EvalError], ["RangeError", RangeError],
    ["ReferenceError", ReferenceError], ["SyntaxError", SyntaxError],
    ["TypeError", TypeError], ["URIError", URIError],
  ]);
  const hiddenDescriptor = {
    value: undefined, writable: false, configurable: false, enumerable: false,
  };
  const hidden = (target, name, value) => {
    hiddenDescriptor.value = value;
    const result = objectDefineProperty(target, name, hiddenDescriptor);
    hiddenDescriptor.value = undefined;
    return result;
  };
  const CJS_WRAPPER_PREFIX =
    "(function (exports, require, module, __filename, __dirname) {";
  const CJS_WRAPPER_OFFSET = CJS_WRAPPER_PREFIX.length;
  const cjsWrappedFiles = new Set();
  let mapStackFrameHook = null;
  let sourceMapsSupportEnabledHook = null;
  let inSourceMapRemap = false;
  const isSourceMapsActive = () =>
    globalThis.process !== undefined
      ? globalThis.process.sourceMapsEnabled === true
      : sourceMapsSupportEnabledHook !== null && sourceMapsSupportEnabledHook();
  const remapFormattedFrame = (line) => {
    if (!line.startsWith("    at ")) return line;
    let funcName = "";
    let loc;
    if (line.endsWith(")")) {
      const open = line.indexOf(" (", 7);
      if (open === -1) return line;
      funcName = line.slice(7, open);
      loc = line.slice(open + 2, -1);
    } else {
      loc = line.slice(7);
    }
    if (loc === "native") return line;
    const lastColon = loc.lastIndexOf(":");
    if (lastColon <= 0) return line;
    const prevColon = loc.lastIndexOf(":", lastColon - 1);
    if (prevColon <= 0) return line;
    const file = loc.slice(0, prevColon);
    if (file.startsWith("node:") || file.startsWith("thinpack:")) return line;
    const lineNum = NumberCtor(loc.slice(prevColon + 1, lastColon));
    const colNum = NumberCtor(loc.slice(lastColon + 1));
    if (!numberIsFinite(lineNum) || !numberIsFinite(colNum) || lineNum < 1 || colNum < 1) {
      return line;
    }
    let mapped;
    inSourceMapRemap = true;
    try {
      mapped = mapStackFrameHook(file, lineNum, colNum, funcName);
    } catch {
      return line;
    } finally {
      inSourceMapRemap = false;
    }
    if (mapped === null || mapped === undefined) return line;
    const outFunc = mapped.funcName;
    const location = mapped.file + ":" + mapped.line + ":" + mapped.col;
    return outFunc ? "    at " + outFunc + " (" + location + ")" : "    at " + location;
  };
  const isAsciiDigits = (text, start, end) => {
    if (start >= end) return false;
    for (let index = start; index < end; index++) {
      const code = text.charCodeAt(index);
      if (code < 48 || code > 57) return false;
    }
    return true;
  };
  const stripLineCol = (loc) => {
    const lastColon = loc.lastIndexOf(":");
    if (lastColon <= 0 || !isAsciiDigits(loc, lastColon + 1, loc.length)) return null;
    const prevColon = loc.lastIndexOf(":", lastColon - 1);
    if (prevColon > 0 && isAsciiDigits(loc, prevColon + 1, lastColon)) {
      return loc.slice(0, prevColon);
    }
    return loc.slice(0, lastColon);
  };
  const extractFrameFile = (line) => {
    if (!line.startsWith("    at ")) return null;
    if (line.endsWith(")")) {
      const open = line.indexOf(" (", 7);
      if (open === -1) return null;
      const inner = line.slice(open + 2, -1);
      if (inner === "native") return "native";
      return stripLineCol(inner);
    }
    return stripLineCol(line.slice(7));
  };
  const THINPACK_NODE_PREFIX = "thinpack:node/";
  const THINPACK_INTERNAL_PREFIX = "node:thinpack/internal/";
  const isLoaderFrame = (file) =>
    file === "thinpack:loader" || (file !== null && file.startsWith("thinpack:loader-"));
  const isInternalStackFile = (file) =>
    file !== null && (
      file === "thinpack:loader" ||
      file.startsWith("thinpack:loader-") ||
      file.startsWith("thinpack:engine/") ||
      file === "<thinpack:main>" ||
      file === "<thinpack:esm-main>" ||
      file === "<finish>"
    );
  const isRuntimeNodeFrame = (file) =>
    file !== null && (
      file.startsWith(THINPACK_NODE_PREFIX) ||
      file.startsWith(THINPACK_INTERNAL_PREFIX)
    );
  const sanitizeRuntimeNodeFrame = (line, file) => {
    const publicFile = file.startsWith(THINPACK_NODE_PREFIX)
      ? "node:internal/" + file.slice(THINPACK_NODE_PREFIX.length)
      : "node:internal/" + file.slice(THINPACK_INTERNAL_PREFIX.length);
    if (line.endsWith(")")) {
      const open = line.indexOf(" (", 7);
      if (open !== -1) {
        return line.slice(0, open + 2) + publicFile + ")";
      }
    }
    return "    at " + publicFile;
  };
  const adjustCjsFrameLine = (line) => {
    if (!line.startsWith("    at ") || !line.includes(":1:")) return line;
    let prefixEnd = 7;
    let suffix = "";
    let end = line.length;
    if (line.endsWith(")")) {
      const open = line.indexOf(" (", 7);
      if (open === -1) return line;
      prefixEnd = open + 2;
      suffix = ")";
      end -= 1;
    }
    const lastColon = line.lastIndexOf(":", end - 1);
    if (lastColon <= prefixEnd) return line;
    const prevColon = line.lastIndexOf(":", lastColon - 1);
    if (prevColon <= prefixEnd) return line;
    if (line.slice(prevColon + 1, lastColon) !== "1") return line;
    const file = line.slice(prefixEnd, prevColon);
    if (!cjsWrappedFiles.has(file)) return line;
    const colText = line.slice(lastColon + 1, end);
    const col = NumberCtor(colText);
    if (!numberIsFinite(col) || col < CJS_WRAPPER_OFFSET || StringCtor(col) !== colText) {
      return line;
    }
    const adjusted = col > CJS_WRAPPER_OFFSET ? col - CJS_WRAPPER_OFFSET : 1;
    return line.slice(0, lastColon + 1) + adjusted + suffix;
  };
  const formatStackFrames = (frames) => {
    const lines = frames.split("\n");
    const kept = [];
    const fallback = [];
    const shouldMap =
      mapStackFrameHook !== null && !inSourceMapRemap && isSourceMapsActive();
    for (let index = 0; index < lines.length; index++) {
      const line = lines[index];
      if ((line === "    at call (native)" || line === "    at apply (native)") &&
          index + 1 < lines.length) {
        const nextFile = extractFrameFile(lines[index + 1]);
        if (isInternalStackFile(nextFile) || isRuntimeNodeFrame(nextFile)) {
          continue;
        }
      }
      const file = extractFrameFile(line);
      if (isInternalStackFile(file)) {
        continue;
      }
      if (isRuntimeNodeFrame(file)) {
        fallback.push(sanitizeRuntimeNodeFrame(line, file));
        continue;
      }
      let formatted = adjustCjsFrameLine(line);
      if (file !== null &&
          cjsWrappedFiles.has(file) &&
          formatted.startsWith("    at <anonymous> (") &&
          formatted.endsWith(")") &&
          index + 2 < lines.length &&
          lines[index + 1] === "    at call (native)" &&
          isLoaderFrame(extractFrameFile(lines[index + 2]))) {
        if (file === "[eval]" || file === "[worker eval]") {
          formatted = "    at " + formatted.slice(20, -1);
        } else {
          formatted = "    at Object.<anonymous> (" + formatted.slice(20);
        }
      }
      if (shouldMap) {
        formatted = remapFormattedFrame(formatted);
      }
      kept.push(formatted);
    }
    return (kept.length > 0 ? kept : fallback).join("\n");
  };
  const errorStackHeader = (error) => {
    const rawName = error.name;
    const name = rawName === undefined
      ? "Error"
      : typeof rawName === "string" ? rawName : StringCtor(rawName);
    const rawMessage = error.message;
    const message = rawMessage === undefined
      ? ""
      : typeof rawMessage === "string" ? rawMessage : StringCtor(rawMessage);
    if (message === "") return name;
    if (name === "") return message;
    return name + ": " + message;
  };
  const normalizeErrorStack = (error, stack) => {
    if (typeof stack !== "string") return stack;
    if (stack !== "" && !stack.startsWith("    at ")) return stack;
    const rawFrames = stack.endsWith("\n") ? stack.slice(0, -1) : stack;
    const frames = rawFrames === "" ? "" : formatStackFrames(rawFrames);
    const header = errorStackHeader(error);
    return frames === "" ? header : header + "\n" + frames;
  };
  const nativeStackDescriptor = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
  if (nativeStackDescriptor !== undefined &&
      typeof nativeStackDescriptor.get === "function") {
    Object.defineProperty(Error.prototype, "stack", {
      configurable: true,
      enumerable: false,
      get() {
        return normalizeErrorStack(this, nativeStackDescriptor.get.call(this));
      },
      set: nativeStackDescriptor.set,
    });
  }
  const nativeCaptureStackTrace = Error.captureStackTrace;
  if (typeof nativeCaptureStackTrace === "function") {
    const captureStackTrace = function captureStackTrace(target, constructorOpt) {
      // QuickJS records C-function frames with a null filename and exposes
      // every frame above the native capture unless a filter matches. With no
      // function constructorOpt, filter at this wrapper so the native skip
      // drops the wrapper and its `.call` frame from the top of user stacks,
      // matching Node where captureStackTrace itself is skipped.
      const filter = typeof constructorOpt === "function"
        ? constructorOpt
        : captureStackTrace;
      const result = nativeCaptureStackTrace.call(this, target, filter);
      if (target !== null &&
          (typeof target === "object" || typeof target === "function")) {
        const descriptor = Object.getOwnPropertyDescriptor(target, "stack");
        if (descriptor !== undefined && "value" in descriptor) {
          const normalized = normalizeErrorStack(target, descriptor.value);
          if (normalized !== descriptor.value) {
            Object.defineProperty(target, "stack", { ...descriptor, value: normalized });
          }
        }
      }
      return result;
    };
    Object.defineProperty(Error, "captureStackTrace", {
      configurable: true,
      enumerable: false,
      writable: true,
      value: captureStackTrace,
    });
  }
  const applyErrorProperties = (error, properties) => {
    let keys;
    for (let index = 0; index + 1 < properties.length; index += 2) {
      const key = properties[index];
      const value = properties[index + 1];
      if (key !== "stack" && key in error) continue;
      objectDefineProperty(error, key, {
        value, writable: true, enumerable: true, configurable: true,
      });
      if (keys === undefined) keys = [];
      keys.push(key);
    }
    if (keys !== undefined) {
      objectDefineProperty(error, errorAdditionalPropertyKeysSymbol, {
        value: keys, writable: false, enumerable: false, configurable: false,
      });
    }
  };
  const makeError = (name, message, properties) => {
    const Ctor = errorClasses.get(name);
    let error;
    if (Ctor !== undefined) {
      error = new Ctor(message);
    } else {
      error = new Error(message);
      error.name = name;
    }
    if (properties !== undefined && properties !== null) {
      applyErrorProperties(error, properties);
    }
    return error;
  };
  const core = {
    moduleEvaluated() {},
    moduleRejected() {},
    trackModule(specifier, promise) {
      promise.then(() => core.moduleEvaluated(specifier),
                   (reason) => core.moduleRejected(specifier, reason));
    },
    invokeTimer(id, repeating) {
      const entry = timerCallbacks.get(id);
      if (entry === undefined) return false;
      if (!repeating) timerCallbacks.delete(id);
      const callback = entry.callback;
      const args = entry.args;
      const handle = entry.handle;
      try {
        if (args.length === 0) callback.call(handle);
        else callback.apply(handle, args);
      } catch (error) {
        const reporter = core.reportExceptionCallback;
        if (typeof reporter === "function") {
          try {
            reporter(error);
          } catch (fatal) {
            timerCallbacks.delete(id);
            throw fatal;
          }
          return true;
        }
        timerCallbacks.delete(id);
        throw error;
      } finally {
        if (!repeating && handle !== null && typeof handle === "object" &&
            handle[timerIdSymbol] === id) {
          handle._destroyed = true;
        }
      }
      return true;
    },
    makeError,
    bigIntToString: (value) => StringCtor(value),
    bigIntFromString: (text) => BigIntCtor(text),
  };
  hidden(globalThis, "__engineCore", core);
  core.promiseIdSymbol = promiseIdSymbol;

  const promiseIdOf = (promise) => {
    if (promise === null ||
        (typeof promise !== "object" && typeof promise !== "function")) return null;
    const id = promise[promiseIdSymbol];
    return typeof id === "number" ? id : null;
  };
  hidden(core, "promiseIdOf", promiseIdOf);
  hidden(core, "timerIdSymbol", timerIdSymbol);
  hidden(core, "timerKindSymbol", timerKindSymbol);
  const objectHasOwn = Object.prototype.hasOwnProperty;
  const objectKeys = Object.keys;
  const objectGetPrototypeOf = Object.getPrototypeOf;
  const arrayIsArray = Array.isArray;
  const symbolToString = Symbol.prototype.toString;
  const regExpToString = RegExp.prototype.toString;
  const dateGetTime = Date.prototype.getTime;
  const dateToISOString = Date.prototype.toISOString;
  const numberIsNaN = Number.isNaN;
  const objectIs = Object.is;
  const standardErrorCtors = new Set([
    Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError,
    ...(typeof AggregateError === "function" ? [AggregateError] : []),
  ]);
  const IDENTIFIER_KEY = /^[A-Za-z_$][A-Za-z0-9_$]*$/;
  const escapeSingleQuoted = (text) => {
    let out = "'";
    for (let i = 0; i < text.length; i++) {
      const ch = text[i];
      if (ch === "\\") out += "\\\\";
      else if (ch === "'") out += "\\'";
      else if (ch === "\n") out += "\\n";
      else if (ch === "\r") out += "\\r";
      else if (ch === "\t") out += "\\t";
      else out += ch;
    }
    return out + "'";
  };
  const formatPropertyKey = (key) =>
    IDENTIFIER_KEY.test(key) ? key : escapeSingleQuoted(key);
  const indentBlock = (text) => text.replaceAll("\n", "\n  ");
  const formatErrorFallback = (err, depth, seen) => {
    let stack;
    try {
      stack = err.stack;
    } catch {
      stack = undefined;
    }
    let base;
    if (typeof stack === "string" && stack.length > 0) {
      base = stack.startsWith("    at ")
        ? normalizeErrorStack(err, stack)
        : (stack.endsWith("\n") ? stack.slice(0, -1) : stack);
      if (!base.includes("\n    at ")) {
        base = "[" + base + "]";
      }
    } else {
      let header;
      try {
        header = errorStackHeader(err);
      } catch {
        header = "Error";
      }
      base = "[" + header + "]";
    }
    const entries = [];
    const seenKeys = new Set();
    let message;
    let name;
    try { message = err.message; } catch { message = undefined; }
    try { name = err.name; } catch { name = undefined; }
    for (const key of objectKeys(err)) {
      if (key === "stack") continue;
      if (key === "message" && (typeof message !== "string" || base.includes(message))) continue;
      if (key === "name" && (typeof name !== "string" || base.includes(name))) continue;
      seenKeys.add(key);
      let propVal;
      try {
        propVal = err[key];
      } catch {
        propVal = "[Getter: <Inspection threw>]";
      }
      entries.push([formatPropertyKey(key), propVal]);
    }
    if (objectHasOwn.call(err, "cause") && !seenKeys.has("cause")) {
      try { entries.push(["[cause]", err.cause]); } catch {}
    }
    if (objectHasOwn.call(err, "errors") && !seenKeys.has("errors")) {
      try {
        if (arrayIsArray(err.errors)) entries.push(["[errors]", err.errors]);
      } catch {}
    }
    if (objectHasOwn.call(err, "error") && !seenKeys.has("error")) {
      try { entries.push(["[error]", err.error]); } catch {}
    }
    if (objectHasOwn.call(err, "suppressed") && !seenKeys.has("suppressed")) {
      try { entries.push(["[suppressed]", err.suppressed]); } catch {}
    }
    if (entries.length === 0) return base;
    seen.add(err);
    try {
      const renderedEntries = [];
      for (let i = 0; i < entries.length; i++) {
        const [label, val] = entries[i];
        const formattedVal = formatInspectValue(val, depth - 1, seen);
        renderedEntries.push("  " + label + ": " + indentBlock(formattedVal));
      }
      return base + " {\n" + renderedEntries.join(",\n") + "\n}";
    } finally {
      seen.delete(err);
    }
  };
  const formatInspectValue = (value, depth, seen) => {
    if (value === null) return "null";
    if (value === undefined) return "undefined";
    const type = typeof value;
    if (type === "string") return escapeSingleQuoted(value);
    if (type === "number") return objectIs(value, -0) ? "-0" : StringCtor(value);
    if (type === "boolean") return StringCtor(value);
    if (type === "bigint") return StringCtor(value) + "n";
    if (type === "symbol") return symbolToString.call(value);
    if (type === "function") {
      return value.name ? "[Function: " + value.name + "]" : "[Function (anonymous)]";
    }
    if (seen.has(value)) return "[Circular]";
    if (value instanceof Error) return formatErrorFallback(value, depth, seen);
    if (value instanceof Date) {
      return numberIsNaN(dateGetTime.call(value)) ? "Invalid Date" : dateToISOString.call(value);
    }
    if (value instanceof RegExp) return regExpToString.call(value);
    if (arrayIsArray(value)) {
      if (value.length === 0) return "[]";
      if (depth < 0) return "[Array]";
      seen.add(value);
      try {
        const parts = [];
        let multiline = false;
        let totalLen = 0;
        for (let i = 0; i < value.length; i++) {
          const item = i in value
            ? formatInspectValue(value[i], depth - 1, seen)
            : "<1 empty item>";
          if (item.includes("\n")) multiline = true;
          totalLen += item.length + 2;
          parts.push(item);
        }
        if (!multiline && totalLen <= 60) {
          return "[ " + parts.join(", ") + " ]";
        }
        return "[\n" + parts.map((part) => "  " + indentBlock(part)).join(",\n") + "\n]";
      } finally {
        seen.delete(value);
      }
    }
    if (value instanceof Map) {
      if (value.size === 0) return "Map(0) {}";
      if (depth < 0) return "[Map]";
      seen.add(value);
      try {
        const parts = [];
        for (const [k, v] of value) {
          parts.push(
            formatInspectValue(k, depth - 1, seen) + " => " +
            formatInspectValue(v, depth - 1, seen),
          );
        }
        return "Map(" + value.size + ") { " + parts.join(", ") + " }";
      } finally {
        seen.delete(value);
      }
    }
    if (value instanceof Set) {
      if (value.size === 0) return "Set(0) {}";
      if (depth < 0) return "[Set]";
      seen.add(value);
      try {
        const parts = [];
        for (const entry of value) parts.push(formatInspectValue(entry, depth - 1, seen));
        return "Set(" + value.size + ") { " + parts.join(", ") + " }";
      } finally {
        seen.delete(value);
      }
    }
    const proto = objectGetPrototypeOf(value);
    const ctorName = proto !== null && value.constructor && typeof value.constructor.name === "string"
      ? value.constructor.name
      : "";
    const prefix = proto === null
      ? "[Object: null prototype] "
      : ctorName !== "" && ctorName !== "Object" ? ctorName + " " : "";
    const keys = objectKeys(value);
    if (keys.length === 0) return prefix + "{}";
    if (depth < 0) return "[" + (ctorName || "Object") + "]";
    seen.add(value);
    try {
      const parts = [];
      let multiline = false;
      let totalLen = prefix.length;
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        let valText;
        try {
          valText = formatInspectValue(value[key], depth - 1, seen);
        } catch {
          valText = "[Getter: <Inspection threw>]";
        }
        if (valText.includes("\n")) multiline = true;
        const entry = formatPropertyKey(key) + ": " + valText;
        totalLen += entry.length + 2;
        parts.push(entry);
      }
      if (!multiline && totalLen <= 60) {
        return prefix + "{ " + parts.join(", ") + " }";
      }
      return prefix + "{\n" + parts.map((part) => "  " + indentBlock(part)).join(",\n") + "\n}";
    } finally {
      seen.delete(value);
    }
  };
  const inspectFallback = (value, options) => {
    const depth = options !== undefined && options !== null && typeof options.depth === "number"
      ? options.depth
      : 2;
    if (depth === -1 && value !== null && typeof value === "object") {
      const ctorName = value.constructor && value.constructor.name;
      return "[" + (ctorName || "Object") + "]";
    }
    return formatInspectValue(value, depth, new Set());
  };
  const normalizeNodeErrorHeader = (error, rendered) => {
    let code;
    try {
      code = error.code;
    } catch {
      return rendered;
    }
    if (typeof code !== "string" || !code.startsWith("ERR_")) {
      return rendered;
    }
    const ctor = error.constructor;
    const ctorName = typeof ctor === "function" ? ctor.name : "";
    const isInternalErr =
      ctorName === code ||
      (typeof ctor === "function" && !standardErrorCtors.has(ctor) && ctorName === "") ||
      objectHasOwn.call(error, errorAdditionalPropertyKeysSymbol);
    if (!isInternalErr) return rendered;
    let name;
    try {
      name = typeof error.name === "string" && error.name.length > 0 ? error.name : "Error";
    } catch {
      name = "Error";
    }
    const inverted = code + " [" + name + "]";
    const expected = name + " [" + code + "]";
    if (rendered.startsWith(inverted)) {
      return expected + rendered.slice(inverted.length);
    }
    if (rendered.startsWith("[" + inverted)) {
      return "[" + expected + rendered.slice(inverted.length + 1);
    }
    if (rendered.startsWith(expected) || rendered.startsWith("[" + expected)) {
      return rendered;
    }
    const offset = rendered.startsWith("[" + name) ? 1 : 0;
    if (rendered.startsWith(name, offset)) {
      const after = rendered[offset + name.length];
      if (after === ":" || after === "\n" || after === "]" || after === undefined) {
        return rendered.slice(0, offset + name.length) +
          " [" + code + "]" +
          rendered.slice(offset + name.length);
      }
    }
    return rendered;
  };
  let cachedUtilInspect;
  const getUtilInspect = () => {
    if (cachedUtilInspect !== undefined) return cachedUtilInspect;
    const req = globalThis.__thinpack_require__;
    if (typeof req !== "function") return null;
    try {
      const mod = req("node:thinpack/internal/util/inspect");
      if (mod !== null && mod !== undefined && typeof mod.inspect === "function") {
        cachedUtilInspect = mod.inspect;
        return cachedUtilInspect;
      }
    } catch {
      // Builtin registry may not be initialized yet.
    }
    return null;
  };
  const formatThrown = (value) => {
    if (value === null || (typeof value !== "object" && typeof value !== "function")) {
      if (typeof value === "string") return value;
      if (typeof value === "symbol") return symbolToString.call(value);
      return StringCtor(value);
    }
    let rendered;
    const utilInspect = getUtilInspect();
    if (utilInspect !== null) {
      try {
        rendered = utilInspect(value, { colors: false });
      } catch {
        rendered = undefined;
      }
    }
    if (typeof rendered !== "string") {
      try {
        rendered = inspectFallback(value);
      } catch {
        return objectToString.call(value);
      }
    }
    if (value instanceof Error) {
      return normalizeNodeErrorHeader(value, rendered);
    }
    return rendered;
  };
  hidden(core, "inspectFallback", inspectFallback);
  hidden(core, "formatThrown", formatThrown);
  hidden(core, "recordEvalSource", (source, specifier) => {
    if (typeof specifier === "string" &&
        typeof source === "string" &&
        source.startsWith(CJS_WRAPPER_PREFIX)) {
      cjsWrappedFiles.add(specifier);
    }
  });
  hidden(core, "recordCjsFile", (specifier) => {
    if (typeof specifier === "string") {
      cjsWrappedFiles.add(specifier);
    }
  });
  hidden(core, "setSourceMapHooks", (mapFrame, isSupportEnabled) => {
    mapStackFrameHook = typeof mapFrame === "function" ? mapFrame : null;
    sourceMapsSupportEnabledHook =
      typeof isSupportEnabled === "function" ? isSupportEnabled : null;
  });
  hidden(core, "registerTimerCallback", (id, callback, args, handle) => {
    timerCallbacks.set(id, { callback, args, handle });
  });
  hidden(core, "unregisterTimerCallback", (id) => {
    timerCallbacks.delete(id);
  });
  hidden(core, "registerErrorClass", (name, errorClass) => {
    if (typeof name !== "string") {
      throw new TypeErrorCtor("Error class name must be a string");
    }
    if (typeof errorClass !== "function") {
      throw new TypeErrorCtor("Error class must be a constructor");
    }
    if (errorClasses.has(name)) {
      throw new TypeErrorCtor(`Error class for "${name}" already registered`);
    }
    errorClasses.set(name, errorClass);
  });
  const thinpack = {};
  hidden(thinpack, "ops", {});
  for (const name of ["cancelPromise", "refPromise", "unrefPromise"]) {
    hidden(thinpack, name, (promise) => {
      const id = promiseIdOf(promise);
      return id === null ? false : core[name](id);
    });
  }

  const normalizeTimerDelay = (value) => {
    const number = typeof value === "number" ? value : NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) return 1;
    return number > 2147483647 ? 2147483647 : mathFloor(number);
  };
  const timerHandlePrototype = {
    ref() { core.setTimerRef(this[timerIdSymbol], true); return this; },
    unref() { core.setTimerRef(this[timerIdSymbol], false); return this; },
    hasRef() { return core.timerHasRef(this[timerIdSymbol]); },
    refresh() { core.refreshTimer(this[timerIdSymbol]); return this; },
  };
  const immediateHandlePrototype = { ...timerHandlePrototype };
  delete immediateHandlePrototype.refresh;
  const timerKindDescriptors = [
    { value: TIMEOUT, writable: false, configurable: false, enumerable: false },
    { value: INTERVAL, writable: false, configurable: false, enumerable: false },
    { value: IMMEDIATE, writable: false, configurable: false, enumerable: false },
  ];
  const makeTimerHandle = (id, kind) => {
    const handle = Object.create(
      kind === IMMEDIATE ? immediateHandlePrototype : timerHandlePrototype,
    );
    hidden(handle, timerIdSymbol, id);
    objectDefineProperty(handle, timerKindSymbol, timerKindDescriptors[kind]);
    return handle;
  };
  const scheduleTimer = (kind, callback, delay, args) => {
    if (typeof callback !== "function") throw new TypeErrorCtor("Callback must be a function");
    const id = core.scheduleTimer(kind, delay, true);
    const handle = makeTimerHandle(id, kind);
    timerCallbacks.set(id, { callback, args, handle });
    return handle;
  };
  const clearTimerHandle = (handle, expectedImmediate) => {
    if (handle === null ||
        (typeof handle !== "object" && typeof handle !== "function")) return;
    const id = handle[timerIdSymbol];
    if (typeof id !== "number") return;
    if ((handle[timerKindSymbol] === IMMEDIATE) !== expectedImmediate) return;
    timerCallbacks.delete(id);
    core.clearTimer(id);
  };
  globalThis.setTimeout = (callback, delay = 0, ...args) =>
    scheduleTimer(TIMEOUT, callback, normalizeTimerDelay(delay), args);
  globalThis.setInterval = (callback, delay = 0, ...args) =>
    scheduleTimer(INTERVAL, callback, normalizeTimerDelay(delay), args);
  globalThis.setImmediate = (callback, ...args) =>
    scheduleTimer(IMMEDIATE, callback, 0, args);
  globalThis.clearTimeout = globalThis.clearInterval =
    (handle) => clearTimerHandle(handle, false);
  globalThis.clearImmediate = (handle) => clearTimerHandle(handle, true);

  // QuickJS implements the blocking Atomics.wait/notify but not the
  // asynchronous Atomics.waitAsync. Node (V8's Atomics builtins) returns an
  // immediate not-equal/timed-out result or { async: true, value: Promise },
  // and that promise does not ref the event loop. Track waiters in a WeakMap
  // keyed by (buffer, byteOffset) so same-isolate Atomics.notify wakes them
  // immediately even without a value change, and keep an unrefed polling
  // fallback for cross-worker wakeups.
  if (typeof Atomics.waitAsync !== "function") {
    const atomicsLoad = Atomics.load;
    const nativeAtomicsNotify = Atomics.notify;
    const dateNow = Date.now;
    const numberIsNaN = Number.isNaN;
    const mathTrunc = Math.trunc;
    const arrayBufferIsView = ArrayBuffer.isView;
    const int32ArrayCtor = Int32Array;
    const bigInt64ArrayCtor = BigInt64Array;
    const waitAsyncRegistry = new WeakMap();
    const isWaitableTypedArray = (value) =>
      arrayBufferIsView(value) &&
      (value instanceof int32ArrayCtor || value instanceof bigInt64ArrayCtor);
    const toAtomicIndex = (typedArray, index) => {
      const number = +index;
      const integer = numberIsNaN(number) || number === 0 ? 0 : mathTrunc(number);
      if (integer < 0 || integer >= typedArray.length) {
        throw new RangeError(`Index ${integer} is out of bounds`);
      }
      return integer === 0 ? 0 : integer;
    };
    const normalizeNotifyCount = (count) => {
      if (count === undefined) return Infinity;
      const number = +count;
      if (numberIsNaN(number) || number <= 0) return 0;
      return numberIsFinite(number) ? mathTrunc(number) : Infinity;
    };
    const registerWaiter = (buffer, byteOffset, entry) => {
      let byOffset = waitAsyncRegistry.get(buffer);
      if (byOffset === undefined) {
        byOffset = new Map();
        waitAsyncRegistry.set(buffer, byOffset);
      }
      let queue = byOffset.get(byteOffset);
      if (queue === undefined) {
        queue = [];
        byOffset.set(byteOffset, queue);
      }
      queue.push(entry);
    };
    const unregisterWaiter = (buffer, byteOffset, entry) => {
      const byOffset = waitAsyncRegistry.get(buffer);
      if (byOffset === undefined) return;
      const queue = byOffset.get(byteOffset);
      if (queue === undefined) return;
      const position = queue.indexOf(entry);
      if (position !== -1) queue.splice(position, 1);
      if (queue.length === 0) {
        byOffset.delete(byteOffset);
        if (byOffset.size === 0) waitAsyncRegistry.delete(buffer);
      }
    };
    const waitAsync = function waitAsync(typedArray, index, value, timeout = Infinity) {
      if (!isWaitableTypedArray(typedArray) ||
          !(typedArray.buffer instanceof SharedArrayBuffer)) {
        throw new TypeError(`${objectToString.call(typedArray)} is not an Int32Array or BigInt64Array backed by a SharedArrayBuffer`);
      }
      const idx = toAtomicIndex(typedArray, index);
      const current = atomicsLoad(typedArray, idx);
      const expected = typedArray instanceof bigInt64ArrayCtor
        ? BigInt.asIntN(64, value)
        : value | 0;
      if (current !== expected) return { async: false, value: "not-equal" };
      let delay = timeout === undefined ? Infinity : +timeout;
      if (numberIsNaN(delay)) delay = Infinity;
      if (delay <= 0) return { async: false, value: "timed-out" };
      const buffer = typedArray.buffer;
      const byteOffset = typedArray.byteOffset + idx * typedArray.BYTES_PER_ELEMENT;
      return {
        async: true,
        value: new PromiseCtor((resolve) => {
          let settled = false;
          let timer = null;
          let poll = null;
          let wait = 1;
          const deadline = numberIsFinite(delay) ? dateNow() + delay : Infinity;
          const cleanup = () => {
            if (settled) return false;
            settled = true;
            if (timer !== null) {
              clearTimeout(timer);
              timer = null;
            }
            if (poll !== null) {
              clearTimeout(poll);
              poll = null;
            }
            unregisterWaiter(buffer, byteOffset, entry);
            return true;
          };
          const finish = (result) => {
            if (!cleanup()) return;
            resolve(result);
          };
          const entry = { resolve, cleanup };
          registerWaiter(buffer, byteOffset, entry);
          const schedulePoll = () => {
            if (settled) return;
            let next = wait;
            if (numberIsFinite(deadline)) {
              const remaining = deadline - dateNow();
              if (remaining <= 0) {
                finish(atomicsLoad(typedArray, idx) !== expected ? "ok" : "timed-out");
                return;
              }
              if (next > remaining) next = remaining;
            }
            poll = setTimeout(() => {
              poll = null;
              if (atomicsLoad(typedArray, idx) !== expected) {
                finish("ok");
                return;
              }
              if (wait < 16) wait *= 2;
              schedulePoll();
            }, next);
            poll.unref();
          };
          schedulePoll();
          if (numberIsFinite(delay)) {
            timer = setTimeout(() => finish("timed-out"), delay);
            timer.unref();
          }
        }),
      };
    };
    const notify = function notify(typedArray, index, count) {
      if (!isWaitableTypedArray(typedArray)) {
        return nativeAtomicsNotify(typedArray, index, count);
      }
      const buffer = typedArray.buffer;
      const byOffset = waitAsyncRegistry.get(buffer);
      if (byOffset === undefined) {
        return nativeAtomicsNotify(typedArray, index, count);
      }
      const idx = toAtomicIndex(typedArray, index);
      const maxCount = normalizeNotifyCount(count);
      if (maxCount === 0) return 0;
      const byteOffset = typedArray.byteOffset + idx * typedArray.BYTES_PER_ELEMENT;
      const queue = byOffset.get(byteOffset);
      let woken = 0;
      if (queue !== undefined) {
        const wakeCount = maxCount < queue.length ? maxCount : queue.length;
        const wokenEntries = queue.splice(0, wakeCount);
        if (queue.length === 0) {
          byOffset.delete(byteOffset);
          if (byOffset.size === 0) waitAsyncRegistry.delete(buffer);
        }
        for (let i = 0; i < wokenEntries.length; i++) {
          const entry = wokenEntries[i];
          if (entry.cleanup()) {
            woken += 1;
            entry.resolve("ok");
          }
        }
      }
      const remaining = maxCount === Infinity ? Infinity : maxCount - woken;
      const nativeWoken = remaining > 0
        ? nativeAtomicsNotify(typedArray, idx, remaining)
        : 0;
      return woken + nativeWoken;
    };
    Object.defineProperty(Atomics, "waitAsync", {
      value: waitAsync,
      writable: true,
      configurable: true,
    });
    Object.defineProperty(Atomics, "notify", {
      value: notify,
      writable: true,
      configurable: true,
    });
  }

  hidden(globalThis, "__thinpack", thinpack);


  // QuickJS CallSite objects only expose the base V8 fields. Node packages such as
  // depd and Express read the remaining accessors (`isEval`, `getEvalOrigin`,
  // `getThis`, ...). Patch CallSite.prototype lazily on the first assignment to
  // `Error.prepareStackTrace` so cold starts that never inspect CallSites avoid
  // an eager `new Error().stack` allocation.
  let callSitePatched = false;
  const nativePrepareDesc = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace");
  const patchCallSitePrototype = () => {
    if (callSitePatched) return;
    callSitePatched = true;
    const previousPrepareStackTrace = Error.prepareStackTrace;
    let callSitePrototype = null;
    try {
      Error.prepareStackTrace = (_, frames) => frames;
      const frames = new Error().stack;
      if (Array.isArray(frames) && frames.length > 0 &&
          (typeof frames[0] === "object" || typeof frames[0] === "function")) {
        callSitePrototype = Object.getPrototypeOf(frames[0]);
      }
    } finally {
      Error.prepareStackTrace = previousPrepareStackTrace;
    }
    if (callSitePrototype !== null) {
      const defineCallSite = (name, value) => {
        if (typeof callSitePrototype[name] !== "function") {
          Object.defineProperty(callSitePrototype, name, {
            value, writable: true, enumerable: false, configurable: true,
          });
        }
      };
      const nativeGetColumnNumber = callSitePrototype.getColumnNumber;
      if (typeof nativeGetColumnNumber === "function") {
        Object.defineProperty(callSitePrototype, "getColumnNumber", {
          value: function getColumnNumber() {
            const column = nativeGetColumnNumber.call(this);
            if (typeof column === "number" &&
                column >= CJS_WRAPPER_OFFSET &&
                this.getLineNumber() === 1 &&
                cjsWrappedFiles.has(this.getFileName())) {
              return column > CJS_WRAPPER_OFFSET ? column - CJS_WRAPPER_OFFSET : 1;
            }
            return column;
          },
          writable: true,
          enumerable: false,
          configurable: true,
        });
      }
      defineCallSite("getScriptNameOrSourceURL", function() { return this.getFileName(); });
      defineCallSite("getEvalOrigin", function() {
        const file = this.getFileName();
        return file === null || file === undefined ? undefined : `eval at unknown (${file})`;
      });
      defineCallSite("getPromiseIndex", function() { return null; });
      defineCallSite("getPosition", function() { return this.getLineNumber() ?? 0; });
      defineCallSite("getThis", function() { return undefined; });
      defineCallSite("getTypeName", function() { return undefined; });
      defineCallSite("getMethodName", function() { return null; });
      defineCallSite("isToplevel", function() {
        if (this.isNative() || this.isConstructor()) return false;
        const typeName = this.getTypeName();
        return typeName === null || typeName === undefined;
      });
      defineCallSite("isEval", function() {
        const file = this.getFileName();
        return file === "<input>" || file === "<eval>";
      });
      defineCallSite("isAsync", function() { return false; });
      defineCallSite("isPromiseAll", function() { return false; });
    }
  };
  if (nativePrepareDesc !== undefined && nativePrepareDesc.configurable) {
    let currentPrepareValue = nativePrepareDesc.value;
    Object.defineProperty(Error, "prepareStackTrace", {
      configurable: true,
      enumerable: nativePrepareDesc.enumerable,
      get() {
        return nativePrepareDesc.get !== undefined
          ? nativePrepareDesc.get.call(this)
          : currentPrepareValue;
      },
      set(value) {
        if (typeof value === "function" && !callSitePatched) {
          Object.defineProperty(Error, "prepareStackTrace", nativePrepareDesc);
          patchCallSitePrototype();
          Error.prepareStackTrace = value;
          return;
        }
        if (nativePrepareDesc.set !== undefined) {
          nativePrepareDesc.set.call(this, value);
        } else {
          currentPrepareValue = value;
        }
      },
    });
  } else {
    patchCallSitePrototype();
  }

  // QuickJS compiles `new Function` bodies under the synthetic filename
  // `<input>`, so a dynamic `import()` inside them cannot be resolved relative
  // to the calling file. Compile import-bearing bodies with the caller's file
  // URL through the engine's eval-context hook, matching V8/Node capture of the
  // creating script while leaving ordinary `Function` calls on the native path.
  const NativeFunction = Function;
  const ReflectApply = Reflect.apply;
  const ReflectConstruct = Reflect.construct;
  const importCall = /\bimport\s*\(/;
  const callerFile = () => {
    const stack = new Error().stack;
    if (typeof stack !== "string") return null;
    for (const line of stack.split("\n")) {
      let match = /\((.*):\d+:\d+\)\s*$/.exec(line);
      if (match === null) match = /^\s*at\s+(.*):\d+:\d+\s*$/.exec(line);
      if (match === null) continue;
      const file = match[1];
      if (file.startsWith("file:") || file.startsWith("/") ||
          /^[A-Za-z]:[\\/]/.test(file) ||
          file === "[eval]" || file === "[worker eval]") {
        return file;
      }
    }
    return null;
  };
  const compileDynamicFunction = (args, newTarget) => {
    const filename = callerFile();
    if (filename === null) return null;
    const params = [];
    for (let index = 0; index < args.length - 1; index++) {
      const arg = args[index];
      if (typeof arg === "symbol") return null;
      params.push(String(arg));
    }
    const body = args[args.length - 1];
    const source = "(function anonymous(" + params.join(",") + "\n) {\n" + body + "\n})";
    const [fn, error] = core.coreEvalContext(source, filename);
    if (error !== null && error !== undefined) throw error.thrown;
    if (newTarget !== null) {
      const proto = newTarget.prototype;
      if (proto !== null && (typeof proto === "object" || typeof proto === "function")) {
        Object.setPrototypeOf(fn, proto);
      }
    }
    return fn;
  };
  function ThinpackFunction(body) {
    const nt = new.target;
    const len = arguments.length;
    if (len > 0) {
      const last = arguments[len - 1];
      if (typeof last === "string" && last.includes("import") && importCall.test(last)) {
        const compiled = compileDynamicFunction(arguments, nt === undefined ? null : nt);
        if (compiled !== null) return compiled;
      }
    }
    if (nt === undefined) {
      if (len === 0) return NativeFunction();
      if (len === 1) return NativeFunction(body);
      return ReflectApply(NativeFunction, this, arguments);
    }
    if (nt === ThinpackFunction) {
      if (len === 0) return new NativeFunction();
      if (len === 1) return new NativeFunction(body);
      return ReflectConstruct(NativeFunction, arguments, NativeFunction);
    }
    return ReflectConstruct(NativeFunction, arguments, nt);
  }
  Object.defineProperty(ThinpackFunction, "name", {
    value: "Function", writable: false, enumerable: false, configurable: true,
  });
  Object.defineProperty(ThinpackFunction, "prototype", {
    value: NativeFunction.prototype, writable: false, enumerable: false, configurable: false,
  });
  Object.defineProperty(NativeFunction.prototype, "constructor", {
    value: ThinpackFunction, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(globalThis, "Function", {
    value: ThinpackFunction, writable: true, enumerable: false, configurable: true,
  });

  // QuickJS-NG 0.18 applies its `/v` character-class checks outside classes,
  // rejecting literal `-`, `/`, and doubled punctuators. Rewrite those
  // characters to equivalent escapes before the engine compiles the pattern.
  const NativeRegExp = RegExp;
  const rewriteUnicodeSetsPattern = (pattern) => {
    const length = pattern.length;
    let output = "";
    let index = 0;
    let classDepth = 0;
    let changed = false;
    const isDoubledLiteral = (code) =>
      code === 33 || code === 35 || code === 37 || code === 38 || code === 44 ||
      code === 58 || code === 59 || code === 60 || code === 61 || code === 62 ||
      code === 64 || code === 96 || code === 126;
    while (index < length) {
      const code = pattern.charCodeAt(index);
      if (code === 92) {
        let end = index + 1;
        if (end < length) {
          const next = pattern.charCodeAt(end);
          end += 1;
          if ((next === 112 || next === 80 || next === 113 || next === 117) &&
              end < length && pattern.charCodeAt(end) === 123) {
            let depth = 0;
            while (end < length) {
              const current = pattern.charCodeAt(end);
              end += 1;
              if (current === 92) {
                if (end < length) end += 1;
                continue;
              }
              if (current === 123) depth += 1;
              else if (current === 125) {
                depth -= 1;
                if (depth === 0) break;
              }
            }
          } else if (next === 107 && end < length && pattern.charCodeAt(end) === 60) {
            while (end < length) {
              const current = pattern.charCodeAt(end);
              end += 1;
              if (current === 62) break;
            }
          }
        }
        output += pattern.slice(index, end);
        index = end;
        continue;
      }
      if (code === 91) {
        classDepth += 1;
        output += "[";
        index += 1;
        continue;
      }
      if (code === 93 && classDepth > 0) {
        classDepth -= 1;
        output += "]";
        index += 1;
        continue;
      }
      if (classDepth > 0) {
        output += pattern[index];
        index += 1;
        continue;
      }
      if (code === 40 && pattern.charCodeAt(index + 1) === 63) {
        const third = pattern.charCodeAt(index + 2);
        if (third === 58 || third === 61 || third === 33) {
          output += pattern.slice(index, index + 3);
          index += 3;
          continue;
        }
        if (third === 60) {
          const fourth = pattern.charCodeAt(index + 3);
          if (fourth === 61 || fourth === 33) {
            output += pattern.slice(index, index + 4);
            index += 4;
            continue;
          }
          let end = index + 3;
          while (end < length) {
            const current = pattern.charCodeAt(end);
            end += 1;
            if (current === 92 && end < length) {
              end += 1;
              continue;
            }
            if (current === 62) break;
          }
          output += pattern.slice(index, end);
          index = end;
          continue;
        }
        if (third === 105 || third === 109 || third === 115 || third === 45) {
          let end = index + 2;
          while (end < length) {
            const current = pattern.charCodeAt(end);
            if (current !== 105 && current !== 109 && current !== 115 && current !== 45) {
              break;
            }
            end += 1;
          }
          if (pattern.charCodeAt(end) === 58) {
            output += pattern.slice(index, end + 1);
            index = end + 1;
            continue;
          }
        }
      }
      if (code === 45) {
        output += "\\x2d";
        index += 1;
        changed = true;
        continue;
      }
      if (code === 47) {
        output += "\\/";
        index += 1;
        changed = true;
        continue;
      }
      if (isDoubledLiteral(code) && index + 1 < length &&
          pattern.charCodeAt(index + 1) === code) {
        output += "\\x" + code.toString(16).padStart(2, "0");
        index += 1;
        changed = true;
        continue;
      }
      output += pattern[index];
      index += 1;
    }
    return changed ? output : null;
  };
  function ThinpackRegExp(pattern, flags) {
    const nt = new.target;
    if (flags === undefined) {
      if (nt === undefined) {
        return arguments.length === 0 ? NativeRegExp() : NativeRegExp(pattern);
      }
      if (pattern instanceof NativeRegExp) {
        const pFlags = pattern.flags;
        if (typeof pFlags === "string" && pFlags.includes("v")) {
          const rewritten = rewriteUnicodeSetsPattern(pattern.source);
          if (rewritten !== null) {
            return nt === ThinpackRegExp
              ? new NativeRegExp(rewritten, pFlags)
              : ReflectConstruct(NativeRegExp, [rewritten, pFlags], nt);
          }
        }
      }
      if (nt === ThinpackRegExp) {
        return arguments.length === 0 ? new NativeRegExp() : new NativeRegExp(pattern);
      }
      return ReflectConstruct(NativeRegExp, arguments, nt);
    }
    if (typeof flags === "string" && flags.includes("v")) {
      const source = pattern instanceof NativeRegExp
        ? pattern.source
        : (typeof pattern === "string" ? pattern : null);
      if (source !== null) {
        const rewritten = rewriteUnicodeSetsPattern(source);
        if (rewritten !== null) pattern = rewritten;
      }
    }
    if (nt === undefined) return NativeRegExp(pattern, flags);
    return nt === ThinpackRegExp
      ? new NativeRegExp(pattern, flags)
      : ReflectConstruct(NativeRegExp, [pattern, flags], nt);
  }
  Object.defineProperty(ThinpackRegExp, "name", {
    value: "RegExp", writable: false, enumerable: false, configurable: true,
  });
  Object.defineProperty(ThinpackRegExp, "prototype", {
    value: NativeRegExp.prototype, writable: false, enumerable: false, configurable: false,
  });
  for (const key of Reflect.ownKeys(NativeRegExp)) {
    if (key === "length" || key === "name" || key === "prototype") continue;
    const desc = Object.getOwnPropertyDescriptor(NativeRegExp, key);
    if (desc !== undefined) Object.defineProperty(ThinpackRegExp, key, desc);
  }
  Object.defineProperty(NativeRegExp.prototype, "constructor", {
    value: ThinpackRegExp, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(globalThis, "RegExp", {
    value: ThinpackRegExp, writable: true, enumerable: false, configurable: true,
  });

  // Node/V8 expose legacy RegExp static properties backed by an immutable
  // snapshot of the last successful match captured in C (`regexp_legacy.rs`).
  const stringSlice = String.prototype.slice;
  const getRegExpInput = () => core.regexpInput();
  const setRegExpInput = function setInput(value) {
    core.setRegexpInputOverride(value);
  };
  const getRegExpLastMatch = () => core.regexpLastMatch();
  const getRegExpLastParen = () => core.regexpLastParen();
  const getRegExpLeftContext = () =>
    stringSlice.call(core.regexpRawInput(), 0, core.regexpMatchIndex());
  const getRegExpRightContext = () =>
    stringSlice.call(
      core.regexpRawInput(),
      core.regexpMatchIndex() + core.regexpLastMatch().length,
    );
  const ignoreRegExpStaticSet = function setStatic() {};
  const defineRegExpLegacyProperty = (name, get, set) => {
    Object.defineProperty(ThinpackRegExp, name, {
      get, set, enumerable: false, configurable: true,
    });
  };
  defineRegExpLegacyProperty("input", getRegExpInput, setRegExpInput);
  defineRegExpLegacyProperty("$_", getRegExpInput, setRegExpInput);
  defineRegExpLegacyProperty("lastMatch", getRegExpLastMatch, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$&", getRegExpLastMatch, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("lastParen", getRegExpLastParen, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$+", getRegExpLastParen, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("leftContext", getRegExpLeftContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$`", getRegExpLeftContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("rightContext", getRegExpRightContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$'", getRegExpRightContext, ignoreRegExpStaticSet);
  for (let index = 1; index <= 9; index++) {
    defineRegExpLegacyProperty(
      `$${index}`,
      () => core.regexpCapture(index),
      ignoreRegExpStaticSet,
    );
  }
})();
