(() => {
  const core = globalThis.__thinpack.core;
  const { Buffer } = require("node:buffer");
  const { Readable } = require("node:stream");
  const { codes } = require("node:thinpack/internal/errors");
  const { validateBoolean, validateObject } = require(
    "node:thinpack/internal/validators",
  );

  const wrapBytes = (bytes) =>
    Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const serialize = (value) => wrapBytes(core.serialize(value));
  const deserialize = (buffer) => {
    const bytes = ArrayBuffer.isView(buffer)
      ? new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength)
      : new Uint8Array(buffer);
    return core.deserialize(bytes);
  };

  const headerBytes = Buffer.from([0xFF, 0x0F]);

  class Serializer {
    #chunks = [];

    writeHeader() {
      this.#chunks.push(headerBytes);
    }

    writeRawBytes(buffer) {
      const bytes = ArrayBuffer.isView(buffer)
        ? Buffer.from(buffer.buffer, buffer.byteOffset, buffer.byteLength)
        : Buffer.from(buffer);
      this.#chunks.push(bytes);
    }

    writeValue(value) {
      this.#chunks.push(wrapBytes(core.serialize(value)));
    }

    releaseBuffer() {
      const result = Buffer.concat(this.#chunks);
      this.#chunks.length = 0;
      return result;
    }

    transferArrayBuffer() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Serializer.transferArrayBuffer");
    }

    writeHostObject() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Serializer.writeHostObject");
    }

    _writeHostObject() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Serializer._writeHostObject");
    }
  }

  class Deserializer {
    #bytes;
    #offset = 0;

    constructor(buffer) {
      if (!ArrayBuffer.isView(buffer) && !(buffer instanceof ArrayBuffer)) {
        throw new codes.ERR_INVALID_ARG_TYPE("buffer", ["Buffer", "TypedArray", "DataView"], buffer);
      }
      this.#bytes = ArrayBuffer.isView(buffer)
        ? Buffer.from(buffer.buffer, buffer.byteOffset, buffer.byteLength)
        : Buffer.from(buffer);
    }

    readHeader() {
      if (
        this.#bytes.length < this.#offset + 2 ||
        this.#bytes[this.#offset] !== 0xFF ||
        this.#bytes[this.#offset + 1] !== 0x0F
      ) {
        throw new Error("invalid serialization data");
      }
      this.#offset += 2;
    }

    readRawBytes(length) {
      const start = this.#offset;
      const end = start + length;
      if (!Number.isInteger(length) || length < 0 || end > this.#bytes.length) {
        throw new Error("invalid serialization data");
      }
      this.#offset = end;
      return this.#bytes.subarray(start, end);
    }

    readValue() {
      if (this.#offset >= this.#bytes.length) return undefined;
      const value = core.deserialize(this.#bytes.subarray(this.#offset));
      this.#offset = this.#bytes.length;
      return value;
    }

    transferArrayBuffer() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Deserializer.transferArrayBuffer");
    }

    readHostObject() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Deserializer.readHostObject");
    }

    _readHostObject() {
      throw new codes.ERR_NOT_IMPLEMENTED("v8.Deserializer._readHostObject");
    }
  }

  class DefaultSerializer extends Serializer {}
  class DefaultDeserializer extends Deserializer {}

  const getHeapSnapshot = (options) => {
    if (options !== undefined) {
      validateObject(options, "options");
      if (options.exposeInternals !== undefined) {
        validateBoolean(options.exposeInternals, "options.exposeInternals");
      }
    }
    const { heapUsed } = core.memoryUsage();
    // QuickJS has no V8 heap snapshot format, so emit a minimal valid V8
    // snapshot document describing the QuickJS heap as one synthetic root.
    const snapshot = {
      snapshot: {
        meta: {
          node_fields: [
            "type",
            "name",
            "id",
            "self_size",
            "edge_count",
            "detachedness",
          ],
          node_types: [
            [
              "hidden",
              "array",
              "string",
              "object",
              "code",
              "closure",
              "regexp",
              "number",
              "native",
              "synthetic",
              "concatenated string",
              "sliced string",
              "symbol",
              "bigint",
              "object shape",
            ],
            "string",
            "number",
            "number",
            "number",
            "number",
          ],
          edge_fields: ["type", "name_or_index", "to_node"],
          edge_types: [
            [
              "context",
              "element",
              "property",
              "internal",
              "hidden",
              "shortcut",
              "weak",
            ],
            "string_or_number",
            "node",
          ],
          trace_function_info_fields: [
            "function_id",
            "name",
            "script_name",
            "script_id",
            "line",
            "column",
          ],
          trace_node_fields: [
            "id",
            "function_info_index",
            "count",
            "size",
            "children",
          ],
          sample_fields: ["timestamp_us", "last_assigned_id"],
          location_fields: ["object_index", "script_id", "line", "column"],
        },
        node_count: 1,
        edge_count: 0,
        trace_function_count: 0,
        extra_native_bytes: 0,
      },
      nodes: [9, 1, 1, heapUsed, 0, 0],
      edges: [],
      trace_function_infos: [],
      trace_tree: [],
      samples: [],
      locations: [],
      strings: ["<dummy>", "(QuickJS heap)"],
    };
    return Readable.from([Buffer.from(JSON.stringify(snapshot))]);
  };

  module.exports = {
    serialize,
    deserialize,
    getHeapSnapshot,
    startupSnapshot: {
      isBuildingSnapshot: () => false,
      addSerializeCallback() {},
      addDeserializeCallback() {},
      setDeserializeMainFunction() {},
    },
    getHeapStatistics: () => {
      // Field order and names follow Node's `v8.getHeapStatistics()` and Deno's
      // `ext/node/polyfills/v8.ts` `getHeapStatistics`. QuickJS reports heap
      // usage via `JS_ComputeMemoryUsage`; when the runtime has an explicit
      // memory limit use it, otherwise the heap is bounded only by the machine's
      // memory.
      const { heapTotal, heapUsed, physicalTotal, external, mallocLimit } =
        core.memoryUsage();
      let heapSizeLimit = mallocLimit > 0 ? mallocLimit : 0;
      if (heapSizeLimit === 0) {
        const total = typeof core.ops.op_process_total_memory === "function"
          ? core.ops.op_process_total_memory()
          : 0;
        heapSizeLimit = total > 0 ? total : 4 * 1024 * 1024 * 1024;
      }
      return {
        total_heap_size: heapTotal,
        total_heap_size_executable: 0,
        total_physical_size: physicalTotal ?? heapTotal,
        total_available_size: Math.max(0, heapSizeLimit - heapUsed),
        used_heap_size: heapUsed,
        heap_size_limit: heapSizeLimit,
        malloced_memory: external,
        peak_malloced_memory: 0,
        does_zap_garbage: 0,
        number_of_native_contexts: 1,
        number_of_detached_contexts: 0,
        total_global_handles_size: 0,
        used_global_handles_size: 0,
        external_memory: external,
        total_allocated_bytes: heapUsed,
      };
    },
    getHeapSpaceStatistics: () => [],
    cachedDataVersionTag: () => 0,
    setFlagsFromString() {},
    // The V8 masquerade string is owned by `process.versions.v8`; reading it
    // back keeps `getV8Version()` and `process.versions.v8` consistent.
    getV8Version: () => process.versions.v8,
    Serializer,
    Deserializer,
    DefaultSerializer,
    DefaultDeserializer,
  };
})();
