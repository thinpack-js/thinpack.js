
(() => {
  "use strict";
  const engineCore = globalThis.__engineCore;
  const thinpack = globalThis.__thinpack;
  if (engineCore === undefined || thinpack === undefined) {
    throw new Error("thinpack runtime bootstrap did not install hidden internals");
  }
  const objectDefineProperty = Object.defineProperty;
  const hiddenDescriptor = {
    value: undefined, writable: false, configurable: false, enumerable: false,
  };
  const hidden = (target, name, value) => {
    hiddenDescriptor.value = value;
    const result = objectDefineProperty(target, name, hiddenDescriptor);
    hiddenDescriptor.value = undefined;
    return result;
  };
  const ErrorCtor = Error, EvalErrorCtor = EvalError, RangeErrorCtor = RangeError;
  const ReferenceErrorCtor = ReferenceError, SyntaxErrorCtor = SyntaxError;
  const TypeErrorCtor = TypeError, URIErrorCtor = URIError;
  const AggregateErrorCtor = AggregateError;
  const MapCtor = Map, WeakMapCtor = WeakMap, WeakSetCtor = WeakSet;
  const SetCtor = Set, PromiseCtor = Promise;
  const ArrayCtor = Array, arrayIsArray = Array.isArray;
  const ArrayBufferCtor = ArrayBuffer, SharedArrayBufferCtor = globalThis.SharedArrayBuffer;
  const ArrayBufferIsView = ArrayBuffer.isView;
  const DataViewCtor = DataView, DateCtor = Date, RegExpCtor = RegExp;
  const Uint8ArrayCtor = Uint8Array;
  const NumberCtor = Number, numberIsFinite = Number.isFinite, mathFloor = Math.floor;
  const numberIsInteger = Number.isInteger;
  const objectCreate = Object.create;
  const objectGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const objectKeys = Object.keys;
  const objectToString = Object.prototype.toString;
  const objectHasOwn = Object.prototype.hasOwnProperty;
  const reflectApply = Reflect.apply;
  const coreIsError = engineCore.coreIsError;
  const errorConstructors = objectCreate(null);
  errorConstructors.Error = ErrorCtor;
  errorConstructors.EvalError = EvalErrorCtor;
  errorConstructors.RangeError = RangeErrorCtor;
  errorConstructors.ReferenceError = ReferenceErrorCtor;
  errorConstructors.SyntaxError = SyntaxErrorCtor;
  errorConstructors.TypeError = TypeErrorCtor;
  errorConstructors.URIError = URIErrorCtor;
  errorConstructors.AggregateError = AggregateErrorCtor;
  const hostObjectBrand = Symbol.for("Deno.core.hostObject");
  const TIMEOUT = 0, INTERVAL = 1, IMMEDIATE = 2;
  const TIMEOUT_MAX = 2147483647;
  const kRefed = Symbol("thinpack.kRefed");
  const timerIdSymbol = engineCore.timerIdSymbol;
  const timerKindSymbol = engineCore.timerKindSymbol;
  const scheduleTimerCore = engineCore.scheduleTimer;
  const clearTimerCore = engineCore.clearTimer;
  const setTimerRefCore = engineCore.setTimerRef;
  const refreshTimerCore = engineCore.refreshTimer;
  const registerTimerCallbackCore = engineCore.registerTimerCallback;
  const unregisterTimerCallbackCore = engineCore.unregisterTimerCallback;
  const promiseIdOfCore = engineCore.promiseIdOf;
  const refPromiseCore = engineCore.refPromise;
  const unrefPromiseCore = engineCore.unrefPromise;
  const timeoutKindDescriptor = {
    value: TIMEOUT, writable: false, configurable: false, enumerable: false,
  };
  const intervalKindDescriptor = {
    value: INTERVAL, writable: false, configurable: false, enumerable: false,
  };
  const immediateKindDescriptor = {
    value: IMMEDIATE, writable: false, configurable: false, enumerable: false,
  };
  const activeImmediates = new MapCtor();
  const emptyTimerArgs = [];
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
    const number = typeof value === "number" ? value : NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) return 1;
    return number > TIMEOUT_MAX ? TIMEOUT_MAX : mathFloor(number);
  };
  const setTimerRef = (timer, refed) => {
    const id = timerIdOf(timer);
    if (id === null) return;
    setTimerRefCore(id, refed);
    timer[kRefed] = refed;
  };
  const scheduleHandle = (timer, kind, delay) => {
    const id = scheduleTimerCore(kind, delay, timer[kRefed] !== false);
    timer._timerId = id;
    timer[timerIdSymbol] = id;
    registerTimerCallbackCore(
      id,
      timer._wrapper,
      timer._timerArgs === undefined ? emptyTimerArgs : timer._timerArgs,
      timer,
    );
    return id;
  };
  const refreshTimer = (timer) => {
    const id = timerIdOf(timer);
    if (id === null || timerKindOf(timer) === IMMEDIATE) return;
    if (refreshTimerCore(id)) return;
    if (typeof timer._onTimeout !== "function") return;
    timer._destroyed = false;
    const kind = timer._repeat ? INTERVAL : TIMEOUT;
    const delay = normalizeTimerDelay(timer._repeat || timer._idleTimeout);
    scheduleHandle(timer, kind, delay);
  };
  const cancelTimer = (timer) => {
    const id = timerIdOf(timer);
    if (id === null || timerKindOf(timer) === IMMEDIATE) return;
    if (timer._destroyed === true) return;
    timer._destroyed = true;
    timer._onTimeout = null;
    unregisterTimerCallbackCore(id);
    clearTimerCore(id);
  };
  const createTimer = (callback, after, args, isRepeat, isRefed) => {
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("Callback must be a function");
    }
    const delay = normalizeTimerDelay(after === undefined ? 1 : after);
    const kind = isRepeat ? INTERVAL : TIMEOUT;
    const id = scheduleTimerCore(kind, delay, !!isRefed);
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
    objectDefineProperty(timer, timerIdSymbol, {
      value: id, writable: true, enumerable: false, configurable: false,
    });
    objectDefineProperty(
      timer,
      timerKindSymbol,
      isRepeat ? intervalKindDescriptor : timeoutKindDescriptor,
    );
    timer[kRefed] = !!isRefed;
    const wrapper = isRepeat
      ? callback
      : function (...timerArgs) {
        const firedId = timer._timerId;
        const fn = timer._onTimeout;
        if (typeof fn === "function") reflectApply(fn, this, timerArgs);
        if (!timer._destroyed && timer._repeat && timer._timerId === firedId) {
          scheduleHandle(timer, INTERVAL, normalizeTimerDelay(timer._repeat));
        }
      };
    objectDefineProperty(timer, "_wrapper", {
      value: wrapper, writable: false, enumerable: false, configurable: false,
    });
    registerTimerCallbackCore(
      id,
      wrapper,
      args === undefined ? emptyTimerArgs : args,
      timer,
    );
    return timer;
  };
  const runImmediate = function (id) {
    activeImmediates.delete(id);
    const immediate = this;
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
  };
  const queueImmediate = (immediate) => {
    if (immediate === null ||
        (typeof immediate !== "object" && typeof immediate !== "function")) {
      return;
    }
    const id = scheduleTimerCore(IMMEDIATE, 0, immediate[kRefed] === true);
    if (!objectHasOwn.call(immediate, timerIdSymbol)) {
      hidden(immediate, timerIdSymbol, id);
      objectDefineProperty(immediate, timerKindSymbol, immediateKindDescriptor);
    }
    activeImmediates.set(id, immediate);
    registerTimerCallbackCore(id, runImmediate, [id], immediate);
  };
  const clearImmediate = (immediate) => {
    const id = timerIdOf(immediate);
    if (id === null || timerKindOf(immediate) !== IMMEDIATE) return;
    immediate._destroyed = true;
    immediate._onImmediate = null;
    immediate[kRefed] = null;
    activeImmediates.delete(id);
    unregisterTimerCallbackCore(id);
    clearTimerCore(id);
  };
  const immediateRefCount = (_increase, immediate) => {
    if (immediate === null || immediate === undefined) return;
    const id = timerIdOf(immediate);
    if (id === null || !activeImmediates.has(id)) return;
    setTimerRefCore(id, immediate[kRefed] === true);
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
  const domExceptionCtor = () =>
    globalThis.__thinpack_dom_exception ?? globalThis.DOMException;
  const isDomException = (value) => {
    const ctor = domExceptionCtor();
    return typeof ctor === "function" && value instanceof ctor;
  };
  const dataCloneError = (message) => {
    const DOMExceptionCtor = domExceptionCtor();
    if (typeof DOMExceptionCtor === "function") {
      return new DOMExceptionCtor(message, "DataCloneError");
    }
    const error = new ErrorCtor(message);
    error.name = "DataCloneError";
    error.code = 25;
    return error;
  };
  const optionsObject = (options) =>
    (options === undefined || options === null ? {} : options);
  const defineOwn = (target, key, value) => {
    objectDefineProperty(target, key, {
      value, writable: true, enumerable: true, configurable: true,
    });
  };
  const defineErrorProp = (target, key, value) => {
    objectDefineProperty(target, key, {
      value, writable: true, enumerable: false, configurable: true,
    });
  };
  const parseSerializeOptions = (options) => {
    const opts = optionsObject(options);
    const transferList = [];
    const rawUntransferable = globalThis.__thinpack_untransferable;
    const untransferable =
      rawUntransferable !== undefined && rawUntransferable !== null
        ? rawUntransferable
        : null;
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
    for (const buffer of transferList) {
      if (untransferable !== null && untransferable.has(buffer)) {
        throw dataCloneError("Cannot transfer object of unsupported type.");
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
    if (state.seen.has(value)) return state.seen.get(value);

    // Built-in cloneable types ignore markAsUncloneable like Node's structured
    // clone; host/plain objects carry the uncloneable transfer mode instead.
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
    if (value instanceof DateCtor) return value;
    if (value instanceof RegExpCtor) {
      const placeholder = {};
      state.seen.set(value, placeholder);
      state.entries.push({
        kind: "regExp",
        source: value.source,
        flags: value.flags,
      });
      state.placeholders.push(placeholder);
      return placeholder;
    }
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
    if (state.uncloneable !== null && state.uncloneable.has(value)) {
      throw dataCloneError("Cannot clone object of unsupported type.");
    }
    if (coreIsError(value)) {
      if (isDomException(value)) {
        const placeholder = {};
        state.seen.set(value, placeholder);
        const rawName = value.name;
        const name = rawName === undefined ? "Error" : `${rawName}`;
        const rawMessage = value.message;
        const message = rawMessage === undefined ? "" : `${rawMessage}`;
        const rawStack = value.stack;
        const stack = typeof rawStack === "string" ? rawStack : undefined;
        state.entries.push({
          kind: "domException",
          name,
          message,
          stack,
        });
        state.placeholders.push(placeholder);
        return placeholder;
      }
      const placeholder = {};
      state.seen.set(value, placeholder);
      const rawName = value.name;
      const name =
        typeof rawName === "string" && errorConstructors[rawName] !== undefined
          ? rawName
          : "Error";
      const messageDesc = objectGetOwnPropertyDescriptor(value, "message");
      const hasMessage = messageDesc !== undefined && "value" in messageDesc;
      const message = hasMessage ? `${messageDesc.value}` : undefined;
      const rawStack = value.stack;
      const stack = typeof rawStack === "string" ? rawStack : undefined;
      const entry = {
        kind: "error",
        name,
        hasMessage,
        message,
        stack,
        hasCause: false,
        cause: undefined,
        hasErrors: false,
        errors: undefined,
      };
      if (name === "AggregateError") {
        const errorsDesc = objectGetOwnPropertyDescriptor(value, "errors");
        if (errorsDesc !== undefined && "value" in errorsDesc) {
          entry.hasErrors = true;
          entry.errors = cloneForSerialize(errorsDesc.value, state);
        }
      }
      const causeDesc = objectGetOwnPropertyDescriptor(value, "cause");
      if (causeDesc !== undefined && "value" in causeDesc) {
        entry.hasCause = true;
        entry.cause = cloneForSerialize(causeDesc.value, state);
      }
      state.entries.push(entry);
      state.placeholders.push(placeholder);
      return placeholder;
    }
    if (state.inRealmHostObjects !== null &&
        (tag === "[object Blob]" || tag === "[object File]")) {
      const BlobCtor = globalThis.Blob;
      if (typeof BlobCtor === "function" && value instanceof BlobCtor) {
        let clonedBlob = new BlobCtor([value], { type: value.type });
        if (tag === "[object File]") {
          const FileCtor = globalThis.File;
          if (typeof FileCtor === "function" && value instanceof FileCtor) {
            clonedBlob = new FileCtor([clonedBlob], value.name, {
              type: value.type,
              lastModified: value.lastModified,
            });
          }
        }
        const placeholder = {};
        state.seen.set(value, placeholder);
        const index = state.inRealmHostObjects.length;
        state.inRealmHostObjects.push(clonedBlob);
        state.entries.push({ kind: "hostObject", index });
        state.placeholders.push(placeholder);
        return placeholder;
      }
    }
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
    const copy = {};
    state.seen.set(value, copy);
    for (const key of objectKeys(value)) {
      const cloned = cloneForSerialize(value[key], state);
      if (key === "__proto__") defineOwn(copy, key, cloned);
      else copy[key] = cloned;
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
      if (entry.kind === "regExp") {
        if (typeof entry.source !== "string" || typeof entry.flags !== "string") {
          throw new TypeErrorCtor("could not deserialize value: invalid RegExp payload");
        }
        const regExp = new RegExpCtor(entry.source, entry.flags);
        state.memo.set(value, regExp);
        return regExp;
      }
      if (entry.kind === "domException") {
        const DOMExceptionCtor = domExceptionCtor();
        if (typeof DOMExceptionCtor !== "function") {
          throw new TypeErrorCtor(
            "could not deserialize value: DOMException is not available",
          );
        }
        if (typeof entry.name !== "string" || typeof entry.message !== "string" ||
            (entry.stack !== undefined && typeof entry.stack !== "string")) {
          throw new TypeErrorCtor("could not deserialize value: invalid DOMException payload");
        }
        const domError = new DOMExceptionCtor(entry.message, entry.name);
        defineErrorProp(domError, "stack", entry.stack);
        state.memo.set(value, domError);
        return domError;
      }
      if (entry.kind === "error") {
        const ctor = typeof entry.name === "string"
          ? errorConstructors[entry.name]
          : undefined;
        if (ctor === undefined || typeof entry.hasMessage !== "boolean" ||
            (entry.hasMessage && typeof entry.message !== "string") ||
            (entry.stack !== undefined && typeof entry.stack !== "string") ||
            typeof entry.hasCause !== "boolean" ||
            typeof entry.hasErrors !== "boolean") {
          throw new TypeErrorCtor("could not deserialize value: invalid Error payload");
        }
        const err = ctor === AggregateErrorCtor
          ? new AggregateErrorCtor([])
          : new ctor();
        state.memo.set(value, err);
        if (entry.hasMessage) defineErrorProp(err, "message", entry.message);
        defineErrorProp(err, "stack", entry.stack);
        if (ctor === AggregateErrorCtor) {
          if (entry.hasErrors) {
            defineErrorProp(err, "errors", resolveDeserialized(entry.errors, state));
          } else {
            delete err.errors;
          }
        }
        if (entry.hasCause) {
          defineErrorProp(err, "cause", resolveDeserialized(entry.cause, state));
        }
        return err;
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
      const resolved = resolveDeserialized(value[key], state);
      if (key === "__proto__") defineOwn(copy, key, resolved);
      else copy[key] = resolved;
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
    const id = promiseIdOfCore(promise);
    return id === null ? false : refPromiseCore(id);
  });
  hidden(core, "unrefOpPromise", (promise) => {
    const id = promiseIdOfCore(promise);
    return id === null ? false : unrefPromiseCore(id);
  });
  const nativeEvalContext = engineCore.coreEvalContext;
  const recordEvalSource = engineCore.recordEvalSource;
  hidden(core, "evalContext", (source, specifier) => {
    recordEvalSource(source, specifier);
    return nativeEvalContext(source, specifier);
  });
  hidden(core, "recordCjsFile", engineCore.recordCjsFile);
  hidden(core, "requireEsm", (specifier) =>
    engineCore.coreRequireEsm(String(specifier)));
  hidden(core, "loadNativeAddon", (filename, bytes) =>
    engineCore.coreLoadNativeAddon(String(filename), bytes));
  const serializeValue = (value, options, inRealmHostObjects) => {
    const parsed = parseSerializeOptions(options);
    const state = {
      seen: new MapCtor(),
      entries: [],
      placeholders: [],
      hostIndices: parsed.hostIndices,
      inRealmHostObjects,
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
  };
  const deserializeValue = (bytes, options) => {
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
      if (pinId !== 0) {
        validateDecoded(
          decoded,
          new SetCtor(),
          pinId,
          parsed.forStorage,
        );
      }
      if (decoded.placeholders.length === 0) {
        return decoded.root;
      }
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
  };
  const structuredCloneImpl = (value, options) => {
    let transferList;
    if (options !== undefined && options !== null) {
      if (typeof options !== "object" && typeof options !== "function") {
        throw new TypeErrorCtor('The "options" argument must be of type object.');
      }
      const transfer = options.transfer;
      if (transfer !== undefined) {
        transferList = [];
        const seenBuffers = new SetCtor();
        for (const item of transfer) {
          if (!(item instanceof ArrayBufferCtor)) {
            throw dataCloneError("Cannot transfer object of unsupported type.");
          }
          if (seenBuffers.has(item)) {
            throw dataCloneError("Transfer list contains duplicate ArrayBuffer.");
          }
          seenBuffers.add(item);
          transferList.push(item);
        }
      }
    }
    if ((value === null ||
         (typeof value !== "object" && typeof value !== "function" && typeof value !== "symbol")) &&
        (transferList === undefined || transferList.length === 0)) {
      return value;
    }
    const inRealmHostObjects = [];
    const bytes = serializeValue(
      value,
      transferList !== undefined ? { transferredArrayBuffers: transferList } : undefined,
      inRealmHostObjects,
    );
    return deserializeValue(
      bytes,
      inRealmHostObjects.length > 0 ? { hostObjects: inRealmHostObjects } : undefined,
    );
  };
  hidden(core, "serialize", (value, options) => serializeValue(value, options, null));
  hidden(core, "deserialize", deserializeValue);
  hidden(core, "structuredClone", structuredCloneImpl);
  hidden(core, "getPromiseDetails", engineCore.coreGetPromiseDetails);
  hidden(core, "memoryUsage", engineCore.coreMemoryUsage);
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
  hidden(core, "realmCompileScript", engineCore.realmCompileScript);
  hidden(core, "realmRunScript", engineCore.realmRunScript);
  hidden(core, "realmScriptCachedData", engineCore.realmScriptCachedData);
  hidden(core, "realmDestroyScript", engineCore.realmDestroyScript);
  hidden(core, "realmCompileFunction", engineCore.realmCompileFunction);
  hidden(core, "normalizeModuleLinkError", engineCore.normalizeModuleLinkError);
  hidden(core, "registerErrorClass", engineCore.registerErrorClass);
  hidden(core, "reportUnhandledException", engineCore.coreReportUnhandledException);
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
  let nextTickDrainCallback = null;
  const runNextTickDrain = () => {
    try {
      nextTickDrainCallback();
    } catch (error) {
      const reporter = engineCore.reportExceptionCallback;
      if (typeof reporter === "function") {
        reporter(error);
        return;
      }
      throw error;
    }
  };
  hidden(core, "setNextTickCallback", (callback) => {
    if (callback === null || callback === undefined) {
      nextTickDrainCallback = null;
      engineCore.setNextTickCallback(null);
      return;
    }
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("expected a function");
    }
    nextTickDrainCallback = callback;
    engineCore.setNextTickCallback(runNextTickDrain);
  });
  hidden(core, "scheduleNextTick", engineCore.scheduleNextTick);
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
    hidden(core, "rawQueueMicrotask", nativeQueueMicrotask);
    // One native job per queued microtask preserves exact ordering relative to
    // promise jobs while avoiding a JS closure allocation on every call.
    const microtaskQueue = [];
    let microtaskHead = 0;
    const runQueuedMicrotask = () => {
      const callback = microtaskQueue[microtaskHead];
      const context = microtaskQueue[microtaskHead + 1];
      microtaskQueue[microtaskHead] = undefined;
      microtaskQueue[microtaskHead + 1] = undefined;
      microtaskHead += 2;
      if (microtaskHead === microtaskQueue.length) {
        microtaskQueue.length = 0;
        microtaskHead = 0;
      } else if (microtaskHead >= 1024 && microtaskHead * 2 >= microtaskQueue.length) {
        microtaskQueue.splice(0, microtaskHead);
        microtaskHead = 0;
      }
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
    };
    globalThis.queueMicrotask = (callback) => {
      if (typeof callback !== "function") {
        throw new TypeErrorCtor("expected a function");
      }
      microtaskQueue.push(callback, asyncContext);
      return nativeQueueMicrotask(runQueuedMicrotask);
    };
  }

  const wrapPromiseHandler = (handler, context) => {
    if (typeof handler !== "function") return handler;
    return function () {
      const previous = asyncContext;
      asyncContext = context;
      try {
        return reflectApply(handler, this, arguments);
      } finally {
        asyncContext = previous;
      }
    };
  };
  hidden(core, "rawPromiseThen", (promise, onFulfilled, onRejected) =>
    rawPromiseThen.call(promise, onFulfilled, onRejected));
  PromiseCtor.prototype.then = function (onFulfilled, onRejected) {
    const context = asyncContext;
    if (context === undefined) {
      return rawPromiseThen.call(this, onFulfilled, onRejected);
    }
    return rawPromiseThen.call(
      this,
      wrapPromiseHandler(onFulfilled, context),
      wrapPromiseHandler(onRejected, context),
    );
  };

  hidden(thinpack, "core", core);
  Object.freeze(core);
  Object.freeze(thinpack);
})();
