// Copyright Node.js contributors. All rights reserved.
// Adapted from Node.js v26.13.1 lib/internal/test_runner/mock/mock.js and
// mock_timers.js (MIT).
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

'use strict';

const timers = require('node:timers');
const timersPromises = require('node:timers/promises');
const { AbortError, codes } = require('node:thinpack/internal/errors');
const {
  validateAbortSignal,
  validateFunction,
  validateInteger,
  validateObject,
  validateString,
  validateStringArray,
  validateUint32,
} = require('node:thinpack/internal/validators');

const { ERR_INVALID_ARG_TYPE, ERR_INVALID_ARG_VALUE, ERR_INVALID_STATE } = codes;
const kDefaultFunction = function() {};
const kInitialEpoch = 0;
const TIMEOUT_MAX = 2147483647;
const SUPPORTED_APIS = [
  'setTimeout',
  'setInterval',
  'setImmediate',
  'Date',
  'scheduler.wait',
  'AbortSignal.timeout',
];
const NativeDate = Date;

function validateTimes(value, name) {
  if (typeof value !== 'number' || !Number.isInteger(value)) {
    throw new ERR_INVALID_ARG_TYPE(name, 'number', value);
  }
  if (value < 0) throw new ERR_INVALID_ARG_VALUE(name, value, 'must be a non-negative integer');
}

function validateStringOrSymbol(value, name) {
  if (typeof value !== 'string' && typeof value !== 'symbol') {
    throw new ERR_INVALID_ARG_TYPE(name, ['string', 'symbol'], value);
  }
}

class MockFunctionContext {
  #calls = [];
  #once = new Map();
  #implementation;
  #restore;
  #times;
  #tracker;

  constructor(tracker, implementation, restore, times) {
    this.#tracker = tracker;
    this.#implementation = implementation;
    this.#restore = restore;
    this.#times = times;
  }

