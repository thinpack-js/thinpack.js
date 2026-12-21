'use strict';

const assert = require('node:assert/strict');
const { kHandle } = require('node:thinpack/internal/blob');

(async () => {
  const blob = new Blob(['hello ', 'world']);
  assert.equal(blob.size, 11);
  assert.equal(await blob.text(), 'hello world');
  assert.equal(await blob.slice(1, 5).text(), 'ello');
  assert.equal(new TextDecoder().decode(await blob.bytes()), 'hello world');
  assert.equal(new TextDecoder().decode(await blob.arrayBuffer()), 'hello world');

  {
    const reader = blob.stream().getReader();
    const text = [];
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      text.push(new TextDecoder().decode(value));
    }
    assert.equal(text.join(''), 'hello world');
  }

  {
    const empty = new Blob([]);
    assert.equal(await empty.text(), '');
    assert.equal((await empty.arrayBuffer()).byteLength, 0);
  }

  {
    const reader = blob[kHandle].getReader();
    let wakeups = 0;
    reader.setWakeup(() => {
      wakeups += 1;
    });

    const statuses = [];
    const chunks = [];
    while (true) {
      const result = reader.pull((status, buffer) => {
        statuses.push(status);
        if (buffer !== undefined) chunks.push(new TextDecoder().decode(buffer));
      });
      if (result === 0) break;
      assert.equal(result, 1);
    }

    assert.deepEqual(statuses, [1, 1, 0]);
    assert.equal(chunks.join(''), 'hello world');
    // Memory-backed parts are always ready, so pull never blocks and the
    // wakeup callback is not needed, matching Node's reader.
    assert.equal(wakeups, 0);
    reader.setWakeup(undefined);
    assert.throws(() => reader.setWakeup(1), TypeError);
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
