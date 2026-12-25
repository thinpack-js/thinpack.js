// Copyright 2018-2026 the Deno authors. MIT license.
// Adapted from Deno v2.9.8 ext/node/polyfills/testing.ts
// (denoland/deno e7b39ebd55c85aaf6a29290c1f5a99e2e21e09dd), with the
// registration and export shape from Node.js v26.13.1 lib/test.js and the
// runner, snapshot, assertion and mock semantics from Node.js v26.13.1
// lib/internal/test_runner/*.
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

const { AsyncLocalStorage } = require('node:async_hooks');
const assertLib = require('node:assert');
const fs = require('node:fs');
const { isAbsolute, resolve } = require('node:path');
const { pathToFileURL } = require('node:url');
const { Readable } = require('node:stream');
const { codes, AbortError } = require('node:thinpack/internal/errors');
const {
  validateAbortSignal,
  validateArray,
  validateFunction,
  validateInteger,
  validateNumber,
  validateObject,
  validateString,
  validateStringArray,
  validateUint32,
} = require('node:thinpack/internal/validators');
const {
  MockFunctionContext,
  MockTracker,
} = require('node:thinpack/internal/test_mock');
const {
  SnapshotManager,
  setDefaultSnapshotSerializers,
  setResolveSnapshotPath,
} = require('node:thinpack/internal/test_snapshot');
const { _createFormatter } = require('node:test/reporters');

const TIMEOUT_MAX = 2147483647;
const RealDate = Date;
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
const realSetInterval = globalThis.setInterval;
const realClearInterval = globalThis.clearInterval;
const contexts = new AsyncLocalStorage();

let activeLoadRunner = null;
const activeTestContexts = [];

function now() {
  return RealDate.now();
}

function testFailure(message, failureType, cause) {
  const error = new Error(message);
  error.code = 'ERR_TEST_FAILURE';
  error.failureType = failureType;
  if (cause !== undefined) error.cause = cause;
  return error;
}

function eventError(error, failureType = 'testCodeFailure') {
  if (error && error.code === 'ERR_TEST_FAILURE') return error;
  const wrapped = testFailure('test failed', failureType, error);
  return wrapped;
}

function unwrapError(error) {
  if (error && error.code === 'ERR_TEST_FAILURE' &&
      error.failureType === 'testCodeFailure' && error.cause) {
    return error.cause;
  }
  return error;
}

function hasFlag(flag) {
  const args = process.argv.slice(2);
  for (const arg of args) {
    if (arg === flag || arg.startsWith(`${flag}=`)) return true;
  }
  const nodeOptions = process.env.NODE_OPTIONS || '';
  return new RegExp(`(^|\\s)${flag.replaceAll('-', '\\-')}(\\s|=|$)`).test(nodeOptions);
}

function updateSnapshotsEnabled(options) {
  if (options && options.updateSnapshots !== undefined) return Boolean(options.updateSnapshots);
  if (hasFlag('--test-update-snapshots')) return true;
  if (process.env.NODE_TEST_UPDATE_SNAPSHOTS === '1' ||
      process.env.THINPACK_TEST_UPDATE_SNAPSHOTS === '1') return true;
  return false;
}

function tokenizeNodeOptions(input) {
  const tokens = [];
  if (!input) return tokens;
  let current = '';
  let quote = '';
  let hasToken = false;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === '\\' && quote !== "'" && i + 1 < input.length) {
      current += input[++i];
      hasToken = true;
      continue;
    }
    if (quote) {
      if (ch === quote) quote = '';
      else current += ch;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      hasToken = true;
      continue;
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        tokens.push(current);
        current = '';
        hasToken = false;
      }
      continue;
    }
    current += ch;
    hasToken = true;
  }
  if (hasToken) tokens.push(current);
  return tokens;
}

function collectFlagValues(args, flag, values) {
  if (!Array.isArray(args)) return;
  const prefix = `${flag}=`;
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (typeof arg !== 'string') continue;
    if (arg === flag) {
      if (i + 1 < args.length) values.push(args[++i]);
    } else if (arg.startsWith(prefix)) {
      values.push(arg.slice(prefix.length));
    }
  }
}

// Adapted from convertStringToRegExp in Node lib/internal/test_runner/utils.js.
function convertStringToRegExp(input, name) {
  const match = /^\/(.*)\/([a-z]*)$/.exec(input);
  if (match) {
    const [, pattern, flags] = match;
    try {
      return new RegExp(pattern, flags);
    } catch {
      throw new codes.ERR_INVALID_ARG_VALUE(name, input, 'is not a valid regular expression');
    }
  }
  return new RegExp(input);
}

function normalizePatterns(value, propName) {
  if (value === undefined) return [];
  const items = Array.isArray(value) ? value : [value];
  const result = [];
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    if (typeof item === 'string') {
      result.push(convertStringToRegExp(item, `${propName}[${i}]`));
    } else if (item instanceof RegExp) {
      result.push(item);
    } else {
      throw new codes.ERR_INVALID_ARG_TYPE(
        `${propName}[${i}]`,
        ['string', 'RegExp'],
        item,
      );
    }
  }
  return result;
}

function readFlagPatterns(flag) {
  const values = [];
  if (typeof process !== 'undefined') {
    collectFlagValues(process.execArgv, flag, values);
    collectFlagValues(process.argv?.slice(2), flag, values);
    collectFlagValues(tokenizeNodeOptions(process.env?.NODE_OPTIONS || ''), flag, values);
  }
  return values.length > 0 ? normalizePatterns(values, flag) : [];
}

function entryNames(entry) {
  const names = [entry.name];
  let parent = entry.parent;
  while (parent && parent.name !== '<root>') {
    names.push(parent.name);
    parent = parent instanceof TestContext ? parent._entry?.parent : parent.parent;
  }
  if (names.length === 1) return names;
  names.reverse();
  return [entry.name, names.join(' > '), names.join(' ')];
}

function matchesAnyPattern(patterns, names) {
  for (let i = 0; i < patterns.length; i++) {
    const pattern = patterns[i];
    for (let j = 0; j < names.length; j++) {
      pattern.lastIndex = 0;
      if (pattern.test(names[j])) return true;
    }
  }
  return false;
}

function anyAncestorMatches(entry, patterns) {
  let parent = entry.parent;
  while (parent && parent.name !== '<root>') {
    const target = parent instanceof TestContext ? parent._entry : parent;
    if (target && matchesAnyPattern(patterns, entryNames(target))) return true;
    parent = target ? target.parent : null;
  }
  return false;
}

function resolveModuleUrl(target, resolveFile) {
  if (target instanceof URL) return target.href;
  const filePath = typeof Buffer !== 'undefined' && Buffer.isBuffer(target)
    ? target.toString()
    : target;
  return pathToFileURL(resolveFile(filePath)).href;
}

