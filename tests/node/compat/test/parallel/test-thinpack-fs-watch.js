'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-fs-watch-'));
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const waitForEvent = (watcher, predicate) =>
  new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      watcher.removeListener('change', onChange);
      reject(new Error('timed out waiting for fs.watch event'));
    }, 5000);
    function onChange(eventType, filename) {
      if (!predicate(eventType, filename)) return;
      clearTimeout(timer);
      watcher.removeListener('change', onChange);
      resolve([eventType, filename]);
    }
    watcher.on('change', onChange);
  });

(async () => {
  const watchers = [];
  try {
    const missing = path.join(root, 'missing');
    assert.throws(() => fs.watch(missing), (error) => {
      assert.equal(error.code, 'ENOENT');
      assert.equal(error.syscall, 'watch');
      assert.equal(error.path, missing);
      assert.equal(error.filename, missing);
      return true;
    });
    assert.throws(() => fs.watch(missing, { throwIfNoEntry: true }), {
      code: 'ENOENT',
      filename: missing,
    });

    for (const throwIfNoEntry of [false, 0, null]) {
      const watcher = fs.watch(missing, { throwIfNoEntry });
      let closed = 0;
      watcher.on('close', () => closed++);
      watcher.close();
      watcher.close();
      await delay(10);
      assert.equal(closed, 0);
    }

    {
      const dir = path.join(root, 'close-order');
      fs.mkdirSync(dir);
      const watcher = fs.watch(dir);
      watchers.push(watcher);
      const order = [];
      watcher.on('close', () => order.push('close'));
      watcher.close();
      order.push('after');
      assert.deepEqual(order, ['after']);
      await delay(20);
      assert.deepEqual(order, ['after', 'close']);
      watcher.close();
      await delay(20);
      assert.deepEqual(order, ['after', 'close']);
    }

    {
      const dir = path.join(root, 'renamed');
      const moved = path.join(root, 'moved');
      fs.mkdirSync(dir);
      const watcher = fs.watch(dir);
      watchers.push(watcher);
      const seen = [];
      const event = waitForEvent(watcher, (eventType, filename) => {
        seen.push([eventType, filename]);
        return filename === 'file.txt' &&
          (eventType === 'rename' || eventType === 'change');
      });
      await delay(100);
      fs.renameSync(dir, moved);
      await delay(100);
      fs.writeFileSync(path.join(moved, 'file.txt'), 'x');
      await event;
      assert.ok(seen.some(([, filename]) => filename === 'file.txt'));
      watcher.close();
    }

    {
      const dir = path.join(root, 'recursive-renamed');
      const sub = path.join(dir, 'sub');
      const renamedSub = path.join(dir, 'renamed-sub');
      fs.mkdirSync(sub, { recursive: true });
      const watcher = fs.watch(dir, { recursive: true });
      watchers.push(watcher);
      const relativeFile = path.join('renamed-sub', 'file.txt');
      const event = waitForEvent(watcher,
        (eventType, filename) => filename === relativeFile &&
          (eventType === 'rename' || eventType === 'change'));
      await delay(100);
      fs.renameSync(sub, renamedSub);
      await delay(100);
      fs.writeFileSync(path.join(renamedSub, 'file.txt'), 'x');
      await event;
      watcher.close();
    }

    {
      const dir = path.join(root, 'ignored');
      fs.mkdirSync(dir);
      const watcher = fs.watch(dir, {
        ignore: ['*.log', /\.tmp$/, (filename) => filename.startsWith('.')],
      });
      watchers.push(watcher);
      const seen = [];
      const event = waitForEvent(watcher, (eventType, filename) => {
        seen.push(filename);
        return filename === 'keep.txt';
      });
      await delay(100);
      fs.writeFileSync(path.join(dir, 'debug.log'), 'x');
      fs.writeFileSync(path.join(dir, 'temp.tmp'), 'x');
      fs.writeFileSync(path.join(dir, '.secret'), 'x');
      fs.writeFileSync(path.join(dir, 'keep.txt'), 'x');
      await event;
      assert.ok(!seen.includes('debug.log'));
      assert.ok(!seen.includes('temp.tmp'));
      assert.ok(!seen.includes('.secret'));
      watcher.close();
    }

    console.log('fs watch ok');
  } finally {
    for (const watcher of watchers) watcher.close();
    fs.rmSync(root, { recursive: true, force: true });
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
