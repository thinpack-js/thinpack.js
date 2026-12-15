//! Production-compatible hidden `__thinpack.core` facade for the rquickjs backend.

use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int};
use std::mem::MaybeUninit;
use std::rc::Rc;

use rquickjs::context::EvalOptions;
use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Exception, Function, Object, Value, qjs};

use crate::ModuleStore;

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
  const timerIds = new WeakMapCtor();
  const activeImmediates = new MapCtor();
  const loadedScripts = new MapCtor();
  let asyncContext;
  let unhandledPromiseRejectionHandler = null;
  let handledPromiseRejectionHandler = null;

  const timerIdOf = (timer) => {
    if (timer === null || (typeof timer !== "object" && typeof timer !== "function")) {
      return null;
    }
    const id = timerIds.get(timer);
    if (typeof id === "number") return id;
    const hiddenId = timer[timerIdSymbol];
    return typeof hiddenId === "number" ? hiddenId : null;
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
    timerIds.set(timer, id);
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
    timerIds.set(immediate, id);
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
  const immediateRefCount = (_increase) => {
    for (const [id, immediate] of activeImmediates) {
      engineCore.setTimerRef(id, immediate[kRefed] === true);
    }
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
  if (typeof nativeQueueMicrotask === "function") {
    globalThis.queueMicrotask = (callback) => {
      if (typeof callback !== "function") {
        throw new TypeErrorCtor("expected a function");
      }
      return nativeQueueMicrotask(() => {
        try {
          callback();
        } catch (error) {
          const reporter = engineCore.reportExceptionCallback;
          if (typeof reporter === "function") {
            reporter(error);
            return;
          }
          throw error;
        }
      });
    };
  }

  hidden(thinpack, "core", core);
  Object.freeze(core);
  Object.freeze(thinpack);
})();
"#;

pub(crate) fn install_core_facade<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<()> {
    let helpers: Object<'js> = ctx.globals().get("__engineCore")?;
    helpers.set("coreEvalContext", eval_context_function(ctx)?)?;
    helpers.set("coreGetPromiseDetails", promise_details_function(ctx)?)?;
    helpers.set("coreMemoryUsage", memory_usage_function(ctx)?)?;
    helpers.set("coreLoadExtScript", load_ext_script_function(ctx, modules)?)?;
    helpers.set(
        "coreReportUnhandledException",
        report_unhandled_exception_function(ctx)?,
    )?;
    crate::structured_clone::install_helpers(ctx, &helpers)?;
    ctx.eval::<(), _>(CORE_FACADE)?;
    Ok(())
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
            if let Some(thrown) = compile_probe(&call_ctx, &source_text, &specifier)? {
                return eval_error_result(&call_ctx, &thrown, true);
            }
            let mut options = EvalOptions::default();
            options.global = true;
            options.strict = false;
            options.filename = Some(specifier);
            match call_ctx.eval_with_options::<Value<'js>, _>(source_text, options) {
                Ok(value) => eval_ok_result(&call_ctx, value),
                Err(rquickjs::Error::Exception) => {
                    let thrown = call_ctx.catch();
                    eval_error_result(&call_ctx, &thrown, false)
                }
                Err(error) => Err(error),
            }
        },
    )
}

fn compile_probe<'js>(
    ctx: &Ctx<'js>,
    source: &str,
    specifier: &str,
) -> rquickjs::Result<Option<Value<'js>>> {
    let filename = CString::new(specifier)
        .map_err(|_| Exception::throw_type(ctx, "Invalid script specifier"))?;
    let mut bytes = source.as_bytes().to_vec();
    bytes.push(0);
    let ctx_ptr = ctx.as_raw().as_ptr();
    let flags = c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY)
        .expect("QuickJS eval flags fit in c_int");
    let source_len = source
        .len()
        .try_into()
        .expect("source length fits QuickJS size_t");
    // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` and `filename` are
    // NUL-terminated buffers that stay alive for the call, and QuickJS does not retain
    // pointers passed to `JS_Eval`.
    let compiled = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            bytes.as_ptr().cast::<c_char>(),
            source_len,
            filename.as_ptr(),
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) } == qjs::JS_TAG_EXCEPTION {
        return Ok(Some(ctx.catch()));
    }
    // SAFETY: `compiled` is a non-exception, owned `JSValue` returned by `JS_Eval`
    // that is discarded without being exposed; freeing it releases the bytecode.
    unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
    Ok(None)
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
) {
    let Ok(helpers) = ctx.globals().get::<_, Object<'js>>("__engineCore") else {
        return;
    };
    let Ok(notify) = helpers.get::<_, Function<'js>>("notifyUnhandledRejection") else {
        return;
    };
    if let Err(error) = notify.call::<_, bool>((promise, reason))
        && matches!(error, rquickjs::Error::Exception)
    {
        let _ = ctx.catch();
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