  get calls() { return this.#calls.slice(); }
  callCount() { return this.#calls.length; }

  mockImplementation(implementation) {
    validateFunction(implementation, 'implementation');
    this.#implementation = implementation;
  }

  mockImplementationOnce(implementation, onCall) {
    validateFunction(implementation, 'implementation');
    const nextCall = this.#calls.length;
    const call = onCall ?? nextCall;
    validateInteger(call, 'onCall', nextCall);
    this.#once.set(call, implementation);
  }

  mockReturnValue(value) { this.#implementation = () => value; }
  mockResolvedValue(value) { this.#implementation = () => Promise.resolve(value); }
  mockRejectedValue(value) { this.#implementation = () => Promise.reject(value); }
  mockThrownValue(value) { this.#implementation = () => { throw value; }; }
  resetCalls() { this.#calls = []; }

  restore() {
    if (this.#restore) {
      if (typeof this.#restore.methodName === 'string' ||
          typeof this.#restore.methodName === 'symbol') {
        Object.defineProperty(
          this.#restore.object,
          this.#restore.methodName,
          this.#restore.descriptor,
        );
      } else {
        this.#implementation = this.#restore.original;
      }
      this.#restore = null;
    }
    this.#tracker._remove(this);
  }

  _next() {
    const index = this.#calls.length;
    const implementation = this.#once.get(index) || this.#implementation;
    this.#once.delete(index);
    if (this.#times !== undefined && index + 1 === this.#times) this.restore();
    return implementation;
  }

  _record(call) {
    this.#calls.push({
      arguments: call.arguments,
      error: call.error,
      result: call.result,
      stack: call.stack,
      target: call.target,
      this: call.this,
    });
  }
}

class MockPropertyContext {
  #object;
  #propertyName;
  #value;
  #originalValue;
  #descriptor;
  #accesses = [];
  #onceValues = new Map();

  constructor(object, propertyName, value) {
    this.#object = object;
    this.#propertyName = propertyName;
    this.#originalValue = object[propertyName];
    this.#value = arguments.length > 2 ? value : this.#originalValue;
    this.#descriptor = Object.getOwnPropertyDescriptor(object, propertyName);
    if (!this.#descriptor) {
      throw new ERR_INVALID_ARG_VALUE(
        'propertyName',
        propertyName,
        'is not a property of the object',
      );
    }
    const { configurable, enumerable } = this.#descriptor;
    Object.defineProperty(object, propertyName, {
      configurable,
      enumerable,
      get: () => {
        const nextValue = this.#getAccessValue(this.#value);
        this.#accesses.push({
          type: 'get',
          value: nextValue,
          stack: new Error(),
        });
        return nextValue;
      },
      set: (next) => this.mockImplementation(next),
    });
  }

  get accesses() { return this.#accesses.slice(); }
  accessCount() { return this.#accesses.length; }

  mockImplementation(value) {
    if (!this.#descriptor.writable) {
      throw new ERR_INVALID_ARG_VALUE(
        'propertyName',
        this.#propertyName,
        'cannot be set',
      );
    }
    const nextValue = this.#getAccessValue(value);
    this.#accesses.push({
      type: 'set',
      value: nextValue,
      stack: new Error(),
    });
    this.#value = nextValue;
  }

  #getAccessValue(value) {
    const accessIndex = this.#accesses.length;
    if (this.#onceValues.has(accessIndex)) {
      const next = this.#onceValues.get(accessIndex);
      this.#onceValues.delete(accessIndex);
      return next;
    }
    return value;
  }

  mockImplementationOnce(value, onAccess) {
    const nextAccess = this.#accesses.length;
    const accessIndex = onAccess ?? nextAccess;
    validateInteger(accessIndex, 'onAccess', nextAccess);
    this.#onceValues.set(accessIndex, value);
  }

  resetAccesses() { this.#accesses = []; }

  restore() {
    if (this.#descriptor) {
      Object.defineProperty(this.#object, this.#propertyName, {
        ...this.#descriptor,
        ...(Object.prototype.hasOwnProperty.call(this.#descriptor, 'value') ||
          'writable' in this.#descriptor ? { value: this.#originalValue } : {}),
      });
    }
  }
}

class Timeout {
  #clear;

  constructor({ id, callback, runAt, interval, args, clear }) {
    this.id = id;
    this.callback = callback;
    this.runAt = runAt;
    this.interval = interval;
    this.args = args;
    this._cleared = false;
    this.#clear = clear;
  }

  hasRef() { return true; }
  ref() { return this; }
  unref() { return this; }
  refresh() { return this; }
  close() { this.#clear(this); return this; }
  [Symbol.dispose]() { this.#clear(this); }
}

function compareTimers(a, b) {
  return (a.runAt - b.runAt) || (a.id - b.id);
}

class MockTimers {
  #timers = [];
  #nextId = 1;
  #now = kInitialEpoch;
  #enabled = false;
  #apis = [];
  #saved = [];
  #createTimer = (isInterval, callback, delay, ...args) => {
    if (typeof callback !== 'function') {
      throw new ERR_INVALID_ARG_TYPE('callback', 'Function', callback);
    }
    if (typeof delay !== 'number' || Number.isNaN(delay)) delay = 0;
    if (delay > TIMEOUT_MAX) delay = 1;
    const timer = new Timeout({
      id: this.#nextId++,
      callback,
      runAt: this.#now + delay,
      interval: isInterval ? delay : undefined,
      args,
      clear: (value) => this.#clearTimer(value),
    });
    this.#timers.push(timer);
    this.#timers.sort(compareTimers);
    return timer;
  };
  #setTimeout = (callback, delay, ...args) => this.#createTimer(false, callback, delay, ...args);
  #setInterval = (callback, delay, ...args) => this.#createTimer(true, callback, delay, ...args);
  #setImmediate = (callback, ...args) => this.#createTimer(false, callback, -1, ...args);
  #clearTimer = (timer) => {
    if (!timer || timer._cleared) return;
    if (timer.id !== undefined) {
      timer._cleared = true;
      const index = this.#timers.indexOf(timer);
      if (index !== -1) this.#timers.splice(index, 1);
    } else if (typeof timer === 'object') {
      const match = this.#timers.find((entry) => entry.id === timer.id);
      if (match) {
        match._cleared = true;
        const index = this.#timers.indexOf(match);
        if (index !== -1) this.#timers.splice(index, 1);
      }
    }
  };

  #define(owner, key, value) {
    const descriptor = Object.getOwnPropertyDescriptor(owner, key);
    this.#saved.push({ owner, key, descriptor });
    Object.defineProperty(owner, key, {
      configurable: true,
      enumerable: descriptor?.enumerable ?? true,
      writable: true,
      value,
    });
  }

  #restoreDescriptors() {
    for (let i = this.#saved.length - 1; i >= 0; i--) {
      const { owner, key, descriptor } = this.#saved[i];
      if (descriptor === undefined) delete owner[key];
      else Object.defineProperty(owner, key, descriptor);
    }
    this.#saved = [];
  }

  #createDate() {
    const self = this;
    function MockDate(...args) {
      if (!new.target) return new NativeDate(self.#now).toString();
      if (args.length === 0) return new NativeDate(self.#now);
      return new NativeDate(...args);
    }
    MockDate.now = () => self.#now;
    MockDate.parse = NativeDate.parse;
    MockDate.UTC = NativeDate.UTC;
    MockDate.prototype = NativeDate.prototype;
    Object.defineProperty(MockDate, 'name', { value: 'Date', configurable: true });
    Object.defineProperty(MockDate, 'isMock', {
      value: true,
      enumerable: true,
      configurable: false,
      writable: false,
    });
    Object.defineProperty(MockDate, 'toString', {
      value: () => 'function Date() { [native code] }',
      configurable: true,
      writable: true,
    });
    return MockDate;
  }

  #abortError(signal) {
    return new AbortError(undefined, { cause: signal.reason });
  }

  #promisifyTimer(isInterval, ms, result, options) {
    try {
      if (options !== undefined) validateObject(options, 'options');
      if (options?.signal !== undefined) {
        validateAbortSignal(options.signal, 'options.signal');
      }
    } catch (err) {
      return Promise.reject(err);
    }
    const signal = options?.signal;
    if (signal?.aborted) return Promise.reject(this.#abortError(signal));
    if (isInterval) return this.#setIntervalPromise(ms, result, signal);
    return new Promise((resolve, reject) => {
      let timer;
      let abortHandler;
      if (signal) {
        abortHandler = () => {
          if (timer) this.#clearTimer(timer);
          signal.removeEventListener('abort', abortHandler);
          reject(this.#abortError(signal));
        };
        signal.addEventListener('abort', abortHandler, { once: true });
      }
      timer = this.#createTimer(isInterval, () => {
        if (abortHandler) signal.removeEventListener('abort', abortHandler);
        resolve(result);
      }, ms);
    });
  }

  #setIntervalPromise(interval, result, signal) {
    let pendingTicks = 0;
    const waiters = [];
    let closed = false;
    const timer = this.#createTimer(true, () => {
      if (waiters.length > 0) {
        const waiter = waiters.shift();
        waiter.resolve({ value: result, done: false });
      } else {
        pendingTicks++;
      }
    }, interval);
    const clear = () => this.#clearTimer(timer);
    const abortError = () => this.#abortError(signal);
    const rejectWaiters = (error) => {
      while (waiters.length > 0) waiters.shift().reject(error);
    };
    const abortHandler = () => {
      clear();
      rejectWaiters(abortError());
    };
    if (signal) signal.addEventListener('abort', abortHandler, { once: true });
    return {
      [Symbol.asyncIterator]() { return this; },
      next() {
        if (pendingTicks > 0) {
          pendingTicks--;
          return Promise.resolve({ value: result, done: false });
        }
        if (closed) return Promise.resolve({ value: undefined, done: true });
        if (signal?.aborted) return Promise.reject(abortError());
        return new Promise((resolve, reject) => waiters.push({ resolve, reject }));
      },
      return() {
        if (!closed) {
          closed = true;
          pendingTicks = 0;
          clear();
          if (signal) signal.removeEventListener('abort', abortHandler);
          while (waiters.length > 0) {
            const waiter = waiters.shift();
            waiter.resolve({ value: undefined, done: true });
          }
        }
        return Promise.resolve({ value: undefined, done: true });
      },
      ref() { return this; },
      unref() { return this; },
    };
  }

  get timers() { return this.#timers; }

  enable(options = { apis: SUPPORTED_APIS, now: 0 }) {
    if (this.#enabled) throw new ERR_INVALID_STATE('MockTimers is already enabled!');
    const internalOptions = { ...options };
    if (internalOptions.now === undefined) internalOptions.now = 0;
    if (internalOptions.apis === undefined) internalOptions.apis = SUPPORTED_APIS;
    validateObject(internalOptions, 'options');
    if (internalOptions.apis === null) {
      throw new ERR_INVALID_ARG_TYPE('options.apis', 'Array', internalOptions.apis);
    }
    validateStringArray(internalOptions.apis, 'options.apis');
    for (const api of internalOptions.apis) {
      if (!SUPPORTED_APIS.includes(api)) {
        throw new ERR_INVALID_ARG_VALUE('options.apis', api, `option ${api} is not supported`);
      }
    }
    const now = internalOptions.now;
    if (typeof now === 'number' && Number.isNaN(now)) {
      throw new ERR_INVALID_ARG_VALUE('now', now, `epoch must be a positive integer received ${now}`);
    }
    if (typeof now === 'number') {
      if (now < 0) throw new ERR_INVALID_ARG_VALUE('now', now, 'must be a positive integer');
    } else if (typeof now === 'object' && now !== null) {
      let time;
      try {
        time = NativeDate.prototype.getTime.call(now);
      } catch {
        throw new ERR_INVALID_ARG_TYPE('initialTime', 'number', now);
      }
      this.#now = time;
    } else {
      throw new ERR_INVALID_ARG_TYPE('initialTime', 'number', now);
    }
    if (typeof now === 'number') this.#now = now;
    this.#apis = internalOptions.apis.slice();
    this.#enabled = true;
    try {
      this.#toggle(true);
    } catch (error) {
      this.#restoreDescriptors();
      this.#apis = [];
      this.#timers = [];
      this.#now = kInitialEpoch;
      this.#enabled = false;
      throw error;
    }
  }

  setTime(time = kInitialEpoch) {
    this.#assertEnabled();
    if (typeof time !== 'number') throw new ERR_INVALID_ARG_TYPE('time', 'number', time);
    if (Number.isNaN(time) || time < 0) {
      throw new ERR_INVALID_ARG_VALUE('time', time, 'must be a positive integer');
    }
    this.#now = time;
  }

  tick(time = 1) {
    this.#assertEnabled();
    if (typeof time !== 'number') throw new ERR_INVALID_ARG_TYPE('time', 'number', time);
    if (Number.isNaN(time) || time < 0) {
      throw new ERR_INVALID_ARG_VALUE('time', time, 'must be a positive integer');
    }
    this.#now += time;
    while (this.#timers.length > 0) {
      const timer = this.#timers[0];
      if (timer.runAt > this.#now) break;
      this.#timers.shift();
      if (timer._cleared) continue;
      timer.callback(...timer.args);
      if (timer.interval !== undefined && !timer._cleared) {
        timer.runAt += timer.interval;
        this.#timers.push(timer);
        this.#timers.sort(compareTimers);
      }
    }
  }

  runAll() {
    this.#assertEnabled();
    if (this.#timers.length === 0) return;
    let furthest = this.#now;
    for (const timer of this.#timers) {
      if (timer.runAt > furthest) furthest = timer.runAt;
    }
    this.tick(furthest - this.#now);
  }

  [Symbol.dispose]() { this.reset(); }

  reset() {
    if (!this.#enabled) return;
    this.#toggle(false);
    this.#restoreDescriptors();
    this.#timers = [];
    this.#apis = [];
    this.#now = kInitialEpoch;
    this.#enabled = false;
  }

  #assertEnabled() {
    if (!this.#enabled) {
      throw new ERR_INVALID_STATE(
        'You should enable MockTimers first by calling the .enable function',
      );
    }
  }

  #toggle(activate) {
    if (!activate) return;
    for (const api of this.#apis) {
      switch (api) {
        case 'setTimeout': {
          this.#define(globalThis, 'setTimeout', this.#setTimeout);
          this.#define(globalThis, 'clearTimeout', this.#clearTimer);
          this.#define(timers, 'setTimeout', this.#setTimeout);
          this.#define(timers, 'clearTimeout', this.#clearTimer);
          this.#define(timersPromises, 'setTimeout', (ms, value, options) =>
            this.#promisifyTimer(false, ms, value, options));
          break;
        }
        case 'setInterval': {
          this.#define(globalThis, 'setInterval', this.#setInterval);
          this.#define(globalThis, 'clearInterval', this.#clearTimer);
          this.#define(timers, 'setInterval', this.#setInterval);
          this.#define(timers, 'clearInterval', this.#clearTimer);
          this.#define(timersPromises, 'setInterval', (ms, value, options) =>
            this.#promisifyTimer(true, ms, value, options));
          break;
        }
        case 'setImmediate': {
          this.#define(globalThis, 'setImmediate', this.#setImmediate);
          this.#define(globalThis, 'clearImmediate', this.#clearTimer);
          this.#define(timers, 'setImmediate', this.#setImmediate);
          this.#define(timers, 'clearImmediate', this.#clearTimer);
          this.#define(timersPromises, 'setImmediate', (value, options) =>
            this.#promisifyTimer(false, -1, value, options));
          break;
        }
        case 'Date': {
          const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'Date');
          if (descriptor?.value?.isMock) {
            throw new ERR_INVALID_STATE('Date is already being mocked!');
          }
          this.#define(globalThis, 'Date', this.#createDate());
          break;
        }
        case 'scheduler.wait': {
          this.#define(timersPromises.scheduler, 'wait', async (delay, options) => {
            if (typeof delay !== 'number') {
              throw new ERR_INVALID_ARG_TYPE('delay', 'number', delay);
            }
            await this.#promisifyTimer(false, delay, undefined, options);
          });
          break;
        }
        case 'AbortSignal.timeout': {
          if (typeof AbortSignal !== 'undefined') {
            const self = this;
            this.#define(AbortSignal, 'timeout', function timeout(delay) {
              validateUint32(delay, 'delay', false);
              const controller = new AbortController();
              self.#createTimer(false, () => controller.abort(), delay);
              return controller.signal;
            });
          }
          break;
        }
      }
    }
  }
}

