'use strict';

const assert = require('node:assert/strict');
const {
  Worker,
  getEnvironmentData,
  markAsUncloneable,
  setEnvironmentData,
} = require('node:worker_threads');

setEnvironmentData('thinpack-env', { value: 1, list: [1, 2] });
setEnvironmentData(42, 'number-key');
setEnvironmentData('deleted', 'gone');
setEnvironmentData('deleted', undefined);

assert.equal(getEnvironmentData('deleted'), undefined);
assert.equal(getEnvironmentData('missing'), undefined);
const shared = { value: 1 };
setEnvironmentData('shared', shared);
assert.equal(getEnvironmentData('shared'), shared);

const worker = new Worker(`
  const assert = require('node:assert/strict');
  const {
    Worker,
    getEnvironmentData,
    parentPort,
    setEnvironmentData,
  } = require('node:worker_threads');

  const first = getEnvironmentData('thinpack-env');
  assert.deepEqual(first, { value: 1, list: [1, 2] });
  assert.equal(getEnvironmentData(42), 'number-key');
  assert.equal(getEnvironmentData('deleted'), undefined);
  assert.equal(getEnvironmentData('missing'), undefined);
  assert.equal(getEnvironmentData('shared').value, 1);
  assert.equal(getEnvironmentData('thinpack-env'), first);

  first.list.push(3);
  assert.deepEqual(getEnvironmentData('thinpack-env'), { value: 1, list: [1, 2, 3] });
  setEnvironmentData('worker-only', 'from-worker');

  const nested = new Worker(\`
    const { parentPort, getEnvironmentData } = require('node:worker_threads');
    parentPort.postMessage({
      env: getEnvironmentData('thinpack-env'),
      shared: getEnvironmentData('shared'),
      workerOnly: getEnvironmentData('worker-only'),
      deleted: getEnvironmentData('deleted'),
    });
  \`, { eval: true });
  nested.once('error', (error) => { throw error; });
  nested.once('message', (message) => {
    parentPort.postMessage(message);
  });
`, { eval: true });

// The worker receives the environment snapshot taken by its constructor.
setEnvironmentData('thinpack-env', { changed: true });
setEnvironmentData('shared', { value: 2 });

worker.once('message', async (message) => {
  try {
    assert.deepEqual(message, {
      env: { value: 1, list: [1, 2, 3] },
      shared: { value: 1 },
      workerOnly: 'from-worker',
      deleted: undefined,
    });
    assert.deepEqual(getEnvironmentData('thinpack-env'), { changed: true });

    const marked = {};
    markAsUncloneable(marked);
    setEnvironmentData('marked', marked);
    assert.throws(
      () => new Worker('1', { eval: true }),
      { name: 'DataCloneError', code: 25 },
    );
    setEnvironmentData('marked', undefined);
    console.log('worker environment data ok');
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  }
});
worker.once('error', (error) => {
  console.error(error);
  process.exitCode = 1;
});
