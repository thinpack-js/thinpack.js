use super::super::{
    BYTECODE_CACHE_MANIFEST_TEST_NAME, PackedTest, VFS_APP_DIRECT_ARGV_TEST_NAME,
    VFS_SYMLINKS_TEST_NAME,
};

pub(super) const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::stat-mode-birthtime",
        directory: "stat-mode-birthtime",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');

const directoryStats = fs.statSync('/__thinpack__');
const fileStats = fs.statSync('/__thinpack__/main.js');
const execStats = fs.statSync('/__thinpack__/bin/tool.sh');
const fd = fs.openSync('/__thinpack__/main.js', 'r');
const fstatMode = fs.fstatSync(fd).mode;
fs.closeSync(fd);
assert.deepEqual(
  {
    directoryMode: directoryStats.mode,
    fileMode: fileStats.mode,
    fstatMode,
    execMode: execStats.mode,
    birthtimeValid:
      fileStats.birthtime instanceof Date &&
      !Number.isNaN(fileStats.birthtime.getTime()),
  },
  {
    directoryMode: 0o40755,
    fileMode: 0o100644,
    fstatMode: 0o100644,
    execMode: 0o100755,
    birthtimeValid: true,
  },
);
",
            ),
            ("/__thinpack__/bin/tool.sh", "#!/bin/sh\necho ok\n"),
        ],
        capabilities: &["assert", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-vfs",
        directory: "worker-vfs",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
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
  runWorker('/__thinpack__/worker.js'),
  runWorker(new URL('file:///__thinpack__/worker.js')),
]).catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
            ),
            (
                "/__thinpack__/worker.js",
                r"
const { parentPort } = require('node:worker_threads');
const assert = require('node:assert/strict');

assert.equal(__dirname, '/__thinpack__');
assert.equal(require.resolve('./worker.js'), '/__thinpack__/worker.js');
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
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import { Worker } from 'node:worker_threads';
import { URL } from 'node:url';

// The imported URL must not be the writable global.
globalThis.URL = function () { return 'file:///__thinpack__/not-used.mjs'; };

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
                "/__thinpack__/worker.mjs",
                r"
import { parentPort } from 'node:worker_threads';
import { helper } from './helper.mjs';

parentPort.postMessage(helper);
",
            ),
            (
                "/__thinpack__/helper.mjs",
                "export const helper = 'relative worker ok';\n",
            ),
        ],
        capabilities: &["assert", "worker_threads"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-missing-entry-code",
        directory: "worker-missing-entry-code",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const { Worker } = require('node:worker_threads');

const events = [];
const worker = new Worker('/__thinpack__/worker.js');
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
                "/__thinpack__/worker.js",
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
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { Worker } = require('node:worker_threads');

assert.equal(fs.readFileSync('/__thinpack__/data.txt', 'utf8'), 'packed\n');
const worker = new Worker('/__thinpack__/worker.js');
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
                "/__thinpack__/worker.js",
                r"
const fs = require('node:fs');
const { parentPort } = require('node:worker_threads');

parentPort.postMessage({
  contents: fs.readFileSync('/__thinpack__/data.txt', 'utf8'),
  size: fs.statSync('/__thinpack__/data.txt').size,
});
",
            ),
            ("/__thinpack__/data.txt", "packed\n"),
        ],
        capabilities: &["assert", "fs", "worker_threads"],
        error: None,
    },
    // Paths under `/__thinpack__` are classified lexically as payload paths even when
    // the requested entry is absent, so they never fall through to host files.
    PackedTest {
        name: "packed::fs-virtual-root-boundary",
        directory: "fs-virtual-root-boundary",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const missingCode = (run, code) => assert.throws(run, { code });

assert.equal(fileURLToPath('file:///__thinpack__/data.txt'), '/__thinpack__/data.txt');
assert.equal(pathToFileURL('/__thinpack__/data.txt').href, 'file:///__thinpack__/data.txt');
assert.equal(fs.existsSync('/__thinpack__/data.txt'), true);
assert.equal(fs.existsSync('/__thinpack__/missing'), false);
assert.equal(fs.existsSync('/__thinpack__/missing/../data.txt'), false);

// `/app` is a normal host path namespace, never shadowed by the packed VFS.
assert.throws(
  () => fs.writeFileSync('/app/__thinpack_nonexistent_dir__/probe.txt', 'host'),
  (error) => error.code !== 'EROFS',
);
if (fs.existsSync('/app/data.txt')) {
  assert.notEqual(fs.readFileSync('/app/data.txt', 'utf8'), 'payload\n');
}

missingCode(() => fs.readFileSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.statSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.lstatSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.accessSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.readdirSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.readlinkSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.realpathSync('/__thinpack__/missing'), 'ENOENT');
missingCode(() => fs.readFileSync('/__thinpack__/missing/../data.txt'), 'ENOENT');
assert.equal(fs.readFileSync('/__thinpack__/sub/../data.txt', 'utf8'), 'payload\n');
assert.equal(fs.readFileSync(path.join('/__thinpack__/sub', '..', 'data.txt'), 'utf8'), 'payload\n');
assert.equal(fs.readFileSync(`${'/__thinpack__/sub'}/../data.txt`, 'utf8'), 'payload\n');

missingCode(() => fs.writeFileSync('/__thinpack__/new.txt', 'nope'), 'EROFS');
missingCode(() => fs.writeFileSync('/__thinpack__/data.txt', 'nope'), 'EROFS');
missingCode(() => fs.openSync('/__thinpack__/new.txt', 'w'), 'EROFS');
missingCode(() => fs.openSync('/__thinpack__/data.txt', 'r+'), 'EROFS');
missingCode(() => fs.appendFileSync('/__thinpack__/data.txt', 'nope'), 'EROFS');
missingCode(() => fs.mkdirSync('/__thinpack__/newdir'), 'EROFS');
missingCode(() => fs.mkdirSync('/__thinpack__/newdir', { recursive: true }), 'EROFS');
missingCode(() => fs.mkdirSync('/__thinpack__/data.txt'), 'EEXIST');
missingCode(() => fs.rmdirSync('/__thinpack__/newdir'), 'EROFS');
missingCode(() => fs.rmSync('/__thinpack__/missing', { force: true }), 'EROFS');
missingCode(() => fs.unlinkSync('/__thinpack__/missing'), 'EROFS');
missingCode(() => fs.chmodSync('/__thinpack__/data.txt', 0o600), 'EROFS');
missingCode(() => fs.utimesSync('/__thinpack__/data.txt', 1, 1), 'EROFS');
missingCode(() => fs.symlinkSync('/tmp', '/__thinpack__/link'), 'EROFS');
missingCode(() => fs.mkdtempSync('/__thinpack__/tmp-'), 'EROFS');
missingCode(() => fs.statfsSync('/__thinpack__/missing'), 'ENOENT');
assert.equal(typeof fs.statfsSync('/__thinpack__').bsize, 'number');
missingCode(() => fs.watch('/__thinpack__/data.txt'), 'ENOTSUP');
assert.equal(fs.existsSync('/__thinpack__/new.txt'), false);

const hostDir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-fs-boundary-'));
try {
  const hostFile = path.join(hostDir, 'host.txt');
  fs.writeFileSync(hostFile, 'host\n');
  assert.equal(fs.readFileSync(hostFile, 'utf8'), 'host\n');
  assert.equal(fs.statSync(hostFile).size, 5);
  const copied = path.join(hostDir, 'copied.txt');
  fs.copyFileSync('/__thinpack__/data.txt', copied);
  assert.equal(fs.readFileSync(copied, 'utf8'), 'payload\n');
  missingCode(() => fs.copyFileSync('/__thinpack__/missing', copied), 'ENOENT');
  missingCode(() => fs.copyFileSync('/__thinpack__/data.txt', '/__thinpack__/copied.txt'), 'EROFS');
  missingCode(() => fs.linkSync('/__thinpack__/data.txt', path.join(hostDir, 'hard')), 'EROFS');
  missingCode(() => fs.linkSync(hostFile, '/__thinpack__/hard'), 'EROFS');
  missingCode(() => fs.renameSync('/__thinpack__/data.txt', copied), 'EROFS');
  missingCode(() => fs.renameSync(hostFile, '/__thinpack__/moved.txt'), 'EROFS');
  const renamed = path.join(hostDir, 'renamed.txt');
  fs.renameSync(hostFile, renamed);
  assert.equal(fs.existsSync(hostFile), false);
  fs.mkdirSync(path.join(hostDir, 'subdir'));
  fs.rmSync(path.join(hostDir, 'subdir'), { recursive: true });
  fs.unlinkSync(renamed);

  await assert.rejects(fs.promises.readFile('/__thinpack__/missing'), { code: 'ENOENT' });
  await assert.rejects(fs.promises.stat('/__thinpack__/missing'), { code: 'ENOENT' });
  await assert.rejects(fs.promises.writeFile('/__thinpack__/new.txt', 'nope'), { code: 'EROFS' });
  await assert.rejects(fs.promises.open('/__thinpack__/data.txt', 'r+'), { code: 'EROFS' });
  await assert.rejects(fs.promises.mkdir('/__thinpack__/newdir'), { code: 'EROFS' });
  await assert.rejects(fs.promises.rm('/__thinpack__/missing', { force: true }), { code: 'EROFS' });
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
            ("/__thinpack__/data.txt", "payload\n"),
            ("/__thinpack__/sub/keep.txt", "keep\n"),
        ],
        capabilities: &["assert", "fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-open-as-blob",
        directory: "fs-open-as-blob",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"const assert = require('node:assert/strict');
const { Blob } = require('node:buffer');
const fs = require('node:fs');
(async () => {
  const blob = fs.openAsBlobSync('/__thinpack__/data.txt', { type: 'text/plain' });
  assert.ok(blob instanceof Blob);
  assert.equal(blob.size, 8);
  assert.equal(blob.type, 'text/plain');
  assert.equal(await blob.text(), 'payload\n');
  assert.equal(await fs.openAsBlob('/__thinpack__/data.txt').then((value) => value.text()), 'payload\n');
  assert.throws(() => fs.openAsBlobSync('/__thinpack__/missing'), {
    code: 'ENOENT',
    syscall: 'stat',
    path: '/__thinpack__/missing',
  });
  console.log('packed fs openAsBlob ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
            ),
            ("/__thinpack__/data.txt", "payload\n"),
        ],
        capabilities: &["assert", "buffer", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-watch-callback-unref",
        directory: "fs-watch-callback-unref",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const events = [];
const worker = new Worker(
  `
    import { parentPort } from 'node:worker_threads';
    import { helper } from '/__thinpack__/helper.mjs';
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
                "/__thinpack__/helper.mjs",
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
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const { Worker } = require('node:worker_threads');

const worker = new Worker('/__thinpack__/worker.js');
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
                "/__thinpack__/worker.js",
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
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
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
                "/__thinpack__/worker.mjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
    PackedTest {
        name: VFS_APP_DIRECT_ARGV_TEST_NAME,
        directory: "vfs-app-direct-argv",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                "console.log('MAIN_ARGS', JSON.stringify(process.argv.slice(2)));\n",
            ),
            (
                "/__thinpack__/sub.cjs",
                "console.log('SUB_RAN', JSON.stringify(process.argv.slice(2)));\n",
            ),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: BYTECODE_CACHE_MANIFEST_TEST_NAME,
        directory: "bytecode-cache-manifest-and-env",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                "const helper = require('./helper.cjs');\n\
                 if (helper.value !== 42) throw new Error('bad helper');\n\
                 console.log('manifest cache test ok');\n",
            ),
            ("/__thinpack__/helper.cjs", "exports.value = 42;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: VFS_SYMLINKS_TEST_NAME,
        directory: "fs-vfs-symlinks",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import fs from 'node:fs';

const target = '/__thinpack__/real/target.txt';
const link = '/__thinpack__/link.txt';
const chain = '/__thinpack__/chain.txt';
const pkgLink = '/__thinpack__/node_modules/pkg';
const pkgReal = '/__thinpack__/node_modules/.pnpm/pkg@1.0.0/node_modules/pkg';
const pkgIndex = `${pkgLink}/index.txt`;
const pkgIndexReal = `${pkgReal}/index.txt`;
const siblingReal = '/__thinpack__/node_modules/.pnpm/pkg@1.0.0/node_modules/sibling.txt';

// 1. readlink (sync, callback, promises)
assert.equal(fs.readlinkSync(link), target);
assert.equal(fs.readlinkSync(chain), link);
assert.equal(fs.readlinkSync(pkgLink), pkgReal);
assert.throws(() => fs.readlinkSync(target), { code: 'EINVAL' });
assert.throws(() => fs.readlinkSync('/__thinpack__/real'), { code: 'EINVAL' });
assert.throws(() => fs.readlinkSync(`${pkgLink}/`), { code: 'EINVAL' });
assert.throws(() => fs.readlinkSync('/__thinpack__/missing'), { code: 'ENOENT' });

assert.equal(await fs.promises.readlink(link), target);
assert.equal(await fs.promises.readlink(chain), link);
assert.equal(await fs.promises.readlink(pkgLink), pkgReal);
await assert.rejects(fs.promises.readlink(target), { code: 'EINVAL' });
await assert.rejects(fs.promises.readlink('/__thinpack__/missing'), { code: 'ENOENT' });

const cbReadlink = await new Promise((resolve, reject) =>
  fs.readlink(chain, (err, value) => (err ? reject(err) : resolve(value))),
);
assert.equal(cbReadlink, link);

// 2. lstat vs stat (sync, callback, promises, bigint)
const linkLstat = fs.lstatSync(link);
assert.equal(linkLstat.isSymbolicLink(), true);
assert.equal(linkLstat.isFile(), false);
assert.equal(linkLstat.isDirectory(), false);
assert.equal(linkLstat.mode, 0o120777);
assert.equal(linkLstat.size, target.length);
assert.ok(linkLstat.ino > 0);

const chainLstat = fs.lstatSync(chain);
assert.equal(chainLstat.isSymbolicLink(), true);
assert.equal(chainLstat.mode, 0o120777);
assert.notEqual(chainLstat.ino, linkLstat.ino);

const chainLstatBig = fs.lstatSync(chain, { bigint: true });
assert.equal(chainLstatBig.isSymbolicLink(), true);
assert.equal(chainLstatBig.mode, 0o120777n);
assert.equal(chainLstatBig.ino, BigInt(chainLstat.ino));

const pkgLstat = fs.lstatSync(pkgLink);
assert.equal(pkgLstat.isSymbolicLink(), true);
assert.equal(pkgLstat.isDirectory(), false);
assert.equal(pkgLstat.mode, 0o120777);

const pkgSlashLstat = fs.lstatSync(`${pkgLink}/`);
assert.equal(pkgSlashLstat.isSymbolicLink(), false);
assert.equal(pkgSlashLstat.isDirectory(), true);

const targetStat = fs.statSync(target);
const chainStat = fs.statSync(chain);
assert.equal(chainStat.isSymbolicLink(), false);
assert.equal(chainStat.isFile(), true);
assert.equal(chainStat.mode, 0o100644);
assert.equal(chainStat.size, 21);
assert.equal(chainStat.ino, targetStat.ino);

const pkgStat = fs.statSync(pkgLink);
assert.equal(pkgStat.isSymbolicLink(), false);
assert.equal(pkgStat.isDirectory(), true);

const asyncLinkLstat = await fs.promises.lstat(chain);
assert.equal(asyncLinkLstat.isSymbolicLink(), true);
assert.equal(asyncLinkLstat.mode, 0o120777);
const asyncChainStat = await fs.promises.stat(chain);
assert.equal(asyncChainStat.isFile(), true);
assert.equal(asyncChainStat.isSymbolicLink(), false);
assert.equal(asyncChainStat.size, 21);
await assert.rejects(fs.promises.lstat('/__thinpack__/missing'), { code: 'ENOENT' });

// 3. realpath (sync, sync.native, callback, callback.native, promises)
assert.equal(fs.realpathSync(link), target);
assert.equal(fs.realpathSync(chain), target);
assert.equal(fs.realpathSync(pkgLink), pkgReal);
assert.equal(fs.realpathSync(pkgIndex), pkgIndexReal);
assert.throws(() => fs.realpathSync('/__thinpack__/missing'), { code: 'ENOENT' });

assert.equal(fs.realpathSync.native(link), target);
assert.equal(fs.realpathSync.native(chain), target);
assert.equal(fs.realpathSync.native(pkgIndex), pkgIndexReal);
assert.equal(fs.realpathSync.native(`${pkgLink}/../sibling.txt`), siblingReal);
assert.throws(() => fs.realpathSync.native('/__thinpack__/missing'), { code: 'ENOENT' });

assert.equal(await fs.promises.realpath(link), target);
assert.equal(await fs.promises.realpath(chain), target);
assert.equal(await fs.promises.realpath(pkgIndex), pkgIndexReal);
assert.equal(await fs.promises.realpath(`${pkgLink}/../sibling.txt`), siblingReal);
await assert.rejects(fs.promises.realpath('/__thinpack__/missing'), { code: 'ENOENT' });

const cbRealpath = await new Promise((resolve, reject) =>
  fs.realpath(chain, (err, value) => (err ? reject(err) : resolve(value))),
);
assert.equal(cbRealpath, target);
const cbRealpathNative = await new Promise((resolve, reject) =>
  fs.realpath.native(pkgIndex, (err, value) => (err ? reject(err) : resolve(value))),
);
assert.equal(cbRealpathNative, pkgIndexReal);

// 4. Reads, open+fstat, and readdir({ withFileTypes: true }) through symlinks
assert.equal(fs.readFileSync(chain, 'utf8'), 'hello symlink target\n');
assert.equal(await fs.promises.readFile(pkgIndex, 'utf8'), 'from pnpm pkg\n');
const fd = fs.openSync(chain, 'r');
try {
  assert.equal(fs.fstatSync(fd).ino, targetStat.ino);
} finally {
  fs.closeSync(fd);
}

const dirents = fs.readdirSync('/__thinpack__/node_modules', { withFileTypes: true });
const pnpmEntry = dirents.find((entry) => entry.name === '.pnpm');
const pkgEntry = dirents.find((entry) => entry.name === 'pkg');
assert.ok(pnpmEntry && pnpmEntry.isDirectory() && !pnpmEntry.isSymbolicLink());
assert.ok(pkgEntry && pkgEntry.isSymbolicLink() && !pkgEntry.isDirectory() && !pkgEntry.isFile());

const asyncDirents = await fs.promises.readdir('/__thinpack__/node_modules', { withFileTypes: true });
const asyncPkgEntry = asyncDirents.find((entry) => entry.name === 'pkg');
assert.ok(asyncPkgEntry && asyncPkgEntry.isSymbolicLink());

console.log('fs vfs symlinks ok');
",
            ),
            ("/__thinpack__/real/target.txt", "hello symlink target\n"),
            (
                "/__thinpack__/node_modules/.pnpm/pkg@1.0.0/node_modules/pkg/index.txt",
                "from pnpm pkg\n",
            ),
            (
                "/__thinpack__/node_modules/.pnpm/pkg@1.0.0/node_modules/sibling.txt",
                "from sibling\n",
            ),
        ],
        capabilities: &["assert", "fs"],
        error: None,
    },
];
