'use strict';

const assert = require('node:assert/strict');

(async () => {
  assert.equal(typeof reportError, 'function');
  assert.throws(() => reportError(), TypeError);

  {
    const seen = [];
    const listener = (event) => {
      seen.push({
        event,
        currentTarget: event.currentTarget,
        eventPhase: event.eventPhase,
      });
      event.preventDefault();
    };
    globalThis.addEventListener('error', listener);

    const error = new Error('handled');
    reportError(error);
    assert.equal(seen.length, 1);
    const event = seen[0].event;
    assert.ok(event instanceof ErrorEvent);
    assert.equal(event.type, 'error');
    assert.equal(event.cancelable, true);
    assert.equal(event.defaultPrevented, true);
    assert.equal(event.error, error);
    assert.equal(event.message, 'Uncaught Error: handled');
    assert.equal(typeof event.filename, 'string');
    assert.equal(typeof event.lineno, 'number');
    assert.equal(typeof event.colno, 'number');
    assert.equal(event.isTrusted, false);
    assert.equal(event.target, globalThis);
    assert.equal(seen[0].currentTarget, globalThis);
    assert.equal(seen[0].eventPhase, Event.AT_TARGET);

    globalThis.removeEventListener('error', listener);
  }

  {
    let onerrorArgs;
    globalThis.onerror = (...args) => {
      onerrorArgs = args;
      return true;
    };
    reportError('onerror');
    assert.equal(onerrorArgs[0], 'Uncaught "onerror"');
    assert.equal(typeof onerrorArgs[1], 'string');
    assert.equal(typeof onerrorArgs[2], 'number');
    assert.equal(typeof onerrorArgs[3], 'number');
    assert.equal(onerrorArgs[4], 'onerror');
    globalThis.onerror = null;
  }

  {
    const uncaught = [];
    const onUncaught = (error, origin) => {
      uncaught.push([error, origin]);
    };
    process.on('uncaughtException', onUncaught);

    const error = new Error('uncaught flow');
    reportError(error);
    assert.equal(uncaught.length, 0);
    await new Promise((resolve) => setTimeout(resolve, 10));
    process.removeListener('uncaughtException', onUncaught);

    assert.equal(uncaught.length, 1);
    assert.equal(uncaught[0][0], error);
    assert.equal(uncaught[0][1], 'uncaughtException');
  }

  {
    let calls = 0;
    const listener = () => {
      calls += 1;
    };
    globalThis.addEventListener('tick', listener);
    assert.equal(globalThis.dispatchEvent(new Event('tick')), true);
    globalThis.removeEventListener('tick', listener);
    globalThis.dispatchEvent(new Event('tick'));
    assert.equal(calls, 1);
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
