'use strict';

const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const { Worker } = require('node:worker_threads');

const collect = (worker) => new Promise((resolve) => {
  const events = [];
  worker.on('message', (message) => events.push(['message', message]));
  worker.on('error', (error) => events.push(['error', error.name, error.code ?? null, error.message]));
  worker.on('exit', (code) => {
    events.push(['exit', code]);
    resolve({ code, events });
  });
});

(async () => {
  const source = `
    import { parentPort, workerData } from 'node:worker_threads';

    const awaited = await Promise.resolve('tla');
    parentPort.postMessage({
      awaited,
      workerData,
      url: import.meta.url,
      filename: import.meta.filename,
      dirname: import.meta.dirname,
      argv1: process.argv[1],
      argvRest: process.argv.slice(2),
      cjsGlobals: [typeof __filename, typeof __dirname, typeof require],
      resolved: import.meta.resolve('./worker-helper.mjs'),
    });
  `;
  const basic = await collect(new Worker(source, {
    eval: true,
    type: 'module',
    workerData: { value: 7 },
    argv: ['extra'],
  }));
  assert.equal(basic.code, 0);
  assert.deepEqual(basic.events.map(([kind]) => kind), ['message', 'exit']);
  const message = basic.events[0][1];
  assert.equal(message.awaited, 'tla');
  assert.deepEqual(message.workerData, { value: 7 });
  assert.equal(message.argv1, '[worker eval]');
  assert.deepEqual(message.argvRest, ['extra']);
  assert.deepEqual(message.cjsGlobals, ['undefined', 'undefined', 'undefined']);
  assert.equal(message.dirname, process.cwd());
  assert.equal(message.filename, path.join(process.cwd(), '[eval1]'));
  // Node's getEvalModuleUrl() builds file://<cwd>/[evalN] with pathToFileURL.
  const cwdUrl = pathToFileURL(process.cwd()).href;
  const cwdPrefix = cwdUrl.endsWith('/') ? cwdUrl : `${cwdUrl}/`;
  assert.equal(message.url, `${cwdPrefix}[eval1]`);
  assert.equal(message.resolved, `${cwdPrefix}worker-helper.mjs`);

  const failure = await collect(new Worker(
    `import { parentPort } from 'node:worker_threads'; throw new Error('esm eval boom');`,
    { eval: true, type: 'module' },
  ));
  assert.equal(failure.code, 1);
  assert.equal(failure.events.length, 2);
  assert.equal(failure.events[0][0], 'error');
  assert.equal(failure.events[0][1], 'Error');
  assert.match(failure.events[0][3], /esm eval boom/);
  assert.deepEqual(failure.events[1], ['exit', 1]);

  const syntax = await collect(new Worker('import {;', { eval: true, type: 'module' }));
  assert.equal(syntax.code, 1);
  assert.equal(syntax.events.length, 2);
  assert.equal(syntax.events[0][0], 'error');
  assert.equal(syntax.events[0][1], 'SyntaxError');

  console.log('worker esm eval ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
