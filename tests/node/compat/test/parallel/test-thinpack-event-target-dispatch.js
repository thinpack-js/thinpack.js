'use strict';

const assert = require('node:assert/strict');
const { listenerCount } = require('node:events');

(async () => {
  {
    const event = new Event('foo');
    const target = new EventTarget();
    assert.equal(target.dispatchEvent(event), true);
    assert.equal(event.target, target);
    assert.equal(event.currentTarget, null);
    assert.equal(event.eventPhase, Event.NONE);
    assert.deepEqual(event.composedPath(), []);
  }

  {
    const calls = [];
    const target = new EventTarget();
    target.addEventListener('x', () => {
      calls.push('first');
      throw new Error('sync boom');
    });
    target.addEventListener('x', async () => {
      calls.push('async');
      throw new Error('async boom');
    });
    target.addEventListener('x', {
      handleEvent() {
        calls.push('object');
        throw new Error('object boom');
      },
    });
    target.addEventListener('x', () => calls.push('last'));

    const uncaught = [];
    const onUncaught = (error, origin) => uncaught.push([error, origin]);
    process.on('uncaughtException', onUncaught);

    target.dispatchEvent(new Event('x'));
    assert.deepEqual(calls, ['first', 'async', 'object', 'last']);
    await new Promise((resolve) => setTimeout(resolve, 10));
    process.removeListener('uncaughtException', onUncaught);

    assert.deepEqual(
      uncaught.map(([error]) => error.message).sort(),
      ['async boom', 'object boom', 'sync boom'],
    );
    assert.ok(uncaught.every(([, origin]) => origin === 'uncaughtException'));
  }

  {
    const target = new EventTarget();
    const order = [];
    const second = () => order.push('second');
    const once = () => order.push('once');
    target.addEventListener('x', () => {
      order.push('first');
      target.removeEventListener('x', second);
    });
    target.addEventListener('x', second);
    target.addEventListener('x', once, { once: true });
    target.addEventListener('x', (event) => {
      order.push('stop');
      event.stopImmediatePropagation();
      throw new Error('ignored by stopImmediatePropagation');
    });
    target.addEventListener('x', () => order.push('after'));

    // Exceptions are reported asynchronously, so only the stop handler's
    // throw can surface; stopImmediatePropagation must skip the last listener.
    const uncaught = [];
    const onUncaught = (error) => uncaught.push(error);
    process.on('uncaughtException', onUncaught);
    target.dispatchEvent(new Event('x'));
    await new Promise((resolve) => setTimeout(resolve, 10));
    process.removeListener('uncaughtException', onUncaught);
    assert.deepEqual(order, ['first', 'once', 'stop']);
    assert.equal(uncaught.length, 1);
    assert.equal(uncaught[0].message, 'ignored by stopImmediatePropagation');
  }

  {
    const controller = new AbortController();
    const target = new EventTarget();
    let fired = false;
    target.addEventListener('x', () => {
      fired = true;
    }, { signal: controller.signal });
    assert.equal(listenerCount(target, 'x'), 1);
    controller.abort();
    target.dispatchEvent(new Event('x'));
    assert.equal(fired, false);
    assert.equal(listenerCount(target, 'x'), 0);
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
