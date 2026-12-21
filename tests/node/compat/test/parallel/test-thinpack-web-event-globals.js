'use strict';

const assert = require('node:assert/strict');

assert.equal(typeof MessageEvent, 'function');
assert.equal(typeof CloseEvent, 'function');
assert.equal(typeof ErrorEvent, 'function');
assert.equal(typeof EventSource, 'undefined');

{
  const event = new MessageEvent('message');
  assert.ok(event instanceof Event);
  assert.equal(event.type, 'message');
  assert.equal(event.data, null);
  assert.equal(event.origin, '');
  assert.equal(event.lastEventId, '');
  assert.equal(event.source, null);
  assert.deepEqual(event.ports, []);
  assert.ok(Object.isFrozen(event.ports));
  assert.equal(event.bubbles, false);
  assert.equal(event.cancelable, false);
  assert.equal(event.composed, false);
  assert.equal(Object.prototype.toString.call(event), '[object MessageEvent]');
  assert.equal(event.constructor, MessageEvent);
  assert.equal(MessageEvent.length, 1);
  assert.deepEqual(Object.keys(MessageEvent.prototype), [
    'data',
    'origin',
    'lastEventId',
    'source',
    'ports',
    'initMessageEvent',
  ]);
}

{
  const data = { value: 42 };
  const event = new MessageEvent('message', {
    data,
    origin: 'https://example.test',
    lastEventId: '7',
    bubbles: true,
    cancelable: true,
    composed: true,
  });
  assert.equal(event.data, data);
  assert.equal(event.origin, 'https://example.test');
  assert.equal(event.lastEventId, '7');
  assert.equal(event.bubbles, true);
  assert.equal(event.cancelable, true);
  assert.equal(event.composed, true);
  assert.equal(event.ports, event.ports);
  assert.ok(Object.isFrozen(event.ports));

  const initialized = event.initMessageEvent(
    'initialized',
    true,
    true,
    'payload',
    'https://origin.test',
    '3',
    null,
    [],
  );
  assert.ok(initialized instanceof MessageEvent);
  assert.equal(initialized.type, 'initialized');
  assert.equal(initialized.data, 'payload');
  assert.equal(initialized.origin, 'https://origin.test');
  assert.equal(initialized.lastEventId, '3');
  assert.equal(initialized.bubbles, true);
  assert.equal(initialized.cancelable, true);
  assert.equal(event.type, 'message');
  assert.equal(event.data, data);
}

assert.throws(() => new MessageEvent(), TypeError);
assert.throws(() => new MessageEvent(Symbol('type')), TypeError);
assert.throws(() => new MessageEvent('message', { source: {} }), TypeError);
assert.throws(() => new MessageEvent('message', { ports: [{}] }), TypeError);
assert.throws(() => Reflect.get(MessageEvent.prototype, 'data', {}), {
  code: 'ERR_INVALID_THIS',
});
assert.throws(() => MessageEvent.prototype.initMessageEvent.call({}, 'x'), {
  code: 'ERR_INVALID_THIS',
});

{
  const defaults = new CloseEvent('close');
  assert.ok(defaults instanceof Event);
  assert.equal(defaults.wasClean, false);
  assert.equal(defaults.code, 0);
  assert.equal(defaults.reason, '');
  assert.equal(Object.prototype.toString.call(defaults), '[object CloseEvent]');
  assert.equal(CloseEvent.length, 1);
  assert.deepEqual(Object.keys(CloseEvent.prototype), [
    'wasClean',
    'code',
    'reason',
  ]);

  const event = new CloseEvent('close', {
    wasClean: true,
    code: 1000,
    reason: 'done',
    bubbles: true,
    cancelable: true,
  });
  assert.equal(event.wasClean, true);
  assert.equal(event.code, 1000);
  assert.equal(event.reason, 'done');
  assert.equal(event.bubbles, true);
  assert.equal(event.cancelable, true);
  assert.equal(new CloseEvent('close', { code: 65536 }).code, 0);
}

assert.throws(() => Reflect.get(CloseEvent.prototype, 'code', {}), {
  code: 'ERR_INVALID_THIS',
});

{
  const defaults = new ErrorEvent('error');
  assert.ok(defaults instanceof Event);
  assert.equal(defaults.message, '');
  assert.equal(defaults.filename, '');
  assert.equal(defaults.lineno, 0);
  assert.equal(defaults.colno, 0);
  assert.equal(defaults.error, undefined);
  assert.equal(Object.prototype.toString.call(defaults), '[object ErrorEvent]');
  assert.equal(ErrorEvent.length, 2);
  assert.deepEqual(Object.keys(ErrorEvent.prototype), [
    'message',
    'filename',
    'lineno',
    'colno',
    'error',
  ]);

  const cause = new Error('cause');
  const event = new ErrorEvent('error', {
    message: 'boom',
    filename: 'file.js',
    lineno: 12,
    colno: 4,
    error: cause,
    bubbles: true,
    cancelable: true,
  });
  assert.equal(event.message, 'boom');
  assert.equal(event.filename, 'file.js');
  assert.equal(event.lineno, 12);
  assert.equal(event.colno, 4);
  assert.equal(event.error, cause);
  assert.equal(event.bubbles, true);
  assert.equal(event.cancelable, true);
}

assert.throws(() => Reflect.get(ErrorEvent.prototype, 'message', {}), {
  code: 'ERR_INVALID_THIS',
});
