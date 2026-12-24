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

const worker = new Worker('/app/worker.js');
worker.once('error', (error) => {
  throw error;
});
worker.once('message', (message) => {
  assert.equal(message, 'worker loaded from the packed VFS');
});
worker.once('exit', (code) => {
  assert.equal(code, 0);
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
        name: "packed::worker-url",
        directory: "worker-url",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const worker = new Worker(new URL('file:///app/worker.js'));
worker.once('error', (error) => {
  throw error;
});
worker.once('message', (message) => {
  assert.equal(message, 'worker url ok');
});
",
            ),
            (
                "/app/worker.js",
                "require('node:worker_threads').parentPort.postMessage('worker url ok');\n",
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
    // `fs` resolves a `..` segment the way the kernel resolves it for a real
    // file: out of a directory it walked into.
    PackedTest {
        name: "packed::fs-parent-segment",
        directory: "fs-parent-segment",
        entry: "/app/lib/main.js",
        files: &[
            (
                "/app/lib/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const expected = 'asset-visible\n';
assert.equal(fs.readFileSync(path.join(__dirname, '..', 'data.txt'), 'utf8'), expected);
assert.equal(fs.readFileSync(`${__dirname}/../data.txt`, 'utf8'), expected);
assert.equal(fs.readFileSync('/app/lib/../data.txt', 'utf8'), expected);
// The parent of a directory the payload does not hold cancels nothing, so the
// path names a file that does not exist, exactly as it would on disk.
assert.throws(() => fs.readFileSync('/app/missing/../data.txt', 'utf8'), { code: 'ENOENT' });
console.log('fs parent segment ok');
",
            ),
            ("/app/data.txt", "asset-visible\n"),
        ],
        capabilities: &["assert", "fs"],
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
        name: "packed::fs-watch",
        directory: "fs-watch",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-watch-'));
const timeout = setTimeout(() => {
  console.log('watch timeout');
  process.exit(1);
}, 10000);
const watcher = fs.watch(dir, (eventType, filename) => {
  if (filename !== 'file.txt') return;
  console.log('watched', eventType, filename);
  clearTimeout(timeout);
  watcher.close();
  fs.rmSync(dir, { recursive: true, force: true });
});
fs.writeFileSync(path.join(dir, 'file.txt'), 'x');
",
        )],
        capabilities: &["fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-watch-recursive",
        directory: "fs-watch-recursive",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-watch-rec-'));
fs.mkdirSync(path.join(dir, 'sub'));
const timeout = setTimeout(() => {
  console.log('watch timeout');
  process.exit(1);
}, 10000);
const watcher = fs.watch(dir, { recursive: true }, (eventType, filename) => {
  if (!filename || !filename.includes('file.txt')) return;
  console.log('recursive watched', eventType, filename);
  clearTimeout(timeout);
  watcher.close();
  fs.rmSync(dir, { recursive: true, force: true });
});
fs.writeFileSync(path.join(dir, 'sub', 'file.txt'), 'x');
",
        )],
        capabilities: &["fs", "os"],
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
        name: "packed::worker-eval",
        directory: "worker-eval",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!(
                "../../../../../tests/node/compat/test/parallel/test-thinpack-worker-eval.js"
            ),
        )],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-uncloneable",
        directory: "worker-uncloneable",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const {
  MessageChannel,
  Worker,
  markAsUncloneable,
  markAsUntransferable,
} = require('node:worker_threads');

const dataCloneError = { name: 'DataCloneError', code: 25 };
assert.equal(markAsUncloneable(null), undefined);
assert.equal(markAsUncloneable(1), undefined);
const marked = {};
markAsUncloneable(marked);
assert.throws(() => structuredClone(marked), dataCloneError);
const { port1, port2 } = new MessageChannel();
assert.throws(() => port1.postMessage(marked), dataCloneError);
assert.throws(() => port1.postMessage({ nested: [marked] }), dataCloneError);
assert.throws(() => port1.postMessage({}, [marked]), dataCloneError);
assert.throws(() => new Worker('1', { eval: true, workerData: marked }), dataCloneError);
const untransferable = new ArrayBuffer(4);
markAsUntransferable(untransferable);
assert.throws(() => port1.postMessage(1, [untransferable]), dataCloneError);
const markedArray = [1, 2];
markAsUncloneable(markedArray);
assert.deepEqual(structuredClone(markedArray), [1, 2]);

