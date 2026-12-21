'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const ops = globalThis.__thinpack.core.ops;
const originalRm = ops.op_fs_rm;
const originalRmAsync = ops.op_fs_rm_async;
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-rm-retries-'));

const fsError = (errno) => {
  const error = new Error(String(errno));
  error.name = 'FsError';
  return error;
};

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

(async () => {
  try {
    {
      const target = path.join(root, 'sync-success');
      fs.mkdirSync(target);
      fs.writeFileSync(path.join(target, 'file.txt'), 'x');
      let calls = 0;
      ops.op_fs_rm = (file, recursive) => {
        calls += 1;
        if (calls <= 2) throw fsError(-16); // EBUSY
        return originalRm(file, recursive);
      };
      const start = Date.now();
      fs.rmSync(target, { recursive: true, maxRetries: 2, retryDelay: 30 });
      const elapsed = Date.now() - start;
      assert.equal(calls, 3);
      assert.equal(fs.existsSync(target), false);
      // Retry delays escalate: 30ms + 60ms.
      assert.ok(elapsed >= 60, `rmSync retried after only ${elapsed}ms`);
      ops.op_fs_rm = originalRm;
    }

    {
      const target = path.join(root, 'sync-exhausted');
      fs.writeFileSync(target, 'x');
      let calls = 0;
      ops.op_fs_rm = () => {
        calls += 1;
        throw fsError(-16);
      };
      assert.throws(() => fs.rmSync(target, { maxRetries: 1, retryDelay: 5 }), {
        code: 'EBUSY',
        syscall: 'rm',
        path: target,
      });
      assert.equal(calls, 2);
      ops.op_fs_rm = originalRm;
    }

    {
      const target = path.join(root, 'sync-non-retryable');
      fs.writeFileSync(target, 'x');
      let calls = 0;
      ops.op_fs_rm = () => {
        calls += 1;
        throw fsError(-13); // EACCES
      };
      assert.throws(() => fs.rmSync(target, { maxRetries: 3, retryDelay: 0 }), {
        code: 'EACCES',
        syscall: 'rm',
        path: target,
      });
      assert.equal(calls, 1);
      ops.op_fs_rm = originalRm;
    }

    {
      const target = path.join(root, 'async-promises');
      fs.mkdirSync(target);
      fs.writeFileSync(path.join(target, 'file.txt'), 'x');
      let calls = 0;
      ops.op_fs_rm_async = async (file, recursive) => {
        calls += 1;
        if (calls <= 2) throw fsError(-16);
        return originalRmAsync(file, recursive);
      };
      const start = Date.now();
      await fs.promises.rm(target, { recursive: true, maxRetries: 2, retryDelay: 20 });
      const elapsed = Date.now() - start;
      assert.equal(calls, 3);
      assert.equal(fs.existsSync(target), false);
      assert.ok(elapsed >= 40, `fs.promises.rm retried after only ${elapsed}ms`);
      ops.op_fs_rm_async = originalRmAsync;
    }

    {
      const target = path.join(root, 'async-callback');
      fs.writeFileSync(target, 'x');
      let calls = 0;
      ops.op_fs_rm_async = async (file, recursive) => {
        calls += 1;
        if (calls === 1) throw fsError(-16);
        return originalRmAsync(file, recursive);
      };
      await new Promise((resolve, reject) => {
        fs.rm(target, { maxRetries: 1, retryDelay: 5 }, (error) => {
          if (error) reject(error);
          else resolve();
        });
      });
      assert.equal(calls, 2);
      assert.equal(fs.existsSync(target), false);
      ops.op_fs_rm_async = originalRmAsync;
    }

    // ENOENT during a retry is treated as success, matching Node's rm.
    {
      const target = path.join(root, 'missing-race');
      let calls = 0;
      ops.op_fs_rm = () => {
        calls += 1;
        throw fsError(-2);
      };
      fs.rmSync(target, { force: true, maxRetries: 2, retryDelay: 0 });
      assert.equal(calls, 1);
      ops.op_fs_rm = originalRm;
    }

    await delay(0);
    console.log('fs rm retries ok');
  } finally {
    ops.op_fs_rm = originalRm;
    ops.op_fs_rm_async = originalRmAsync;
    fs.rmSync(root, { recursive: true, force: true });
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
