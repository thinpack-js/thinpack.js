(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;

  const types = Object.freeze({
    VOID: "void",
    POINTER: "pointer",
    BUFFER: "buffer",
    ARRAY_BUFFER: "arraybuffer",
    FUNCTION: "function",
    BOOL: "bool",
    CHAR: "char",
    STRING: "string",
    FLOAT: "float",
    DOUBLE: "double",
    INT_8: "int8",
    UINT_8: "uint8",
    INT_16: "int16",
    UINT_16: "uint16",
    INT_32: "int32",
    UINT_32: "uint32",
    INT_64: "int64",
    UINT_64: "uint64",
    FLOAT_32: "float32",
    FLOAT_64: "float64",
  });

  const EMPTY_ARGS = Object.freeze([]);

  const typeName = (type) => {
    if (typeof type !== "string") {
      throw new TypeError("FFI types must be strings");
    }
    switch (type) {
      case "void": case "pointer": case "ptr": case "buffer":
      case "arraybuffer": case "function": case "bool": case "char":
      case "string": case "cstring": case "float": case "double":
      case "int8": case "i8": case "uint8": case "u8":
      case "int16": case "i16": case "uint16": case "u16":
      case "int32": case "i32": case "uint32": case "u32":
      case "int64": case "i64": case "uint64": case "u64":
      case "usize": case "isize": case "float32": case "f32":
      case "float64": case "f64":
        return type === "ptr" ? "pointer" : type;
      default:
        throw new TypeError("Unsupported FFI type: " + String(type));
    }
  };

  const ffiDefinition = (definition) => ({
    parameters: (definition.arguments ?? definition.args ?? []).map(typeName),
    result: typeName(definition.return ?? definition.returns ?? "void"),
  });

  const isPointerType = (name) =>
    name === "pointer" || name === "function" || name === "buffer" ||
    name === "arraybuffer" || name === "string" || name === "cstring";

  const unwrapPointer = (value) => {
    if (value === null || value === undefined || typeof value !== "object") {
      return value;
    }
    if (value instanceof CallbackHandle) return value.pointer;
    if (value.pointer !== undefined) return BigInt(value.pointer);
    return value;
  };

  const makeCall = (handle, definition) => {
    const params = definition.parameters;
    if (params.length === 0) {
      return () => ops.op_ffi_call(handle, EMPTY_ARGS);
    }
    const pointerIndices = [];
    for (let index = 0; index < params.length; index += 1) {
      if (isPointerType(params[index])) pointerIndices.push(index);
    }
    if (pointerIndices.length === 0) {
      return (...args) => ops.op_ffi_call(handle, args);
    }
    return (...args) => {
      for (let i = 0; i < pointerIndices.length; i += 1) {
        const index = pointerIndices[i];
        if (index < args.length) args[index] = unwrapPointer(args[index]);
      }
      return ops.op_ffi_call(handle, args);
    };
  };

  class CallbackHandle {
    #callbackId;
    #closed = false;

    constructor(definition, callback) {
      const normalized = ffiDefinition(definition);
      const returnsPointer = normalized.result === "pointer" || normalized.result === "function";
      const target = returnsPointer
        ? (...parameters) => {
          const result = callback(...parameters);
          return result === null || result === undefined
            ? 0n
            : BigInt(unwrapPointer(result));
        }
        : callback;
      const callbackId = core.registerCallback(target);
      try {
        this.pointer = BigInt(ops.op_ffi_create_callback(callbackId, normalized));
      } catch (error) {
        core.unregisterCallback(callbackId);
        throw error;
      }
      this.#callbackId = callbackId;
    }

    close() {
      if (this.#closed) return;
      this.#closed = true;
      ops.op_ffi_close_callback(this.pointer);
      core.unregisterCallback(this.#callbackId);
    }
  }

  const dlopen = (path, definitions) => {
    const entries = [];
    for (const [name, definition] of Object.entries(definitions)) {
      entries.push([name, ffiDefinition(definition)]);
    }
    const [library, handles] = ops.op_ffi_dlopen(path, entries);
    const functions = {};
    for (let index = 0; index < entries.length; index += 1) {
      const [name, definition] = entries[index];
      functions[name] = makeCall(handles[index], definition);
    }
    const callbacks = new Map();
    const lib = {
      registerCallback(definition, callback) {
        const handle = new CallbackHandle(definition, callback);
        const pointer = handle.pointer;
        callbacks.set(pointer, handle);
        return pointer;
      },
      unregisterCallback(pointer) {
        const value = BigInt(pointer);
        const callback = callbacks.get(value);
        if (callback !== undefined) {
          callbacks.delete(value);
          callback.close();
        }
      },
      close() {
        ops.op_ffi_close(library);
        for (const callback of callbacks.values()) callback.close();
        callbacks.clear();
      },
    };
    return { lib, functions };
  };

  const rawPointer = (value) => {
    if (typeof value === "bigint") return value;
    if (typeof value === "number") return BigInt(value);
    if (value instanceof CallbackHandle) return value.pointer;
    if (value !== null && typeof value === "object" && value.pointer !== undefined) {
      return BigInt(value.pointer);
    }
    throw new TypeError("Unsupported FFI pointer value");
  };
  const getRawPointer = rawPointer;
  const ptr = rawPointer;

  const toArrayBuffer = (pointer, length, _copy = true) => {
    const bytes = ops.op_ffi_read_memory(BigInt(pointer), length);
    if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) {
      return bytes.buffer;
    }
    return bytes.slice().buffer;
  };

  const suffix = process.platform === "win32" ? ".dll" :
    process.platform === "darwin" ? ".dylib" : ".so";

  module.exports = {
    dlopen,
    getRawPointer,
    ptr,
    suffix,
    toArrayBuffer,
    types,
  };
})();
