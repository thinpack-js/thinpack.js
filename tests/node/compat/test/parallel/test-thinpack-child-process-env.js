'use strict';
// Regression: an absent `env` option inherits the parent environment, while an explicit
// object, even `{}` or one whose values are all `undefined`, clears it.

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');

process.env.THINPACK_CHILD_ENV_TEST = 'parent';
const script = 'process.stdout.write(JSON.stringify(process.env))';

const parseEnvText = (text) => {
  const env = JSON.parse(text);
  // macOS may add this platform text-encoding variable to any child process.
  if (process.platform === 'darwin') delete env.__CF_USER_TEXT_ENCODING;
  return env;
};
const parseEnv = (result) => {
  assert.equal(result.status, 0, result.stderr?.toString());
  return parseEnvText(result.stdout);
};

const inherited = spawnSync(process.execPath, ['-e', script], { encoding: 'utf8' });
assert.equal(parseEnv(inherited).THINPACK_CHILD_ENV_TEST, 'parent');

for (const env of [{}, { THINPACK_CHILD_ENV_TEST: undefined }]) {
  const result = spawnSync(process.execPath, ['-e', script], { encoding: 'utf8', env });
  assert.deepEqual(parseEnv(result), {});
}

const only = spawnSync(process.execPath, ['-e', script], {
  encoding: 'utf8',
  env: { THINPACK_ONLY: 'yes', DROPPED: undefined },
});
assert.deepEqual(parseEnv(only), { THINPACK_ONLY: 'yes' });

const collect = (child) => new Promise((resolve, reject) => {
  let stdout = '';
  let stderr = '';
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { stdout += chunk; });
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  child.on('error', reject);
  child.on('close', (code) => resolve({ code, stdout, stderr }));
});

(async () => {
  const inheritedChild = await collect(spawn(process.execPath, ['-e', script], {
    stdio: ['ignore', 'pipe', 'pipe'],
  }));
  assert.equal(inheritedChild.code, 0, inheritedChild.stderr);
  assert.equal(parseEnvText(inheritedChild.stdout).THINPACK_CHILD_ENV_TEST, 'parent');

  const clearedChild = await collect(spawn(process.execPath, ['-e', script], {
    env: {},
    stdio: ['ignore', 'pipe', 'pipe'],
  }));
  assert.equal(clearedChild.code, 0, clearedChild.stderr);
  assert.deepEqual(parseEnvText(clearedChild.stdout), {});

  const undefinedChild = await collect(spawn(process.execPath, ['-e', script], {
    env: { THINPACK_CHILD_ENV_TEST: undefined },
    stdio: ['ignore', 'pipe', 'pipe'],
  }));
  assert.equal(undefinedChild.code, 0, undefinedChild.stderr);
  assert.deepEqual(parseEnvText(undefinedChild.stdout), {});
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
