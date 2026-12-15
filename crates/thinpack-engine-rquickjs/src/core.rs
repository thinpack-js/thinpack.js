//! Production-compatible hidden `__thinpack.core` facade for the rquickjs backend.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::rc::Rc;

use rquickjs::context::EvalOptions;
use rquickjs::function::Opt;
use rquickjs::promise::PromiseHookType;
use rquickjs::{Array, Ctx, Exception, Filter, Function, Object, Persistent, Runtime, Value, qjs};

use crate::{ModuleStore, RegisteredModules};

const CORE_FACADE: &str = r#"
(() => {
  const engineCore = globalThis.__engineCore;
  const thinpack = globalThis.__thinpack;
  if (engineCore === undefined || thinpack === undefined) {
    throw new Error("thinpack runtime bootstrap did not install hidden internals");
  }
  const hidden = (target, name, value) => Object.defineProperty(target, name, {
    value, writable: false, configurable: false, enumerable: false,
  });
  const ErrorCtor = Error, TypeErrorCtor = TypeError;
  const MapCtor = Map, WeakMapCtor = WeakMap, WeakSetCtor = WeakSet;
  const SetCtor = Set, PromiseCtor = Promise;
  const ArrayCtor = Array, arrayIsArray = Array.isArray;
  const ArrayBufferCtor = ArrayBuffer, SharedArrayBufferCtor = globalThis.SharedArrayBuffer;
  const ArrayBufferIsView = ArrayBuffer.isView;
  const DataViewCtor = DataView, DateCtor = Date, RegExpCtor = RegExp;
  const Uint8ArrayCtor = Uint8Array;
  const NumberCtor = Number, numberIsFinite = Number.isFinite, mathFloor = Math.floor;
  const numberIsInteger = Number.isInteger;
  const objectKeys = Object.keys, objectDefineProperty = Object.defineProperty;
  const objectToString = Object.prototype.toString;
  const hostObjectBrand = Symbol.for("Deno.core.hostObject");
  const TIMEOUT = 0, INTERVAL = 1, IMMEDIATE = 2;
  const TIMEOUT_MAX = 2147483647;
  const kRefed = Symbol("thinpack.kRefed");
  const timerIdSymbol = engineCore.timerIdSymbol;
  const timerKindSymbol = engineCore.timerKindSymbol;
  const activeImmediates = new MapCtor();
  const loadedScripts = new MapCtor();
  let asyncContext;
  let unhandledPromiseRejectionHandler = null;
  let handledPromiseRejectionHandler = null;

  const timerIdOf = (timer) => {
    if (timer === null || (typeof timer !== "object" && typeof timer !== "function")) {
      return null;
    }
    const id = timer[timerIdSymbol];
    return typeof id === "number" ? id : null;
  };
  const timerKindOf = (timer) => timer[timerKindSymbol];
  const normalizeTimerDelay = (value) => {
    const number = NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) return 1;
    return number > TIMEOUT_MAX ? TIMEOUT_MAX : mathFloor(number);
  };
  const setTimerRef = (timer, refed) => {
    const id = timerIdOf(timer);
    if (id === null) return;
    engineCore.setTimerRef(id, refed);
    timer[kRefed] = refed;
  };
  const refreshTimer = (timer) => {
    const id = timerIdOf(timer);
    if (id === null) return;
    engineCore.refreshTimer(id);
  };
  const cancelTimer = (timer) => {
    const id = timerIdOf(timer);
    if (id === null || timerKindOf(timer) === IMMEDIATE) return;
    if (timer._destroyed === true) return;
    timer._destroyed = true;
    timer._onTimeout = null;
    engineCore.unregisterTimerCallback(id);
    engineCore.clearTimer(id);
  };
  const createTimer = (callback, after, args, isRepeat, isRefed) => {
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("Callback must be a function");
    }
    const delay = normalizeTimerDelay(after === undefined ? 1 : after);
    const kind = isRepeat ? INTERVAL : TIMEOUT;
    const id = engineCore.scheduleTimer(kind, delay, Boolean(isRefed));
    const timer = {
      _idleTimeout: delay,
      _idlePrev: null,
      _idleNext: null,
      _idleStart: null,
      _onTimeout: callback,
      _timerArgs: args,
      _repeat: isRepeat ? delay : null,
      _destroyed: false,
      _timerId: id,
    };
    hidden(timer, timerIdSymbol, id);
    hidden(timer, timerKindSymbol, kind);
    engineCore.registerTimerCallback(
      id,
      callback,
      args === undefined ? [] : args,
      timer,
    );
    return timer;
  };
  const queueImmediate = (immediate) => {
    if (immediate === null ||
        (typeof immediate !== "object" && typeof immediate !== "function")) {
      return;
    }
    const id = engineCore.scheduleTimer(IMMEDIATE, 0, immediate[kRefed] === true);
    if (!Object.prototype.hasOwnProperty.call(immediate, timerIdSymbol)) {
      hidden(immediate, timerIdSymbol, id);
      hidden(immediate, timerKindSymbol, IMMEDIATE);
    }
    activeImmediates.set(id, immediate);
    engineCore.registerTimerCallback(id, () => {
      activeImmediates.delete(id);
      if (immediate._destroyed) return;
      immediate._destroyed = true;
      const onImmediate = immediate._onImmediate;
      const argv = immediate._argv;
      try {
        if (typeof onImmediate === "function") {
          if (argv) onImmediate.apply(immediate, argv);
          else onImmediate.call(immediate);
        }
      } finally {
        immediate._onImmediate = null;
      }
    }, [], immediate);
  };
  const clearImmediate = (immediate) => {
    const id = timerIdOf(immediate);
    if (id === null || timerKindOf(immediate) !== IMMEDIATE) return;
    immediate._destroyed = true;
    immediate._onImmediate = null;
    immediate[kRefed] = null;
    activeImmediates.delete(id);
    engineCore.unregisterTimerCallback(id);
    engineCore.clearTimer(id);
  };
  const immediateRefCount = (_increase, immediate) => {
    if (immediate === null || immediate === undefined) return;
    const id = timerIdOf(immediate);
    if (id === null || !activeImmediates.has(id)) return;
    engineCore.setTimerRef(id, immediate[kRefed] === true);
  };
  const setRejectionHandler = (name, handler) => {
    if (handler === null || handler === undefined) return null;
    if (typeof handler !== "function") {
      throw new TypeErrorCtor(`expected a function for ${name}`);
    }
    return handler;
  };

  const ENVELOPE_KIND = "thinpack.structured-clone";
  const ENVELOPE_VERSION = 1;
  const dataCloneError = (message) => {
    const error = new ErrorCtor(message);
    error.name = "DataCloneError";
    return error;
  };
  const optionsObject = (options) =>
    (options === undefined || options === null ? {} : options);
  const defineOwn = (target, key, value) => {
    objectDefineProperty(target, key, {
      value, writable: true, enumerable: true, configurable: true,
    });
  };
  const parseSerializeOptions = (options) => {
    const opts = optionsObject(options);
    const transferList = [];
    const transferred = opts.transferredArrayBuffers;
    if (transferred !== undefined) {
      if (!arrayIsArray(transferred)) {
        throw new TypeErrorCtor("transferredArrayBuffers not an array");
      }
      const seenBuffers = new SetCtor();
      for (let index = 0; index < transferred.length; index++) {
        const buffer = transferred[index];
        if (!(buffer instanceof ArrayBufferCtor)) {
          throw new TypeErrorCtor("item in transferredArrayBuffers not an ArrayBuffer");
        }
        if (seenBuffers.has(buffer)) {
          throw new TypeErrorCtor(
            `ArrayBuffer at index ${index} is present in transferredArrayBuffers more than once`,
          );
        }
        seenBuffers.add(buffer);
        if (buffer.detached) {
          throw dataCloneError(`ArrayBuffer at index ${index} is already detached`);
        }
        if (buffer.immutable === true) {
          throw new TypeErrorCtor("item in transferredArrayBuffers is not transferable");
        }
        transferList.push(buffer);
      }
    }
    let hostIndices = null;
    const hostObjects = opts.hostObjects;
    if (hostObjects !== undefined) {
      if (!arrayIsArray(hostObjects)) throw new TypeErrorCtor("hostObjects not an array");
      hostIndices = new MapCtor();
      for (let index = 0; index < hostObjects.length; index++) {
        const item = hostObjects[index];
        if (!hostIndices.has(item)) hostIndices.set(item, index);
      }
    }
    const rawUncloneable = globalThis.__thinpack_uncloneable;
    const uncloneable =
      rawUncloneable !== undefined && rawUncloneable !== null ? rawUncloneable : null;
    return {
      transferList,
      hostIndices,
      uncloneable,
      forStorage: Boolean(opts.forStorage ?? false),
    };
  };
  const parseDeserializeOptions = (options) => {
    const opts = optionsObject(options);
    let hostObjects = null;
    const rawHostObjects = opts.hostObjects;
    if (rawHostObjects !== undefined) {
      if (!arrayIsArray(rawHostObjects)) throw new TypeErrorCtor("hostObjects not an array");
      hostObjects = rawHostObjects;
    }
    const transferred = opts.transferredArrayBuffers;
    if (transferred !== undefined) {
      if (!arrayIsArray(transferred)) {
        throw new TypeErrorCtor("transferredArrayBuffers not an array");
      }
      for (let index = 0; index < transferred.length; index++) {
        if (typeof transferred[index] !== "number") {
          throw new TypeErrorCtor("item in transferredArrayBuffers not number");
        }
      }
    }
    let deserializers = null;
    const rawDeserializers = opts.deserializers;
    if (rawDeserializers !== undefined) {
      if (rawDeserializers === null ||
          (typeof rawDeserializers !== "object" &&
           typeof rawDeserializers !== "function")) {
        throw new TypeErrorCtor("deserializers not an object");
      }
      deserializers = rawDeserializers;
    }
    return {
      hostObjects,
      deserializers,
      forStorage: Boolean(opts.forStorage ?? false),
    };
  };
  const cloneForSerialize = (value, state) => {
    if (value === null) return null;
    const type = typeof value;
    if (type === "undefined" || type === "boolean" || type === "number" ||
        type === "string" || type === "bigint") {
      return value;
    }
    if (type === "symbol") throw dataCloneError("Symbol could not be cloned");
    if (type === "function") throw dataCloneError("Function could not be cloned");
    if (state.uncloneable !== null && state.uncloneable.has(value)) {
      throw dataCloneError("Value could not be cloned");
    }
    if (state.seen.has(value)) return state.seen.get(value);

    if (hostObjectBrand in value) {
      const method = value[hostObjectBrand];
      if (typeof method === "function") {
        const placeholder = {};
        state.seen.set(value, placeholder);
        const payload = method.call(value);
        const serializedPayload = cloneForSerialize(payload, state);
        state.entries.push({ kind: "host", payload: serializedPayload });
        state.placeholders.push(placeholder);
        return placeholder;
      }
      if (state.hostIndices === null || !state.hostIndices.has(value)) {
        throw dataCloneError("Unsupported object type");
      }
    }
    if (state.hostIndices !== null && state.hostIndices.has(value)) {
      const placeholder = {};
      state.seen.set(value, placeholder);
      state.entries.push({ kind: "hostObject", index: state.hostIndices.get(value) });
      state.placeholders.push(placeholder);
      return placeholder;
    }
    if (SharedArrayBufferCtor !== undefined && value instanceof SharedArrayBufferCtor) {
      if (state.forStorage) {
        throw dataCloneError("SharedArrayBuffer could not be cloned for storage");
      }
      return value;
    }
    if (value instanceof ArrayBufferCtor) return value;
    if (ArrayBufferIsView(value)) {
      if (value instanceof DataViewCtor) {
        const placeholder = {};
        state.seen.set(value, placeholder);
        const buffer = cloneForSerialize(value.buffer, state);
        state.entries.push({
          kind: "dataView",
          buffer,
          byteOffset: value.byteOffset,
          byteLength: value.byteLength,
        });
        state.placeholders.push(placeholder);
        return placeholder;
      }
      cloneForSerialize(value.buffer, state);
      return value;
    }
    if (value instanceof ErrorCtor) {
      throw dataCloneError("Error objects could not be cloned");
    }
    if (value instanceof DateCtor || value instanceof RegExpCtor) return value;
    if (value instanceof MapCtor) {
      const copy = new MapCtor();
      state.seen.set(value, copy);
      for (const entry of value) {
        const key = cloneForSerialize(entry[0], state);
        const item = cloneForSerialize(entry[1], state);
        copy.set(key, item);
      }
      return copy;
    }
    if (value instanceof SetCtor) {
      const copy = new SetCtor();
      state.seen.set(value, copy);
      for (const item of value) copy.add(cloneForSerialize(item, state));
      return copy;
    }
    if (value instanceof WeakMapCtor) throw dataCloneError("WeakMap could not be cloned");
    if (value instanceof WeakSetCtor) throw dataCloneError("WeakSet could not be cloned");
    if (value instanceof PromiseCtor) throw dataCloneError("Promise could not be cloned");
    if (arrayIsArray(value)) {
      const copy = new ArrayCtor(value.length);
      state.seen.set(value, copy);
      for (let index = 0; index < value.length; index++) {
        if (index in value) copy[index] = cloneForSerialize(value[index], state);
      }
      return copy;
    }
    const tag = objectToString.call(value);
    if (tag === "[object Symbol]") throw dataCloneError("Symbol could not be cloned");
    if (tag === "[object Number]" || tag === "[object String]" ||
        tag === "[object Boolean]" || tag === "[object BigInt]") {
      return value;
    }
    const copy = {};
    state.seen.set(value, copy);
    for (const key of objectKeys(value)) {
      defineOwn(copy, key, cloneForSerialize(value[key], state));
    }
    return copy;
  };
  const validateDecoded = (value, seen, pinId, forStorage) => {
    if (value === null || typeof value !== "object") return;
    if (seen.has(value)) return;
    seen.add(value);
    if (SharedArrayBufferCtor !== undefined && value instanceof SharedArrayBufferCtor) {
      if (forStorage) {
        throw dataCloneError("SharedArrayBuffer could not be cloned for storage");
      }
      if (!engineCore.coreValidateSharedArrayBuffer(value, pinId)) {
        throw new TypeErrorCtor(
          "could not deserialize value: invalid SharedArrayBuffer backing store",
        );
      }
      return;
    }
    if (value instanceof ArrayBufferCtor) return;
    if (ArrayBufferIsView(value)) {
      const buffer = value.buffer;
      if (SharedArrayBufferCtor !== undefined && buffer instanceof SharedArrayBufferCtor) {
        if (forStorage) {
          throw dataCloneError("SharedArrayBuffer could not be cloned for storage");
        }
        if (!engineCore.coreValidateSharedArrayBuffer(buffer, pinId)) {
          throw new TypeErrorCtor(
            "could not deserialize value: invalid SharedArrayBuffer backing store",
          );
        }
      }
      return;
    }
    if (value instanceof DateCtor || value instanceof RegExpCtor) return;
    if (value instanceof MapCtor) {
      for (const entry of value) {
        validateDecoded(entry[0], seen, pinId, forStorage);
        validateDecoded(entry[1], seen, pinId, forStorage);
      }
      return;
    }
    if (value instanceof SetCtor) {
      for (const item of value) validateDecoded(item, seen, pinId, forStorage);
      return;
    }
    if (arrayIsArray(value)) {
      for (let index = 0; index < value.length; index++) {
        if (index in value) validateDecoded(value[index], seen, pinId, forStorage);
      }
      return;
    }
    for (const key of objectKeys(value)) {
      validateDecoded(value[key], seen, pinId, forStorage);
    }
  };
  const resolveDeserialized = (value, state) => {
    if (value === null || typeof value !== "object") return value;
    if (state.memo.has(value)) return state.memo.get(value);
    const entry = state.placeholderEntries.get(value);
    if (entry !== undefined) {
      if (entry === null || typeof entry !== "object") {
        throw new TypeErrorCtor(
          "could not deserialize value: invalid structured clone entry",
        );
      }
      if (entry.kind === "dataView") {
        if (!numberIsInteger(entry.byteOffset) || !numberIsInteger(entry.byteLength)) {
          throw new TypeErrorCtor("could not deserialize value: invalid DataView payload");
        }
        const buffer = resolveDeserialized(entry.buffer, state);
        const isArrayBuffer = buffer instanceof ArrayBufferCtor;
        const isShared = SharedArrayBufferCtor !== undefined &&
          buffer instanceof SharedArrayBufferCtor;
        if (!isArrayBuffer && !isShared) {
          throw new TypeErrorCtor("could not deserialize value: invalid DataView buffer");
        }
        const view = new DataViewCtor(buffer, entry.byteOffset, entry.byteLength);
        state.memo.set(value, view);
        return view;
      }
      if (entry.kind === "hostObject") {
        const hostObjects = state.hostObjects;
        const index = entry.index;
        if (hostObjects === null || !numberIsInteger(index) ||
            index < 0 || index >= hostObjects.length) {
          throw new ErrorCtor("Failed to deserialize host object");
        }
        const resolved = hostObjects[index];
        if (resolved === null ||
            (typeof resolved !== "object" && typeof resolved !== "function")) {
          throw new ErrorCtor("Failed to deserialize host object");
        }
        state.memo.set(value, resolved);
        return resolved;
      }
      if (entry.kind === "host") {
        if (state.resolving.has(value)) {
          throw new ErrorCtor("Failed to deserialize host object");
        }
        state.resolving.add(value);
        try {
          const payload = resolveDeserialized(entry.payload, state);
          if (payload === null || typeof payload !== "object") {
            throw new ErrorCtor("Failed to deserialize host object");
          }
          const deserializers = state.deserializers;
          if (deserializers === null) {
            throw new ErrorCtor("Failed to deserialize host object");
          }
          const type = payload.type;
          const deserializer =
            typeof type === "string" ? deserializers[type] : undefined;
          if (typeof deserializer !== "function") {
            throw new ErrorCtor("Failed to deserialize host object");
          }
          const result = deserializer.call(deserializers, payload);
          state.memo.set(value, result);
          return result;
        } finally {
          state.resolving.delete(value);
        }
      }
      throw new TypeErrorCtor(
        "could not deserialize value: unknown structured clone entry",
      );
    }
    if (SharedArrayBufferCtor !== undefined && value instanceof SharedArrayBufferCtor) {
      return value;
    }
    if (value instanceof ArrayBufferCtor) return value;
    if (ArrayBufferIsView(value)) return value;
    if (value instanceof DateCtor || value instanceof RegExpCtor) return value;
    if (value instanceof MapCtor) {
      const copy = new MapCtor();
      state.memo.set(value, copy);
      for (const item of value) {
        const key = resolveDeserialized(item[0], state);
        const entry = resolveDeserialized(item[1], state);
        copy.set(key, entry);
      }
      return copy;
    }
    if (value instanceof SetCtor) {
      const copy = new SetCtor();
      state.memo.set(value, copy);
      for (const item of value) copy.add(resolveDeserialized(item, state));
      return copy;
    }
    if (arrayIsArray(value)) {
      const copy = new ArrayCtor(value.length);
      state.memo.set(value, copy);
      for (let index = 0; index < value.length; index++) {
        if (index in value) copy[index] = resolveDeserialized(value[index], state);
      }
      return copy;
    }
    const tag = objectToString.call(value);
    if (tag === "[object Number]" || tag === "[object String]" ||
        tag === "[object Boolean]" || tag === "[object BigInt]") {
      return value;
    }
    const copy = {};
    state.memo.set(value, copy);
    for (const key of objectKeys(value)) {
      defineOwn(copy, key, resolveDeserialized(value[key], state));
    }
    return copy;
  };
  const bytesView = (bytes) => {
    if (ArrayBufferIsView(bytes)) {
      return new Uint8ArrayCtor(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }
    if (bytes instanceof ArrayBufferCtor) return new Uint8ArrayCtor(bytes);
    throw new TypeErrorCtor(
      "deserialize expects an ArrayBuffer or ArrayBuffer view",
    );
  };

  const core = {};
  hidden(core, "ops", thinpack.ops);
  hidden(core, "refOpPromise", (promise) => {
    const id = engineCore.promiseIdOf(promise);
    return id === null ? false : engineCore.refPromise(id);
  });
  hidden(core, "unrefOpPromise", (promise) => {
    const id = engineCore.promiseIdOf(promise);
    return id === null ? false : engineCore.unrefPromise(id);
  });
  hidden(core, "evalContext", (source, specifier) =>
    engineCore.coreEvalContext(source, specifier));
  hidden(core, "requireEsm", (specifier) =>
    engineCore.coreRequireEsm(String(specifier)));
  hidden(core, "loadExtScript", (specifier) => {
    const key = String(specifier);
    if (loadedScripts.has(key)) return loadedScripts.get(key);
    const result = engineCore.coreLoadExtScript(key);
    loadedScripts.set(key, result);
    return result;
  });
  hidden(core, "serialize", (value, options) => {
    const parsed = parseSerializeOptions(options);
    const state = {
      seen: new MapCtor(),
      entries: [],
      placeholders: [],
      hostIndices: parsed.hostIndices,
      uncloneable: parsed.uncloneable,
      forStorage: parsed.forStorage,
    };
    const root = cloneForSerialize(value, state);
    const envelope = {
      kind: ENVELOPE_KIND,
      version: ENVELOPE_VERSION,
      root,
      placeholders: state.placeholders,
      entries: state.entries,
    };
    const bytes = engineCore.coreEncodeStructuredClone(envelope);
    for (const buffer of parsed.transferList) {
      engineCore.coreDetachArrayBuffer(buffer);
    }
    return bytes;
  });
  hidden(core, "deserialize", (bytes, options) => {
    const parsed = parseDeserializeOptions(options);
    const view = bytesView(bytes);
    const decodedResult = engineCore.coreDecodeStructuredClone(view);
    const decoded = decodedResult[0];
    const pinId = decodedResult[1];
    try {
      if (decoded === null || typeof decoded !== "object" ||
          arrayIsArray(decoded) || decoded.kind !== ENVELOPE_KIND ||
          decoded.version !== ENVELOPE_VERSION ||
          !arrayIsArray(decoded.placeholders) ||
          !arrayIsArray(decoded.entries) ||
          decoded.placeholders.length !== decoded.entries.length) {
        throw new TypeErrorCtor(
          "could not deserialize value: invalid structured clone payload",
        );
      }
      validateDecoded(
        decoded,
        new SetCtor(),
        pinId,
        parsed.forStorage,
      );
      const placeholderEntries = new MapCtor();
      for (let index = 0; index < decoded.placeholders.length; index++) {
        const placeholder = decoded.placeholders[index];
        if (placeholder === null || typeof placeholder !== "object") {
          throw new TypeErrorCtor(
            "could not deserialize value: invalid structured clone placeholder",
          );
        }
        placeholderEntries.set(placeholder, decoded.entries[index]);
      }
      const state = {
        placeholderEntries,
        memo: new MapCtor(),
        resolving: new SetCtor(),
        hostObjects: parsed.hostObjects,
        deserializers: parsed.deserializers,
      };
      return resolveDeserialized(decoded.root, state);
    } finally {
      if (pinId !== 0) engineCore.coreFinishStructuredCloneDecode(pinId);
    }
  });
  hidden(core, "getPromiseDetails", (promise) =>
    engineCore.coreGetPromiseDetails(promise));
  hidden(core, "memoryUsage", () => engineCore.coreMemoryUsage());
  hidden(core, "hostObjectBrand", hostObjectBrand);
  hidden(core, "getAsyncContext", () => asyncContext);
  hidden(core, "setAsyncContext", (value) => {
    asyncContext = value;
  });
  hidden(core, "getOwnNonIndexProperties", engineCore.getOwnNonIndexProperties);
  hidden(core, "setPromiseHooks", engineCore.setPromiseHooks);
  hidden(core, "registerCallback", engineCore.registerCallback);
  hidden(core, "unregisterCallback", engineCore.unregisterCallback);
  hidden(core, "realmCreate", engineCore.realmCreate);
  hidden(core, "realmDestroy", engineCore.realmDestroy);
  hidden(core, "realmRun", engineCore.realmRun);
  hidden(core, "realmCompileFunction", engineCore.realmCompileFunction);
  hidden(core, "normalizeModuleLinkError", engineCore.normalizeModuleLinkError);
  hidden(core, "registerErrorClass", engineCore.registerErrorClass);
  hidden(core, "reportUnhandledException", (error) =>
    engineCore.coreReportUnhandledException(error));
  hidden(core, "setUnhandledPromiseRejectionHandler", (handler) => {
    unhandledPromiseRejectionHandler = setRejectionHandler(
      "setUnhandledPromiseRejectionHandler",
      handler,
    );
  });
  hidden(core, "setHandledPromiseRejectionHandler", (handler) => {
    handledPromiseRejectionHandler = setRejectionHandler(
      "setHandledPromiseRejectionHandler",
      handler,
    );
  });
  hidden(core, "setReportExceptionCallback", (callback) => {
    if (callback === null || callback === undefined) {
      engineCore.reportExceptionCallback = null;
      return;
    }
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("expected a function");
    }
    engineCore.reportExceptionCallback = callback;
  });
  hidden(core, "createTimer", createTimer);
  hidden(core, "cancelTimer", cancelTimer);
  hidden(core, "refreshTimer", refreshTimer);
  hidden(core, "refTimer", (timer) => setTimerRef(timer, true));
  hidden(core, "unrefTimer", (timer) => setTimerRef(timer, false));
  hidden(core, "queueImmediate", queueImmediate);
  hidden(core, "clearImmediate", clearImmediate);
  hidden(core, "immediateRefCount", immediateRefCount);
  hidden(core, "kRefed", kRefed);

  engineCore.notifyUnhandledRejection = (promise, reason) => {
    if (unhandledPromiseRejectionHandler === null) return false;
    return unhandledPromiseRejectionHandler(promise, reason) === true;
  };
  engineCore.notifyHandledRejection = (promise) => {
    if (handledPromiseRejectionHandler !== null) {
      handledPromiseRejectionHandler(promise);
    }
  };

  const nativeQueueMicrotask = globalThis.queueMicrotask;
  const rawPromiseThen = PromiseCtor.prototype.then;
  if (typeof nativeQueueMicrotask === "function") {
    hidden(core, "rawQueueMicrotask", (callback) => nativeQueueMicrotask(callback));
    globalThis.queueMicrotask = (callback) => {
      if (typeof callback !== "function") {
        throw new TypeErrorCtor("expected a function");
      }
      const context = asyncContext;
      return nativeQueueMicrotask(() => {
        const previous = asyncContext;
        asyncContext = context;
        try {
          callback();
        } catch (error) {
          const reporter = engineCore.reportExceptionCallback;
          if (typeof reporter === "function") {
            reporter(error);
            return;
          }
          throw error;
        } finally {
          asyncContext = previous;
        }
      });
    };
  }

  const normalizePromiseError = (error) => {
    if (error !== null && typeof error === "object" &&
        typeof error.message === "string" &&
        error.message.startsWith("Could not find export '")) {
      engineCore.normalizeModuleLinkError(error);
    }
    return error;
  };
  const wrapPromiseHandler = (handler, context, rejection) => {
    if (typeof handler !== "function") return handler;
    return function (...args) {
      if (rejection && args.length > 0) args[0] = normalizePromiseError(args[0]);
      const previous = asyncContext;
      asyncContext = context;
      try {
        return Reflect.apply(handler, this, args);
      } finally {
        asyncContext = previous;
      }
    };
  };
  hidden(core, "rawPromiseThen", (promise, onFulfilled, onRejected) =>
    Reflect.apply(rawPromiseThen, promise, [onFulfilled, onRejected]));
  PromiseCtor.prototype.then = function (onFulfilled, onRejected) {
    const context = asyncContext;
    return Reflect.apply(rawPromiseThen, this, [
      wrapPromiseHandler(onFulfilled, context, false),
      wrapPromiseHandler(onRejected, context, true),
    ]);
  };

  hidden(thinpack, "core", core);
  Object.freeze(core);
  Object.freeze(thinpack);
})();
"#;