const worker = new Worker(
  `require('node:worker_threads').parentPort.on('message', () => {});`,
  { eval: true },
);
assert.throws(() => worker.postMessage(marked), dataCloneError);
worker.terminate().then(() => {
  port1.close();
  port2.close();
  console.log('worker uncloneable ok');
}, (error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-environment-data",
        directory: "worker-environment-data",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const {
  Worker,
  getEnvironmentData,
  markAsUncloneable,
  setEnvironmentData,
} = require('node:worker_threads');

setEnvironmentData('packed-env', { value: 3 });
setEnvironmentData(42, 'number-key');
setEnvironmentData('deleted', 'gone');
setEnvironmentData('deleted', undefined);
assert.equal(getEnvironmentData('missing'), undefined);

const worker = new Worker(`
  const assert = require('node:assert/strict');
  const {
    Worker,
    getEnvironmentData,
    parentPort,
    setEnvironmentData,
  } = require('node:worker_threads');
  const first = getEnvironmentData('packed-env');
  assert.deepEqual(first, { value: 3 });
  assert.equal(getEnvironmentData(42), 'number-key');
  assert.equal(getEnvironmentData('deleted'), undefined);
  assert.equal(getEnvironmentData('packed-env'), first);
  first.value = 9;
  assert.equal(getEnvironmentData('packed-env').value, 9);
  setEnvironmentData('from-worker', 'yes');
  const nested = new Worker(\`
    const { parentPort, getEnvironmentData } = require('node:worker_threads');
    parentPort.postMessage([getEnvironmentData('packed-env'), getEnvironmentData('from-worker')]);
  \`, { eval: true });
  nested.once('error', (error) => { throw error; });
  nested.once('message', (message) => parentPort.postMessage(message));
`, { eval: true });
setEnvironmentData('packed-env', { value: 4 });

worker.once('error', (error) => {
  console.error(error);
  process.exit(1);
});
worker.once('message', (message) => {
  assert.deepEqual(message, [{ value: 9 }, 'yes']);
  assert.deepEqual(getEnvironmentData('packed-env'), { value: 4 });
  const marked = {};
  markAsUncloneable(marked);
  setEnvironmentData('marked-env', marked);
  assert.throws(() => new Worker('1', { eval: true }), { name: 'DataCloneError', code: 25 });
  setEnvironmentData('marked-env', undefined);
  console.log('worker environment data ok');
});
",
        )],
        capabilities: &["assert", "worker_threads"],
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
    import { helper } from '/app/helper.mjs';
    const awaited = await Promise.resolve('tla');
    parentPort.postMessage({
      awaited,
      helper,
      workerData,
      url: import.meta.url,
      dirname: import.meta.dirname,
      argv1: process.argv[1],
      cjs: [typeof __filename, typeof __dirname, typeof require],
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
  assert.equal(message.helper, 'from-helper');
  assert.deepEqual(message.workerData, { value: 7 });
  assert.equal(message.argv1, '[worker eval]');
  assert.deepEqual(message.cjs, ['undefined', 'undefined', 'undefined']);
  assert.equal(message.dirname, process.cwd());
  assert.ok(message.url.startsWith('file://'));
  assert.ok(message.url.endsWith('/[eval1]'));

  const failure = await collect(new Worker(
    `import { parentPort } from 'node:worker_threads'; throw new Error('module boom');`,
    { eval: true, type: 'module' },
  ));
  assert.equal(failure.code, 1);
  assert.equal(failure.events.length, 2);
  assert.equal(failure.events[0][0], 'error');
  assert.equal(failure.events[0][1], 'Error');
  assert.match(failure.events[0][3], /module boom/);
  assert.deepEqual(failure.events[1], ['exit', 1]);

  const syntax = await collect(new Worker('import {;', { eval: true, type: 'module' }));
  assert.equal(syntax.code, 1);
  assert.equal(syntax.events[0][0], 'error');
  assert.equal(syntax.events[0][1], 'SyntaxError');
  console.log('worker esm eval ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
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
        name: "packed::worker-path-validation",
        directory: "worker-path-validation",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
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
",
        )],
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
        name: "packed::broadcast-channel-global",
        directory: "broadcast-channel-global",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { BroadcastChannel, Worker } = require('node:worker_threads');

assert.equal(typeof BroadcastChannel, 'function');
assert.equal(globalThis.BroadcastChannel, BroadcastChannel);
assert.ok(BroadcastChannel.prototype instanceof EventTarget);

(async () => {
  const first = new BroadcastChannel('packed-broadcast');
  const second = new BroadcastChannel('packed-broadcast');
  const messages = [];
  first.onmessage = () => messages.push('self');
  second.onmessage = (event) => messages.push(event.data);
  first.unref();
  second.unref();
  first.postMessage({ value: 42 });
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.deepEqual(messages, [{ value: 42 }]);
  first.close();
  second.close();

  const main = new BroadcastChannel('packed-worker-broadcast');
  main.unref();
  const worker = new Worker(`
    const { BroadcastChannel, parentPort } = require('node:worker_threads');
    const channel = new BroadcastChannel('packed-worker-broadcast');
    channel.onmessage = (event) => {
      parentPort.postMessage(event.data);
      channel.close();
    };
    parentPort.postMessage('ready');
  `, { eval: true });
  const reply = new Promise((resolve, reject) => {
    worker.once('error', reject);
    worker.on('message', (message) => {
      if (message === 'ready') main.postMessage({ from: 'main' });
      else resolve(message);
    });
  });
  assert.deepEqual(await reply, { from: 'main' });
  await worker.terminate();
  main.close();
  console.log('packed broadcast channel ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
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
