// Copyright 2018-2026 the Deno authors. MIT license.

// Based on https://github.com/nodejs/node/blob/889ad35d3d41e376870f785b0c1b669cb732013d/lib/internal/per_context/primordials.js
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
// This file subclasses and stores the JS builtins that come from the VM
// so that Node.js's builtin modules do not need to later look these up from
// the global proxy, which can be mutated by users.

// Use of primordials have sometimes a dramatic impact on performance, please
// benchmark all changes made in performance-sensitive areas of the codebase.
// See: https://github.com/nodejs/node/pull/38248
// deno-lint-ignore-file deno-internal/prefer-primordials

"use strict";

(() => {
  // QuickJS releases unreferenced objects immediately, whereas WeakRef targets must stay
  // alive until the end of the current microtask turn. Keep targets strongly referenced
  // until a queued microtask clears the kept set, then defer to the native WeakRef when
  // the target is still alive through another reference.
  const NativeWeakRef = globalThis.WeakRef;
  if (typeof NativeWeakRef === "function") {
    const scheduleMicrotask = globalThis.queueMicrotask;
    const kept = new Map();
    let scheduled = false;
    const clearKept = () => {
      kept.clear();
      scheduled = false;
    };
    const scheduleClear = () => {
      if (scheduled) return;
      scheduled = true;
      scheduleMicrotask(clearKept);
    };
    class WeakRef {
      #native;
      constructor(target) {
        if (target === null ||
            (typeof target !== "object" && typeof target !== "function")) {
          throw new TypeError("WeakRef target must be an object");
        }
        this.#native = new NativeWeakRef(target);
        kept.set(this, target);
        scheduleClear();
      }
      deref() {
        const target = kept.get(this);
        if (target !== undefined) {
          scheduleClear();
          return target;
        }
        return this.#native.deref();
      }
    }
    Object.defineProperty(WeakRef.prototype, Symbol.toStringTag, {
      value: "WeakRef",
      configurable: true,
    });
    globalThis.WeakRef = WeakRef;
  }
  const primordials = {};

  const {
    defineProperty: ReflectDefineProperty,
    getOwnPropertyDescriptor: ReflectGetOwnPropertyDescriptor,
    ownKeys: ReflectOwnKeys,
  } = Reflect;

  // `uncurryThis` is equivalent to `func => Function.prototype.call.bind(func)`.
  // Using `bind.bind(call)` avoids using `Function.prototype.bind`/`call` after
  // they may have been mutated by users.
  const { apply, bind, call } = Function.prototype;
  const uncurryThis = bind.bind(call);
  primordials.uncurryThis = uncurryThis;

  // `applyBind` is equivalent to `func => Function.prototype.apply.bind(func)`.
  const applyBind = bind.bind(apply);
  primordials.applyBind = applyBind;

  // Only the varargs methods referenced by Node builtins need `${name}Apply`.
  const varargsMethods = ["ArrayPrototypePush", "ArrayPrototypeUnshift"];

  function getNewKey(key) {
    return typeof key === "symbol"
      ? `Symbol${key.description[7].toUpperCase()}${key.description.slice(8)}`
      : `${key[0].toUpperCase()}${key.slice(1)}`;
  }

  function copyAccessor(dest, prefix, key, { enumerable, get, set }) {
    ReflectDefineProperty(dest, `${prefix}Get${key}`, {
      __proto__: null,
      value: uncurryThis(get),
      enumerable,
    });
    if (set !== undefined) {
      ReflectDefineProperty(dest, `${prefix}Set${key}`, {
        __proto__: null,
        value: uncurryThis(set),
        enumerable,
      });
    }
  }

  function copyStatics(src, prefix, keys, bound) {
    if (typeof keys === "string") keys = keys.split(" ");
    for (const key of keys) {
      const desc = ReflectGetOwnPropertyDescriptor(src, key);
      if (desc === undefined) continue;
      const newKey = getNewKey(key);
      if ("get" in desc) {
        copyAccessor(primordials, prefix, newKey, desc);
      } else {
        const value = desc.value;
        ReflectDefineProperty(primordials, `${prefix}${newKey}`, {
          __proto__: null,
          ...desc,
          value: bound && typeof value === "function" ? value.bind(src) : value,
        });
      }
    }
  }

  function copyPrototype(src, prefix, keys) {
    if (typeof keys === "string") keys = keys.split(" ");
    for (const key of keys) {
      const desc = ReflectGetOwnPropertyDescriptor(src, key);
      if (desc === undefined) continue;
      const newKey = getNewKey(key);
      if ("get" in desc) {
        copyAccessor(primordials, prefix, newKey, desc);
      } else {
        const value = desc.value;
        const name = `${prefix}${newKey}`;
        ReflectDefineProperty(primordials, name, {
          __proto__: null,
          ...desc,
          value: typeof value === "function" ? uncurryThis(value) : value,
        });
        if (varargsMethods.includes(name)) {
          ReflectDefineProperty(primordials, `${name}Apply`, {
            __proto__: null,
            value: applyBind(value),
          });
        }
      }
    }
  }

  for (const name of "AggregateError Array ArrayBuffer BigInt BigInt64Array BigUint64Array Boolean DataView Date Error Float32Array Float64Array Function Int16Array Int32Array Int8Array Map Number Object Promise RangeError RegExp Set String Symbol TypeError Uint16Array Uint32Array Uint8Array Uint8ClampedArray WeakMap WeakSet decodeURIComponent globalThis".split(" ")) {
    primordials[name] = globalThis[name];
  }

  const TypedArray = Reflect.getPrototypeOf(Uint8Array);
  primordials.TypedArray = TypedArray;

  const stringIteratorPrototype = Reflect.getPrototypeOf(
    String.prototype[Symbol.iterator](),
  );

  copyStatics(AggregateError, "AggregateError", "prototype");
  copyStatics(ArrayBuffer, "ArrayBuffer", "isView prototype");
  copyStatics(Array, "Array", "from fromAsync isArray prototype");
  copyStatics(Boolean, "Boolean", "prototype");
  copyStatics(DataView, "DataView", "prototype");
  copyStatics(Date, "Date", "now prototype");
  copyStatics(Error, "Error", "captureStackTrace prototype");
  copyStatics(Function, "Function", "prototype");
  copyStatics(JSON, "JSON", "stringify");
  copyStatics(Map, "Map", "prototype");
  copyStatics(Math, "Math", "abs ceil floor max min pow round sign sqrt trunc");
  copyStatics(Number, "Number", "isFinite isInteger isNaN isSafeInteger MAX_SAFE_INTEGER MIN_SAFE_INTEGER parseFloat parseInt prototype");
  copyStatics(Object, "Object", "assign defineProperties defineProperty entries freeze getOwnPropertyDescriptor getOwnPropertyDescriptors getOwnPropertyNames getOwnPropertySymbols getPrototypeOf is keys prototype seal setPrototypeOf values");
  copyStatics(globalThis.Promise, "Promise", "prototype reject resolve withResolvers", true);
  copyStatics(RangeError, "RangeError", "prototype");
  copyStatics(Reflect, "Reflect", "apply ownKeys");
  copyStatics(RegExp, "RegExp", "prototype");
  copyStatics(Set, "Set", "prototype");
  copyStatics(String, "String", "prototype");
  copyStatics(Symbol, "Symbol", "asyncDispose asyncIterator dispose for hasInstance iterator species toPrimitive toStringTag");
  copyStatics(TypeError, "TypeError", "prototype");
  copyStatics(WeakMap, "WeakMap", "prototype");
  copyStatics(WeakSet, "WeakSet", "prototype");
  copyStatics(TypedArray, "TypedArray", "prototype");

  copyPrototype(ArrayBuffer.prototype, "ArrayBufferPrototype", "byteLength detached resizable slice transfer");
  copyPrototype(Array.prototype, "ArrayPrototype", "at every fill filter find flatMap forEach includes indexOf join map pop push reverse shift slice some sort splice toSorted unshift");
  copyPrototype(BigInt.prototype, "BigIntPrototype", "toString valueOf");
  copyPrototype(Boolean.prototype, "BooleanPrototype", "valueOf");
  copyPrototype(DataView.prototype, "DataViewPrototype", "buffer byteLength byteOffset");
  copyPrototype(Date.prototype, "DatePrototype", "getTime toISOString toString");
  copyPrototype(Error.prototype, "ErrorPrototype", "toString");
  copyPrototype(Function.prototype, "FunctionPrototype", ["bind", "call", Symbol.hasInstance, "toString"]);
  copyPrototype(Map.prototype, "MapPrototype", "entries size");
  copyPrototype(Number.prototype, "NumberPrototype", "toString valueOf");
  copyPrototype(Object.prototype, "ObjectPrototype", "hasOwnProperty isPrototypeOf propertyIsEnumerable toString");
  copyPrototype(globalThis.Promise.prototype, "PromisePrototype", "then");
  copyPrototype(RegExp.prototype, "RegExpPrototype", ["exec", Symbol.replace, Symbol.split, "toString"]);
  copyPrototype(Set.prototype, "SetPrototype", "size values");
  copyPrototype(stringIteratorPrototype, "StringIteratorPrototype", "next");
  copyPrototype(String.prototype, "StringPrototype", ["at", "charAt", "charCodeAt", "codePointAt", "endsWith", "includes", "indexOf", "lastIndexOf", "normalize", "padEnd", "padStart", "repeat", "replace", "replaceAll", "slice", "split", "startsWith", Symbol.iterator, "toLowerCase", "toUpperCase", "toWellFormed", "trim", "valueOf"]);
  copyPrototype(Symbol.prototype, "SymbolPrototype", "toString valueOf");
  copyPrototype(TypedArray.prototype, "TypedArrayPrototype", ["at", "fill", "includes", "set", "subarray", "buffer", "byteLength", "byteOffset", "length", Symbol.toStringTag]);

  const {
    ArrayPrototypeMap,
    FunctionPrototypeCall,
    ObjectDefineProperty,
    ObjectFreeze,
    ObjectGetPrototypeOf,
    ObjectPrototypeIsPrototypeOf,
    ObjectSetPrototypeOf,
    Promise,
    PromisePrototype,
    PromisePrototypeThen,
    SymbolIterator,
  } = primordials;

  // `makeSafe` is exposed on primordials, so it uses only captured consts.
  const createSafeIterator = (factory, next) => {
    class SafeIterator {
      constructor(iterable) {
        this._iterator = factory(iterable);
      }
      next() {
        return next(this._iterator);
      }
      [SymbolIterator]() {
        return this;
      }
    }
    ObjectSetPrototypeOf(SafeIterator.prototype, null);
    ObjectFreeze(SafeIterator.prototype);
    ObjectFreeze(SafeIterator);
    return SafeIterator;
  };

  class SafeArrayIterator {
    #array;
    #done = false;
    #index = 0;
    constructor(array) {
      this.#array = array;
    }
    next() {
      if (this.#done) {
        return { value: undefined, done: true };
      }
      const array = this.#array;
      const index = this.#index;
      if (index >= array.length) {
        this.#done = true;
        return { value: undefined, done: true };
      }
      this.#index = index + 1;
      return { value: array[index], done: false };
    }
    [SymbolIterator]() {
      return this;
    }
  }
  ObjectSetPrototypeOf(SafeArrayIterator.prototype, null);
  ObjectFreeze(SafeArrayIterator.prototype);
  ObjectFreeze(SafeArrayIterator);
  primordials.SafeArrayIterator = SafeArrayIterator;

  primordials.SafeStringIterator = createSafeIterator(
    primordials.StringPrototypeSymbolIterator,
    primordials.StringIteratorPrototypeNext,
  );

  const copyProps = (src, dest) => {
    const srcKeys = ReflectOwnKeys(src);
    for (let i = 0; i < srcKeys.length; i++) {
      const key = srcKeys[i];
      if (!ReflectGetOwnPropertyDescriptor(dest, key)) {
        ReflectDefineProperty(dest, key, {
          __proto__: null,
          ...ReflectGetOwnPropertyDescriptor(src, key),
        });
      }
    }
  };

  const makeSafe = (unsafe, safe) => {
    if (SymbolIterator in unsafe.prototype) {
      const dummy = new unsafe();
      let next;
      const keys = ReflectOwnKeys(unsafe.prototype);
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        if (!ReflectGetOwnPropertyDescriptor(safe.prototype, key)) {
          const desc = ReflectGetOwnPropertyDescriptor(unsafe.prototype, key);
          if (
            typeof desc.value === "function" &&
            desc.value.length === 0 &&
            SymbolIterator in (FunctionPrototypeCall(desc.value, dummy) ?? {})
          ) {
            const createIterator = uncurryThis(desc.value);
            next ??= uncurryThis(createIterator(dummy).next);
            const SafeIterator = createSafeIterator(createIterator, next);
            desc.value = function () {
              return new SafeIterator(this);
            };
          }
          ReflectDefineProperty(safe.prototype, key, {
            __proto__: null,
            ...desc,
          });
        }
      }
    } else {
      copyProps(unsafe.prototype, safe.prototype);
    }
    copyProps(unsafe, safe);

    ObjectSetPrototypeOf(safe.prototype, null);
    ObjectFreeze(safe.prototype);
    ObjectFreeze(safe);
    return safe;
  };
  primordials.makeSafe = makeSafe;

  // Subclass constructors because we need their prototype methods later, and
  // define constructors explicitly to avoid the user-mutable default iterator.
  primordials.SafeMap = makeSafe(
    Map,
    class SafeMap extends Map {
      constructor(i) {
        if (i == null) {
          super();
          return;
        }
        super(new SafeArrayIterator(i));
      }
    },
  );

  primordials.SafeSet = makeSafe(
    Set,
    class SafeSet extends Set {
      constructor(i) {
        if (i == null) {
          super();
          return;
        }
        super(new SafeArrayIterator(i));
      }
    },
  );

  primordials.SafeFinalizationRegistry = makeSafe(
    FinalizationRegistry,
    class SafeFinalizationRegistry extends FinalizationRegistry {
      constructor(cleanupCallback) {
        super(cleanupCallback);
      }
    },
  );

  const SafePromise = makeSafe(
    Promise,
    class SafePromise extends Promise {
      constructor(executor) {
        super(executor);
      }
    },
  );

  primordials.PromiseResolve = (value) => Promise.resolve(value);

  const arrayToSafePromiseIterable = (array) =>
    new SafeArrayIterator(
      ArrayPrototypeMap(
        array,
        (p) => {
          if (ObjectPrototypeIsPrototypeOf(PromisePrototype, p)) {
            return new SafePromise((c, d) => PromisePrototypeThen(p, c, d));
          }
          return p;
        },
      ),
    );

  // Wrapping in a new Promise keeps the SafePromise prototype internal.
  primordials.SafePromiseAll = (values) =>
    new Promise((a, b) =>
      SafePromise.all(arrayToSafePromiseIterable(values)).then(a, b)
    );

  primordials.SafePromiseRace = (values) =>
    new Promise((a, b) =>
      SafePromise.race(arrayToSafePromiseIterable(values)).then(a, b)
    );

  primordials.SafePromisePrototypeFinally = (thisPromise, onFinally) =>
    new Promise((a, b) =>
      new SafePromise((a, b) => PromisePrototypeThen(thisPromise, a, b))
        .finally(onFinally)
        .then(a, b)
    );

  let queueMicrotask = undefined;
  ObjectDefineProperty(primordials, "queueMicrotask", {
    __proto__: null,
    get() {
      return queueMicrotask;
    },
  });
  primordials.setQueueMicrotask = (value) => {
    if (queueMicrotask !== undefined) {
      throw new Error("queueMicrotask is already defined");
    }
    queueMicrotask = value;
  };

  // Renaming from `eval` avoids direct evaluation accessing local variables.
  primordials.indirectEval = eval;

  if (primordials.AsyncIteratorPrototype === undefined) {
    const iterator = (async function* () {})();
    primordials.AsyncIteratorPrototype = ObjectGetPrototypeOf(
      ObjectGetPrototypeOf(iterator),
    );
  }
  // Compatibility shims for QuickJS and Node builtins that extend Deno's set.
  if (primordials.SymbolDispose === undefined) {
    ObjectDefineProperty(primordials, "SymbolDispose", {
      __proto__: null,
      value: Symbol.dispose ?? Symbol.for("nodejs.dispose"),
      enumerable: true,
      writable: false,
      configurable: false,
    });
  }
  if (primordials.SymbolAsyncDispose === undefined) {
    ObjectDefineProperty(primordials, "SymbolAsyncDispose", {
      __proto__: null,
      value: Symbol.asyncDispose ?? Symbol.for("nodejs.asyncDispose"),
      enumerable: true,
      writable: false,
      configurable: false,
    });
  }
  for (const name of ["SafeSet", "SafeMap"]) {
    const Original = primordials[name];
    primordials[name] = class extends Original {
      constructor(iterable) {
        super(iterable == null ? undefined : Array.from(iterable));
      }
    };
  }
  primordials.SafePromiseAllReturnVoid = (values) =>
    new Promise((resolve, reject) =>
      SafePromise.all(arrayToSafePromiseIterable(values)).then(() => resolve(), reject)
    );

  ObjectSetPrototypeOf(primordials, null);
  ObjectFreeze(primordials);

  ObjectDefineProperty(globalThis, "primordials", {
    value: primordials,
    writable: true,
    configurable: true,
    enumerable: false,
  });
})();