#[derive(Default)]
pub(crate) struct RealmTable {
    next_id: u32,
    contexts: HashMap<u32, rquickjs::Context>,
}

impl RealmTable {
    pub(crate) fn clear(&mut self) {
        self.contexts.clear();
    }
}

#[derive(Default)]
pub(crate) struct PromiseHooksState {
    init: Option<Persistent<Value<'static>>>,
    before: Option<Persistent<Value<'static>>>,
    after: Option<Persistent<Value<'static>>>,
    resolve: Option<Persistent<Value<'static>>>,
}

impl PromiseHooksState {
    pub(crate) fn clear(&mut self) {
        self.init = None;
        self.before = None;
        self.after = None;
        self.resolve = None;
    }
}

pub(crate) fn install_promise_hook(runtime: &Runtime, state: Rc<RefCell<PromiseHooksState>>) {
    runtime.set_promise_hook(Some(Box::new(move |ctx, kind, promise, parent| {
        let persistent = {
            let Ok(hooks) = state.try_borrow() else {
                return;
            };
            match kind {
                PromiseHookType::Init => hooks.init.clone(),
                PromiseHookType::Before => hooks.before.clone(),
                PromiseHookType::After => hooks.after.clone(),
                PromiseHookType::Resolve => hooks.resolve.clone(),
            }
        };
        let Some(persistent) = persistent else {
            return;
        };
        let Ok(value) = persistent.restore(&ctx) else {
            return;
        };
        let Some(function) = value.into_function() else {
            return;
        };
        let result: rquickjs::Result<Value<'_>> = match kind {
            PromiseHookType::Init => function.call((promise, parent)),
            PromiseHookType::Before | PromiseHookType::After | PromiseHookType::Resolve => {
                function.call((promise,))
            }
        };
        if matches!(result, Err(rquickjs::Error::Exception)) {
            let _ = ctx.catch();
        }
    })));
}