class MockTracker {
  #mocks = [];
  #timers;

  get timers() {
    this.#timers ??= new MockTimers();
    return this.#timers;
  }

  fn(original, implementation, options) {
    if (original !== null && typeof original === 'object') {
      options = original;
      original = function() {};
      implementation = original;
    } else if (implementation !== null && typeof implementation === 'object') {
      options = implementation;
      implementation = original;
    }
    if (original === undefined) original = function() {};
    if (implementation === undefined) implementation = original;
    if (options === undefined) options = {};
    validateFunction(original, 'original');
    validateFunction(implementation, 'implementation');
    validateObject(options, 'options');
    const { times = Infinity } = options;
    if (times !== Infinity) validateTimes(times, 'options.times');
    return mockFunction(this, original, implementation, times, null);
  }

  method(object, key, implementation, options) {
    validateStringOrSymbol(key, 'methodName');
    if (typeof object !== 'function') validateObject(object, 'object');
    if (implementation !== null && typeof implementation === 'object') {
      options = implementation;
      implementation = kDefaultFunction;
    }
    if (implementation === undefined) implementation = kDefaultFunction;
    validateFunction(implementation, 'implementation');
    if (options === undefined) options = {};
    validateObject(options, 'options');
    const { getter = false, setter = false, times = Infinity } = options;
    if (typeof getter !== 'boolean') throw new ERR_INVALID_ARG_TYPE('options.getter', 'boolean', getter);
    if (typeof setter !== 'boolean') throw new ERR_INVALID_ARG_TYPE('options.setter', 'boolean', setter);
    if (times !== Infinity) validateTimes(times, 'options.times');
    if (setter && getter) {
      throw new ERR_INVALID_ARG_VALUE(
        'options.setter',
        setter,
        "cannot be used with 'options.getter'",
      );
    }
    const descriptor = findMethodOnPrototypeChain(object, key);
    let original;
    if (getter) original = descriptor?.get;
    else if (setter) original = descriptor?.set;
    else original = descriptor?.value;
    if (typeof original !== 'function') {
      throw new ERR_INVALID_ARG_VALUE('methodName', original, 'must be a method');
    }
    const impl = implementation === kDefaultFunction ? original : implementation;
    const restore = { descriptor, object, methodName: key, original };
    const mock = mockFunction(this, original, impl, times, restore);
    const mockDescriptor = {
      configurable: descriptor.configurable,
      enumerable: descriptor.enumerable,
    };
    if (getter) {
      mockDescriptor.get = mock;
      if (descriptor.set) mockDescriptor.set = descriptor.set;
    } else if (setter) {
      mockDescriptor.set = mock;
      if (descriptor.get) mockDescriptor.get = descriptor.get;
    } else {
      mockDescriptor.writable = descriptor.writable;
      mockDescriptor.value = mock;
    }
    Object.defineProperty(object, key, mockDescriptor);
    return mock;
  }

