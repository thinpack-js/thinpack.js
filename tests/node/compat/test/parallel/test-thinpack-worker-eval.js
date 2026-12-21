'use strict';

const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const collect = (worker) => new Promise((resolve) => {
  const events = [];
  worker.on('message', (message) => events.push(['message', message]));
  worker.on('error', (error) => events.push(['error', error.code ?? null, error.message]));
  worker.on('exit', (code) => {
    events.push(['exit', code]);
    resolve({ code, events });
  });
});

(async () => {
  process.env.THINPACK_WORKER_EVAL = 'snapshot';
  const basic = await collect(new Worker(`
    const assert = require('node:assert/strict');
    const { parentPort } = require('node:worker_threads');
    assert.equal(__filename, '[worker eval]');
    assert.equal(__dirname, '.');
    assert.equal(process.argv[1], '[worker eval]');
    assert.deepEqual(process.argv.slice(2), ['one', 'two']);
    assert.equal(process.env.THINPACK_WORKER_EVAL, 'snapshot');
    parentPort.postMessage('ok');
  `, { eval: true, argv: ['one', 'two'] }));
  assert.equal(basic.code, 0);
  assert.deepEqual(basic.events, [['message', 'ok'], ['exit', 0]]);

  const echo = new Worker(`
    const { parentPort } = require('node:worker_threads');
    parentPort.on('message', (message) => parentPort.postMessage({ echo: message }));
  `, { eval: true });
  await new Promise((resolve, reject) => {
    echo.once('error', reject);
    echo.once('message', async (message) => {
      try {
        assert.deepEqual(message, { echo: { value: 7 } });
        await echo.terminate();
        resolve();
      } catch (error) {
        reject(error);
      }
    });
    echo.postMessage({ value: 7 });
  });

  const failure = await collect(new Worker('throw new Error("eval boom")', { eval: true }));
  assert.equal(failure.code, 1);
  assert.equal(failure.events.length, 2);
  assert.equal(failure.events[0][0], 'error');
  assert.match(failure.events[0][2], /eval boom/);
  assert.deepEqual(failure.events[1], ['exit', 1]);

  assert.throws(
    () => new Worker({}, { eval: true }),
    { code: 'ERR_INVALID_ARG_VALUE' },
  );
  assert.throws(
    () => new Worker('0', { eval: true, argv: 'not-an-array' }),
    { code: 'ERR_INVALID_ARG_TYPE' },
  );

  console.log('worker eval ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
