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

  const bytesOf = (value) => {
    if (ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    }
    return new Uint8Array(value);
  };

  const encodeValue = (value, type) => {
    if (isPointerType(type)) {
      if (value === null || value === undefined) return { k: "null" };
      if (typeof value === "bigint") return { k: "bigint", v: value.toString() };
      if (typeof value === "number") return { k: "bigint", v: BigInt(value).toString() };
      if (typeof value === "string") return { k: "string", v: value };
      if (value instanceof CallbackHandle) {
        return { k: "bigint", v: value.pointer.toString() };
      }
      if (typeof value === "object" && value.pointer !== undefined) {
        return { k: "bigint", v: BigInt(value.pointer).toString() };
      }
      if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) {
        return { k: "bytes", v: bytesOf(value) };
      }
      throw new TypeError("Unsupported FFI pointer argument");
    }
    if (type === "bool") return { k: "bool", v: Boolean(value) };
    if (typeof value === "bigint") return { k: "bigint", v: value.toString() };
    if (typeof value === "number") return { k: "number", v: value };
    if (typeof value === "boolean") return { k: "number", v: value ? 1 : 0 };
    if (typeof value === "string") return { k: "string", v: value };
    if (value === null || value === undefined) return { k: "null" };
    throw new TypeError("Unsupported FFI argument");
  };

  const decodeValue = (value, type) => {
    let decoded;
    switch (value.k) {
      case "null": decoded = null; break;
      case "bool": decoded = Boolean(value.v); break;
      case "number": decoded = value.v; break;
      case "bigint": decoded = BigInt(value.v); break;
      case "string": decoded = value.v; break;
      case "bytes": decoded = value.v; break;
      default: decoded = value.v; break;
    }
    if (type === "void") return undefined;
    if (type === "pointer" || type === "function") {
      return decoded === null || decoded === undefined ? 0n : BigInt(decoded);
    }
    return decoded;
  };

  const makeCall = (library, name, definition) => (...parameters) => {
    const args = definition.parameters.map((type, index) =>
      encodeValue(parameters[index], type)
    );
    const result = ops.op_ffi_call(library, name, args);
    return decodeValue(result, definition.result);
  };

  class CallbackHandle {
    #callbackId;
    #closed = false;

    constructor(definition, callback) {
      const normalized = ffiDefinition(definition);
      const callbackId = core.registerCallback((...parameters) => {
        const converted = parameters.map((value, index) => {
          const type = normalized.parameters[index];
          if ((type === "pointer" || type === "function") && value !== 0n) {
            return BigInt(value);
          }
          return value;
        });
        const result = callback(...converted);
        if (normalized.result === "pointer" || normalized.result === "function") {
          return BigInt(result ?? 0);
        }
        return result;
      });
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
    const normalized = {};
    const entries = [];
    for (const [name, definition] of Object.entries(definitions)) {
      const value = ffiDefinition(definition);
      normalized[name] = value;
      entries.push([name, value]);
    }
    const library = ops.op_ffi_dlopen(path, entries);
    const functions = {};
    for (const [name, definition] of Object.entries(normalized)) {
      functions[name] = makeCall(library, name, definition);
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
