'use strict';

const assert = require('node:assert/strict');
const {
  EventEmitter,
  getEventListeners,
  getMaxListeners,
  listenerCount,
  setMaxListeners,
} = require('node:events');
const { kWeakHandler } = require('node:thinpack/internal/event_target');

const delay = () => new Promise((resolve) => setTimeout(resolve, 0));

(async () => {
  const warnings = [];
  const onWarning = (warning) => warnings.push(warning);
  process.on('warning', onWarning);

  {
    const target = new EventTarget();
    assert.equal(getMaxListeners(target), 10);
    setMaxListeners(2, target);
    assert.equal(getMaxListeners(target), 2);

    target.addEventListener('foo', () => {});
    target.addEventListener('foo', () => {});
    assert.equal(listenerCount(target, 'foo'), 2);
    target.addEventListener('foo', () => {});
    await delay();

    assert.equal(warnings.length, 1);
    assert.equal(warnings[0].name, 'MaxListenersExceededWarning');
    assert.equal(warnings[0].target, target);
    assert.equal(warnings[0].type, 'foo');
    assert.equal(warnings[0].count, 3);
    assert.equal(
      warnings[0].message,
      'Possible EventTarget memory leak detected. 3 foo listeners added to ' +
        'EventTarget. MaxListeners is 2. Use events.setMaxListeners() to ' +
        'increase limit',
    );

    target.addEventListener('foo', () => {});
    await delay();
    assert.equal(warnings.length, 1);
  }

  {
    const original = EventEmitter.defaultMaxListeners;
    EventEmitter.defaultMaxListeners = 3;
    const target = new EventTarget();
    assert.equal(getMaxListeners(target), 3);
    EventEmitter.defaultMaxListeners = original;
  }

  {
    const original = EventEmitter.defaultMaxListeners;
    setMaxListeners(1);
    const ignored = new AbortController();
    assert.equal(getMaxListeners(ignored.signal), 0);
    ignored.signal.addEventListener('foo', () => {});
    ignored.signal.addEventListener('foo', () => {});
    await delay();
    assert.equal(warnings.length, 1);

    const limited = new AbortController();
    setMaxListeners(1, limited.signal);
    limited.signal.addEventListener('foo', () => {});
    limited.signal.addEventListener('foo', () => {});
    await delay();
    assert.equal(warnings.length, 2);
    assert.equal(
      warnings[1].message,
      'Possible EventTarget memory leak detected. 2 foo listeners added to ' +
        '[AbortSignal]. MaxListeners is 1. Use events.setMaxListeners() to ' +
        'increase limit',
    );
    setMaxListeners(original);
  }

  {
    const target = new EventTarget();
    target.addEventListener('foo', null);
    await delay();
    assert.equal(warnings.length, 3);
    assert.equal(warnings[2].name, 'AddEventListenerArgumentTypeWarning');
    assert.equal(warnings[2].target, target);
  }

  {
    const target = new EventTarget();
    const calls = [];
    const retainer = {};
    const first = () => calls.push('first');
    const second = () => calls.push('second');

    target.addEventListener('foo', first, { [kWeakHandler]: retainer });
    target.addEventListener('foo', second, { [kWeakHandler]: retainer });
    assert.deepEqual(getEventListeners(target, 'foo'), [first, second]);
    assert.equal(listenerCount(target, 'foo'), 2);

    target.dispatchEvent(new Event('foo'));
    assert.deepEqual(calls, ['first', 'second']);

    target.removeEventListener('foo', first);
    target.dispatchEvent(new Event('foo'));
    assert.deepEqual(calls, ['first', 'second', 'second']);
    assert.deepEqual(getEventListeners(target, 'foo'), [second]);

    target.removeEventListener('foo', second);
    assert.equal(listenerCount(target, 'foo'), 0);
  }

  process.removeListener('warning', onWarning);
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
