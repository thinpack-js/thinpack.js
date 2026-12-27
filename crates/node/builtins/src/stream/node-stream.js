// Vendored from Node.js v26.13.1 lib/stream.js (MIT, https://github.com/nodejs/node).
// Patched: require("internal/...") -> require("node:thinpack/internal/...").

// Copyright Joyent, Inc. and other Node contributors.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to permit
// persons to whom the Software is furnished to do so, subject to the
// following conditions:
//
// The above copyright notice and this permission notice shall be included
// in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
// NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
// OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
// USE OR OTHER DEALINGS IN THE SOFTWARE.

'use strict';

const {
  ObjectDefineProperty,
  ObjectGetPrototypeOf,
  ObjectKeys,
  ObjectSetPrototypeOf,
  ReflectApply,
} = primordials;

const {
  promisify: { custom: customPromisify },
} = require('node:thinpack/internal/util');

const {
  codes: {
    ERR_ILLEGAL_CONSTRUCTOR,
  },
} = require('node:thinpack/internal/errors');
const { setDefaultHighWaterMark, getDefaultHighWaterMark } = require('node:thinpack/internal/streams/state');
const utils = require('node:thinpack/internal/streams/utils');
const { isArrayBufferView, isUint8Array } = require('node:thinpack/internal/util/types');

const Stream = module.exports = require('node:thinpack/internal/streams/legacy').Stream;

Stream.isDestroyed = utils.isDestroyed;
Stream.isDisturbed = utils.isDisturbed;
Stream.isErrored = utils.isErrored;
Stream.isReadable = utils.isReadable;
Stream.isWritable = utils.isWritable;

let promises;
function lazyLoadPromises() {
  return promises ??= require('stream/promises');
}

const defineLazyStreamValue = (name, load) => {
  ObjectDefineProperty(Stream, name, {
    __proto__: null,
    configurable: true,
    enumerable: true,
    get() {
      const value = load();
      ObjectDefineProperty(Stream, name, {
        __proto__: null,
        value,
        writable: true,
        configurable: true,
        enumerable: true,
      });
      return value;
    },
    set(value) {
      ObjectDefineProperty(Stream, name, {
        __proto__: null,
        value,
        writable: true,
        configurable: true,
        enumerable: true,
      });
    },
  });
};

const defineLazyCustomPromisified = (fn, property) => {
  ObjectDefineProperty(fn, customPromisify, {
    __proto__: null,
    enumerable: true,
    get() {
      return lazyLoadPromises()[property];
    },
  });
};