  getter(object, methodName, implementation, options) {
    if (implementation !== null && typeof implementation === 'object') {
      options = implementation;
      implementation = kDefaultFunction;
    } else if (options === undefined) {
      options = {};
    }
    validateObject(options, 'options');
    if (options.getter === false) {
      throw new ERR_INVALID_ARG_VALUE('options.getter', options.getter, 'cannot be false');
    }
    if (options.setter === true) {
      throw new ERR_INVALID_ARG_VALUE(
        'options.setter',
        options.setter,
        "cannot be used with 'options.getter'",
      );
    }
    return this.method(object, methodName, implementation, { ...options, getter: true });
  }

  setter(object, methodName, implementation, options) {
    if (implementation !== null && typeof implementation === 'object') {
      options = implementation;
      implementation = kDefaultFunction;
    } else if (options === undefined) {
      options = {};
    }
    validateObject(options, 'options');
    if (options.setter === false) {
      throw new ERR_INVALID_ARG_VALUE('options.setter', options.setter, 'cannot be false');
    }
    if (options.getter === true) {
      throw new ERR_INVALID_ARG_VALUE(
        'options.setter',
        options.getter,
        "cannot be used with 'options.getter'",
      );
    }
    return this.method(object, methodName, implementation, { ...options, setter: true });
  }

