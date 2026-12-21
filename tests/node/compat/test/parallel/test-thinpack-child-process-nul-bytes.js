'use strict';
// Regression: NUL bytes in commands, arguments and environment entries must throw
// ERR_INVALID_ARG_VALUE instead of being split into extra argv or env entries by the
// NUL-joined wire format.

const assert = require('node:assert/strict');
const path = require('node:path');
const {
  spawn,
  spawnSync,
  exec,
  execFile,
  execFileSync,
  execSync,
  fork,
} = require('node:child_process');

const fixture = path.join(__dirname, '..', 'fixtures', 'child-process-stdio.js');

const assertInvalidValue = (fn, name) => {
  assert.throws(fn, (error) => {
    assert.equal(error.code, 'ERR_INVALID_ARG_VALUE');
    if (name !== undefined) assert.ok(error.message.includes(name), error.message);
    return true;
  });
};

assertInvalidValue(() => spawn(process.execPath, ['a\0b']), 'args[0]');
assertInvalidValue(() => spawn('ec\0ho'), 'file');
assertInvalidValue(
  () => spawn(process.execPath, [], { env: { A: 'a\0b' } }),
  "options.env['A']",
);
assertInvalidValue(
  () => spawn(process.execPath, [], { env: { 'A\0B': '1' } }),
  "options.env['A",
);
assertInvalidValue(
  () => spawn(process.execPath, ['-e', ''], { argv0: 'a\0b' }),
  'options.argv0',
);
assertInvalidValue(() => spawnSync(process.execPath, ['a\0b']), 'args[0]');
assertInvalidValue(() => spawnSync('ec\0ho'), 'file');
assertInvalidValue(
  () => spawnSync(process.execPath, [], { env: { A: 'a\0b' } }),
  "options.env['A']",
);
assertInvalidValue(() => execFileSync(process.execPath, ['a\0b']), 'args[0]');
assertInvalidValue(() => execSync('echo\0x'), 'command');
assertInvalidValue(() => exec('echo\0x', () => {}), 'command');
assertInvalidValue(() => execFile('ec\0ho', [], () => {}), 'file');
assertInvalidValue(
  () => fork(fixture, ['a\0b'], { execArgv: [] }),
  'args[1]',
);
assertInvalidValue(
  () => fork(fixture, [], { env: { A: 'a\0b' } }),
  "options.env['A']",
);
assertInvalidValue(() => fork('a\0b'), 'modulePath');
assertInvalidValue(
  () => fork(fixture, [], { execArgv: ['a\0b'] }),
  'options.execArgv[0]',
);
assertInvalidValue(
  () => fork(fixture, [], { execPath: '/bin/n\0ode' }),
  'options.execPath',
);
