(() => {
  const { Buffer } = require("node:buffer");
  const { Transform } = require("node:stream");
  const { opError } = require("node:thinpack/internal/errors");
  const { zlib: constants } = require("node:thinpack/internal/constants");

  const { ops } = globalThis.__thinpack.core;
  const wrap = (bytes) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const levelOf = (options) => {
    if (typeof options === "number") return options;
    return options?.level ?? constants.Z_DEFAULT_COMPRESSION;
  };

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const toNativeBytes = (data) => {
    if (data instanceof Uint8Array && !isSharedBuffer(data.buffer)) {
      return data;
    }
    if (ArrayBuffer.isView(data)) {
      const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      return isSharedBuffer(bytes.buffer) ? bytes.slice() : bytes;
    }
    if (isSharedBuffer(data)) return new Uint8Array(data).slice();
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

  const kFlushFlag = Symbol("kFlushFlag");

  const closedError = () => {
    const error = new Error("Cannot write to a closed zlib stream");
    error.code = "ERR_ZLIB_BINDING_CLOSED";
    return error;
  };

  // Adapted from Node.js lib/zlib.js `ZlibBase` (`_transform`, `_flush`, `flush`, `kFlushFlag`,
  // `_processChunk`) and `processCallback` backpressure handling, using native streaming state.
  class ZlibTransform extends Transform {
    #format;
    #parameters;
    #chunkSize;
    #flushFlag;
    #defaultFullFlushFlag;
    #streamId = null;
    #closed = false;
    #pendingOutput = [];
    #pendingOffset = 0;
    #pendingCallback = null;

    constructor(format, options) {
      super();
      this.#format = format;
      this.#parameters = parameters(format, options);
      const chunkSize = options?.chunkSize ?? 16 * 1024;
      this.#chunkSize = Number.isInteger(chunkSize) && chunkSize > 0 ? chunkSize : 16 * 1024;
      this.#flushFlag = options?.flush ?? 0;
      if (format === "brotli" || format === "unbrotli") {
        this.#defaultFullFlushFlag = constants.BROTLI_OPERATION_FLUSH ?? 1;
      } else if (format === "zstd" || format === "unzstd") {
        this.#defaultFullFlushFlag = constants.ZSTD_e_flush ?? 1;
      } else {
        this.#defaultFullFlushFlag = constants.Z_FULL_FLUSH;
      }
      // Node's zlib streams carry an internal sync handle; minizlib (used by
      // minipass-fetch and tar) calls `_processChunk` and expects a
      // closeable `_handle` object.
      this._handle = { close() {} };
    }

    #ensureStream() {
      if (this.#closed) throw closedError();
      if (this.#streamId === null) {
        try {
          this.#streamId = ops.op_zlib_stream_create(this.#format, ...this.#parameters);
        } catch (error) {
          throw opError(error);
        }
      }
      return this.#streamId;
    }

    #enqueueOutput(bytes, callback) {
      const buffer = wrap(bytes);
      if (buffer.length > 0) {
        for (let offset = 0; offset < buffer.length; offset += this.#chunkSize) {
          this.#pendingOutput.push(
            buffer.subarray(offset, Math.min(offset + this.#chunkSize, buffer.length)),
          );
        }
      }
      this.#pendingCallback = callback;
      this.#drainOutput();
    }

    #drainOutput() {
      while (this.#pendingOffset < this.#pendingOutput.length) {
        const chunk = this.#pendingOutput[this.#pendingOffset];
        this.#pendingOffset += 1;
        if (!this.push(chunk)) return;
      }
      this.#pendingOutput = [];
      this.#pendingOffset = 0;
      const callback = this.#pendingCallback;
      if (callback !== null) {
        this.#pendingCallback = null;
        callback();
      }
    }

    _read(size) {
      super._read(size);
      this.#drainOutput();
    }

    _transform(chunk, _encoding, callback) {
      if (this.#closed) {
        callback(closedError());
        return;
      }
      const flushFlag = typeof chunk[kFlushFlag] === "number"
        ? chunk[kFlushFlag]
        : this.#flushFlag;
      let promise;
      try {
        const id = this.#ensureStream();
        promise = ops.op_zlib_stream_write_async(
          id,
          toNativeBytes(chunk),
          flushFlag,
        );
      } catch (error) {
        callback(opError(error));
        return;
      }
      promise.then(
        (bytes) => {
          try {
            this.#enqueueOutput(bytes, () => callback());
          } catch (error) {
            callback(error);
          }
        },
        (error) => callback(opError(error)),
      );
    }

    _flush(callback) {
      let id;
      try {
        id = this.#ensureStream();
      } catch (error) {
        callback(opError(error));
        return;
      }
      this.#streamId = null;
      ops.op_zlib_stream_finish_async(id).then(
        (bytes) => {
          try {
            this.#enqueueOutput(bytes, () => callback());
          } catch (error) {
            callback(error);
          }
        },
        (error) => callback(opError(error)),
      );
    }

    _destroy(error, callback) {
      if (this.#streamId !== null) {
        ops.op_zlib_stream_destroy(this.#streamId);
        this.#streamId = null;
      }
      this.#pendingOutput = [];
      this.#pendingOffset = 0;
      const pending = this.#pendingCallback;
      this.#pendingCallback = null;
      this.#closed = true;
      if (pending !== null) pending(error);
      callback(error);
    }

    flush(kind, callback) {
      if (typeof kind === "function" || (kind === undefined && !callback)) {
        callback = kind;
        kind = undefined;
      }
      if (kind === undefined) kind = this.#defaultFullFlushFlag;
      if (this.writableFinished) {
        if (typeof callback === "function") process.nextTick(callback);
        return;
      }
      if (this.writableEnded) {
        if (typeof callback === "function") this.once("end", callback);
        return;
      }
      const chunk = Buffer.alloc(0);
      chunk[kFlushFlag] = kind;
      this.write(chunk, typeof callback === "function" ? callback : undefined);
    }

    _processChunk(chunk, flushFlag) {
      if (this.#closed) throw closedError();
      const id = this.#ensureStream();
      const data = chunk === undefined
        ? Buffer.alloc(0)
        : toNativeBytes(chunk);
      const finish = flushFlag === constants.Z_FINISH
        || ((this.#format === "brotli" || this.#format === "unbrotli")
          && flushFlag === constants.BROTLI_OPERATION_FINISH);
      try {
        if (finish) {
          this.#streamId = null;
          return wrap(ops.op_zlib_stream_finish(id));
        }
        const flush = flushFlag !== undefined && flushFlag !== constants.Z_NO_FLUSH ? 1 : 0;
        return wrap(ops.op_zlib_stream_write(id, data, flush));
      } catch (error) {
        throw opError(error);
      }
    }

    close(callback) {
      if (this.#streamId !== null) {
        ops.op_zlib_stream_destroy(this.#streamId);
        this.#streamId = null;
      }
      this.#closed = true;
      if (typeof callback === "function") process.nextTick(callback);
      return this;
    }

    reset() {
      if (this.#streamId !== null) {
        ops.op_zlib_stream_destroy(this.#streamId);
        this.#streamId = null;
      }
      this.#pendingOutput = [];
      this.#pendingOffset = 0;
      this.#closed = false;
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
    const input = toNativeBytes(data);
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
    if (typeof callback !== "function") {
      throw new TypeError("The \"callback\" argument must be of type function");
    }
    const input = toNativeBytes(data);
    let promise;
    try {
      promise = ops.op_zlib_transform_async(
        format,
        input,
        ...parameters(format, options),
      );
    } catch (error) {
      queueMicrotask(() => callback(opError(error)));
      return;
    }
    complete(promise, callback);
  };

  const stream = (Ctor) => (options) => new Ctor(options);

  const crc32 = (data, value = 0) => ops.op_zlib_crc32(toNativeBytes(data), Number(value) >>> 0);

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
