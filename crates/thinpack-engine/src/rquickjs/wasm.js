
(() => {
  "use strict";
  const native = globalThis.__thinpack_wasm_native;
  try { delete globalThis.__thinpack_wasm_native; } catch (_) {}
  if (native === undefined) {
    throw new Error("thinpack WebAssembly native bridge is missing");
  }
  const objectDefineProperty = Object.defineProperty;
  const objectCreate = Object.create;
  const arrayBufferIsView = ArrayBuffer.isView;
  const ArrayBufferCtor = ArrayBuffer;
  const SharedArrayBufferCtor = globalThis.SharedArrayBuffer;
  const BigIntCtor = BigInt;
  const BigIntAsIntN = BigInt.asIntN;
  const MathFround = Math.fround;
  const MathTrunc = Math.trunc;
  const TypeErrorCtor = TypeError;
  const RangeErrorCtor = RangeError;
  const ErrorCtor = Error;
  const PromiseCtor = Promise;
  const WeakMapCtor = WeakMap;
  const WeakSetCtor = WeakSet;
  const MapCtor = Map;
  const StringCtor = String;
  const Uint8ArrayCtor = Uint8Array;
  const PAGE_SIZE = 65536;
  const MAX_PAGES = 65536;

  class CompileError extends ErrorCtor {}
  class LinkError extends ErrorCtor {}
  class RuntimeError extends ErrorCtor {}
  const defineErrorName = (ctor, name) => {
    objectDefineProperty(ctor.prototype, "name", {
      value: name, writable: true, enumerable: false, configurable: true,
    });
  };
  defineErrorName(CompileError, "CompileError");
  defineErrorName(LinkError, "LinkError");
  defineErrorName(RuntimeError, "RuntimeError");

  const toNumber = (value) => {
    if (typeof value === "bigint") {
      throw new TypeErrorCtor("Cannot convert a BigInt value to a number");
    }
    if (typeof value === "symbol") {
      throw new TypeErrorCtor("Cannot convert a Symbol value to a number");
    }
    return Number(value);
  };
  const toInt32 = (value) => toNumber(value) | 0;
  const toBigInt64 = (value) => {
    if (typeof value === "bigint") return BigIntAsIntN(64, value);
    if (typeof value === "number") {
      throw new TypeErrorCtor("Cannot convert a number to a BigInt");
    }
    return BigIntAsIntN(64, BigIntCtor(value));
  };
  const toStringValue = (value) => {
    if (typeof value === "symbol") {
      throw new TypeErrorCtor("Cannot convert a Symbol value to a string");
    }
    return StringCtor(value);
  };
  const toBufferSource = (value, operation, message) => {
    if (arrayBufferIsView(value)) {
      return new Uint8ArrayCtor(value.buffer, value.byteOffset, value.byteLength);
    }
    if (value instanceof ArrayBufferCtor) {
      return new Uint8ArrayCtor(value);
    }
    throw new TypeErrorCtor(
      message || `${operation}: Argument 0 must be a buffer source`,
    );
  };
  const toNonNegative = (value, operation, errorCtor, message) => {
    const number = toNumber(value);
    if (!Number.isFinite(number) || number < 0) {
      throw new (errorCtor || TypeErrorCtor)(
        message || `${operation}: Argument must be non-negative`,
      );
    }
    return MathTrunc(number);
  };
  const normalizeValueType = (valueType, forGlobal) => {
    const text = toStringValue(valueType);
    if (text === "i32" || text === "i64" || text === "f32" ||
        text === "f64" || text === "externref") {
      return text;
    }
    if (text === "funcref" || text === "anyfunc") {
      if (forGlobal) return "funcref";
      return "funcref";
    }
    if (text === "v128") {
      throw new TypeErrorCtor(
        "WebAssembly.Global(): A global of type 'v128' cannot be created in JavaScript",
      );
    }
    throw new TypeErrorCtor(
      "WebAssembly.Global(): Descriptor property 'value' must be a WebAssembly type",
    );
  };
  const coerceGlobalValue = (valueType, value) => {
    switch (valueType) {
      case "i32": return toInt32(value);
      case "i64": return toBigInt64(value);
      case "f32": return MathFround(toNumber(value));
      case "f64": return toNumber(value);
      case "externref": return value;
      case "funcref": {
        if (value === null || value === undefined) return null;
        if (typeof value === "function") return value;
        throw new TypeErrorCtor("WebAssembly.Global(): function-typed object must be null (if nullable) or a Wasm function object");
      }
      default: throw new TypeErrorCtor("WebAssembly.Global(): invalid value type");
    }
  };
  const defaultValueFor = (valueType) => {
    switch (valueType) {
      case "i32": return 0;
      case "i64": return 0n;
      case "f32": return 0;
      case "f64": return 0;
      case "externref": return undefined;
      case "funcref": return null;
      default: return undefined;
    }
  };

  const moduleHandles = new WeakMapCtor();
  const memoryHandles = new WeakMapCtor();
  const tableHandles = new WeakMapCtor();
  const globalHandles = new WeakMapCtor();
  const memoryStates = new WeakMapCtor();
  const tableStates = new WeakMapCtor();
  const globalStates = new WeakMapCtor();
  const instanceExports = new WeakMapCtor();
  const wasmFunctions = new WeakSetCtor();

  const wrapModule = (id) => {
    const module = objectCreate(Module.prototype);
    moduleHandles.set(module, { id });
    return module;
  };

  class Module {
    constructor(bytes) {
      const view = toBufferSource(bytes, "WebAssembly.Module()");
      const id = native.compile(view, "WebAssembly.Module()");
      moduleHandles.set(this, { id });
    }
    static exports(module) {
      const handle = moduleHandles.get(module);
      if (handle === undefined) {
        throw new TypeErrorCtor(
          "WebAssembly.Module.exports(): Argument 0 must be a WebAssembly.Module",
        );
      }
      return native.moduleExportSpecs(handle.id);
    }
    static imports(module) {
      const handle = moduleHandles.get(module);
      if (handle === undefined) {
        throw new TypeErrorCtor(
          "WebAssembly.Module.imports(): Argument 0 must be a WebAssembly.Module",
        );
      }
      const specs = native.moduleImportSpecs(handle.id);
      const result = [];
      for (let i = 0; i < specs.length; i++) {
        const spec = specs[i];
        result.push({ module: spec.module, name: spec.name, kind: spec.kind });
      }
      return result;
    }
    static customSections(module, sectionName) {
      const handle = moduleHandles.get(module);
      if (handle === undefined) {
        throw new TypeErrorCtor(
          "WebAssembly.Module.customSections(): Argument 0 must be a WebAssembly.Module",
        );
      }
      return native.customSections(handle.id, toStringValue(sectionName));
    }
  }

  class Memory {
    constructor(descriptor) {
      if (descriptor === null || typeof descriptor !== "object") {
        throw new TypeErrorCtor(
          "WebAssembly.Memory(): Argument 0 must be a memory descriptor",
        );
      }
      const initialRaw = descriptor.initial;
      if (initialRaw === undefined) {
        throw new TypeErrorCtor("WebAssembly.Memory(): Property 'initial' is required");
      }
      const initialNumber = toNumber(initialRaw);
      if (!Number.isFinite(initialNumber) || initialNumber < 0) {
        throw new TypeErrorCtor(
          "WebAssembly.Memory(): Property 'initial' must be non-negative",
        );
      }
      const initial = MathTrunc(initialNumber);
      if (initial > MAX_PAGES) {
        throw new RangeErrorCtor(
          "WebAssembly.Memory(): Property 'initial' is too large",
        );
      }
      let maximum = MAX_PAGES;
      let hasMaximum = false;
      const maximumRaw = descriptor.maximum;
      if (maximumRaw !== undefined) {
        const maximumNumber = toNumber(maximumRaw);
        if (!Number.isFinite(maximumNumber) || maximumNumber < 0) {
          throw new TypeErrorCtor(
            "WebAssembly.Memory(): Property 'maximum' must be non-negative",
          );
        }
        maximum = MathTrunc(maximumNumber);
        if (maximum < initial) {
          throw new RangeErrorCtor(
            `WebAssembly.Memory(): Property 'maximum': value ${maximum} is below the lower bound ${initial}`,
          );
        }
        if (maximum > MAX_PAGES) {
          throw new RangeErrorCtor(
            "WebAssembly.Memory(): Property 'maximum' is too large",
          );
        }
        hasMaximum = true;
      }
      const shared = !!descriptor.shared;
      if (shared && !hasMaximum) {
        throw new TypeErrorCtor(
          "WebAssembly.Memory(): If shared is true, maximum property should be defined.",
        );
      }
      if (shared && typeof SharedArrayBufferCtor !== "function") {
        throw new TypeErrorCtor("WebAssembly.Memory: Shared memory is not supported");
      }
      if (!shared) {
        const id = native.tryCreateHostMemory(
          initial,
          hasMaximum ? maximum : undefined,
        );
        if (id > 0) {
          memoryHandles.set(this, { id });
          return;
        }
      }
      const bytes = initial * PAGE_SIZE;
      const buffer = shared
        ? new SharedArrayBufferCtor(bytes)
        : new ArrayBufferCtor(bytes);
      memoryStates.set(this, {
        pages: initial, maximum, shared, buffer,
      });
    }
    get buffer() {
      const handle = memoryHandles.get(this);
      if (handle !== undefined) return native.memoryBuffer(handle.id);
      const state = memoryStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      return state.buffer;
    }
    grow(delta) {
      const pages = toNonNegative(
        delta, "WebAssembly.Memory.grow()", TypeErrorCtor,
      );
      if (pages > 0xffffffff) {
        throw new RangeErrorCtor("WebAssembly.Memory.grow(): invalid delta");
      }
      const handle = memoryHandles.get(this);
      if (handle !== undefined) return native.memoryGrow(handle.id, pages);
      const state = memoryStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      if (state.pages + pages > state.maximum) {
        throw new RangeErrorCtor(
          "WebAssembly.Memory.grow(): Maximum memory size exceeded",
        );
      }
      if (pages === 0 && state.shared) return state.pages;
      const oldPages = state.pages;
      const newPages = oldPages + pages;
      const newBytes = newPages * PAGE_SIZE;
      const oldBuffer = state.buffer;
      const newBuffer = state.shared
        ? new SharedArrayBufferCtor(newBytes)
        : new ArrayBufferCtor(newBytes);
      if (oldBuffer.byteLength > 0) {
        new Uint8ArrayCtor(newBuffer).set(new Uint8ArrayCtor(oldBuffer));
      }
      state.buffer = newBuffer;
      state.pages = newPages;
      if (!state.shared) native.detachArrayBuffer(oldBuffer);
      return oldPages;
    }
  }

  const normalizeElementType = (element, operation) => {
    const text = toStringValue(element);
    if (text === "anyfunc" || text === "funcref") return "funcref";
    if (text === "externref") return "externref";
    throw new TypeErrorCtor(
      `${operation}: Descriptor property 'element' must be a WebAssembly reference type`,
    );
  };
  const toTableIndex = (value, operation) => {
    const number = toNumber(value);
    if (!Number.isFinite(number) || number < 0) {
      throw new TypeErrorCtor(`${operation}: Argument 0 must be non-negative`);
    }
    if (!Number.isInteger(number)) {
      throw new TypeErrorCtor(`${operation}: Argument 0 must be an integer`);
    }
    if (number > 0xffffffff) {
      throw new RangeErrorCtor(`${operation}: invalid address`);
    }
    return number;
  };
  const validateTableValue = (element, value) => {
    if (element === "funcref") {
      if (value !== null && !wasmFunctions.has(value)) {
        throw new TypeErrorCtor(
          "WebAssembly.Table.set(): Argument 1 is invalid for table: function-typed object must be null (if nullable) or a Wasm function object",
        );
      }
    }
  };

  class Table {
    constructor(descriptor) {
      if (descriptor === null || typeof descriptor !== "object") {
        throw new TypeErrorCtor(
          "WebAssembly.Table(): Argument 0 must be a table descriptor",
        );
      }
      const element = normalizeElementType(descriptor.element, "WebAssembly.Table()");
      const initialRaw = descriptor.initial;
      if (initialRaw === undefined) {
        throw new TypeErrorCtor("WebAssembly.Table(): Property 'initial' is required");
      }
      const initialNumber = toNumber(initialRaw);
      if (!Number.isFinite(initialNumber) || initialNumber < 0) {
        throw new TypeErrorCtor(
          "WebAssembly.Table(): Property 'initial' must be non-negative",
        );
      }
      const initial = MathTrunc(initialNumber);
      let maximum = 0xffffffff;
      const maximumRaw = descriptor.maximum;
      if (maximumRaw !== undefined) {
        const maximumNumber = toNumber(maximumRaw);
        if (!Number.isFinite(maximumNumber) || maximumNumber < 0 ||
            maximumNumber < initial) {
          throw new RangeErrorCtor("WebAssembly.Table(): invalid maximum size");
        }
        maximum = MathTrunc(maximumNumber);
      }
      const values = [];
      for (let i = 0; i < initial; i++) values.push(null);
      tableStates.set(this, { element, maximum, values });
    }
    get length() {
      const handle = tableHandles.get(this);
      if (handle !== undefined) return native.tableLength(handle.id);
      const state = tableStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      return state.values.length;
    }
    get(index) {
      const idx = toTableIndex(index, "WebAssembly.Table.get()");
      const handle = tableHandles.get(this);
      if (handle !== undefined) {
        const value = native.tableGet(handle.id, idx);
        return handle.element === "funcref" && value !== null
          ? wrapExport(value)
          : value;
      }
      const state = tableStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      if (idx >= state.values.length) {
        throw new RangeErrorCtor(
          `WebAssembly.Table.get(): invalid address ${idx} in ${state.element} table of size ${state.values.length}`,
        );
      }
      const value = state.values[idx];
      if (state.element === "funcref" && value === undefined) return null;
      return value;
    }
    set(index, value) {
      const idx = toTableIndex(index, "WebAssembly.Table.set()");
      const handle = tableHandles.get(this);
      if (handle !== undefined) return native.tableSet(handle.id, idx, value);
      const state = tableStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      if (idx >= state.values.length) {
        throw new RangeErrorCtor(
          `WebAssembly.Table.set(): invalid address ${idx} in ${state.element} table of size ${state.values.length}`,
        );
      }
      validateTableValue(state.element, value);
      state.values[idx] = value === undefined && state.element === "funcref" ? null : value;
      return undefined;
    }
    grow(delta, value) {
      const pages = toNonNegative(delta, "WebAssembly.Table.grow()", TypeErrorCtor);
      if (pages > 0xffffffff) {
        throw new RangeErrorCtor("WebAssembly.Table.grow(): invalid delta");
      }
      const handle = tableHandles.get(this);
      if (handle !== undefined) {
        return native.tableGrow(handle.id, pages, value === undefined ? null : value);
      }
      const state = tableStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      if (state.values.length + pages > state.maximum) {
        throw new RangeErrorCtor(
          "WebAssembly.Table.grow(): Maximum table size exceeded",
        );
      }
      const initial = value === undefined ? null : value;
      validateTableValue(state.element, initial);
      const oldLength = state.values.length;
      for (let i = 0; i < pages; i++) {
        state.values.push(initial === undefined && state.element === "funcref" ? null : initial);
      }
      return oldLength;
    }
  }

  class Global {
    constructor(descriptor, initialValue) {
      if (descriptor === null || typeof descriptor !== "object") {
        throw new TypeErrorCtor(
          "WebAssembly.Global(): Argument 0 must be a global descriptor",
        );
      }
      const valueType = normalizeValueType(descriptor.value, true);
      const mutable = !!descriptor.mutable;
      const value = arguments.length >= 2
        ? coerceGlobalValue(valueType, initialValue)
        : defaultValueFor(valueType);
      globalStates.set(this, { valueType, mutable, value });
    }
    get value() {
      const handle = globalHandles.get(this);
      if (handle !== undefined) return native.globalGet(handle.id);
      const state = globalStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      return state.value;
    }
    set value(newValue) {
      const handle = globalHandles.get(this);
      if (handle !== undefined) {
        native.globalSet(handle.id, newValue);
        return;
      }
      const state = globalStates.get(this);
      if (state === undefined) throw new TypeErrorCtor("Illegal invocation");
      if (!state.mutable) {
        throw new TypeErrorCtor(
          "set WebAssembly.Global.value): Can't set the value of an immutable global.",
        );
      }
      state.value = coerceGlobalValue(state.valueType, newValue);
    }
    valueOf() {
      return this.value;
    }
  }

  const wrapExport = (desc, importedMemories) => {
    if (desc.kind === "function") {
      const id = desc.id;
      const fn = function (...args) {
        return native.callFunction(id, args);
      };
      wasmFunctions.add(fn);
      objectDefineProperty(fn, "name", {
        value: desc.functionName, configurable: true,
      });
      objectDefineProperty(fn, "length", {
        value: desc.length, configurable: true,
      });
      return fn;
    }
    if (desc.kind === "memory") {
      if (importedMemories !== undefined && importedMemories.has(desc.id)) {
        return importedMemories.get(desc.id);
      }
      const memory = objectCreate(Memory.prototype);
      memoryHandles.set(memory, { id: desc.id });
      return memory;
    }
    if (desc.kind === "global") {
      const global = objectCreate(Global.prototype);
      globalHandles.set(global, {
        id: desc.id, valueType: desc.valueType, mutable: desc.mutable,
      });
      return global;
    }
    if (desc.kind === "table") {
      const table = objectCreate(Table.prototype);
      tableHandles.set(table, { id: desc.id, element: desc.element });
      return table;
    }
    throw new ErrorCtor("unknown WebAssembly export kind");
  };

  const resolveImports = (imports, specs) => {
    const normalized = [];
    const importedMemories = new MapCtor();
    if (specs.length === 0) {
      if (imports !== undefined &&
          (imports === null ||
           (typeof imports !== "object" && typeof imports !== "function"))) {
        throw new TypeErrorCtor("WebAssembly.Instance(): Argument 1 must be an object");
      }
      return { normalized, importedMemories };
    }
    if (imports === undefined) {
      throw new TypeErrorCtor(
        "WebAssembly.Instance(): Imports argument must be present and must be an object",
      );
    }
    if (imports === null ||
        (typeof imports !== "object" && typeof imports !== "function")) {
      throw new TypeErrorCtor("WebAssembly.Instance(): Argument 1 must be an object");
    }
    for (let i = 0; i < specs.length; i++) {
      const spec = specs[i];
      const moduleObj = imports[spec.module];
      if (moduleObj === null ||
          (typeof moduleObj !== "object" && typeof moduleObj !== "function")) {
        throw new TypeErrorCtor(
          `WebAssembly.Instance(): Import #${i} "${spec.module}": module is not an object or function`,
        );
      }
      const value = moduleObj[spec.name];
      if (spec.kind === "function") {
        if (typeof value !== "function") {
          throw new LinkError(
            `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": function import requires a callable`,
          );
        }
        normalized.push({ kind: "function", value });
      } else if (spec.kind === "global") {
        const nativeHandle = globalHandles.get(value);
        if (nativeHandle !== undefined) {
          normalized.push({
            kind: "global", valueType: nativeHandle.valueType,
            mutable: nativeHandle.mutable, value: value.value,
          });
          continue;
        }
        const state = globalStates.get(value);
        if (state !== undefined) {
          normalized.push({
            kind: "global", valueType: state.valueType,
            mutable: state.mutable, value: state.value,
          });
          continue;
        }
        if (spec.mutable) {
          throw new LinkError(
            `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": imported global does not match the expected mutability`,
          );
        }
        const type = typeof value;
        if (value === null || value === undefined ||
            (type !== "number" && type !== "bigint" &&
             type !== "boolean" && type !== "string")) {
          throw new LinkError(
            `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": global import must be a number, valid Wasm reference, or WebAssembly.Global object`,
          );
        }
        normalized.push({
          kind: "global", valueType: spec.valueType,
          mutable: false, value,
        });
      } else if (spec.kind === "memory") {
        if (!(value instanceof Memory)) {
          throw new LinkError(
            `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": memory import requires a WebAssembly.Memory`,
          );
        }
        const handle = memoryHandles.get(value);
        if (handle !== undefined) {
          importedMemories.set(handle.id, value);
          normalized.push({ kind: "memory", id: handle.id });
          continue;
        }
        const state = memoryStates.get(value);
        const label = state !== undefined && state.shared ? "shared memory" : "memory";
        throw new LinkError(
          `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": imported ${label} is not supported by this WebAssembly runtime`,
        );
      } else if (spec.kind === "table") {
        if (!(value instanceof Table)) {
          throw new LinkError(
            `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": table import requires a WebAssembly.Table`,
          );
        }
        const handle = tableHandles.get(value);
        normalized.push({ kind: "table", id: handle === undefined ? 0 : handle.id });
      } else {
        throw new LinkError(
          `WebAssembly.Instance(): Import #${i} "${spec.module}" "${spec.name}": unsupported import kind`,
        );
      }
    }
    return { normalized, importedMemories };
  };

  class Instance {
    constructor(module, imports) {
      const handle = moduleHandles.get(module);
      if (handle === undefined) {
        throw new TypeErrorCtor(
          "WebAssembly.Instance(): Argument 0 must be a WebAssembly.Module",
        );
      }
      const specs = native.moduleImportSpecs(handle.id);
      const { normalized, importedMemories } = resolveImports(imports, specs);
      const descs = native.instantiate(handle.id, normalized);
      const exports = objectCreate(null);
      for (let i = 0; i < descs.length; i++) {
        const desc = descs[i];
        objectDefineProperty(exports, desc.name, {
          value: wrapExport(desc, importedMemories),
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
      instanceExports.set(this, exports);
    }
    get exports() {
      const exports = instanceExports.get(this);
      if (exports === undefined) throw new TypeErrorCtor("Illegal invocation");
      return exports;
    }
  }

  const validate = (source) => {
    const view = toBufferSource(source, "WebAssembly.validate()");
    return native.validate(view);
  };
  const compile = (source) => {
    let view;
    try {
      view = toBufferSource(source, "WebAssembly.compile()");
    } catch (error) {
      return PromiseCtor.reject(error);
    }
    try {
      const id = native.compile(view, "WebAssembly.compile()");
      return PromiseCtor.resolve(wrapModule(id));
    } catch (error) {
      return PromiseCtor.reject(error);
    }
  };
  const instantiate = (source, imports) => {
    const handle = moduleHandles.get(source);
    if (handle !== undefined) {
      try {
        const instance = new Instance(source, imports);
        return PromiseCtor.resolve(instance);
      } catch (error) {
        return PromiseCtor.reject(error);
      }
    }
    let view;
    try {
      view = toBufferSource(
        source,
        "WebAssembly.instantiate()",
        "WebAssembly.instantiate(): Argument 0 must be a buffer source or a WebAssembly.Module object",
      );
    } catch (error) {
      return PromiseCtor.reject(error);
    }
    let id;
    try {
      id = native.compile(view, "WebAssembly.instantiate()");
    } catch (error) {
      return PromiseCtor.reject(error);
    }
    const module = wrapModule(id);
    try {
      const instance = new Instance(module, imports);
      return PromiseCtor.resolve({ module, instance });
    } catch (error) {
      return PromiseCtor.reject(error);
    }
  };
  const streamingBytes = async (source) => {
    const response = await source;
    if (typeof Response !== "undefined" && !(response instanceof Response)) {
      throw new TypeErrorCtor("Invalid WebAssembly response object");
    }
    const headers = response && response.headers;
    const contentType = ((headers && typeof headers.get === "function" &&
        headers.get("content-type")) || "")
      .split(";")[0].trim().toLowerCase();
    if (contentType !== "application/wasm") {
      throw new TypeErrorCtor(
        "Invalid WebAssembly content type, expected 'application/wasm'.",
      );
    }
    return response.arrayBuffer();
  };
  const compileStreaming = async (source) =>
    compile(await streamingBytes(source));
  const instantiateStreaming = async (source, imports) =>
    instantiate(await streamingBytes(source), imports);

  const WebAssemblyObject = {};
  objectDefineProperty(WebAssemblyObject, "compile", {
    value: compile, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "validate", {
    value: validate, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "instantiate", {
    value: instantiate, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "compileStreaming", {
    value: compileStreaming, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "instantiateStreaming", {
    value: instantiateStreaming, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "Module", {
    value: Module, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "Instance", {
    value: Instance, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "Memory", {
    value: Memory, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "Table", {
    value: Table, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "Global", {
    value: Global, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "CompileError", {
    value: CompileError, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "LinkError", {
    value: LinkError, writable: true, enumerable: true, configurable: true,
  });
  objectDefineProperty(WebAssemblyObject, "RuntimeError", {
    value: RuntimeError, writable: true, enumerable: true, configurable: true,
  });

  objectDefineProperty(Module.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Module", configurable: true,
  });
  objectDefineProperty(Instance.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Instance", configurable: true,
  });
  objectDefineProperty(Memory.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Memory", configurable: true,
  });
  objectDefineProperty(Table.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Table", configurable: true,
  });
  objectDefineProperty(Global.prototype, Symbol.toStringTag, {
    value: "WebAssembly.Global", configurable: true,
  });

  const defineFunctionLength = (fn, length) => {
    objectDefineProperty(fn, "length", { value: length, configurable: true });
  };
  defineFunctionLength(Module, 1);
  defineFunctionLength(Instance, 1);
  defineFunctionLength(Memory, 1);
  defineFunctionLength(Table, 1);
  defineFunctionLength(Global, 1);
  defineFunctionLength(compile, 1);
  defineFunctionLength(instantiate, 1);
  defineFunctionLength(validate, 1);
  defineFunctionLength(compileStreaming, 1);
  defineFunctionLength(instantiateStreaming, 2);

  // Module/Wasm object prototypes are not constructors themselves.
  objectDefineProperty(WebAssemblyObject, Symbol.toStringTag, {
    value: "WebAssembly", configurable: true,
  });
  objectDefineProperty(globalThis, "WebAssembly", {
    value: WebAssemblyObject,
    writable: true,
    enumerable: false,
    configurable: true,
  });
})();