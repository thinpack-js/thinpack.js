'use strict';

const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

for (const filename of ['worker.js', '', '.', '..', 'data:text/javascript,1']) {
  assert.throws(
    () => new Worker(filename),
    { name: 'TypeError', code: 'ERR_WORKER_PATH' },
  );
}

assert.throws(
  () => new Worker(new URL('https://example.com/worker.js')),
  { name: 'TypeError', code: 'ERR_INVALID_URL_SCHEME' },
);

console.log('worker path validation ok');
