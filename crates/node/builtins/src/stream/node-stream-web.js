// Vendored from Node.js v26.13.1 lib/stream/web.js (MIT, https://github.com/nodejs/node).
// Patched: require("internal/...") -> require("node:thinpack/internal/...").

'use strict';

const {
  ReadableStream,
  ReadableStreamDefaultReader,
  ReadableStreamBYOBReader,
  ReadableStreamBYOBRequest,
  ReadableByteStreamController,
  ReadableStreamDefaultController,
  isReadableStream,
  readableStreamTee,
} = require('node:thinpack/internal/webstreams/readablestream');

const {
  codes: {
    ERR_INVALID_ARG_TYPE,
  },
} = require('node:thinpack/internal/errors');

const {
  validateBoolean,
} = require('node:thinpack/internal/validators');

function ReadableStreamTee(stream, cloneForBranch2 = false) {
  if (!isReadableStream(stream)) {
    throw new ERR_INVALID_ARG_TYPE('stream', 'ReadableStream', stream);
  }
  validateBoolean(cloneForBranch2, 'cloneForBranch2');
  return readableStreamTee(stream, cloneForBranch2);
}

module.exports = {
  ReadableStream,
  ReadableStreamTee,
  ReadableStreamDefaultReader,
  ReadableStreamBYOBReader,
  ReadableStreamBYOBRequest,
  ReadableByteStreamController,
  ReadableStreamDefaultController,
};

// TransformStream, the queuing strategies and the encoding/compression streams
// are optional entry points: keep them lazy so requiring node:stream/web (or
// reading only the stream globals) does not parse those modules and their
// codec dependencies up front.
const defineLazyExport = (name, id) => {
  Object.defineProperty(module.exports, name, {
    __proto__: null,
    configurable: true,
    enumerable: true,
    get() {
      const value = require(id)[name];
      Object.defineProperty(module.exports, name, {
        __proto__: null,
        value,
        writable: true,
        configurable: true,
        enumerable: true,
      });
      return value;
    },
    set(value) {
      Object.defineProperty(module.exports, name, {
        __proto__: null,
        value,
        writable: true,
        configurable: true,
        enumerable: true,
      });
    },
  });
};

defineLazyExport('TransformStream', 'node:thinpack/internal/webstreams/transformstream');
defineLazyExport('TransformStreamDefaultController', 'node:thinpack/internal/webstreams/transformstream');
defineLazyExport('WritableStream', 'node:thinpack/internal/webstreams/writablestream');
defineLazyExport('WritableStreamDefaultWriter', 'node:thinpack/internal/webstreams/writablestream');
defineLazyExport('WritableStreamDefaultController', 'node:thinpack/internal/webstreams/writablestream');
defineLazyExport('ByteLengthQueuingStrategy', 'node:thinpack/internal/webstreams/queuingstrategies');
defineLazyExport('CountQueuingStrategy', 'node:thinpack/internal/webstreams/queuingstrategies');
defineLazyExport('TextEncoderStream', 'node:thinpack/internal/webstreams/encoding');
defineLazyExport('TextDecoderStream', 'node:thinpack/internal/webstreams/encoding');
defineLazyExport('CompressionStream', 'node:thinpack/internal/webstreams/compression');
defineLazyExport('DecompressionStream', 'node:thinpack/internal/webstreams/compression');

globalThis.__thinpack_declare_builtin_exports__('node:stream/web', [
  'TransformStream',
  'TransformStreamDefaultController',
  'WritableStream',
  'WritableStreamDefaultWriter',
  'WritableStreamDefaultController',
  'ByteLengthQueuingStrategy',
  'CountQueuingStrategy',
  'TextEncoderStream',
  'TextDecoderStream',
  'CompressionStream',
  'DecompressionStream',
]);
