'use strict';

const assert = require('node:assert/strict');
const { spawnSync, execFileSync } = require('node:child_process');

if (process.platform !== 'win32') {
  const outputLength = 256 * 1024;
  // The child fills stdout before it starts consuming the large stdin payload.
  const result = spawnSync(
    '/bin/sh',
    ['-c', `head -c ${outputLength} /dev/zero; cat >/dev/null`],
    { input: Buffer.alloc(1024 * 1024, 0x61) },
  );

  assert.equal(result.error, undefined);
  assert.equal(result.status, 0);
  assert.equal(result.stdout.length, outputLength);
  assert.ok(result.stdout.every((byte) => byte === 0));
}

// A child that exits without consuming all stdin closes the pipe; Node ignores that
// broken pipe and returns the child's status and output.
const input = Buffer.alloc(1024 * 1024, 0x61);
const unread = spawnSync(process.execPath, ['-e', 'process.stdout.write("ok")'], { input });
assert.equal(unread.error, undefined, unread.error && unread.error.message);
assert.equal(unread.status, 0);
assert.equal(unread.signal, null);
assert.equal(unread.stdout.toString(), 'ok');

const failed = spawnSync(process.execPath, ['-e', 'process.exit(7)'], { input });
assert.equal(failed.error, undefined, failed.error && failed.error.message);
assert.equal(failed.status, 7);

const unreadExec = execFileSync(
  process.execPath,
  ['-e', 'process.stdout.write("ok")'],
  { input },
);
assert.equal(unreadExec.toString(), 'ok');
