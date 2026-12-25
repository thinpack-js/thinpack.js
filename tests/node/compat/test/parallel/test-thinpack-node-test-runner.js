'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  describe,
  it,
  mock,
  run,
  snapshot,
  test,
} = require('node:test');
const { dot, spec, tap } = require('node:test/reporters');

function tempDirectory() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-node-test-'));
}

function writeFixture(directory, name, source) {
  const file = path.join(directory, name);
  fs.writeFileSync(file, source, 'utf8');
  return file;
}

test('virtual /__thinpack__ paths round-trip through file URLs', () => {
  const { pathToFileURL, fileURLToPath } = require('node:url');
  const url = pathToFileURL('/__thinpack__/child.cjs');
  assert.strictEqual(url.href, 'file:///__thinpack__/child.cjs');
  assert.strictEqual(fileURLToPath(url), '/__thinpack__/child.cjs');
  assert.strictEqual(
    pathToFileURL('/__thinpack__/foo/../child.cjs').href,
    'file:///__thinpack__/child.cjs',
  );
});

test('test context exposes assertions, plan, waitFor and setTimeout', async (t) => {
  t.plan(4);
  t.assert.ok(true);
  t.assert.deepStrictEqual({ a: [1, 2] }, { a: [1, 2] });
  const waited = await t.waitFor(() => {
    return 'ready';
  }, { interval: 1, timeout: 1000 });
  t.assert.strictEqual(waited, 'ready');
  const fired = await new Promise((resolve) => {
    t.setTimeout(() => resolve(true), 1);
  });
  t.assert.strictEqual(fired, true);
});

test('test context plan validation', (t) => {
  t.assert.throws(() => t.plan('one'), { code: 'ERR_INVALID_ARG_TYPE' });
  t.assert.throws(() => t.plan(1, null), { code: 'ERR_INVALID_ARG_TYPE' });
  t.assert.throws(() => t.waitFor(5), { code: 'ERR_INVALID_ARG_TYPE' });
});

test('mock assertions validate mock functions', (t) => {
  const fn = t.mock.fn((value) => value + 1);
  assert.strictEqual(fn(4), 5);
  assert.strictEqual(fn.mock.callCount(), 1);
  t.assert.called(fn);
  t.assert.callCount(fn, 1);
  t.assert.nthCalledWith(fn, 1, 4);
  t.assert.lastCalledWith(fn, 4);
  t.assert.throws(() => t.assert.called(() => {}), {
    code: 'ERR_INVALID_ARG_TYPE',
  });
});

test('mock trackers support getters, setters, properties and timers', (t) => {
  const subject = {
    value: 1,
    get doubled() { return this.value * 2; },
    set doubled(next) { this.value = next; },
    label: 'real',
  };
  const getter = t.mock.getter(subject, 'doubled');
  assert.strictEqual(subject.doubled, 2);
  assert.strictEqual(getter.mock.callCount(), 1);
  getter.mock.restore();

  const setter = t.mock.setter(subject, 'doubled');
  subject.doubled = 5;
  assert.strictEqual(subject.value, 5);
  assert.strictEqual(setter.mock.callCount(), 1);
  setter.mock.restore();

  const property = t.mock.property(subject, 'label', 'mocked');
  assert.strictEqual(subject.label, 'mocked');
  subject.label = 'next';
  assert.strictEqual(subject.label, 'next');
  assert.strictEqual(property.mock.accessCount(), 3);
  property.mock.restore();
  assert.strictEqual(subject.label, 'real');

  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'setImmediate', 'Date'] });
  const order = [];
  setTimeout(() => order.push('timeout'), 100);
  const interval = setInterval(() => order.push('interval'), 50);
  setImmediate(() => order.push('immediate'));
  t.mock.timers.tick(0);
  assert.deepStrictEqual(order, ['immediate']);
  t.mock.timers.tick(50);
  assert.deepStrictEqual(order, ['immediate', 'interval']);
  t.mock.timers.tick(50);
  assert.deepStrictEqual(order, ['immediate', 'interval', 'timeout', 'interval']);
  clearInterval(interval);
  assert.strictEqual(Date.now(), 100);
  t.mock.timers.reset();
});