pub(crate) fn install_core_facade<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    callbacks: &Rc<RefCell<crate::host::CallbackTable>>,
    realms: &Rc<RefCell<RealmTable>>,
    runtime: &Runtime,
    promise_hooks: &Rc<RefCell<PromiseHooksState>>,
) -> rquickjs::Result<()> {
    let helpers: Object<'js> = ctx.globals().get("__engineCore")?;
    helpers.set("coreEvalContext", eval_context_function(ctx)?)?;
    helpers.set("coreRequireEsm", require_esm_function(ctx, registered)?)?;
    helpers.set("coreGetPromiseDetails", promise_details_function(ctx)?)?;
    helpers.set("coreMemoryUsage", memory_usage_function(ctx)?)?;
    helpers.set(
        "coreLoadExtScript",
        load_ext_script_function(ctx, registered.modules())?,
    )?;
    helpers.set(
        "coreReportUnhandledException",
        report_unhandled_exception_function(ctx)?,
    )?;
    {
        let modules = Rc::clone(registered.modules());
        helpers.set(
            "normalizeModuleLinkError",
            Function::new(ctx.clone(), move |error: Value<'js>| {
                crate::rewrite_link_error_value(&modules, &error);
            })?,
        )?;
    }
    helpers.set(
        "getOwnNonIndexProperties",
        get_own_non_index_properties_function(ctx)?,
    )?;
    helpers.set(
        "setPromiseHooks",
        set_promise_hooks_function(ctx, Rc::clone(promise_hooks))?,
    )?;
    crate::host::install_callback_helpers(ctx, &helpers, Rc::clone(callbacks))?;
    helpers.set(
        "realmCreate",
        realm_create_function(ctx, Rc::clone(realms), runtime.clone())?,
    )?;
    helpers.set(
        "realmDestroy",
        realm_destroy_function(ctx, Rc::clone(realms))?,
    )?;
    helpers.set("realmRun", realm_run_function(ctx, Rc::clone(realms))?)?;
    helpers.set(
        "realmCompileFunction",
        realm_compile_function(ctx, realms.clone())?,
    )?;
    crate::structured_clone::install_helpers(ctx, &helpers)?;
    ctx.eval::<(), _>(CORE_FACADE)?;
    Ok(())
}

