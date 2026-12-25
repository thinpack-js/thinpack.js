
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
  const extractFrameFile = (line) => {
    if (!line.startsWith("    at ")) return null;
    if (line.endsWith(")")) {
      const open = line.indexOf(" (", 7);
      if (open === -1) return null;
      const inner = line.slice(open + 2, -1);
      if (inner === "native") return "native";
      const lastColon = inner.lastIndexOf(":");
      if (lastColon <= 0) return null;
      const prevColon = inner.lastIndexOf(":", lastColon - 1);
      return prevColon > 0 ? inner.slice(0, prevColon) : null;
    }
    const loc = line.slice(7);
    const lastColon = loc.lastIndexOf(":");
    if (lastColon <= 0) return null;
    const prevColon = loc.lastIndexOf(":", lastColon - 1);
    return prevColon > 0 ? loc.slice(0, prevColon) : null;
  };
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
    for (let index = 0; index < lines.length; index++) {
      const line = lines[index];
      if ((line === "    at call (native)" || line === "    at apply (native)") &&
          index + 1 < lines.length &&
          isInternalStackFile(extractFrameFile(lines[index + 1]))) {
        continue;
      }
      const file = extractFrameFile(line);
      if (isInternalStackFile(file)) {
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
      kept.push(formatted);
    }
    return kept.join("\n");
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
        if (!repeating && handle !== null && typeof handle === "object") {
          handle._destroyed = true;
        }
      }
      return true;
    },
    makeError,
    bigIntToString: (value) => StringCtor(value),
    bigIntFromString: (text) => BigIntCtor(text),
    arrayBufferViewBytes: (value) =>
      arrayBufferIsView(value)
        ? new Uint8ArrayCtor(value.buffer, value.byteOffset, value.byteLength)
        : null,
    writeArrayBufferViewBytes: (target, source) => {
      if (!arrayBufferIsView(target)) {
        return "mutable buffer argument is not an ArrayBuffer view";
      }
      let view;
      try {
        view = new Uint8ArrayCtor(target.buffer, target.byteOffset, target.byteLength);
      } catch (error) {
        const detail = error instanceof Error ? `: ${error.message}` : "";
        return `mutable buffer argument is detached${detail}`;
      }
      if (view.length !== source.length) {
        return `mutable buffer length changed from ${source.length} to ${view.length}`;
      }
      view.set(source);
      return "";
    },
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
  // `getThis`, ...), so extend the prototype with the values derivable from the
  // native frame data and conservative placeholders for details QuickJS does not
  // retain.
  const previousPrepareStackTrace = Error.prepareStackTrace;
  let callSitePrototype = null;
  try {
    Error.prepareStackTrace = (_, frames) => frames;
    const probe = new Error();
    const frames = probe.stack;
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
    defineCallSite("isToplevel", function() { return false; });
    defineCallSite("isEval", function() {
      const file = this.getFileName();
      return file === "<input>" || file === "<eval>";
    });
    defineCallSite("isAsync", function() { return false; });
    defineCallSite("isPromiseAll", function() { return false; });
  }

  // QuickJS compiles `new Function` bodies under the synthetic filename
  // `<input>`, so a dynamic `import()` inside them cannot be resolved relative
  // to the calling file. Compile import-bearing bodies with the caller's file
  // URL through the engine's eval-context hook, matching V8/Node capture of the
  // creating script while leaving ordinary `Function` calls on the native path.
  const NativeFunction = Function;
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
    if (args.length === 0) return null;
    const body = args[args.length - 1];
    if (typeof body !== "string" || !importCall.test(body)) return null;
    const filename = callerFile();
    if (filename === null) return null;
    const params = [];
    for (let index = 0; index < args.length - 1; index++) {
      const arg = args[index];
      if (typeof arg === "symbol") return null;
      params.push(String(arg));
    }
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
  const ThinpackFunction = new Proxy(NativeFunction, {
    apply(target, thisArg, args) {
      return compileDynamicFunction(args, null) ?? Reflect.apply(target, thisArg, args);
    },
    construct(target, args, newTarget) {
      return compileDynamicFunction(args, newTarget) ?? Reflect.construct(target, args, newTarget);
    },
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
  const rewriteRegExpArgs = (args) => {
    if (args.length === 0) return null;
    const pattern = args[0];
    const flags = args[1];
    let source;
    let rewrittenFlags = flags;
    if (pattern instanceof NativeRegExp) {
      const effectiveFlags = flags === undefined ? pattern.flags : flags;
      if (typeof effectiveFlags !== "string" || !effectiveFlags.includes("v")) return null;
      source = rewriteUnicodeSetsPattern(pattern.source);
      if (source === null) return null;
      if (flags === undefined) rewrittenFlags = pattern.flags;
    } else if (typeof pattern === "string" && typeof flags === "string" &&
               flags.includes("v")) {
      source = rewriteUnicodeSetsPattern(pattern);
      if (source === null) return null;
    } else {
      return null;
    }
    const result = Array.prototype.slice.call(args);
    result[0] = source;
    if (rewrittenFlags !== undefined) result[1] = rewrittenFlags;
    return result;
  };
  const ThinpackRegExp = new Proxy(NativeRegExp, {
    apply(target, thisArg, args) {
      if (args.length === 0 || (args[0] instanceof NativeRegExp && args[1] === undefined)) {
        return Reflect.apply(target, thisArg, args);
      }
      return Reflect.apply(target, thisArg, rewriteRegExpArgs(args) ?? args);
    },
    construct(target, args, newTarget) {
      const rewritten = rewriteRegExpArgs(args) ?? args;
      return Reflect.construct(target, rewritten, newTarget === ThinpackRegExp ? target : newTarget);
    },
  });
  Object.defineProperty(NativeRegExp.prototype, "constructor", {
    value: ThinpackRegExp, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(globalThis, "RegExp", {
    value: ThinpackRegExp, writable: true, enumerable: false, configurable: true,
  });

  // Node/V8 expose legacy RegExp static properties backed by the last
  // successful match. QuickJS does not implement them, so update them from
  // every successful native exec, which also covers test, match, matchAll,
  // replace, and split through RegExpExec.
  const NativeRegExpExec = NativeRegExp.prototype.exec;
  const stringSlice = String.prototype.slice;
  const regexpLegacyState = {
    input: "",
    matchInput: "",
    matchIndex: 0,
    lastMatch: "",
    lastParen: "",
    captureCount: 0,
    captures: ["", "", "", "", "", "", "", "", ""],
  };
  const captureText = (value) => (typeof value === "string" ? value : "");
  const getRegExpLastMatch = () => regexpLegacyState.lastMatch;
  const getRegExpLastParen = () => regexpLegacyState.lastParen;
  const getRegExpLeftContext = () =>
    stringSlice.call(regexpLegacyState.matchInput, 0, regexpLegacyState.matchIndex);
  const getRegExpRightContext = () =>
    stringSlice.call(
      regexpLegacyState.matchInput,
      regexpLegacyState.matchIndex + regexpLegacyState.lastMatch.length,
    );
  const regexpExec = function exec(string) {
    const result = Reflect.apply(NativeRegExpExec, this, arguments);
    if (result !== null) {
      const state = regexpLegacyState;
      const input = result.input;
      const captureCount = result.length - 1;
      state.input = input;
      state.matchInput = input;
      state.matchIndex = result.index;
      state.lastMatch = result[0];
      state.lastParen = captureCount > 0 ? captureText(result[captureCount]) : "";
      const copied = captureCount < 9 ? (captureCount > 0 ? captureCount : 0) : 9;
      for (let index = 0; index < copied; index++) {
        state.captures[index] = captureText(result[index + 1]);
      }
      for (let index = copied; index < state.captureCount; index++) {
        state.captures[index] = "";
      }
      state.captureCount = copied;
    }
    return result;
  };
  Object.defineProperty(NativeRegExp.prototype, "exec", {
    value: regexpExec, writable: true, enumerable: false, configurable: true,
  });
  const defineRegExpLegacyProperty = (name, get, set) => {
    Object.defineProperty(NativeRegExp, name, {
      get, set, enumerable: false, configurable: true,
    });
  };
  const setRegExpInput = function setInput(value) {
    regexpLegacyState.input = `${value}`;
  };
  const ignoreRegExpStaticSet = function setStatic() {};
  for (const name of ["input", "$_"]) {
    defineRegExpLegacyProperty(
      name,
      () => regexpLegacyState.input,
      setRegExpInput,
    );
  }
  defineRegExpLegacyProperty("lastMatch", getRegExpLastMatch, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$&", getRegExpLastMatch, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("lastParen", getRegExpLastParen, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$+", getRegExpLastParen, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("leftContext", getRegExpLeftContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$`", getRegExpLeftContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("rightContext", getRegExpRightContext, ignoreRegExpStaticSet);
  defineRegExpLegacyProperty("$'", getRegExpRightContext, ignoreRegExpStaticSet);
  for (let index = 0; index < 9; index++) {
    defineRegExpLegacyProperty(
      `$${index + 1}`,
      () => regexpLegacyState.captures[index],
      ignoreRegExpStaticSet,
    );
  }

  // Track live ArrayBuffer/SharedArrayBuffer storage for `process.memoryUsage`
  // and `v8.getHeapStatistics`. Node gets these from V8's ArrayBuffer backing
  // store accounting; QuickJS's `JS_ComputeMemoryUsage` folds that storage into
  // `memory_used_size`, so the engine facade counts the buffers created through
  // the realm's constructors and releases them through the finalizer.
  const NativeArrayBuffer = globalThis.ArrayBuffer;
  const NativeSharedArrayBuffer = globalThis.SharedArrayBuffer;
  const WeakMapCtor = WeakMap;
  const ReflectConstruct = Reflect.construct;
  const ReflectApply = Reflect.apply;
  const bufferRecords = new WeakMapCtor();
  let arrayBufferBytes = 0;
  let sharedArrayBufferBytes = 0;
  const bufferFinalizer = typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry((record) => {
      if (record.shared) {
        sharedArrayBufferBytes = Math.max(0, sharedArrayBufferBytes - record.bytes);
      } else {
        arrayBufferBytes = Math.max(0, arrayBufferBytes - record.bytes);
      }
    })
    : undefined;
  const updateBufferRecord = (record, bytes) => {
    if (bytes === record.bytes) return;
    const delta = bytes - record.bytes;
    if (record.shared) sharedArrayBufferBytes += delta;
    else arrayBufferBytes += delta;
    record.bytes = bytes;
  };
  const trackBuffer = (buffer) => {
    if (buffer === null || (typeof buffer !== "object" && typeof buffer !== "function")) {
      return;
    }
    const bytes = Number(buffer.byteLength) || 0;
    const existing = bufferRecords.get(buffer);
    if (existing !== undefined) {
      updateBufferRecord(existing, bytes);
      return;
    }
    if (bytes === 0) return;
    const shared = NativeSharedArrayBuffer !== undefined &&
      buffer instanceof NativeSharedArrayBuffer;
    const record = { bytes, shared };
    bufferRecords.set(buffer, record);
    bufferFinalizer?.register(buffer, record);
    if (shared) sharedArrayBufferBytes += bytes;
    else arrayBufferBytes += bytes;
  };
  const markBufferDetached = (buffer) => {
    const record = bufferRecords.get(buffer);
    if (record !== undefined) updateBufferRecord(record, 0);
  };
  const wrapBufferConstructor = (name, NativeCtor) => {
    if (typeof NativeCtor !== "function") return;
    const Wrapped = new Proxy(NativeCtor, {
      construct(target, args, newTarget) {
        const result = ReflectConstruct(
          target,
          args,
          newTarget === Wrapped ? target : newTarget,
        );
        trackBuffer(result);
        return result;
      },
    });
    Object.defineProperty(NativeCtor.prototype, "constructor", {
      value: Wrapped, writable: true, enumerable: false, configurable: true,
    });
    Object.defineProperty(globalThis, name, {
      value: Wrapped, writable: true, enumerable: false, configurable: true,
    });
  };
  const wrapTypedArrayConstructor = (name) => {
    const NativeCtor = globalThis[name];
    if (typeof NativeCtor !== "function") return;
    const Wrapped = new Proxy(NativeCtor, {
      construct(target, args, newTarget) {
        const result = ReflectConstruct(
          target,
          args,
          newTarget === Wrapped ? target : newTarget,
        );
        if (args.length === 0 || result.buffer !== args[0] || !bufferRecords.has(args[0])) {
          trackBuffer(result.buffer);
        }
        return result;
      },
      apply(target, thisArg, args) {
        const result = ReflectApply(target, thisArg, args);
        if (args.length === 0 || result.buffer !== args[0] || !bufferRecords.has(args[0])) {
          trackBuffer(result.buffer);
        }
        return result;
      },
    });
    Object.defineProperty(NativeCtor.prototype, "constructor", {
      value: Wrapped, writable: true, enumerable: false, configurable: true,
    });
    Object.defineProperty(globalThis, name, {
      value: Wrapped, writable: true, enumerable: false, configurable: true,
    });
  };
  const wrapBufferMethod = (proto, name, after) => {
    if (proto === undefined || proto === null) return;
    const original = proto[name];
    if (typeof original !== "function") return;
    const wrapped = new Proxy(original, {
      apply(target, thisArg, args) {
        const result = ReflectApply(target, thisArg, args);
        after(thisArg, result);
        return result;
      },
    });
    Object.defineProperty(proto, name, {
      value: wrapped, writable: true, enumerable: false, configurable: true,
    });
  };

  wrapBufferConstructor("ArrayBuffer", NativeArrayBuffer);
  wrapBufferConstructor("SharedArrayBuffer", NativeSharedArrayBuffer);
  for (const name of [
    "Int8Array", "Uint8Array", "Uint8ClampedArray",
    "Int16Array", "Uint16Array", "Int32Array", "Uint32Array",
    "Float16Array", "Float32Array", "Float64Array",
    "BigInt64Array", "BigUint64Array",
  ]) {
    wrapTypedArrayConstructor(name);
  }
  const arrayBufferPrototype = NativeArrayBuffer.prototype;
  wrapBufferMethod(arrayBufferPrototype, "slice", (_buffer, result) => {
    trackBuffer(result);
  });
  wrapBufferMethod(arrayBufferPrototype, "resize", (buffer) => {
    trackBuffer(buffer);
  });
  wrapBufferMethod(arrayBufferPrototype, "transfer", (buffer, result) => {
    markBufferDetached(buffer);
    trackBuffer(result);
  });
  wrapBufferMethod(arrayBufferPrototype, "transferToFixedLength", (buffer, result) => {
    markBufferDetached(buffer);
    trackBuffer(result);
  });
  const sharedArrayBufferPrototype = NativeSharedArrayBuffer?.prototype;
  wrapBufferMethod(sharedArrayBufferPrototype, "slice", (_buffer, result) => {
    trackBuffer(result);
  });
  wrapBufferMethod(sharedArrayBufferPrototype, "grow", (buffer) => {
    trackBuffer(buffer);
  });
  const typedArrayPrototype = Object.getPrototypeOf(globalThis.Uint8Array.prototype);
  for (const name of ["slice", "map", "filter", "toReversed", "toSorted", "with", "toSpliced"]) {
    wrapBufferMethod(typedArrayPrototype, name, (_array, result) => {
      if (result !== null && typeof result === "object") trackBuffer(result.buffer);
    });
  }
  hidden(core, "arrayBufferUsage", () => ({
    external: arrayBufferBytes,
    arrayBuffers: arrayBufferBytes + sharedArrayBufferBytes,
  }));
  hidden(core, "markArrayBufferDetached", markBufferDetached);
})();