  property(object, propertyName, value) {
    validateObject(object, 'object');
    validateStringOrSymbol(propertyName, 'propertyName');
    const ctx = arguments.length > 2
      ? new MockPropertyContext(object, propertyName, value)
      : new MockPropertyContext(object, propertyName);
    this.#mocks.push({ ctx, restore: () => ctx.restore() });
    return new Proxy(object, {
      get(target, property, receiver) {
        if (property === 'mock') return ctx;
        return Reflect.get(target, property, receiver);
      },
    });
  }

  reset() {
    this.restoreAll();
    this.#timers?.reset();
  }

  restoreAll() {
    const entries = this.#mocks.slice().reverse();
    this.#mocks = [];
    for (const entry of entries) entry.restore();
  }

  _add(ctx) { this.#mocks.push({ ctx, restore: () => ctx.restore() }); }

  _remove(ctx) {
    const index = this.#mocks.findIndex((entry) => entry.ctx === ctx);
    if (index !== -1) this.#mocks.splice(index, 1);
  }
}

function mockFunction(tracker, original, implementation, times, restore) {
  const ctx = new MockFunctionContext(tracker, implementation, restore, times);
  tracker._add(ctx);
  const target = typeof original === 'function' ? original : kDefaultFunction;
  const mock = new Proxy(target, {
    apply(_target, thisArg, argList) {
      const impl = ctx._next();
      let result;
      let error;
      try {
        result = impl ? Reflect.apply(impl, thisArg, argList) : undefined;
      } catch (caught) {
        error = caught;
        throw caught;
      } finally {
        ctx._record({
          arguments: argList,
          error,
          result,
          stack: new Error(),
          target: undefined,
          this: thisArg,
        });
      }
      return result;
    },
    construct(_target, argList, newTarget) {
      const impl = ctx._next();
      let result;
      let error;
      try {
        result = impl
          ? Reflect.construct(impl, argList, newTarget)
          : Object.create(newTarget.prototype);
      } catch (caught) {
        error = caught;
        throw caught;
      } finally {
        ctx._record({
          arguments: argList,
          error,
          result,
          stack: new Error(),
          target,
          this: result,
        });
      }
      return result;
    },
    get(targetObj, property, receiver) {
      if (property === 'mock') return ctx;
      return Reflect.get(targetObj, property, receiver);
    },
  });
  return mock;
}

function findMethodOnPrototypeChain(object, key) {
  for (let current = object; current; current = Object.getPrototypeOf(current)) {
    const descriptor = Object.getOwnPropertyDescriptor(current, key);
    if (descriptor) return descriptor;
  }
}

module.exports = {
  MockFunctionContext,
  MockPropertyContext,
  MockTracker,
  MockTimers,
};