fn require_esm_function<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
) -> rquickjs::Result<Function<'js>> {
    let registered = registered.clone();
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, specifier: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let Some(specifier) = specifier.as_string() else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "requireEsm expects a string specifier",
                ));
            };
            let specifier = specifier.to_string()?;
            registered.require_esm(&call_ctx, &specifier)
        },
    )
}

fn eval_context_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              source: Value<'js>,
              specifier: Opt<Value<'js>>|
              -> rquickjs::Result<Value<'js>> {
            let Some(source_value) = source.as_string() else {
                return Err(Exception::throw_type(&call_ctx, "Invalid source"));
            };
            let source_text = source_value.to_string()?;
            let specifier = match specifier.0 {
                Some(value) if !value.is_undefined() && !value.is_null() => {
                    let Some(text) = value.as_string() else {
                        return Err(Exception::throw_type(&call_ctx, "Invalid script specifier"));
                    };
                    text.to_string()?
                }
                _ => "<evalContext>".to_owned(),
            };
            eval_context_source(&call_ctx, &source_text, &specifier)
        },
    )
}

fn bytecode_cache_path(specifier: &str, source: &str) -> Option<PathBuf> {
    if std::env::var_os("THINPACK_NO_BC_CACHE").is_some() {
        return None;
    }
    let directory = std::env::var_os("THINPACK_BC_CACHE_DIR")?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    1_u32.hash(&mut hasher);
    specifier.hash(&mut hasher);
    source.hash(&mut hasher);
    Some(PathBuf::from(directory).join(format!("{:016x}.qbc", hasher.finish())))
}

