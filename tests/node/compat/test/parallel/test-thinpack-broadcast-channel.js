'use strict';

// BroadcastChannel is exported from worker_threads, exposed as a global, and
// delivers structured-cloned messages within and across workers.
const assert = require('node:assert/strict');
const {
  BroadcastChannel,
  Worker,
} = require('node:worker_threads');

assert.equal(typeof BroadcastChannel, 'function');
assert.equal(globalThis.BroadcastChannel, BroadcastChannel);
assert.ok(BroadcastChannel.prototype instanceof EventTarget);
const onmessage = Object.getOwnPropertyDescriptor(
  BroadcastChannel.prototype,
  'onmessage',
);
assert.equal(typeof onmessage.get, 'function');
assert.equal(typeof onmessage.set, 'function');

assert.throws(() => new BroadcastChannel(), { code: 'ERR_MISSING_ARGS' });

const delayed = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

(async () => {
  const first = new BroadcastChannel('broadcast-test');
  const second = new BroadcastChannel('broadcast-test');
  const other = new BroadcastChannel('broadcast-other');
  assert.equal(first.name, 'broadcast-test');
  assert.equal(Object.prototype.toString.call(first), '[object BroadcastChannel]');
  assert.equal(first.unref(), first);
  assert.equal(first.ref(), first);
  assert.throws(() => first.postMessage(), { code: 'ERR_MISSING_ARGS' });

  const received = [];
  const otherReceived = [];
  first.onmessage = () => received.push('self');
  second.onmessage = (event) => received.push(event.data);
  other.onmessage = (event) => otherReceived.push(event.data);

  const payload = { nested: [1, 'two'] };
  first.postMessage(payload);
  payload.nested.push('mutated');
  await delayed(20);
  assert.deepEqual(received, [{ nested: [1, 'two'] }]);
  assert.deepEqual(otherReceived, []);

  assert.throws(() => first.postMessage(Symbol('no')), {
    name: 'DataCloneError',
    code: 25,
  });

  first.close();
  first.close();
  assert.throws(() => first.postMessage(1), {
    name: 'InvalidStateError',
    code: 11,
  });
  second.close();
  other.close();

  // Cross-thread delivery through the worker messaging layer.
  const main = new BroadcastChannel('broadcast-worker');
  main.unref();
  const worker = new Worker(`
    const { BroadcastChannel, parentPort } = require('node:worker_threads');
    const channel = new BroadcastChannel('broadcast-worker');
    channel.onmessage = (event) => {
      parentPort.postMessage({ echo: event.data });
      channel.close();
    };
    parentPort.postMessage('ready');
  `, { eval: true });
  const workerReply = new Promise((resolve, reject) => {
    worker.once('error', reject);
    worker.once('exit', (code) => {
      if (code !== 0) reject(new Error('worker exited with ' + code));
    });
    worker.on('message', (message) => {
      if (message === 'ready') {
        main.postMessage({ ping: 7 });
      } else {
        resolve(message);
      }
    });
  });
  assert.deepEqual(await workerReply, { echo: { ping: 7 } });
  await worker.terminate();
  main.close();
  console.log('broadcast channel ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
