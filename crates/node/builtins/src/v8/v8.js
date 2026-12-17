(() => {
  const core = globalThis.__thinpack.core;
  const { Buffer } = require("node:buffer");
  const { codes } = require("node:thinpack/internal/errors");

  const serialize = (value) => Buffer.from(core.serialize(value));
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
      this.#chunks.push(Buffer.from(core.serialize(value)));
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

  module.exports = {
    serialize,
    deserialize,
    startupSnapshot: {
      isBuildingSnapshot: () => false,
      addSerializeCallback() {},
      addDeserializeCallback() {},
      setDeserializeMainFunction() {},
    },
    getHeapStatistics: () => {
      // QuickJS reports heap usage via `JS_ComputeMemoryUsage`.
      // The engine binding exposes no heap limit.
      const { heapTotal, heapUsed, external } = core.memoryUsage();
      return {
        total_heap_size: heapTotal,
        used_heap_size: heapUsed,
        external_memory: external,
        heap_size_limit: 0,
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