fn read_cached_bytecode(ctx: &Ctx<'_>, path: &PathBuf) -> Option<qjs::JSValue> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let flags = c_int::try_from(qjs::JS_READ_OBJ_BYTECODE).ok()?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context and `bytes` stays alive for the call;
    // `JS_ReadObject` copies and decodes the serialized bytecode before returning.
    let value = unsafe {
        qjs::JS_ReadObject(
            ctx_ptr,
            bytes.as_ptr(),
            u64::try_from(bytes.len()).ok()?,
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    if tag != qjs::JS_TAG_OBJECT {
        // SAFETY: the value is owned and not an exception; release it before falling
        // back to compiling the source.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return None;
    }
    Some(value)
}

fn write_cached_bytecode(ctx_ptr: *mut qjs::JSContext, path: &PathBuf, compiled: qjs::JSValue) {
    let Ok(flags) = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE) else {
        return;
    };
    let mut size = 0_u64;
    // SAFETY: `ctx_ptr` is the live context and `compiled` is a valid compiled function;
    // `JS_WriteObject` returns a `js_malloc`-owned buffer that is copied and freed below.
    let data = unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, flags) };
    if data.is_null() {
        return;
    }
    let Ok(size) = usize::try_from(size) else {
        // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
        unsafe { qjs::js_free(ctx_ptr, data.cast()) };
        return;
    };
    // SAFETY: `data` points to `size` initialized bytes written by `JS_WriteObject`.
    let bytes = unsafe { std::slice::from_raw_parts(data, size) };
    let _ = std::fs::write(path, bytes);
    // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
    unsafe { qjs::js_free(ctx_ptr, data.cast()) };
}