function readReporterSelection() {
  let reporter;
  let destination;
  const args = process.argv.slice(2);
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === '--test-reporter') { reporter = args[++i]; continue; }
    if (arg.startsWith('--test-reporter=')) { reporter = arg.slice('--test-reporter='.length); continue; }
    if (arg === '--test-reporter-destination') { destination = args[++i]; continue; }
    if (arg.startsWith('--test-reporter-destination=')) {
      destination = arg.slice('--test-reporter-destination='.length);
      continue;
    }
  }
  const nodeOptions = process.env.NODE_OPTIONS || '';
  if (!reporter) {
    const match = /--test-reporter(?:=|\s+)(\S+)/.exec(nodeOptions);
    if (match) reporter = match[1];
  }
  if (!destination) {
    const match = /--test-reporter-destination(?:=|\s+)(\S+)/.exec(nodeOptions);
    if (match) destination = match[1];
  }
  if (!reporter && process.env.NODE_TEST_REPORTER) reporter = process.env.NODE_TEST_REPORTER;
  return { reporter: reporter || 'tap', destination: destination || 'stdout' };
}

function writeToDestination(destination, text) {
  if (!text) return;
  if (typeof destination === 'function') {
    destination(text);
    return;
  }
  if (destination === undefined || destination === 'stdout') {
    process.stdout.write(text);
    return;
  }
  if (destination === 'stderr') {
    process.stderr.write(text);
    return;
  }
  fs.appendFileSync(destination, text);
}

// Adapted from TestsStream in Node lib/internal/test_runner/tests_stream.js.
class TestsStream extends Readable {
  constructor() {
    super({ objectMode: true, highWaterMark: Number.MAX_SAFE_INTEGER });
    this._ended = false;
  }

  _read() {}

  _emitEvent(type, data) {
    if (this._ended) return;
    this.emit(type, data);
    this.push({ type, data });
  }

  end() {
    if (this._ended) return;
    this._ended = true;
    this.push(null);
  }
}

// Ported from TestPlan in Node lib/internal/test_runner/test.js.
class TestPlan {
  #waitIndefinitely = false;
  #planPromise = null;
  #timeoutId = null;

  constructor(count, options = {}) {
    validateUint32(count, 'count');
    validateObject(options, 'options');
    this.expected = count;
    this.actual = 0;
    const { wait } = options;
    if (typeof wait === 'boolean') {
      this.wait = wait;
      this.#waitIndefinitely = wait;
    } else if (typeof wait === 'number') {
      validateNumber(wait, 'options.wait', 0, TIMEOUT_MAX);
      this.wait = wait;
    } else if (wait !== undefined) {
      throw new codes.ERR_INVALID_ARG_TYPE('options.wait', ['boolean', 'number'], wait);
    }
  }

