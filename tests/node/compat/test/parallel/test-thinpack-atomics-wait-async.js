'use strict';

// QuickJS lacks Atomics.waitAsync; the runtime provides a polling fallback so
// worker pools that park on shared memory (for example npkill) do not crash.

const assert = require('node:assert/strict');

const view = new Int32Array(new SharedArrayBuffer(16));
assert.deepEqual(Atomics.waitAsync(view, 0, 1, 0), { async: false, value: 'not-equal' });
assert.deepEqual(Atomics.waitAsync(view, 0, 0, 0), { async: false, value: 'timed-out' });
assert.throws(() => Atomics.waitAsync(new Int32Array(4), 0, 0), TypeError);

(async () => {
  const waiting = Atomics.waitAsync(view, 0, 0, 1000);
  assert.equal(waiting.async, true);
  setTimeout(() => {
    Atomics.store(view, 0, 1);
    Atomics.notify(view, 0);
  }, 10);
  assert.equal(await waiting.value, 'ok');
  // Node's waitAsync promise does not ref the event loop, so keep a timer alive
  // while awaiting the timeout result.
  const keepAlive = setTimeout(() => {}, 100);
  const timedOut = Atomics.waitAsync(view, 0, 1, 10);
  assert.equal(timedOut.async, true);
  assert.equal(await timedOut.value, 'timed-out');
  clearTimeout(keepAlive);
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