fn eval_context_source<'js>(
    ctx: &Ctx<'js>,
    source: &str,
    specifier: &str,
) -> rquickjs::Result<Value<'js>> {
    let filename = CString::new(specifier)
        .map_err(|_| Exception::throw_type(ctx, "Invalid script specifier"))?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    let flags = c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY)
        .expect("QuickJS eval flags fit in c_int");
    let source_len = source
        .len()
        .try_into()
        .expect("source length fits QuickJS size_t");
    let cache_path = bytecode_cache_path(specifier, source);
    let cached = cache_path
        .as_ref()
        .and_then(|path| read_cached_bytecode(ctx, path));
    let compiled = cached.unwrap_or_else(|| {
        let mut bytes = source.as_bytes().to_vec();
        bytes.push(0);
        // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` is NUL-terminated
        // and stays alive for the call, `filename` is NUL-terminated, and compile-only
        // `JS_Eval` copies the source into bytecode before returning.
        let compiled = unsafe {
            qjs::JS_Eval(
                ctx_ptr,
                bytes.as_ptr().cast::<c_char>(),
                source_len,
                filename.as_ptr(),
                flags,
            )
        };
        // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `compiled`.
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) } != qjs::JS_TAG_EXCEPTION
            && let Some(path) = &cache_path
        {
            write_cached_bytecode(ctx_ptr, path, compiled);
        }
        compiled
    });
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) } == qjs::JS_TAG_EXCEPTION {
        let thrown = ctx.catch();
        return eval_error_result(ctx, &thrown, true);
    }
    // SAFETY: the compiled value is a valid, owned function value in `ctx`;
    // `JS_EvalFunction` consumes that ownership and returns an owned result or
    // `JS_EXCEPTION` after setting the context exception.
    let result = unsafe { qjs::JS_EvalFunction(ctx_ptr, compiled) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        let thrown = ctx.catch();
        return eval_error_result(ctx, &thrown, false);
    }
    // SAFETY: `result` is a non-exception owned `JSValue` returned by
    // `JS_EvalFunction`; transferring it into `Value::from_raw` ties it to `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), result) };
    eval_ok_result(ctx, value)
}

fn eval_ok_result<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<Value<'js>> {
    let tuple = Array::new(ctx.clone())?;
    tuple.set(0, value)?;
    tuple.set(1, Value::new_null(ctx.clone()))?;
    Ok(tuple.into_value())
}

fn eval_error_result<'js>(
    ctx: &Ctx<'js>,
    thrown: &Value<'js>,
    is_compile_error: bool,
) -> rquickjs::Result<Value<'js>> {
    let details = Object::new(ctx.clone())?;
    details.set("thrown", thrown.clone())?;
    details.set("isNativeError", thrown.is_error())?;
    details.set("isCompileError", is_compile_error)?;
    let tuple = Array::new(ctx.clone())?;
    tuple.set(0, Value::new_null(ctx.clone()))?;
    tuple.set(1, details)?;
    Ok(tuple.into_value())
}

