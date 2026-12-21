'use strict';

const assert = require('node:assert/strict');
const {
  MessageChannel,
  Worker,
  isMarkedAsUntransferable,
  markAsUncloneable,
  markAsUntransferable,
} = require('node:worker_threads');

const dataCloneError = { name: 'DataCloneError', code: 25 };

for (const value of [null, undefined, 1, 'text', true, Symbol('value')]) {
  assert.equal(markAsUncloneable(value), undefined);
}

const marked = {};
markAsUncloneable(marked);

assert.throws(() => structuredClone(marked), dataCloneError);
assert.throws(() => structuredClone({ nested: [marked] }), dataCloneError);

const { port1, port2 } = new MessageChannel();
assert.throws(() => port1.postMessage(marked), dataCloneError);
assert.throws(() => port1.postMessage({ nested: marked }), dataCloneError);
assert.throws(() => port1.postMessage({}, [marked]), dataCloneError);
assert.throws(() => port1.postMessage(1, [{}]), dataCloneError);

// Node ignores markAsUncloneable for built-in cloneable values.
const markedArray = [1, 2];
markAsUncloneable(markedArray);
assert.deepEqual(structuredClone(markedArray), [1, 2]);
const markedBuffer = new ArrayBuffer(4);
new Uint8Array(markedBuffer).set([1, 2, 3, 4]);
markAsUncloneable(markedBuffer);
assert.deepEqual(new Uint8Array(structuredClone(markedBuffer)), new Uint8Array([1, 2, 3, 4]));
assert.equal(port1.postMessage(markedBuffer, [markedBuffer]), undefined);
assert.equal(markedBuffer.byteLength, 0);

const untransferable = new ArrayBuffer(4);
markAsUntransferable(untransferable);
assert.equal(isMarkedAsUntransferable(untransferable), true);
assert.throws(
  () => port2.postMessage(1, [untransferable]),
  dataCloneError,
);

assert.throws(
  () => new Worker('1', { eval: true, workerData: marked }),
  dataCloneError,
);

(async () => {
  const worker = new Worker(`
    const { parentPort } = require('node:worker_threads');
    parentPort.on('message', () => {});
  `, { eval: true });
  assert.throws(() => worker.postMessage(marked), dataCloneError);
  assert.throws(() => worker.postMessage({}, [marked]), dataCloneError);
  await worker.terminate();
  port1.close();
  port2.close();
  console.log('worker uncloneable ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
