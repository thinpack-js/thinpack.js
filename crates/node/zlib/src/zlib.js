(() => {
  const { Buffer } = require("node:buffer");
  const { Transform } = require("node:stream");
  const { opError } = require("node:thinpack/internal/errors");
  const { zlib: constants } = require("node:thinpack/internal/constants");

  const { ops } = globalThis.__thinpack.core;
  const EMPTY_BYTES = new Uint8Array(0);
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

  const flushConfig = (format) => {
    if (format === "brotli" || format === "unbrotli") {
      return {
        min: constants.BROTLI_OPERATION_PROCESS,
        max: constants.BROTLI_OPERATION_FINISH,
        defaultFlush: constants.BROTLI_OPERATION_PROCESS,
        defaultFinishFlush: constants.BROTLI_OPERATION_FINISH,
        defaultFullFlush: constants.BROTLI_OPERATION_FLUSH,
      };
    }
    if (format === "zstd" || format === "unzstd") {
      const cont = constants.ZSTD_e_continue ?? 0;
      const flush = constants.ZSTD_e_flush ?? 1;
      const end = constants.ZSTD_e_end ?? 2;
      return {
        min: cont,
        max: end,
        defaultFlush: cont,
        defaultFinishFlush: end,
        defaultFullFlush: flush,
      };
    }
    const isCompress = format === "gzip" || format === "deflate" || format === "deflate-raw";
    return {
      min: constants.Z_NO_FLUSH,
      max: isCompress ? constants.Z_BLOCK : constants.Z_TREES,
      defaultFlush: constants.Z_NO_FLUSH,
      defaultFinishFlush: constants.Z_FINISH,
      defaultFullFlush: constants.Z_FULL_FLUSH,
    };
  };

  const validateFlushFlag = (name, value, min, max, fallback) => {
    if (value === undefined) return fallback;
    if (typeof value !== "number") {
      const error = new TypeError(
        `The "options.${name}" property must be of type number. Received type ${typeof value}`,
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (!Number.isInteger(value) || value < min || value > max) {
      const error = new RangeError(
        `The value of "options.${name}" is out of range. It must be >= ${min} && <= ${max}. Received ${value}`,
      );
      error.code = "ERR_OUT_OF_RANGE";
      throw error;
    }
    return value;
  };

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
    #finishFlushFlag;
    #defaultFinishFlushFlag;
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
      const config = flushConfig(format);
      this.#flushFlag = validateFlushFlag(
        "flush",
        options?.flush,
        config.min,
        config.max,
        config.defaultFlush,
      );
      this.#finishFlushFlag = validateFlushFlag(
        "finishFlush",
        options?.finishFlush,
        config.min,
        config.max,
        config.defaultFinishFlush,
      );
      this.#defaultFinishFlushFlag = config.defaultFinishFlush;
      this.#defaultFullFlushFlag = config.defaultFullFlush;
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
      if (bytes.byteLength > 0) {
        const buffer = wrap(bytes);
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
            this.#enqueueOutput(bytes, callback);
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
      ops.op_zlib_stream_finish_async(id, this.#finishFlushFlag).then(
        (bytes) => {
          try {
            this.#enqueueOutput(bytes, callback);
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
      const data = chunk === undefined ? EMPTY_BYTES : toNativeBytes(chunk);
      const effectiveFlush = flushFlag === undefined ? this.#finishFlushFlag : flushFlag;
      const shouldFinish = flushFlag === undefined ||
        effectiveFlush === this.#defaultFinishFlushFlag;
      try {
        if (shouldFinish) {
          this.#streamId = null;
          if (data.byteLength === 0) {
            return wrap(ops.op_zlib_stream_finish(id, effectiveFlush));
          }
          return wrap(
            ops.op_zlib_stream_write_finish(id, data, this.#flushFlag, effectiveFlush),
          );
        }
        return wrap(ops.op_zlib_stream_write(id, data, effectiveFlush));
      } catch (error) {
        if (shouldFinish) {
          ops.op_zlib_stream_destroy(id);
          this.#streamId = null;
        }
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
    const config = flushConfig(format);
    const flush = validateFlushFlag(
      "flush",
      options?.flush,
      config.min,
      config.max,
      config.defaultFlush,
    );
    const finishFlush = validateFlushFlag(
      "finishFlush",
      options?.finishFlush,
      config.min,
      config.max,
      config.defaultFinishFlush,
    );
    if (flush === config.defaultFlush && finishFlush === config.defaultFinishFlush) {
      try {
        return wrap(ops.op_zlib_transform(format, input, ...parameters(format, options)));
      } catch (error) {
        throw opError(error);
      }
    }
    let id;
    try {
      id = ops.op_zlib_stream_create(format, ...parameters(format, options));
      return wrap(ops.op_zlib_stream_write_finish(id, input, flush, finishFlush));
    } catch (error) {
      if (id !== undefined) ops.op_zlib_stream_destroy(id);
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
    const config = flushConfig(format);
    const flush = validateFlushFlag(
      "flush",
      options?.flush,
      config.min,
      config.max,
      config.defaultFlush,
    );
    const finishFlush = validateFlushFlag(
      "finishFlush",
      options?.finishFlush,
      config.min,
      config.max,
      config.defaultFinishFlush,
    );
    if (flush === config.defaultFlush && finishFlush === config.defaultFinishFlush) {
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
      return;
    }
    const input = toNativeBytes(data);
    let id;
    let promise;
    try {
      id = ops.op_zlib_stream_create(format, ...parameters(format, options));
      promise = ops.op_zlib_stream_write_finish_async(id, input, flush, finishFlush);
    } catch (error) {
      if (id !== undefined) ops.op_zlib_stream_destroy(id);
      queueMicrotask(() => callback(opError(error)));
      return;
    }
    promise.then(
      (output) => callback(null, wrap(output)),
      (error) => {
        ops.op_zlib_stream_destroy(id);
        callback(opError(error));
      },
    );
  };

  const callable = (Ctor) =>
    new Proxy(Ctor, {
      apply: (target, _thisArg, args) => new target(...args),
    });

  const stream = (Ctor) => (options) => new Ctor(options);

  const crc32 = (data, value = 0) => ops.op_zlib_crc32(toNativeBytes(data), Number(value) >>> 0);

  module.exports = {
    constants,
    Gzip: callable(Gzip),
    Gunzip: callable(Gunzip),
    Deflate: callable(Deflate),
    Inflate: callable(Inflate),
    DeflateRaw: callable(DeflateRaw),
    InflateRaw: callable(InflateRaw),
    Unzip: callable(Unzip),
    BrotliCompress: callable(BrotliCompress),
    BrotliDecompress: callable(BrotliDecompress),
    ZstdCompress: callable(ZstdCompress),
    ZstdDecompress: callable(ZstdDecompress),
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
    gunzipSync: (data, options) => sync("ungzip", data, options),
    deflateSync: (data, options) => sync("deflate", data, options),
    inflateSync: (data, options) => sync("inflate", data, options),
    deflateRawSync: (data, options) => sync("deflate-raw", data, options),
    inflateRawSync: (data, options) => sync("inflate-raw", data, options),
    unzipSync: (data, options) => sync("unzip", data, options),
    brotliCompressSync: (data, options) => sync("brotli", data, options),
    brotliDecompressSync: (data, options) => sync("unbrotli", data, options),
    zstdCompress: (data, options, cb) => callbackStyle("zstd", data, options, cb),
    zstdDecompress: (data, options, cb) => callbackStyle("unzstd", data, options, cb),
    crc32,
    zstdCompressSync: (data, options) => sync("zstd", data, options),
    zstdDecompressSync: (data, options) => sync("unzstd", data, options),
  };
})();