fn promise_details_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
            if !value.is_promise() {
                return Err(Exception::throw_type(&call_ctx, "Expected a Promise"));
            }
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context and `value` is a promise in it;
            // `JS_PromiseState` only reads the promise's state.
            let state = unsafe { qjs::JS_PromiseState(ctx_ptr, value.as_raw()) };
            let state_number = match state {
                qjs::JSPromiseStateEnum_JS_PROMISE_PENDING => 0.0,
                qjs::JSPromiseStateEnum_JS_PROMISE_FULFILLED => 1.0,
                qjs::JSPromiseStateEnum_JS_PROMISE_REJECTED => 2.0,
                _ => return Err(Exception::throw_internal(&call_ctx, "Expected a Promise")),
            };
            let result = if state == qjs::JSPromiseStateEnum_JS_PROMISE_PENDING {
                Value::new_null(call_ctx.clone())
            } else {
                // SAFETY: `JS_PromiseResult` returns an owned reference to the settled
                // promise result or rejection reason in `ctx`; `Value::from_raw` takes
                // ownership of that reference and ties it to `call_ctx`.
                unsafe {
                    Value::from_raw(
                        call_ctx.clone(),
                        qjs::JS_PromiseResult(ctx_ptr, value.as_raw()),
                    )
                }
            };
            let out = Array::new(call_ctx.clone())?;
            out.set(0, state_number)?;
            out.set(1, result)?;
            Ok(out.into_value())
        },
    )
}

fn memory_usage_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context, and `JS_GetRuntime` returns the
            // runtime that owns it without transferring ownership.
            let runtime_ptr = unsafe { qjs::JS_GetRuntime(ctx_ptr) };
            let mut stats = MaybeUninit::<qjs::JSMemoryUsage>::uninit();
            // SAFETY: `runtime_ptr` is the live runtime belonging to `call_ctx`, and
            // `JS_ComputeMemoryUsage` initializes every field of `JSMemoryUsage`.
            let stats = unsafe {
                qjs::JS_ComputeMemoryUsage(runtime_ptr, stats.as_mut_ptr());
                stats.assume_init()
            };
            let object = Object::new(call_ctx)?;
            object.set("physicalTotal", stats.malloc_size)?;
            object.set("heapTotal", stats.malloc_size)?;
            object.set("heapUsed", stats.memory_used_size)?;
            object.set("external", stats.binary_object_size)?;
            Ok(object.into_value())
        },
    )
}

fn load_ext_script_function<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<Function<'js>> {
    let modules = Rc::clone(modules);
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, specifier: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let Some(specifier_value) = specifier.as_string() else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "loadExtScript expects a string specifier",
                ));
            };
            let specifier = specifier_value.to_string()?;
            let source = modules.borrow().source(&specifier);
            let Some(source) = source else {
                let message = format!(
                    "__thinpack.core.loadExtScript: no extension source registered for \
                     `{specifier}` in the rquickjs backend"
                );
                return Err(Exception::throw_message(&call_ctx, &message));
            };
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(specifier);
            call_ctx.eval_with_options::<Value<'js>, _>(source, options)
        },
    )
}

fn report_unhandled_exception_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
            Err(call_ctx.throw(value))
        },
    )
}

pub(crate) fn notify_unhandled_rejection<'js>(
    ctx: &Ctx<'js>,
    promise: Value<'js>,
    reason: Value<'js>,
) -> bool {
    let Ok(helpers) = ctx.globals().get::<_, Object<'js>>("__engineCore") else {
        return false;
    };
    let Ok(notify) = helpers.get::<_, Function<'js>>("notifyUnhandledRejection") else {
        return false;
    };
    match notify.call::<_, bool>((promise, reason)) {
        Ok(handled) => handled,
        Err(error) => {
            if matches!(error, rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            false
        }
    }
}

pub(crate) fn notify_handled_rejection<'js>(ctx: &Ctx<'js>, promise: Value<'js>) {
    let Ok(helpers) = ctx.globals().get::<_, Object<'js>>("__engineCore") else {
        return;
    };
    let Ok(notify) = helpers.get::<_, Function<'js>>("notifyHandledRejection") else {
        return;
    };
    if let Err(error) = notify.call::<_, ()>((promise,))
        && matches!(error, rquickjs::Error::Exception)
    {
        let _ = ctx.catch();
    }
}

fn get_own_non_index_properties_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              value: Value<'js>,
              filter_flags: u32|
              -> rquickjs::Result<Value<'js>> {
            let Some(object) = value.as_object() else {
                return Err(Exception::throw_type(&call_ctx, "object expected"));
            };
            let mut filter = Filter::new().string();
            if filter_flags & 2 != 0 {
                filter = filter.enum_only();
            }
            let keys = Array::new(call_ctx.clone())?;
            let mut index = 0_usize;
            for key in object.own_keys::<rquickjs::String<'js>>(filter) {
                let key = key?;
                let text = crate::js_string_to_rust(&key)?;
                if is_array_index(&text) {
                    continue;
                }
                keys.set(index, text)?;
                index += 1;
            }
            Ok(keys.into_value())
        },
    )
}

fn is_array_index(key: &str) -> bool {
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if key.len() > 1 && key.starts_with('0') {
        return false;
    }
    key.parse::<u32>().is_ok_and(|value| value != u32::MAX)
}

fn set_promise_hooks_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<PromiseHooksState>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              init: Value<'js>,
              before: Value<'js>,
              after: Value<'js>,
              resolve: Value<'js>|
              -> rquickjs::Result<()> {
            let init = save_hook(&call_ctx, &init)?;
            let before = save_hook(&call_ctx, &before)?;
            let after = save_hook(&call_ctx, &after)?;
            let resolve = save_hook(&call_ctx, &resolve)?;
            let mut hooks = state.borrow_mut();
            hooks.init = init;
            hooks.before = before;
            hooks.after = after;
            hooks.resolve = resolve;
            Ok(())
        },
    )
}

fn save_hook<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> rquickjs::Result<Option<Persistent<Value<'static>>>> {
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    if !value.is_function() {
        return Err(Exception::throw_type(
            ctx,
            "promise hook must be a function",
        ));
    }
    Ok(Some(Persistent::save(ctx, value.clone())))
}