describe('suite concurrency', { concurrency: true }, () => {
  let firstFinished = false;
  it('starts the first child', async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
    firstFinished = true;
  });
  it('starts the second child concurrently', () => {
    assert.strictEqual(firstFinished, false);
  });
});

test('run() returns a TestsStream with structured events and reporters', async () => {
  const directory = tempDirectory();
  try {
    const passing = writeFixture(directory, 'passing.cjs', `
      const { test } = require('node:test');
      test('passes', (t) => { t.assert.ok(true); });
    `);
    const failing = writeFixture(directory, 'failing.cjs', `
      const { test } = require('node:test');
      test('fails', () => { throw new Error('boom'); });
    `);

    const events = [];
    const passEvents = [];
    const failEvents = [];
    const diagnostics = [];
    const stream = run({ files: [passing, failing] });
    stream.on('test:pass', (data) => passEvents.push(data));
    stream.on('test:fail', (data) => failEvents.push(data));
    stream.on('test:diagnostic', (data) => diagnostics.push(data));
    for await (const event of stream) events.push(event);

    assert.ok(events.some((event) => event.type === 'test:summary'));
    assert.strictEqual(passEvents.length, 1);
    assert.strictEqual(passEvents[0].name, 'passes');
    assert.strictEqual(failEvents.length, 1);
    assert.strictEqual(failEvents[0].name, 'fails');
    assert.strictEqual(failEvents[0].details.error.failureType, 'testCodeFailure');
    assert.ok(diagnostics.some((event) => event.level === 'info'));

    const missingFails = [];
    const missing = run({ files: [path.join(directory, 'missing.cjs')] });
    missing.on('test:fail', (data) => missingFails.push(data));
    for await (const _ of missing) {}
    assert.strictEqual(missingFails.length, 1);

    let emptyEvents = 0;
    for await (const event of run({ files: [] })) {
      assert.notStrictEqual(event.type, 'test:pass');
      assert.notStrictEqual(event.type, 'test:fail');
      emptyEvents++;
    }
    assert.ok(emptyEvents > 0);

    const tapFile = writeFixture(directory, 'reporter-tap.cjs', `
      const { test } = require('node:test');
      test('tap pass', () => {});
    `);
    const tapChunks = await run({ files: [tapFile] }).compose(tap).toArray();
    const tapOutput = tapChunks.map((chunk) => chunk.toString()).join('');
    assert.match(tapOutput, /^TAP version 13\n/);
    assert.match(tapOutput, /ok 1 - tap pass/);

    const specFile = writeFixture(directory, 'reporter-spec.cjs', `
      const { test } = require('node:test');
      test('spec fail', () => { throw new Error('spec boom'); });
    `);
    const specChunks = await run({ files: [specFile] }).compose(spec()).toArray();
    const specOutput = specChunks.map((chunk) => chunk.toString()).join('');
    assert.match(specOutput, /✖ spec fail/);
    assert.match(specOutput, /failing tests:/);
    assert.match(specOutput, /ℹ tests 1/);

    const dotFile = writeFixture(directory, 'reporter-dot.cjs', `
      const { test } = require('node:test');
      test('dot pass', () => {});
    `);
    const dotChunks = await run({ files: [dotFile] }).compose(dot).toArray();
    const dotOutput = dotChunks.map((chunk) => chunk.toString()).join('');
    assert.match(dotOutput, /\.\n/);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('run() honors timeout and plan failures', async () => {
  const directory = tempDirectory();
  try {
    const timeoutFile = writeFixture(directory, 'timeout.cjs', `
      const { test } = require('node:test');
      test('hangs', { timeout: 20 }, () => new Promise(() => {}));
    `);
    const timeoutFails = [];
    const timeoutStream = run({ files: [timeoutFile] });
    timeoutStream.on('test:fail', (data) => timeoutFails.push(data));
    for await (const _ of timeoutStream) {}
    assert.ok(timeoutFails.some((event) =>
      event.details.error.failureType === 'testTimeoutFailure'));

    const planFile = writeFixture(directory, 'plan.cjs', `
      const { test } = require('node:test');
      test('too few assertions', (t) => { t.plan(2); t.assert.ok(true); });
    `);
    const planFails = [];
    const planStream = run({ files: [planFile] });
    planStream.on('test:fail', (data) => planFails.push(data));
    for await (const _ of planStream) {}
    assert.ok(planFails.some((event) => {
      const error = event.details.error;
      return /plan expected 2 assertions but received 1/.test(
        `${error.message} ${error.cause?.message ?? ''}`,
      );
    }));

    const suiteTimeoutFile = writeFixture(directory, 'suite-timeout.cjs', `
      const { describe, it } = require('node:test');
      describe('slow suite', { timeout: 20 }, () => {
        it('inherits timeout', () => new Promise(() => {}));
      });
    `);
    const suiteFails = [];
    const suiteStream = run({ files: [suiteTimeoutFile] });
    suiteStream.on('test:fail', (data) => suiteFails.push(data));
    for await (const _ of suiteStream) {}
    assert.ok(suiteFails.some((event) =>
      event.details.error.failureType === 'testTimeoutFailure'));
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('snapshot and fileSnapshot assertions support update and read modes', async () => {
  const directory = tempDirectory();
  const snapshotPath = path.join(directory, 'snapshots.js');
  const fileSnapshotPath = path.join(directory, 'file.snap');
  const defaultResolver = (testPath) => `${testPath}.snapshot`;
  snapshot.setResolveSnapshotPath(() => snapshotPath);
  try {
    const updateFile = writeFixture(directory, 'snapshot-update.cjs', `
      const { test } = require('node:test');
      test('snapshot', (t) => {
        t.assert.snapshot({ answer: 42 });
        t.assert.fileSnapshot({ answer: 42 }, ${JSON.stringify(fileSnapshotPath)});
      });
    `);
    const updateFailures = [];
    const updateStream = run({ files: [updateFile], updateSnapshots: true });
    updateStream.on('test:fail', (data) => updateFailures.push(data));
    for await (const _ of updateStream) {}
    assert.strictEqual(updateFailures.length, 0);
    assert.ok(fs.existsSync(snapshotPath));
    assert.ok(fs.existsSync(fileSnapshotPath));

    const readFile = writeFixture(directory, 'snapshot-read.cjs', `
      const { test } = require('node:test');
      test('snapshot', (t) => {
        t.assert.snapshot({ answer: 42 });
        t.assert.fileSnapshot({ answer: 42 }, ${JSON.stringify(fileSnapshotPath)});
      });
    `);
    const readFailures = [];
    const readStream = run({ files: [readFile] });
    readStream.on('test:fail', (data) => readFailures.push(data));
    for await (const _ of readStream) {}
    assert.strictEqual(readFailures.length, 0);

    const mismatchFile = writeFixture(directory, 'snapshot-mismatch.cjs', `
      const { test } = require('node:test');
      test('snapshot', (t) => {
        t.assert.snapshot({ answer: 7 });
      });
    `);
    const mismatchFailures = [];
    const mismatchStream = run({ files: [mismatchFile] });
    mismatchStream.on('test:fail', (data) => mismatchFailures.push(data));
    for await (const _ of mismatchStream) {}
    assert.ok(mismatchFailures.length >= 1);
  } finally {
    snapshot.setResolveSnapshotPath(defaultResolver);
    fs.rmSync(directory, { recursive: true, force: true });
  }
});
