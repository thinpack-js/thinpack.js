'use strict';

const assert = require('node:assert/strict');

assert.equal(typeof EventSource, 'function');
assert.equal(EventSource.CONNECTING, 0);
assert.equal(EventSource.OPEN, 1);
assert.equal(EventSource.CLOSED, 2);
assert.throws(() => new EventSource('http://127.0.0.1/'), {
  code: 'ERR_NOT_IMPLEMENTED',
  name: 'Error',
});