fn realm_create_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
    runtime: Runtime,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, _codegen_strings: Opt<bool>| -> rquickjs::Result<Value<'js>> {
            // SAFETY: `call_ctx` is the live context and `JS_GetRuntime` returns its
            // owning runtime without transferring ownership.
            let runtime_ptr = unsafe { qjs::JS_GetRuntime(call_ctx.as_raw().as_ptr()) };
            // SAFETY: the runtime is locked while this callback runs, and
            // `JS_NewContext` creates a new context in that same runtime.
            let raw_context = unsafe { qjs::JS_NewContext(runtime_ptr) };
            let Some(raw_context) = std::ptr::NonNull::new(raw_context) else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to create JavaScript realm",
                ));
            };
            // SAFETY: `JS_NewContext` returned a context with an owned reference that
            // `Context::from_raw` takes over and frees when the realm is destroyed.
            let context = unsafe { rquickjs::Context::from_raw(raw_context, runtime.clone()) };
            let raw_context = context.as_raw();
            let id = {
                let mut table = realms.borrow_mut();
                table.next_id = table.next_id.wrapping_add(1).max(1);
                let id = table.next_id;
                table.contexts.insert(id, context);
                id
            };
            // SAFETY: the realm context is stored in `realms` and the runtime lock is
            // held; the temporary `Ctx` only borrows the context for this callback.
            let realm_ctx: Ctx<'js> = unsafe { Ctx::from_raw(raw_context) };
            let global = realm_ctx.globals().into_value();
            let out = Array::new(call_ctx.clone())?;
            out.set(0, id)?;
            out.set(1, global)?;
            Ok(out.into_value())
        },
    )
}

fn realm_destroy_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), move |_call_ctx: Ctx<'js>, id: u32| {
        realms.borrow_mut().contexts.remove(&id);
    })
}

fn target_realm_context<'js>(
    call_ctx: &Ctx<'js>,
    realms: &Rc<RefCell<RealmTable>>,
    id: i32,
) -> rquickjs::Result<Ctx<'js>> {
    if id == 0 {
        return Ok(call_ctx.clone());
    }
    let Some(id) = u32::try_from(id).ok() else {
        return Err(Exception::throw_type(call_ctx, "Unknown vm context"));
    };
    let Some(raw) = realms
        .borrow()
        .contexts
        .get(&id)
        .map(rquickjs::Context::as_raw)
    else {
        return Err(Exception::throw_type(call_ctx, "Unknown vm context"));
    };
    // SAFETY: the target context is owned by `realms` for the duration of the runtime
    // lock held by this call; `from_raw` duplicates its reference for the local `Ctx`.
    Ok(unsafe { Ctx::from_raw(raw) })
}

fn make_eval_result<'js>(
    call_ctx: &Ctx<'js>,
    threw: bool,
    value: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let out = Array::new(call_ctx.clone())?;
    out.set(0, threw)?;
    out.set(1, value)?;
    Ok(out.into_value())
}

fn realm_run_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              filename: String,
              line_offset: i32,
              column_offset: i32|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = usize::try_from(line_offset.max(0)).unwrap_or(0);
            let column_offset = usize::try_from(column_offset.max(0)).unwrap_or(0);
            let source = if line_offset == 0 && column_offset == 0 {
                source
            } else {
                let mut adjusted =
                    String::with_capacity(source.len() + line_offset + column_offset);
                adjusted.extend(std::iter::repeat_n('\n', line_offset));
                adjusted.extend(std::iter::repeat_n(' ', column_offset));
                adjusted.push_str(&source);
                adjusted
            };
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename);
            match target.eval_with_options::<Value<'js>, _>(source, options) {
                Ok(value) => make_eval_result(&call_ctx, false, value),
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    make_eval_result(&call_ctx, true, thrown)
                }
                Err(error) => Err(error),
            }
        },
    )
}

fn realm_compile_function<'js>(
    ctx: &Ctx<'js>,
    realms: Rc<RefCell<RealmTable>>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              id: i32,
              source: String,
              params: Array<'js>,
              extensions: Array<'js>,
              filename: String,
              offsets: Array<'js>|
              -> rquickjs::Result<Value<'js>> {
            let target = target_realm_context(&call_ctx, &realms, id)?;
            let line_offset = offsets.get::<i32>(0).unwrap_or(0).max(0);
            let column_offset = offsets.get::<i32>(1).unwrap_or(0).max(0);
            let mut parameter_names = Vec::with_capacity(params.len());
            for parameter in params.iter::<rquickjs::String<'js>>() {
                parameter_names.push(crate::js_string_to_rust(&parameter?)?);
            }
            let extension_values = extensions
                .iter::<Value<'js>>()
                .collect::<rquickjs::Result<Vec<_>>>()?;
            let extension_count = extension_values.len();
            let mut function_source = String::new();
            if extension_count == 0 {
                function_source.push_str("(function(");
                function_source.push_str(&parameter_names.join(","));
                function_source.push_str("){");
            } else {
                function_source.push_str("(function(__thinpack_exts){return function(");
                function_source.push_str(&parameter_names.join(","));
                function_source.push_str("){");
                for index in 0..extension_count {
                    let _ = write!(function_source, "with(__thinpack_exts[{index}]){{");
                }
            }
            let line_offset = usize::try_from(line_offset.max(0)).unwrap_or(0);
            let column_offset = usize::try_from(column_offset.max(0)).unwrap_or(0);
            function_source.extend(std::iter::repeat_n('\n', line_offset));
            function_source.extend(std::iter::repeat_n(' ', column_offset));
            function_source.push_str(&source);
            function_source.extend(std::iter::repeat_n('}', extension_count));
            if extension_count == 0 {
                function_source.push_str("})");
            } else {
                function_source.push_str("}})");
            }
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(filename);
            let factory = match target.eval_with_options::<Value<'js>, _>(function_source, options)
            {
                Ok(value) => value,
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    return make_eval_result(&call_ctx, true, thrown);
                }
                Err(error) => return Err(error),
            };
            if extension_count == 0 {
                return make_eval_result(&call_ctx, false, factory);
            }
            let Some(factory) = factory.into_function() else {
                return Err(Exception::throw_internal(
                    &call_ctx,
                    "failed to compile function factory",
                ));
            };
            let extension_array = Array::new(target.clone())?;
            for (index, extension) in extension_values.into_iter().enumerate() {
                extension_array.set(index, extension)?;
            }
            match factory.call::<_, Value<'js>>((extension_array,)) {
                Ok(function) => make_eval_result(&call_ctx, false, function),
                Err(rquickjs::Error::Exception) => {
                    let thrown = target.catch();
                    make_eval_result(&call_ctx, true, thrown)
                }
                Err(error) => Err(error),
            }
        },
    )
}
