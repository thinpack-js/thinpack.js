(() => {
  const { Buffer } = require("node:buffer");
  const { Transform } = require("node:stream");
  const { opError } = require("node:thinpack/internal/errors");
  const { zlib: constants } = require("node:thinpack/internal/constants");

  const { ops } = globalThis.__thinpack.core;
  const wrap = (bytes) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  // minizlib temporarily replaces Buffer.concat while it calls `_processChunk`
  // on Node's sync zlib handle, so keep a private reference for that path.
  const concatBuffers = Buffer.concat;

  const levelOf = (options) => {
    if (typeof options === "number") return options;
    return options?.level ?? constants.Z_DEFAULT_COMPRESSION;
  };

  const toBuffer = (data) => {
    if (typeof data === "string") return Buffer.from(data);
    if (ArrayBuffer.isView(data)) {
      return Buffer.from(data.buffer, data.byteOffset, data.byteLength);
    }
    return Buffer.from(data);
  };

  const zstdLevel = (options) => {
    const params = options?.params ?? {};
    return params[constants.ZSTD_c_compressionLevel] ?? constants.ZSTD_CLEVEL_DEFAULT;
  };

  const brotliParams = (options) => {
    const params = options?.params ?? {};
    return {
      quality: params[constants.BROTLI_PARAM_QUALITY] ?? constants.BROTLI_DEFAULT_QUALITY,
      lgwin: params[constants.BROTLI_PARAM_LGWIN] ?? constants.BROTLI_DEFAULT_WINDOW,
      mode: params[constants.BROTLI_PARAM_MODE] ?? constants.BROTLI_MODE_GENERIC,
    };
  };

  const parameters = (format, options) => {
    if (format === "brotli") {
      const { quality, lgwin, mode } = brotliParams(options);
      return [quality, lgwin, mode];
    }
    return [format === "zstd" ? zstdLevel(options) : levelOf(options), 0, 0];
  };

  const complete = (promise, callback) => {
    promise.then((output) => callback(null, wrap(output)), (error) => callback(opError(error)));
  };

  class ZlibTransform extends Transform {
    #format;
    #parameters;
    #chunks;

    constructor(format, options) {
      super();
      this.#format = format;
      this.#parameters = parameters(format, options);
      this.#chunks = [];
      // Node's zlib streams carry an internal sync handle; minizlib (used by
      // minipass-fetch and tar) calls `_processChunk` and expects a
      // closeable `_handle` object. Buffer pieces are decoded synchronously
      // at the final flush.
      this._handle = { close() {} };
    }

    _transform(chunk, encoding, callback) {
      this.#chunks.push(Buffer.from(chunk));
      callback();
    }

    _flush(callback) {
      const input = Buffer.concat(this.#chunks);
      this.#chunks.length = 0;
      complete(ops.op_zlib_transform_async(this.#format, input, ...this.#parameters), callback);
    }

    _processChunk(chunk, _flushFlag) {
      const data = chunk === undefined
        ? Buffer.alloc(0)
        : Buffer.isBuffer(chunk)
          ? chunk
          : Buffer.from(chunk);
      if (data.length > 0) {
        this.#chunks.push(data);
        return Buffer.alloc(0);
      }
      if (this.#chunks.length === 0) return Buffer.alloc(0);
      const input = concatBuffers(this.#chunks);
      this.#chunks.length = 0;
      try {
        return wrap(ops.op_zlib_transform(this.#format, input, ...this.#parameters));
      } catch (error) {
        throw opError(error);
      }
    }

    close(callback) {
      this.#chunks.length = 0;
      if (typeof callback === "function") process.nextTick(callback);
      return this;
    }

    reset() {
      this.#chunks.length = 0;
      return this;
    }
  }

  class Gzip extends ZlibTransform {
    constructor(options) {
      super("gzip", options);
    }
  }

  class Gunzip extends ZlibTransform {
    constructor(options) {
      super("ungzip", options);
    }
  }

  class Deflate extends ZlibTransform {
    constructor(options) {
      super("deflate", options);
    }
  }

  class Inflate extends ZlibTransform {
    constructor(options) {
      super("inflate", options);
    }
  }

  class DeflateRaw extends ZlibTransform {
    constructor(options) {
      super("deflate-raw", options);
    }
  }

  class InflateRaw extends ZlibTransform {
    constructor(options) {
      super("inflate-raw", options);
    }
  }

  class Unzip extends ZlibTransform {
    constructor(options) {
      super("unzip", options);
    }
  }

  class BrotliCompress extends ZlibTransform {
    constructor(options) {
      super("brotli", options);
    }
  }

  class BrotliDecompress extends ZlibTransform {
    constructor(options) {
      super("unbrotli", options);
    }
  }

  class ZstdCompress extends ZlibTransform {
    constructor(options) {
      super("zstd", options);
    }
  }

  class ZstdDecompress extends ZlibTransform {
    constructor(options) {
      super("unzstd", options);
    }
  }

  const sync = (format, data, options) => {
    const input = toBuffer(data);
    try {
      return wrap(ops.op_zlib_transform(format, input, ...parameters(format, options)));
    } catch (error) {
      throw opError(error);
    }
  };

  const callbackStyle = (format, data, options, callback) => {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    const run = async () => ops.op_zlib_transform_async(format, toBuffer(data), ...parameters(format, options));
    complete(run(), callback);
  };

  const stream = (Ctor) => (options) => new Ctor(options);

  const crc32 = (data, value = 0) => ops.op_zlib_crc32(toBuffer(data), Number(value) >>> 0);

  module.exports = {
    constants,
    Gzip,
    Gunzip,
    Deflate,
    Inflate,
    DeflateRaw,
    InflateRaw,
    Unzip,
    BrotliCompress,
    BrotliDecompress,
    ZstdCompress,
    ZstdDecompress,
    createGzip: stream(Gzip),
    createGunzip: stream(Gunzip),
    createDeflate: stream(Deflate),
    createInflate: stream(Inflate),
    createDeflateRaw: stream(DeflateRaw),
    createInflateRaw: stream(InflateRaw),
    createUnzip: stream(Unzip),
    createBrotliCompress: stream(BrotliCompress),
    createBrotliDecompress: stream(BrotliDecompress),
    createZstdCompress: stream(ZstdCompress),
    createZstdDecompress: stream(ZstdDecompress),
    gzip: (data, options, cb) => callbackStyle("gzip", data, options, cb),
    gunzip: (data, options, cb) => callbackStyle("ungzip", data, options, cb),
    deflate: (data, options, cb) => callbackStyle("deflate", data, options, cb),
    inflate: (data, options, cb) => callbackStyle("inflate", data, options, cb),
    deflateRaw: (data, options, cb) => callbackStyle("deflate-raw", data, options, cb),
    inflateRaw: (data, options, cb) => callbackStyle("inflate-raw", data, options, cb),
    unzip: (data, options, cb) => callbackStyle("unzip", data, options, cb),
    brotliCompress: (data, options, cb) => callbackStyle("brotli", data, options, cb),
    brotliDecompress: (data, options, cb) => callbackStyle("unbrotli", data, options, cb),
    gzipSync: (data, options) => sync("gzip", data, options),
    gunzipSync: (data) => sync("ungzip", data),
    deflateSync: (data, options) => sync("deflate", data, options),
    inflateSync: (data) => sync("inflate", data),
    deflateRawSync: (data, options) => sync("deflate-raw", data, options),
    inflateRawSync: (data) => sync("inflate-raw", data),
    unzipSync: (data) => sync("unzip", data),
    brotliCompressSync: (data, options) => sync("brotli", data, options),
    brotliDecompressSync: (data, options) => sync("unbrotli", data, options),
    zstdCompress: (data, options, cb) => callbackStyle("zstd", data, options, cb),
    zstdDecompress: (data, options, cb) => callbackStyle("unzstd", data, options, cb),
    crc32,
    zstdCompressSync: (data, options) => sync("zstd", data, options),
    zstdDecompressSync: (data, options) => sync("unzstd", data, options),
  };
})();
