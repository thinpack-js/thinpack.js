use super::super::PackedTest;

pub(super) const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::stat-mode-birthtime",
        directory: "stat-mode-birthtime",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');

const directoryStats = fs.statSync('/app');
const fileStats = fs.statSync('/app/main.js');
assert.deepEqual(
  {
    directoryMode: directoryStats.mode,
    fileMode: fileStats.mode,
    birthtimeValid:
      fileStats.birthtime instanceof Date &&
      !Number.isNaN(fileStats.birthtime.getTime()),
  },
  { directoryMode: 0o40755, fileMode: 0o100755, birthtimeValid: true },
);
",
        )],
        capabilities: &["assert", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-vfs",
        directory: "worker-vfs",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const runWorker = (specifier) => new Promise((resolve, reject) => {
  const worker = new Worker(specifier);
  let sawMessage = false;
  worker.once('error', reject);
  worker.once('message', (message) => {
    try {
      assert.equal(message, 'worker loaded from the packed VFS');
      sawMessage = true;
    } catch (error) {
      reject(error);
    }
  });
  worker.once('exit', (code) => {
    try {
      assert.equal(code, 0);
      assert.equal(sawMessage, true);
      resolve();
    } catch (error) {
      reject(error);
    }
  });
});

Promise.all([
  runWorker('/app/worker.js'),
  runWorker(new URL('file:///app/worker.js')),
]).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
            ),
            (
                "/app/worker.js",
                r"
const { parentPort } = require('node:worker_threads');
const assert = require('node:assert/strict');

assert.equal(__dirname, '/app');
assert.equal(require.resolve('./worker.js'), '/app/worker.js');
parentPort.postMessage('worker loaded from the packed VFS');
",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-relative-url",
        directory: "worker-relative-url",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import { Worker } from 'node:worker_threads';
import { URL } from 'node:url';

// The imported URL must not be the writable global.
globalThis.URL = function () { return 'file:///app/not-used.mjs'; };

const worker = new Worker(new URL('./worker.mjs', import.meta.url));
worker.once('error', (error) => {
  throw error;
});
worker.once('message', (message) => {
  assert.equal(message, 'relative worker ok');
});
worker.once('exit', (code) => {
  assert.equal(code, 0);
});
",
            ),
            (
                "/app/worker.mjs",
                r"
import { parentPort } from 'node:worker_threads';
import { helper } from './helper.mjs';

parentPort.postMessage(helper);
",
            ),
            (
                "/app/helper.mjs",
                "export const helper = 'relative worker ok';\n",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-missing-entry-code",
        directory: "worker-missing-entry-code",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"
const { Worker } = require('node:worker_threads');

const events = [];
const worker = new Worker('./not-there.cjs');
worker.on('error', (error) => events.push(['error', error.code ?? null]));
worker.on('exit', (code) => {
  events.push(['exit', code]);
  const observed = JSON.stringify(events);
  if (observed !== '[["error","MODULE_NOT_FOUND"],["exit",1]]') {
    throw new Error(`unexpected worker events: ${observed}`);
  }
  console.log(observed);
});
"#,
        )],
        capabilities: &["worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-error-message-control",
        directory: "worker-error-message-control",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const { Worker } = require('node:worker_threads');

const events = [];
const worker = new Worker('/app/worker.js');
worker.on('error', (error) => events.push(['error', error.message, error.code ?? null]));
worker.on('exit', (code) => {
  events.push(['exit', code]);
  const [kind, message, errorCode] = events[0];
  const observed = JSON.stringify(events);
  if (kind !== 'error' || errorCode !== null || !message.includes('worker\u0000message')) {
    throw new Error(`unexpected worker error: ${observed}`);
  }
  if (events[1][0] !== 'exit' || events[1][1] !== 1) {
    throw new Error(`unexpected worker exit: ${observed}`);
  }
  console.log(observed);
});
",
            ),
            (
                "/app/worker.js",
                r"
throw new Error('worker\u0000message');
",
            ),
        ],
        capabilities: &["worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-main-and-worker-mount",
        directory: "fs-main-and-worker-mount",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { Worker } = require('node:worker_threads');

assert.equal(fs.readFileSync('/app/data.txt', 'utf8'), 'packed\n');
const worker = new Worker('/app/worker.js');
worker.once('error', (error) => {
  throw error;
});
worker.once('message', (message) => {
  assert.deepEqual(message, { contents: 'packed\n', size: 7 });
});
worker.once('exit', (code) => {
  assert.equal(code, 0);
});
",
            ),
            (
                "/app/worker.js",
                r"
const fs = require('node:fs');
const { parentPort } = require('node:worker_threads');

parentPort.postMessage({
  contents: fs.readFileSync('/app/data.txt', 'utf8'),
  size: fs.statSync('/app/data.txt').size,
});
",
            ),
            ("/app/data.txt", "packed\n"),
        ],
        capabilities: &["assert", "fs", "worker_threads"],
        error: None,
    },
    // Paths under `/app` are classified lexically as payload paths even when
    // the requested entry is absent, so they never fall through to host files.
    PackedTest {
        name: "packed::fs-virtual-root-boundary",
        directory: "fs-virtual-root-boundary",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const missingCode = (run, code) => assert.throws(run, { code });

assert.equal(fs.existsSync('/app/data.txt'), true);
assert.equal(fs.existsSync('/app/missing'), false);
assert.equal(fs.existsSync('/app/missing/../data.txt'), false);

missingCode(() => fs.readFileSync('/app/missing'), 'ENOENT');
missingCode(() => fs.statSync('/app/missing'), 'ENOENT');
missingCode(() => fs.lstatSync('/app/missing'), 'ENOENT');
missingCode(() => fs.accessSync('/app/missing'), 'ENOENT');
missingCode(() => fs.readdirSync('/app/missing'), 'ENOENT');
missingCode(() => fs.readlinkSync('/app/missing'), 'ENOENT');
missingCode(() => fs.realpathSync('/app/missing'), 'ENOENT');
missingCode(() => fs.readFileSync('/app/missing/../data.txt'), 'ENOENT');
assert.equal(fs.readFileSync('/app/sub/../data.txt', 'utf8'), 'payload\n');
assert.equal(fs.readFileSync(path.join('/app/sub', '..', 'data.txt'), 'utf8'), 'payload\n');
assert.equal(fs.readFileSync(`${'/app/sub'}/../data.txt`, 'utf8'), 'payload\n');

missingCode(() => fs.writeFileSync('/app/new.txt', 'nope'), 'EROFS');
missingCode(() => fs.writeFileSync('/app/data.txt', 'nope'), 'EROFS');
missingCode(() => fs.openSync('/app/new.txt', 'w'), 'EROFS');
missingCode(() => fs.openSync('/app/data.txt', 'r+'), 'EROFS');
missingCode(() => fs.appendFileSync('/app/data.txt', 'nope'), 'EROFS');
missingCode(() => fs.mkdirSync('/app/newdir'), 'EROFS');
missingCode(() => fs.mkdirSync('/app/newdir', { recursive: true }), 'EROFS');
missingCode(() => fs.mkdirSync('/app/data.txt'), 'EEXIST');
missingCode(() => fs.rmdirSync('/app/newdir'), 'EROFS');
missingCode(() => fs.rmSync('/app/missing', { force: true }), 'EROFS');
missingCode(() => fs.unlinkSync('/app/missing'), 'EROFS');
missingCode(() => fs.chmodSync('/app/data.txt', 0o600), 'EROFS');
missingCode(() => fs.utimesSync('/app/data.txt', 1, 1), 'EROFS');
missingCode(() => fs.symlinkSync('/tmp', '/app/link'), 'EROFS');
missingCode(() => fs.mkdtempSync('/app/tmp-'), 'EROFS');
missingCode(() => fs.statfsSync('/app/missing'), 'ENOENT');
assert.equal(typeof fs.statfsSync('/app').bsize, 'number');
missingCode(() => fs.watch('/app/data.txt'), 'ENOTSUP');
assert.equal(fs.existsSync('/app/new.txt'), false);

const hostDir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-fs-boundary-'));
try {
  const hostFile = path.join(hostDir, 'host.txt');
  fs.writeFileSync(hostFile, 'host\n');
  assert.equal(fs.readFileSync(hostFile, 'utf8'), 'host\n');
  assert.equal(fs.statSync(hostFile).size, 5);
  const copied = path.join(hostDir, 'copied.txt');
  fs.copyFileSync('/app/data.txt', copied);
  assert.equal(fs.readFileSync(copied, 'utf8'), 'payload\n');
  missingCode(() => fs.copyFileSync('/app/missing', copied), 'ENOENT');
  missingCode(() => fs.copyFileSync('/app/data.txt', '/app/copied.txt'), 'EROFS');
  missingCode(() => fs.linkSync('/app/data.txt', path.join(hostDir, 'hard')), 'EROFS');
  missingCode(() => fs.linkSync(hostFile, '/app/hard'), 'EROFS');
  missingCode(() => fs.renameSync('/app/data.txt', copied), 'EROFS');
  missingCode(() => fs.renameSync(hostFile, '/app/moved.txt'), 'EROFS');
  const renamed = path.join(hostDir, 'renamed.txt');
  fs.renameSync(hostFile, renamed);
  assert.equal(fs.existsSync(hostFile), false);
  fs.mkdirSync(path.join(hostDir, 'subdir'));
  fs.rmSync(path.join(hostDir, 'subdir'), { recursive: true });
  fs.unlinkSync(renamed);

  await assert.rejects(fs.promises.readFile('/app/missing'), { code: 'ENOENT' });
  await assert.rejects(fs.promises.stat('/app/missing'), { code: 'ENOENT' });
  await assert.rejects(fs.promises.writeFile('/app/new.txt', 'nope'), { code: 'EROFS' });
  await assert.rejects(fs.promises.open('/app/data.txt', 'r+'), { code: 'EROFS' });
  await assert.rejects(fs.promises.mkdir('/app/newdir'), { code: 'EROFS' });
  await assert.rejects(fs.promises.rm('/app/missing', { force: true }), { code: 'EROFS' });
  const hostAsync = path.join(hostDir, 'async.txt');
  await fs.promises.writeFile(hostAsync, 'async\n');
  assert.equal(await fs.promises.readFile(hostAsync, 'utf8'), 'async\n');
  await fs.promises.rm(hostAsync);
  assert.equal(fs.existsSync(hostAsync), false);
} finally {
  fs.rmSync(hostDir, { recursive: true, force: true });
}
console.log('fs virtual root boundary ok');
",
            ),
            ("/app/data.txt", "payload\n"),
            ("/app/sub/keep.txt", "keep\n"),
        ],
        capabilities: &["assert", "fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-open-as-blob",
        directory: "fs-open-as-blob",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"const assert = require('node:assert/strict');
const { Blob } = require('node:buffer');
const fs = require('node:fs');
(async () => {
  const blob = fs.openAsBlobSync('/app/data.txt', { type: 'text/plain' });
  assert.ok(blob instanceof Blob);
  assert.equal(blob.size, 8);
  assert.equal(blob.type, 'text/plain');
  assert.equal(await blob.text(), 'payload\n');
  assert.equal(await fs.openAsBlob('/app/data.txt').then((value) => value.text()), 'payload\n');
  assert.throws(() => fs.openAsBlobSync('/app/missing'), {
    code: 'ENOENT',
    syscall: 'stat',
    path: '/app/missing',
  });
  console.log('packed fs openAsBlob ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
            ),
            ("/app/data.txt", "payload\n"),
        ],
        capabilities: &["assert", "buffer", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-watch-callback-unref",
        directory: "fs-watch-callback-unref",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-watch-unref-'));
const file = path.join(directory, 'created.txt');
let completed = false;
const timeout = setTimeout(() => {
  completed = true;
  watcher.close();
  fs.rmSync(directory, { recursive: true, force: true });
  console.error('unrefed watcher did not deliver the file event');
  process.exit(1);
}, 5000);
const watcher = fs.watch(directory, (eventType, filename) => {
  if (completed || filename !== 'created.txt') return;
  try {
    assert.ok(eventType === 'rename' || eventType === 'change');
    assert.equal(fs.readFileSync(file, 'utf8'), 'watched');
    completed = true;
    clearTimeout(timeout);
    watcher.close();
    fs.rmSync(directory, { recursive: true, force: true });
    console.log('fs watch callback unref ok');
  } catch (error) {
    completed = true;
    clearTimeout(timeout);
    watcher.close();
    fs.rmSync(directory, { recursive: true, force: true });
    throw error;
  }
});
watcher.unref();
fs.writeFileSync(file, 'watched');
",
        )],
        capabilities: &["assert", "fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-esm-eval",
        directory: "worker-esm-eval",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const events = [];
const worker = new Worker(
  `
    import { parentPort } from 'node:worker_threads';
    import { helper } from '/app/helper.mjs';
    parentPort.postMessage(helper);
  `,
  { eval: true, type: 'module' },
);
worker.on('message', (message) => events.push(['message', message]));
worker.on('error', (error) => {
  console.error(error);
  process.exitCode = 1;
});
worker.on('exit', (code) => {
  events.push(['exit', code]);
  assert.deepEqual(events, [['message', 'from-helper'], ['exit', 0]]);
  console.log('worker esm eval vfs ok');
});
",
            ),
            (
                "/app/helper.mjs",
                "export const helper = 'from-helper';
",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-message-terminate-lifecycle",
        directory: "worker-message-terminate-lifecycle",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const worker = new Worker('/app/worker.js');
worker.once('error', (error) => {
  console.error(error);
  process.exitCode = 1;
});
const exited = new Promise((resolve) => worker.once('exit', resolve));
worker.once('message', async (message) => {
  try {
    assert.deepEqual(message, { echo: { text: 'roundtrip', sequence: 17 } });
    const exitCode = await worker.terminate();
    assert.equal(await exited, exitCode);
    console.log('worker lifecycle ok');
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  }
});
worker.postMessage({ text: 'roundtrip', sequence: 17 });
",
            ),
            (
                "/app/worker.js",
                r"
const { parentPort } = require('node:worker_threads');
parentPort.on('message', (message) => parentPort.postMessage({ echo: message }));
",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-transferred-message-port",
        directory: "worker-transferred-message-port",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import {
  MessageChannel,
  Worker,
  receiveMessageOnPort,
} from 'node:worker_threads';

const signal = new Int32Array(new SharedArrayBuffer(4));
const sub = new MessageChannel();
const worker = new Worker(new URL('./worker.mjs', import.meta.url), { execArgv: [] });
worker.on('error', (error) => {
  console.error(error);
  process.exit(1);
});
worker.postMessage({ signal, port: sub.port1 }, [sub.port1]);
assert.equal(Atomics.wait(signal, 0, 0, 5000), 'ok');
assert.deepEqual(receiveMessageOnPort(sub.port2), { message: { result: 'ok' } });
assert.equal(receiveMessageOnPort(sub.port2), undefined);

const closed = new Promise((resolve) => sub.port2.once('close', resolve));
sub.port2.on('message', () => {
  throw new Error('unexpected message after drain');
});
await closed;
await worker.terminate();
console.log('worker transferred message port ok');
",
            ),
            (
                "/app/worker.mjs",
                r"
import { parentPort } from 'node:worker_threads';

parentPort.on('message', ({ signal, port }) => {
  port.postMessage({ result: 'ok' });
  port.close();
  Atomics.store(signal, 0, 1);
  Atomics.notify(signal, 0);
});
",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-eval-auto-esm",
        directory: "worker-eval-auto-esm",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

(async () => {
  const esmWorker = new Worker(
    `import { parentPort } from 'node:worker_threads';
     const value = await Promise.resolve(42);
     parentPort.postMessage({ kind: 'esm', value });`,
    { eval: true },
  );
  const esmMsg = await new Promise((resolve, reject) => {
    esmWorker.once('message', resolve);
    esmWorker.once('error', reject);
  });
  assert.deepEqual(esmMsg, { kind: 'esm', value: 42 });

  const cjsWorker = new Worker(
    `const { parentPort } = require('node:worker_threads');
     parentPort.postMessage({ kind: 'cjs', hasExports: typeof exports === 'object' });`,
    { eval: true },
  );
  const cjsMsg = await new Promise((resolve, reject) => {
    cjsWorker.once('message', resolve);
    cjsWorker.once('error', reject);
  });
  assert.deepEqual(cjsMsg, { kind: 'cjs', hasExports: true });
  console.log('worker eval auto esm ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
];
