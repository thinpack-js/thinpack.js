'use strict';

// A Function-constructed dynamic import resolves relative to the script that created the
// function (Prettier's CLI launcher), and CallSite exposes the V8 accessors packages such
// as Express' depd read from Error.prepareStackTrace.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const frames = (() => {
  const prepareStackTrace = Error.prepareStackTrace;
  try {
    Error.prepareStackTrace = (_, callSites) => callSites;
    return new Error('probe').stack;
  } finally {
    Error.prepareStackTrace = prepareStackTrace;
  }
})();

assert.equal(Array.isArray(frames), true);
for (const name of [
  'isEval', 'getEvalOrigin', 'getScriptNameOrSourceURL', 'getThis', 'getTypeName',
  'getMethodName', 'isToplevel', 'isAsync', 'isPromiseAll', 'getPromiseIndex', 'getPosition',
]) {
  assert.equal(typeof frames[0][name], 'function', `missing CallSite#${name}`);
}
assert.equal(typeof frames[0].isEval(), 'boolean');

(async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-function-import-'));
  try {
    fs.writeFileSync(path.join(directory, 'target.mjs'), 'export default 42;\n');
    fs.writeFileSync(
      path.join(directory, 'caller.cjs'),
      'module.exports = new Function("specifier", "return import(specifier)");\n',
    );
    const dynamicImport = require(path.join(directory, 'caller.cjs'));
    assert.equal((await dynamicImport('./target.mjs')).default, 42);
    assert.equal((await dynamicImport(pathToFileURL(path.join(directory, 'target.mjs')).href)).default, 42);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