const operatorNames = [
  'drop', 'filter', 'flatMap', 'map', 'take',
  'every', 'forEach', 'reduce', 'toArray', 'some', 'find',
];
let operatorsInstalled = false;
function installOperators(Readable) {
  if (operatorsInstalled) return;
  operatorsInstalled = true;
  const {
    streamReturningOperators,
    promiseReturningOperators,
  } = require('node:thinpack/internal/streams/operators');
  const streamKeys = ObjectKeys(streamReturningOperators);
  for (let i = 0; i < streamKeys.length; i++) {
    const key = streamKeys[i];
    const op = streamReturningOperators[key];
    function fn(...args) {
      if (new.target) {
        throw new ERR_ILLEGAL_CONSTRUCTOR();
      }
      return Readable.from(ReflectApply(op, this, args));
    }
    ObjectDefineProperty(fn, 'name', { __proto__: null, value: op.name });
    ObjectDefineProperty(fn, 'length', { __proto__: null, value: op.length });
    ObjectDefineProperty(Readable.prototype, key, {
      __proto__: null,
      value: fn,
      enumerable: false,
      configurable: true,
      writable: true,
    });
  }
  const promiseKeys = ObjectKeys(promiseReturningOperators);
  for (let i = 0; i < promiseKeys.length; i++) {
    const key = promiseKeys[i];
    const op = promiseReturningOperators[key];
    function fn(...args) {
      if (new.target) {
        throw new ERR_ILLEGAL_CONSTRUCTOR();
      }
      return ReflectApply(op, this, args);
    }
    ObjectDefineProperty(fn, 'name', { __proto__: null, value: op.name });
    ObjectDefineProperty(fn, 'length', { __proto__: null, value: op.length });
    ObjectDefineProperty(Readable.prototype, key, {
      __proto__: null,
      value: fn,
      enumerable: false,
      configurable: true,
      writable: true,
    });
  }
}
function installOperatorGetters(Readable) {
  for (let i = 0; i < operatorNames.length; i++) {
    const key = operatorNames[i];
    ObjectDefineProperty(Readable.prototype, key, {
      __proto__: null,
      configurable: true,
      enumerable: false,
      get() {
        installOperators(Readable);
        return Readable.prototype[key];
      },
      set(value) {
        ObjectDefineProperty(Readable.prototype, key, {
          __proto__: null,
          value,
          writable: true,
          configurable: true,
          enumerable: false,
        });
      },
    });
  }
}
defineLazyStreamValue('Readable', () => {
  const Readable = require('node:thinpack/internal/streams/readable');
  installOperatorGetters(Readable);
  return Readable;
});
defineLazyStreamValue('Writable', () => require('node:thinpack/internal/streams/writable'));
defineLazyStreamValue('Duplex', () => require('node:thinpack/internal/streams/duplex'));
defineLazyStreamValue('Transform', () => require('node:thinpack/internal/streams/transform'));
defineLazyStreamValue('PassThrough', () => require('node:thinpack/internal/streams/passthrough'));
defineLazyStreamValue('duplexPair', () => require('node:thinpack/internal/streams/duplexpair'));
defineLazyStreamValue('pipeline', () => {
  const { pipeline } = require('node:thinpack/internal/streams/pipeline');
  defineLazyCustomPromisified(pipeline, 'pipeline');
  return pipeline;
});
defineLazyStreamValue('addAbortSignal', () => require('node:thinpack/internal/streams/add-abort-signal').addAbortSignal);
defineLazyStreamValue('finished', () => {
  const { eos } = require('node:thinpack/internal/streams/end-of-stream');
  defineLazyCustomPromisified(eos, 'finished');
  return eos;
});
defineLazyStreamValue('destroy', () => require('node:thinpack/internal/streams/destroy').destroyer);
defineLazyStreamValue('compose', () => require('node:thinpack/internal/streams/compose'));
Stream.setDefaultHighWaterMark = setDefaultHighWaterMark;
Stream.getDefaultHighWaterMark = getDefaultHighWaterMark;

ObjectDefineProperty(Stream, 'promises', {
  __proto__: null,
  configurable: true,
  enumerable: true,
  get() {
    return lazyLoadPromises();
  },
});

// Backwards-compat with node 0.4.x
Stream.Stream = Stream;

let cachedFastBuffer;
Stream._isArrayBufferView = isArrayBufferView;
Stream._isUint8Array = isUint8Array;
Stream._uint8ArrayToBuffer = function _uint8ArrayToBuffer(chunk) {
  cachedFastBuffer ??= require('node:thinpack/internal/buffer').FastBuffer;
  return new cachedFastBuffer(chunk.buffer,
                              chunk.byteOffset,
                              chunk.byteLength);
};

globalThis.__thinpack_declare_builtin_exports__('node:stream', [
  'Readable',
  'Writable',
  'Duplex',
  'Transform',
  'PassThrough',
  'duplexPair',
  'pipeline',
  'addAbortSignal',
  'finished',
  'destroy',
  'compose',
  'promises',
]);

// Wire `Stream.prototype` into stdio prototypes lazily when `node:stream` loads
// unless `Writable.prototype` or `Readable.prototype` is already wired.
if (globalThis.process) {
  const eventEmitterProto = ObjectGetPrototypeOf(Stream.prototype);
  for (const stdio of [globalThis.process.stdout, globalThis.process.stdin]) {
    if (!stdio) continue;
    const proto = ObjectGetPrototypeOf(stdio);
    if (!proto || proto === Object.prototype) continue;
    const parent = ObjectGetPrototypeOf(proto);
    if (parent === Object.prototype || parent === eventEmitterProto) {
      ObjectSetPrototypeOf(proto, Stream.prototype);
    }
  }
}