  #planMet() {
    return this.actual === this.expected;
  }

  #settle() {
    if (this.#timeoutId !== null) {
      realClearTimeout(this.#timeoutId);
      this.#timeoutId = null;
    }
    if (this.#planPromise) {
      const { resolve } = this.#planPromise;
      this.#planPromise = null;
      resolve();
    }
  }

  #createTimeout(reject) {
    return realSetTimeout(() => {
      this.#planPromise = null;
      this.#timeoutId = null;
      reject(testFailure(
        `plan timed out after ${this.wait}ms with ${this.actual} assertions when expecting ${this.expected}`,
        'testTimeoutFailure',
      ));
    }, this.wait);
  }

  check() {
    if (this.#planMet()) {
      this.#settle();
      return;
    }
    if (this.actual > this.expected || !this.wait) {
      this.#settle();
      throw testFailure(
        `plan expected ${this.expected} assertions but received ${this.actual}`,
        'testCodeFailure',
      );
    }
    if (!this.#planPromise) {
      let resolve;
      let reject;
      const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
      this.#planPromise = { promise, resolve, reject };
      if (!this.#waitIndefinitely) {
        this.#timeoutId = this.#createTimeout((error) => {
          this.#planPromise = null;
          reject(error);
        });
      }
      return promise;
    }
    return this.#planPromise.promise;
  }

  count() {
    this.actual++;
    if (this.#planPromise) {
      try {
        this.check();
      } catch (error) {
        const pending = this.#planPromise;
        this.#planPromise = null;
        if (this.#timeoutId !== null) {
          realClearTimeout(this.#timeoutId);
          this.#timeoutId = null;
        }
        pending?.reject(error);
        throw error;
      }
    }
  }

  cancel() {
    if (this.#timeoutId !== null) {
      realClearTimeout(this.#timeoutId);
      this.#timeoutId = null;
    }
    if (this.#planPromise) {
      const { reject } = this.#planPromise;
      this.#planPromise = null;
      reject(testFailure('test aborted', 'testAborted'));
    }
  }
}

const methodsToCopy = [
  'deepEqual',
  'deepStrictEqual',
  'doesNotMatch',
  'doesNotReject',
  'doesNotThrow',
  'equal',
  'fail',
  'ifError',
  'match',
  'notDeepEqual',
  'notDeepStrictEqual',
  'notEqual',
  'notStrictEqual',
  'partialDeepStrictEqual',
  'rejects',
  'strictEqual',
  'throws',
];

let assertionMap;

function getMockContext(fn) {
  const ctx = fn?.mock;
  if (!(ctx instanceof MockFunctionContext)) {
    throw new codes.ERR_INVALID_ARG_TYPE('fn', 'mock function', fn);
  }
  return ctx;
}

function randomAssertionError(options) {
  return new assertLib.AssertionError(options);
}

function assertCalled(fn, message) {
  const count = getMockContext(fn).callCount();
  if (count === 0) {
    throw randomAssertionError({
      message: message ?? 'Expected mock function to have been called',
      actual: count,
      operator: 'called',
      stackStartFn: assertCalled,
    });
  }
}

function assertCallCount(fn, times, message) {
  validateInteger(times, 'times', 0);
  const count = getMockContext(fn).callCount();
  if (count !== times) {
    throw randomAssertionError({
      message: message ??
        `Expected mock function to have been called ${times} times, but it was called ${count} times`,
      actual: count,
      expected: times,
      operator: 'callCount',
      stackStartFn: assertCallCount,
    });
  }
}

function assertCalledWithAt(fn, n, args, stackStartFn) {
  const calls = getMockContext(fn).calls;
  if (n > calls.length) {
    throw randomAssertionError({
      message: `Expected mock function to have been called at least ${n} times, ` +
        `but it was called ${calls.length} times`,
      actual: calls.length,
      expected: n,
      operator: stackStartFn.name,
      stackStartFn,
    });
  }
  const actual = calls[n - 1].arguments;
  try {
    assertLib.deepStrictEqual(actual, args);
  } catch {
    throw randomAssertionError({
      message: `Expected call ${n} of mock function to have been called with:`,
      actual,
      expected: args,
      operator: 'deepStrictEqual',
      stackStartFn,
    });
  }
}

function assertNthCalledWith(fn, n, ...args) {
  validateInteger(n, 'n', 1);
  assertCalledWithAt(fn, n, args, assertNthCalledWith);
}

function assertLastCalledWith(fn, ...args) {
  const count = getMockContext(fn).callCount();
  if (count === 0) {
    throw randomAssertionError({
      message: 'Expected mock function to have been called',
      actual: count,
      operator: 'lastCalledWith',
      stackStartFn: assertLastCalledWith,
    });
  }
  assertCalledWithAt(fn, count, args, assertLastCalledWith);
}

function snapshotAssertion(actual, options = {}) {
  const manager = this._runner.snapshotManager;
  if (updateSnapshotsEnabled(this._runner.options)) manager.updateSnapshots = true;
  return manager.createAssert().call(this, actual, options);
}

function fileSnapshotAssertion(actual, file, options = {}) {
  const manager = this._runner.snapshotManager;
  if (updateSnapshotsEnabled(this._runner.options)) manager.updateSnapshots = true;
  return manager.createFileAssert().call(this, actual, file, options);
}

// Ported from lib/internal/test_runner/assert.js and its mock matchers.
function getAssertionMap() {
  if (assertionMap !== undefined) return assertionMap;
  assertionMap = new Map();
  for (const name of methodsToCopy) assertionMap.set(name, assertLib[name]);
  assertionMap.set('ok', assertLib.ok);
  assertionMap.set('called', assertCalled);
  assertionMap.set('callCount', assertCallCount);
  assertionMap.set('lastCalledWith', assertLastCalledWith);
  assertionMap.set('nthCalledWith', assertNthCalledWith);
  assertionMap.set('snapshot', snapshotAssertion);
  assertionMap.set('fileSnapshot', fileSnapshotAssertion);
  return assertionMap;
}

function registerAssertion(name, fn) {
  validateString(name, 'name');
  validateFunction(fn, 'fn');
  getAssertionMap().set(name, fn);
}

function makeSuite(name, parent, options) {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return {
    kind: 'suite',
    name,
    parent,
    options,
    children: [],
    before: [],
    after: [],
    beforeEach: [],
    afterEach: [],
    body: undefined,
    bodyError: undefined,
    promise,
    resolve,
    context: undefined,
    testId: undefined,
  };
}

function makeTest(name, fn, options, parent) {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return {
    kind: 'test',
    name,
    fn,
    options,
    parent,
    promise,
    resolve,
    testId: undefined,
  };
}

function normalize(name, options, fn, overrides = {}) {
  if (typeof name === 'function') {
    fn = name;
    name = fn.name;
    options = {};
  } else if (name !== null && typeof name === 'object') {
    fn = options;
    options = name;
    name = undefined;
  } else if (typeof options === 'function') {
    fn = options;
    options = {};
  }
  if (options === null || typeof options !== 'object') options = {};
  if (typeof fn !== 'function') fn = () => {};
  if (typeof name !== 'string' || name.length === 0) name = fn.name || '<anonymous>';
  return { name, fn, options: { ...options, ...overrides } };
}

function store() {
  return contexts.getStore() || {};
}

function currentRunner() {
  return store().runner || activeLoadRunner || defaultRunner;
}

function queueRun(runner) {
  if (!runner.autoRun || runner.drainScheduled || runner.draining) return;
  runner.drainScheduled = true;
  realSetTimeout(() => {
    runner.drainScheduled = false;
    runner.execute();
  }, 0);
}

function concurrencyLimit(value) {
  if (value === true || value === Infinity) return Infinity;
  if (typeof value === 'number' && value > 0) return value;
  return 1;
}

// TestContext APIs follow Node lib/internal/test_runner/test.js (TestContext,
// TestPlan, waitFor, snapshot assertion wiring) with Thinpack's existing
// AsyncLocalStorage-based registration and hook flow.
class TestContext {
  #name;
  #parent;
  #abortController = new AbortController();
  #before = [];
  #after = [];
  #beforeEach = [];
  #afterEach = [];
  #subtestTail = Promise.resolve();
  #subtestActive = 0;
  #subtestCount = 0;
  #subtestFailed = false;
  #beforeRan = false;
  #afterRan = false;
  #mock;
  #skip;
  #todo;
  #plan = null;
  #assert;
  #runOnly = false;
  _entry;

  constructor(name, parent = null, entry = null, runner = null) {
    this.#name = name;
    this.#parent = parent;
    this._entry = entry;
    this._runner = runner;
    this._asyncError = undefined;
  }

  get name() { return this.#name; }

  get fullName() {
    if (!this.#parent || this.#parent.name === '<root>') return this.#name;
    return `${this.#parent.fullName} > ${this.#name}`;
  }

  get signal() { return this.#abortController.signal; }

  get filePath() {
    return this._runner?.entryFile ?? (typeof process !== 'undefined' ? process.argv[1] : undefined);
  }

  get error() { return this._entry?.error ?? null; }
  get passed() { return Boolean(this._entry?.passed); }
  get attempt() { return 0; }
  get tags() { return []; }
  get workerId() { return undefined; }

  get mock() { return this.#mock ??= new MockTracker(); }

  get assert() {
    if (this.#assert === undefined) {
      const assertion = {};
      for (const [name, method] of getAssertionMap()) {
        assertion[name] = (...args) => {
          this._countPlan();
          return Reflect.apply(method, this, args);
        };
      }
      this.#assert = assertion;
    }
    return this.#assert;
  }

  diagnostic(message) {
    const depth = this._entry ? nestingOf(this._entry, this._runner.root) : 0;
    this._runner.diagnostic(message, depth);
  }

  log(message, data) {
    validateString(message, 'message');
    const depth = this._entry ? nestingOf(this._entry, this._runner.root) : 0;
    this._runner.log(depth, message, data);
  }

  plan(count, options = {}) {
    if (this._entry && this._entry.plan !== null && this._entry.plan !== undefined) {
      throw testFailure('cannot set plan more than once', 'testCodeFailure');
    }
    this.#plan = new TestPlan(count, options);
    if (this._entry) this._entry.plan = this.#plan;
  }

  _countPlan() {
    if (this.#plan) this.#plan.count();
  }

  _getPlan() { return this.#plan; }

  _cancelPlan() { this.#plan?.cancel(); }

  _recordAsyncError(error) {
    if (this._asyncError === undefined) this._asyncError = error;
    this._abort(error);
  }

  _checkPlan() {
    if (!this.#plan) return undefined;
    return this.#plan.check();
  }

  setTimeout(callback, delay, ...args) {
    if (typeof callback === 'number') {
      if (typeof delay === 'function') return globalThis.setTimeout(delay, callback, ...args);
      return new Promise((resolve) => globalThis.setTimeout(resolve, callback));
    }
    return globalThis.setTimeout(callback, delay, ...args);
  }

  waitFor(condition, options = {}) {
    validateFunction(condition, 'condition');
    validateObject(options, 'options');
    const { interval = 50, timeout = 1000 } = options;
    validateNumber(interval, 'options.interval', 0, TIMEOUT_MAX);
    validateNumber(timeout, 'options.timeout', 0, TIMEOUT_MAX);
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    const noError = Symbol('noError');
    let cause = noError;
    let pollerId;
    let timeoutId;
    let settled = false;
    const done = (error, result) => {
      if (settled) return;
      settled = true;
      if (pollerId !== undefined) realClearTimeout(pollerId);
      if (timeoutId !== undefined) realClearTimeout(timeoutId);
      if (error === noError) resolve(result);
      else reject(error);
    };
    timeoutId = realSetTimeout(() => {
      const error = new Error('waitFor() timed out');
      if (cause !== noError) error.cause = cause;
      done(error);
    }, timeout);
    const poller = async () => {
      if (settled) return;
      try {
        const result = await condition();
        done(noError, result);
      } catch (error) {
        if (settled) return;
        cause = error;
        pollerId = realSetTimeout(poller, interval);
      }
    };
    poller();
    return promise;
  }

  skip(message) { this.#skip ??= message ?? true; }
  todo(message) { this.#todo ??= message ?? true; }

  runOnly(value) {
    this.#runOnly = Boolean(value);
    return undefined;
  }

  before(fn) { this.#before.push(requireFunction(fn, 'before')); }
  after(fn) { this.#after.push(requireFunction(fn, 'after')); }
  beforeEach(fn) { this.#beforeEach.push(requireFunction(fn, 'beforeEach')); }
  afterEach(fn) { this.#afterEach.push(requireFunction(fn, 'afterEach')); }

  test(name, options, fn) {
    const prepared = normalize(name, options, fn);
    this._countPlan();
    const entry = makeTest(prepared.name, prepared.fn, prepared.options, this);
    const number = ++this.#subtestCount;
    const current = store();
    const suites = current.suites || [this._runner.root];
    const tests = current.tests || [this];
    this.#subtestActive++;
    const runSubtest = async () => {
      try {
        await this._runBeforeOnce(current);
        const result = await runEntry(this._runner, entry, number, suites, tests);
        if (!result.ok) this.#subtestFailed = true;
        return result;
      } finally {
        this.#subtestActive--;
      }
    };
    if (concurrencyLimit(this._entry?.options?.concurrency) > 1) {
      const promise = runSubtest();
      this.#subtestTail = this.#subtestTail
        .then(() => promise.then(() => undefined, () => undefined));
      return promise;
    }
    const promise = this.#subtestTail.then(runSubtest);
    this.#subtestTail = promise.then(() => undefined, () => undefined);
    return promise;
  }

  _beforeHooks() { return this.#before; }
  _afterHooks() { return this.#after; }
  _directives() { return { skip: this.#skip, todo: this.#todo }; }
  _runOnly() { return this.#runOnly; }
  _setRunner(runner) { this._runner = runner; }

  _resetMock() {
    if (this.#mock) {
      this.#mock.reset();
      this.#mock = undefined;
    }
  }

  async _runBeforeOnce(current) {
    if (this.#beforeRan) return;
    this.#beforeRan = true;
    const context = { ...current, runner: this._runner, test: this };
    for (const hook of this.#before) await contexts.run(context, () => call(hook, this));
  }

  async _runAfterOnce(current) {
    if (this.#afterRan) return;
    this.#afterRan = true;
    const context = { ...current, runner: this._runner, test: this };
    for (const hook of this.#after) await contexts.run(context, () => call(hook, this));
  }

  async _runBeforeEach(child, current) {
    const context = { ...current, runner: this._runner, test: this };
    for (const hook of this.#beforeEach) await contexts.run(context, () => call(hook, child));
  }

  async _runAfterEach(child, current) {
    const context = { ...current, runner: this._runner, test: this };
    for (const hook of [...this.#afterEach].reverse()) {
      await contexts.run(context, () => call(hook, child));
    }
  }

  async _awaitSubtests() {
    await this.#subtestTail;
  }

  async _finish(current) {
    await this.#subtestTail;
    await this._runAfterOnce(current);
    if (this.#subtestFailed) throw new Error('one or more subtests failed');
  }

  _abort(reason) {
    if (!this.signal.aborted) {
      if (reason !== undefined) this.#abortController.abort(reason);
      else this.#abortController.abort();
    }
  }
}

function requireFunction(fn, name) {
  if (typeof fn !== 'function') throw new TypeError(`${name}() requires a function`);
  return fn;
}

function call(fn, context) {
  if (fn.length < 2) return Promise.resolve(fn(context));
  return new Promise((resolve, reject) => {
    let complete = false;
    const done = (error) => {
      if (complete) return;
      complete = true;
      if (error) reject(error);
      else resolve();
    };
    try {
      const result = fn(context, done);
      if (result && typeof result.then === 'function') {
        result.catch(() => {});
        reject(new TypeError('callback and promise results are mutually exclusive'));
      }
    } catch (error) {
      reject(error);
    }
  });
}

async function runFunction(fn, context, timeout, signal) {
  const body = call(fn, context);
  const races = [body];
  let timeoutId;
  let abortHandler;
  let contextAbortHandler;

  if (typeof timeout === 'number' && timeout > 0) {
    races.push(new Promise((_, reject) => {
      timeoutId = realSetTimeout(() => {
        const error = testFailure(`test timed out after ${timeout}ms`, 'testTimeoutFailure');
        context._abort(error);
        reject(error);
      }, timeout);
    }));
  }
  if (signal) {
    races.push(new Promise((_, reject) => {
      abortHandler = () => reject(signal.reason || new Error('The test was aborted'));
      if (signal.aborted) abortHandler();
      else signal.addEventListener('abort', abortHandler, { once: true });
    }));
  }
  if (context.signal) {
    races.push(new Promise((_, reject) => {
      contextAbortHandler = () => reject(
        context.signal.reason || new Error('The test was aborted'),
      );
      if (context.signal.aborted) contextAbortHandler();
      else context.signal.addEventListener('abort', contextAbortHandler, { once: true });
    }));
  }

  try {
    return await Promise.race(races);
  } finally {
    if (timeoutId !== undefined) realClearTimeout(timeoutId);
    if (abortHandler && signal) signal.removeEventListener('abort', abortHandler);
    if (contextAbortHandler && context.signal) {
      context.signal.removeEventListener('abort', contextAbortHandler);
    }
  }
}

function runWithTimeout(promise, timeout, context) {
  if (typeof timeout !== 'number' || timeout <= 0) return promise;
  let timeoutId;
  const timer = new Promise((_, reject) => {
    timeoutId = realSetTimeout(() => {
      const error = testFailure(`test timed out after ${timeout}ms`, 'testTimeoutFailure');
      context._abort(error);
      reject(error);
    }, timeout);
  });
  return Promise.race([promise, timer]).finally(() => {
    if (timeoutId !== undefined) realClearTimeout(timeoutId);
  });
}

async function runHookList(hooks, context, activeStore) {
  for (const hook of hooks) await contexts.run(activeStore, () => call(hook, context));
}

async function runEachHooks(suites, kind, context, activeStore, reverse = false) {
  const chain = reverse ? [...suites].reverse() : suites;
  for (const suite of chain) {
    await runHookList(suite[kind], context, {
      ...activeStore,
      runner: activeStore.runner,
      suite,
      test: suite.context || activeStore.test,
    });
  }
}

function directive(options) {
  if (options.skip !== undefined && options.skip !== false) {
    return ` # SKIP${options.skip === true ? '' : ` ${String(options.skip)}`}`;
  }
  if (options.todo !== undefined && options.todo !== false) {
    return ` # TODO${options.todo === true ? '' : ` ${String(options.todo)}`}`;
  }
  return '';
}

function writeError(runner, depth, error) {
  const err = unwrapError(error);
  runner.write(depth, '  ---');
  runner.write(depth, `  message: ${JSON.stringify(err?.message || String(err))}`);
  if (err?.stack) runner.write(depth, `  stack: ${JSON.stringify(err.stack)}`);
  runner.write(depth, '  ...');
}

function parentContext(parent) {
  if (parent instanceof TestContext) return parent;
  return parent?.context || null;
}

function nestingOf(entry, root) {
  let nesting = 0;
  let parent = entry.parent;
  while (parent && parent !== root && parent.name !== '<root>') {
    nesting++;
    if (parent instanceof TestContext) {
      parent = parent._entry ? parent._entry.parent : null;
    } else {
      parent = parent.parent;
    }
  }
  return nesting;
}

function ancestorId(entry) {
  let parent = entry.parent;
  while (parent) {
    if (parent instanceof TestContext) {
      if (parent._entry?.testId !== undefined) return parent._entry.testId;
      parent = parent._entry ? parent._entry.parent : null;
    } else {
      if (parent.testId !== undefined) return parent.testId;
      parent = parent.parent;
    }
  }
  return undefined;
}

function effectiveTimeout(entry, runner) {
  if (typeof entry.options?.timeout === 'number') return entry.options.timeout;
  let parent = entry.parent;
  while (parent) {
    if (parent instanceof TestContext) {
      if (typeof parent._entry?.options?.timeout === 'number') {
        return parent._entry.options.timeout;
      }
      parent = parent._entry ? parent._entry.parent : null;
    } else {
      if (typeof parent.options?.timeout === 'number') return parent.options.timeout;
      parent = parent.parent;
    }
  }
  if (typeof runner.options?.timeout === 'number') return runner.options.timeout;
  return undefined;
}

function shouldSkipSibling(parent, child) {
  const only = parent.children.some((entry) => entry.options.only);
  return only && !child.options.only;
}

async function runChildren(runner, parent, children, suiteChain, tests, onlyOverride) {
  let childFailed = false;
  const limit = concurrencyLimit(parent.options.concurrency);
  const runOne = async (child, index) => {
    const forceSkip = onlyOverride ?? (parent.children.some((entry) => entry.options.only) &&
      !child.options.only);
    const result = await runEntry(runner, child, index + 1, suiteChain, tests, forceSkip);
    if (!result.ok) childFailed = true;
  };
  if (limit <= 1) {
    for (let i = 0; i < children.length; i++) await runOne(children[i], i);
  } else {
    let next = 0;
    const worker = async () => {
      while (true) {
        const index = next++;
        if (index >= children.length) return;
        await runOne(children[index], index);
      }
    };
    const workers = [];
    const count = Number.isFinite(limit) ? Math.min(limit, children.length) : children.length;
    for (let i = 0; i < count; i++) workers.push(worker());
    await Promise.all(workers);
  }
  return childFailed;
}

async function runEntry(runner, entry, number, suites, tests, forceSkip = false) {
  const depth = Math.max(0, suites.length - 1);
  const eventNesting = nestingOf(entry, runner.root);
  const entryStart = now();
  entry.testId ??= ++runner.idCounter;
  const parentId = ancestorId(entry);
  const baseEvent = () => ({
    name: entry.name,
    nesting: eventNesting,
    testNumber: number,
    testId: entry.testId,
    parentId,
  });

  runner.emit('test:enqueue', { ...baseEvent(), type: entry.kind });
  runner.emit('test:dequeue', { ...baseEvent(), type: entry.kind });
  runner.emit('test:start', { ...baseEvent(), type: entry.kind });
  runner.write(depth, `# Subtest: ${entry.name}`);

  let error;
  let skippedEntry = forceSkip || Boolean(entry.options.skip);
  const parentTodo = suites.find((suite) => suite.options.todo)?.options.todo;
  let todoReason = entry.options.todo || parentTodo;
  let skipReason = entry.options.skip;
  if (!skippedEntry && (runner.testSkipPatterns.length > 0 || runner.testNamePatterns.length > 0)) {
    const names = entryNames(entry);
    if (runner.testSkipPatterns.length > 0 && matchesAnyPattern(runner.testSkipPatterns, names)) {
      skippedEntry = true;
      skipReason = 'test name matches skip pattern';
    } else if (entry.kind === 'test' && runner.testNamePatterns.length > 0 &&
               !matchesAnyPattern(runner.testNamePatterns, names) &&
               !anyAncestorMatches(entry, runner.testNamePatterns)) {
      skippedEntry = true;
      skipReason = 'test name does not match pattern';
    }
  }
  let wasTodo = !skippedEntry && Boolean(todoReason);
  let childFailed = false;

  if (skippedEntry) {
    if (entry.kind === 'test') {
      runner.testCount++;
      runner.skippedCount++;
    } else {
      runner.suiteCount++;
    }
  } else if (entry.kind === 'suite') {
    runner.suiteCount++;
    const context = entry.context || new TestContext(
      entry.name,
      parentContext(entry.parent),
      entry,
      runner,
    );
    context._setRunner(runner);
    entry.context = context;
    const suiteChain = [...suites, entry];
    const activeStore = {
      runner,
      suite: entry,
      test: context,
      suites: suiteChain,
      tests,
    };
    const suiteTimeout = effectiveTimeout(entry, runner);
    try {
      if (entry.bodyError) throw entry.bodyError;
      if (entry.body && typeof entry.body.then === 'function') {
        await runWithTimeout(entry.body, suiteTimeout, context);
      }
      await runWithTimeout(
        runHookList(entry.before, context, activeStore),
        suiteTimeout,
        context,
      );
      await runWithTimeout(
        runHookList(context._beforeHooks(), context, activeStore),
        suiteTimeout,
        context,
      );
      const childFailedForSuite = await runChildren(
        runner,
        entry,
        entry.children,
        suiteChain,
        tests,
        undefined,
      );
      if (childFailedForSuite) childFailed = true;
      if (entry.children.length > 0) {
        runner.emit('test:plan', { nesting: eventNesting, count: entry.children.length });
      }
    } catch (caught) {
      error = caught;
    } finally {
      try {
        await runWithTimeout(
          runHookList(context._afterHooks(), context, activeStore),
          suiteTimeout,
          context,
        );
        await runWithTimeout(
          runHookList(entry.after, context, activeStore),
          suiteTimeout,
          context,
        );
      } catch (caught) {
        error ||= caught;
      }
      context._resetMock();
    }
  } else {
    runner.testCount++;
    const context = new TestContext(entry.name, parentContext(entry.parent), entry, runner);
    context._setRunner(runner);
    entry.context = context;
    const activeStore = {
      runner,
      suite: suites[suites.length - 1] || runner.root,
      test: context,
      suites,
      tests: [...tests, context],
    };
    activeTestContexts.push(context);
    let beforeEachComplete = false;
    const timeout = effectiveTimeout(entry, runner);
    try {
      await runEachHooks(suites, 'beforeEach', context, activeStore);
      for (const parentContextEntry of tests) await parentContextEntry._runBeforeOnce(activeStore);
      for (const parentContextEntry of tests) {
        await parentContextEntry._runBeforeEach(context, activeStore);
      }
      beforeEachComplete = true;
      if (entry.options.plan !== undefined && context._getPlan() === null) {
        context.plan(entry.options.plan);
      }

      let bodyError;
      try {
        await contexts.run(activeStore, () =>
          runFunction(entry.fn, context, timeout, entry.options.signal));
        if (context._asyncError !== undefined) throw context._asyncError;
        await context._awaitSubtests();
        if (context._asyncError !== undefined) throw context._asyncError;
        const planResult = context._checkPlan();
        if (planResult && typeof planResult.then === 'function') {
          await racePlan(planResult, timeout, context);
        }
        if (context._asyncError !== undefined) throw context._asyncError;
      } catch (caught) {
        bodyError = caught;
      }

      try {
        await context._finish(activeStore);
      } catch (caught) {
        bodyError ||= caught;
      }

      const directives = context._directives();
      if (directives.skip !== undefined) {
        skippedEntry = true;
        wasTodo = false;
        skipReason = directives.skip;
      } else if (directives.todo !== undefined) {
        wasTodo = true;
        todoReason = directives.todo;
      }

      if (entry.options.expectFailure) {
        if (!bodyError) throw new Error('test was expected to fail but passed');
      } else if (bodyError) {
        throw bodyError;
      }
    } catch (caught) {
      error = caught;
    } finally {
      if (beforeEachComplete) {
        try {
          for (const parentContextEntry of [...tests].reverse()) {
            await parentContextEntry._runAfterEach(context, activeStore);
          }
          await runEachHooks(suites, 'afterEach', context, activeStore, true);
        } catch (caught) {
          error ||= caught;
        }
      }
      context._cancelPlan();
      context._resetMock();
      const index = activeTestContexts.lastIndexOf(context);
      if (index !== -1) activeTestContexts.splice(index, 1);
    }

    if (skippedEntry) runner.skippedCount++;
    else if (wasTodo) runner.todoCount++;
  }

  const ok = !error && !childFailed;
  const duration = Math.max(0, now() - entryStart);
  const suffix = skippedEntry
    ? directive({ skip: skipReason || true })
    : wasTodo ? directive({ todo: todoReason || true }) : '';

  if (skippedEntry) {
    runner.write(depth, `ok ${number} - ${entry.name}${suffix}`);
  } else if (wasTodo) {
    if (ok) {
      runner.write(depth, `ok ${number} - ${entry.name}${suffix}`);
    } else {
      runner.write(depth, `not ok ${number} - ${entry.name}${suffix}`);
      writeError(runner, depth, error || new Error('one or more subtests failed'));
    }
  } else if (ok) {
    if (entry.kind === 'test') runner.passCount++;
    runner.write(depth, `ok ${number} - ${entry.name}`);
  } else {
    runner.runFailed = true;
    if (entry.kind === 'test') runner.failCount++;
    runner.write(depth, `not ok ${number} - ${entry.name}`);
    writeError(runner, depth, error || new Error('one or more subtests failed'));
  }

  const passed = ok || skippedEntry || wasTodo;
  const failure = skippedEntry
    ? undefined
    : (ok
      ? undefined
      : (error ?? (childFailed
        ? testFailure('test failed', 'subtestsFailed', new Error('one or more subtests failed'))
        : undefined)));
  const details = {
    duration_ms: duration,
    type: entry.kind === 'suite' ? 'suite' : 'test',
  };
  if (failure) details.error = eventError(failure, 'testCodeFailure');
  const eventData = {
    ...baseEvent(),
    details,
  };
  if (skippedEntry) eventData.skip = skipReason || true;
  else if (wasTodo) eventData.todo = todoReason || true;

  if (passed && !(wasTodo && !ok)) runner.emit('test:pass', eventData);
  else runner.emit('test:fail', eventData);
  runner.emit('test:complete', eventData);

  entry.error = error || null;
  entry.passed = ok;
  if (entry.context) {
    entry.context._error = error || null;
    entry.context._passed = ok;
  }
  const result = { ok: passed, skipped: skippedEntry, todo: wasTodo };
  entry.resolve?.(result);
  return result;
}

async function racePlan(planPromise, timeout, context) {
  const races = [planPromise];
  let timeoutId;
  let abortHandler;
  if (typeof timeout === 'number' && timeout > 0) {
    races.push(new Promise((_, reject) => {
      timeoutId = realSetTimeout(() => {
        const error = testFailure(`test timed out after ${timeout}ms`, 'testTimeoutFailure');
        context._abort(error);
        reject(error);
      }, timeout);
    }));
  }
  if (context.signal) {
    races.push(new Promise((_, reject) => {
      abortHandler = () => reject(
        context.signal.reason || new Error('The test was aborted'),
      );
      if (context.signal.aborted) abortHandler();
      else context.signal.addEventListener('abort', abortHandler, { once: true });
    }));
  }
  try {
    return await Promise.race(races);
  } finally {
    if (timeoutId !== undefined) realClearTimeout(timeoutId);
    if (abortHandler && context.signal) {
      context.signal.removeEventListener('abort', abortHandler);
    }
  }
}

class Runner {
  constructor(options = {}) {
    this.autoRun = Boolean(options.autoRun);
    this.tap = options.tap !== false;
    this.options = options.runOptions || {};
    this.testNamePatterns = this.options.testNamePatterns ?? [];
    this.testSkipPatterns = this.options.testSkipPatterns ?? [];
    this.root = makeSuite('<root>', null, {});
    this.root.testId = 1;
    this.root.context = new TestContext('<root>', null, this.root, this);
    this.rootIndex = 0;
    this.rootBeforeRan = false;
    this.rootAfterRan = false;
    this.drainScheduled = false;
    this.draining = false;
    this.testCount = 0;
    this.suiteCount = 0;
    this.passCount = 0;
    this.failCount = 0;
    this.skippedCount = 0;
    this.todoCount = 0;
    this.runFailed = false;
    this.idCounter = 1;
    this.entryFile = options.entryFile ??
      (typeof process !== 'undefined' && process.argv[1] ? process.argv[1] : undefined);
    this.stream = options.stream || null;
    this.formatter = options.formatter || null;
    this.output = options.output || 'stdout';
    this._snapshotManager = null;
  }

  get snapshotManager() {
    if (this._snapshotManager === null) {
      this._snapshotManager = new SnapshotManager(
        updateSnapshotsEnabled(this.options),
      );
    }
    return this._snapshotManager;
  }

  counts() {
    return {
      tests: this.testCount,
      suites: this.suiteCount,
      passed: this.passCount,
      failed: this.failCount,
      cancelled: 0,
      skipped: this.skippedCount,
      todo: this.todoCount,
      topLevel: this.root.children.length,
    };
  }

  write(depth, text) {
    if (this.tap) console.log(`${'  '.repeat(depth)}${text}`);
  }

  writeOutput(text) {
    writeToDestination(this.output, text);
  }

  formatterStart() {
    if (this.formatter) {
      const start = this.formatter.start?.();
      if (start) this.writeOutput(start);
    }
  }

  emit(type, data) {
    if (this.stream) this.stream._emitEvent(type, data);
    if (this.formatter) {
      const chunk = this.formatter.handle(type, data);
      if (chunk) this.writeOutput(chunk);
    }
  }

  diagnostic(message, depth = 0, level = 'info') {
    if (this.tap) console.log(`# ${String(message)}`);
    this.emit('test:diagnostic', {
      nesting: depth,
      message: String(message),
      level,
    });
  }

  log(depth, message, data) {
    if (this.tap) console.log(`# ${message}`);
    this.emit('test:log', {
      name: undefined,
      nesting: depth,
      message,
      data,
    });
  }

  queue() {
    queueRun(this);
  }

  async execute() {
    if (this.draining) return;
    this.draining = true;
    const started = now();
    // Ported from Deno's TAP runner keep-alive: the runner itself keeps the
    // event loop alive while tests await promises or unref'd timers.
    const keepAlive = realSetInterval(() => {}, 1 << 30);
    const activeStore = {
      runner: this,
      suite: this.root,
      test: this.root.context,
      suites: [this.root],
      tests: [],
    };
    let rootError;
    try {
      if (!this.rootBeforeRan) {
        this.rootBeforeRan = true;
        this.write(0, 'TAP version 13');
        this.formatterStart();
        try {
          await runHookList(this.root.before, this.root.context, activeStore);
        } catch (error) {
          rootError = error;
        }
      }
      if (!rootError) {
        const rootLimit = concurrencyLimit(this.root.options.concurrency);
        if (rootLimit > 1) {
          const startIndex = this.rootIndex;
          const entries = this.root.children.slice(startIndex);
          this.rootIndex = this.root.children.length;
          await runChildren(
            this,
            this.root,
            entries,
            [this.root],
            [],
            undefined,
          );
        } else {
          while (this.rootIndex < this.root.children.length) {
            const entry = this.root.children[this.rootIndex];
            this.rootIndex++;
            const only = this.root.children.some((child) => child.options.only);
            await runEntry(
              this,
              entry,
              this.rootIndex,
              [this.root],
              [],
              only && !entry.options.only,
            );
          }
        }
      }
      if (!this.rootAfterRan) {
        this.rootAfterRan = true;
        try {
          await runHookList(this.root.after, this.root.context, activeStore);
        } catch (error) {
          rootError ||= error;
        }
      }
    } finally {
      this.draining = false;
    }

    if (rootError) {
      this.runFailed = true;
      this.write(0, '# root hook failed');
      writeError(this, 0, rootError);
      this.emit('test:diagnostic', {
        nesting: 0,
        message: `root hook failed: ${unwrapError(rootError)?.message || rootError}`,
        level: 'error',
      });
    }
    if (this._snapshotManager !== null) {
      try {
        this._snapshotManager.writeSnapshotFiles();
      } catch (error) {
        this.runFailed = true;
        this.emit('test:diagnostic', {
          nesting: 0,
          message: `Cannot write snapshot file: ${unwrapError(error)?.message || error}`,
          level: 'error',
        });
      }
    }
    const counts = this.counts();
    const duration = Math.max(0, now() - started);
    this.write(0, `1..${this.root.children.length}`);
    this.write(0, `# tests ${this.testCount}`);
    this.write(0, `# suites ${this.suiteCount}`);
    this.write(0, `# pass ${this.passCount}`);
    this.write(0, `# fail ${this.failCount}`);
    this.write(0, `# skipped ${this.skippedCount}`);
    this.write(0, `# todo ${this.todoCount}`);

    this.emit('test:plan', { nesting: 0, count: this.root.children.length });
    this.emit('test:diagnostic', { nesting: 0, message: `tests ${this.testCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `suites ${this.suiteCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `pass ${this.passCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `fail ${this.failCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: 'cancelled 0', level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `skipped ${this.skippedCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `todo ${this.todoCount}`, level: 'info' });
    this.emit('test:diagnostic', { nesting: 0, message: `duration_ms ${duration}`, level: 'info' });
    this.emit('test:summary', {
      success: !this.runFailed,
      counts,
      duration_ms: duration,
      file: this.entryFile,
    });
    if (this.formatter) {
      const tail = this.formatter.flush();
      if (tail) this.writeOutput(tail);
    }
    if (this.runFailed && this.autoRun) globalThis.process.exitCode = 1;
    if (this.autoRun && this.rootIndex < this.root.children.length) this.queue();
    realClearInterval(keepAlive);
  }
}

class DefaultRunner extends Runner {
  constructor(options) {
    super(options);
    this.autoRun = true;
    this.root.options = {};
  }
}

let defaultRunner;

function addTest(name, options, fn, overrides) {
  const prepared = normalize(name, options, fn, overrides);
  const current = store();
  const runner = currentRunner();
  if (current.test) {
    return current.test.test(prepared.name, prepared.options, prepared.fn);
  }
  const parent = current.suite || runner.root;
  const entry = makeTest(prepared.name, prepared.fn, prepared.options, parent);
  parent.children.push(entry);
  queueRun(runner);
  return parent === runner.root ? entry.promise : Promise.resolve();
}

function addSuite(name, options, fn, overrides) {
  const prepared = normalize(name, options, fn, overrides);
  const current = store();
  const runner = currentRunner();
  if (current.test) {
    return current.test.test(prepared.name, prepared.options, async (context) => {
      const entry = makeSuite(prepared.name, context, prepared.options);
      entry.context = context;
      const nestedStore = {
        ...store(),
        runner,
        suite: entry,
        test: undefined,
      };
      await contexts.run(nestedStore, () => prepared.fn(context));
      const suites = [...(current.suites || []), entry];
      for (let i = 0; i < entry.children.length; i++) {
        await runEntry(runner, entry.children[i], i + 1, suites, current.tests || []);
      }
    });
  }

  const parent = current.suite || runner.root;
  const entry = makeSuite(prepared.name, parent, prepared.options);
  entry.context = new TestContext(prepared.name, parentContext(parent), entry, runner);
  parent.children.push(entry);
  queueRun(runner);

  const suites = [...(current.suites || (parent === runner.root ? [runner.root] : [])), entry];
  try {
    entry.body = contexts.run(
      { ...current, runner, suite: entry, test: undefined, suites },
      () => prepared.fn(entry.context),
    );
  } catch (error) {
    entry.bodyError = error;
  }
  return parent === runner.root ? entry.promise : Promise.resolve();
}

// Adapted from Node lib/internal/test_runner/runner.js run() and
// lib/internal/test_runner/tests_stream.js. Thinpack has no --test CLI or
// per-file child process isolation, so files are imported in-process.
function run() {
  const options = arguments[0] === undefined ? {} : arguments[0];
  validateObject(options, 'options');
  if (options.files !== undefined) {
    validateArray(options.files, 'options.files');
    for (let i = 0; i < options.files.length; i++) {
      validateString(options.files[i], `options.files[${i}]`);
    }
  }
  if (options.timeout !== undefined) {
    validateNumber(options.timeout, 'options.timeout', 0, TIMEOUT_MAX);
  }
  if (options.concurrency !== undefined &&
      typeof options.concurrency !== 'boolean' &&
      typeof options.concurrency !== 'number') {
    throw new codes.ERR_INVALID_ARG_TYPE('options.concurrency', ['boolean', 'number'], options.concurrency);
  }
  if (options.signal !== undefined) validateAbortSignal(options.signal, 'options.signal');
  if (options.cwd !== undefined) validateString(options.cwd, 'options.cwd');
  if (options.globalSetupPath !== undefined) {
    const setupPath = options.globalSetupPath;
    if (typeof setupPath !== 'string' && !(setupPath instanceof URL) &&
        !(typeof Buffer !== 'undefined' && Buffer.isBuffer(setupPath))) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        'options.globalSetupPath',
        ['string', 'Buffer', 'URL'],
        setupPath,
      );
    }
  }
  const testNamePatterns = options.testNamePatterns !== undefined
    ? normalizePatterns(options.testNamePatterns, 'options.testNamePatterns')
    : readFlagPatterns('--test-name-pattern');
  const testSkipPatterns = options.testSkipPatterns !== undefined
    ? normalizePatterns(options.testSkipPatterns, 'options.testSkipPatterns')
    : readFlagPatterns('--test-skip-pattern');
  let formatter = null;
  if (options.reporter !== undefined) {
    if (typeof options.reporter !== 'string') {
      throw new codes.ERR_INVALID_ARG_TYPE('options.reporter', 'string', options.reporter);
    }
    formatter = _createFormatter(options.reporter);
  }
  const stream = new TestsStream();
  const runner = new Runner({
    autoRun: false,
    tap: false,
    stream,
    formatter,
    output: options.reporterDestination ?? options.destination ?? 'stdout',
    entryFile: options.files?.[0],
    runOptions: {
      timeout: options.timeout,
      concurrency: options.concurrency,
      updateSnapshots: options.updateSnapshots,
      signal: options.signal,
      testNamePatterns,
      testSkipPatterns,
    },
  });
  runner.root.options.concurrency = options.concurrency;
  realSetTimeout(() => { executeRun(runner, options, stream); }, 0);
  return stream;
}

async function executeRun(runner, options, stream) {
  const files = options.files ?? [];
  const cwd = options.cwd ?? process.cwd();
  // Match Node's isolation:'none' runner: absolute paths are passed through
  // unchanged and relative paths resolve against cwd. Thinpack payload paths
  // are POSIX `/__thinpack__/...` paths on every platform, including Windows, where
  // path.resolve would otherwise prepend the current drive letter.
  const resolveFile = (file) => isAbsolute(file) ? file : resolve(cwd, file);
  if (files.length > 0) runner.entryFile = resolveFile(files[0]);
  let globalTeardown;
  let globalSetupDone = false;
  try {
    if (options.signal?.aborted) {
      await runner.execute();
      return;
    }
    if (options.globalSetupPath !== undefined) {
      const setupUrl = resolveModuleUrl(options.globalSetupPath, resolveFile);
      const setupModule = await import(setupUrl);
      const globalSetup =
        setupModule && Object.hasOwn(setupModule, 'globalSetup')
          ? setupModule.globalSetup
          : setupModule?.default?.globalSetup;
      globalTeardown =
        setupModule && Object.hasOwn(setupModule, 'globalTeardown')
          ? setupModule.globalTeardown
          : setupModule?.default?.globalTeardown;
      if (globalSetup !== undefined) validateFunction(globalSetup, 'globalSetup');
      if (globalTeardown !== undefined) validateFunction(globalTeardown, 'globalTeardown');
      if (globalSetup !== undefined) await globalSetup();
      globalSetupDone = true;
    }
    for (let index = 0; index < files.length; index++) {
      const resolved = resolveFile(files[index]);
      const before = runner.root.children.length;
      const previousLoadRunner = activeLoadRunner;
      activeLoadRunner = runner;
      try {
        await contexts.run({
          runner,
          suite: runner.root,
          test: undefined,
          suites: [runner.root],
          tests: [],
        }, async () => {
          const url = pathToFileURL(resolved).href;
          await import(url);
        });
      } catch (error) {
        const entry = makeTest(resolved, () => { throw error; }, {}, runner.root);
        runner.root.children.push(entry);
      } finally {
        activeLoadRunner = previousLoadRunner;
      }
      if (runner.root.children.length === before) {
        const entry = makeTest(resolved, () => {}, {}, runner.root);
        runner.root.children.push(entry);
      }
    }
    await runner.execute();
  } catch (error) {
    runner.runFailed = true;
    runner.emit('test:diagnostic', {
      nesting: 0,
      message: String(error?.message || error),
      level: 'error',
    });
  } finally {
    if (globalSetupDone && globalTeardown !== undefined) {
      try {
        await globalTeardown();
      } catch (error) {
        runner.runFailed = true;
        runner.emit('test:diagnostic', {
          nesting: 0,
          message: String(error?.message || error),
          level: 'error',
        });
      }
    }
    if (runner.formatter) {
      const tail = runner.formatter.flush();
      if (tail) runner.writeOutput(tail);
    }
    stream.end();
  }
}

function registerHook(kind, fn) {
  requireFunction(fn, kind);
  const runner = currentRunner();
  const current = store();
  if (current.test) current.test[kind](fn);
  else (current.suite || runner.root)[kind].push(fn);
  queueRun(runner);
}

function before(fn) { registerHook('before', fn); }
function after(fn) { registerHook('after', fn); }
function beforeEach(fn) { registerHook('beforeEach', fn); }
function afterEach(fn) { registerHook('afterEach', fn); }
function test(name, options, fn, overrides) { return addTest(name, options, fn, overrides); }
function suite(name, options, fn, overrides) { return addSuite(name, options, fn, overrides); }

function getTestContext() {
  const current = store();
  return current.test || current.suite?.context;
}

function variant(registration, option, value) {
  return (name, options, fn) => registration(name, options, fn, { [option]: value });
}

test.skip = variant(test, 'skip', true);
test.todo = variant(test, 'todo', true);
test.only = variant(test, 'only', true);
test.expectFailure = variant(test, 'expectFailure', true);
suite.skip = variant(suite, 'skip', true);
suite.todo = variant(suite, 'todo', true);
suite.only = variant(suite, 'only', true);
test.test = test;
test.it = test;
test.describe = suite;
test.suite = suite;

const mock = new MockTracker();
const snapshot = {
  setDefaultSnapshotSerializers,
  setResolveSnapshotPath,
};

const defaultSelection = readReporterSelection();
let defaultFormatter = null;
if (defaultSelection.reporter !== 'tap') {
  try {
    defaultFormatter = _createFormatter(defaultSelection.reporter);
  } catch {
    defaultFormatter = null;
  }
}
defaultRunner = new DefaultRunner({
  autoRun: true,
  tap: defaultFormatter === null,
  formatter: defaultFormatter,
  output: defaultSelection.destination,
  runOptions: {
    testNamePatterns: readFlagPatterns('--test-name-pattern'),
    testSkipPatterns: readFlagPatterns('--test-skip-pattern'),
  },
});

function handleProcessError(error) {
  const current = store();
  const context = current.test ||
    (activeTestContexts.length > 0
      ? activeTestContexts[activeTestContexts.length - 1]
      : undefined);
  if (context && context._runner) {
    context._recordAsyncError(error);
    return;
  }
  const runner = current.runner || defaultRunner;
  if (runner && runner.draining) {
    runner.runFailed = true;
    runner.diagnostic(
      `Error: ${error?.message || error}`,
      0,
      'error',
    );
    if (runner.autoRun) globalThis.process.exitCode = 1;
    return;
  }
  console.error(error?.stack || error);
  globalThis.process.exitCode = 1;
}

let processErrorHandlersInstalled = false;
function installProcessErrorHandlers() {
  if (processErrorHandlersInstalled) return;
  if (typeof process === 'undefined' || typeof process.on !== 'function') return;
  processErrorHandlersInstalled = true;
  process.on('uncaughtException', handleProcessError);
  process.on('unhandledRejection', handleProcessError);
}

installProcessErrorHandlers();

module.exports = {
  TestContext,
  after,
  afterEach,
  before,
  beforeEach,
  describe: suite,
  getTestContext,
  it: test,
  mock,
  run,
  snapshot,
  suite,
  test,
  assert: { register: registerAssertion },
};
