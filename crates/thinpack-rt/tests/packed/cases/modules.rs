use super::super::PackedTest;

const LARGE_ESM_FILES: &[(&str, &str)] = &[
    (
        "/__thinpack__/main.mjs",
        "import { total } from './esm/registry.mjs';\nif (total !== 120) throw new Error(`unexpected total: ${total}`);\n",
    ),
    (
        "/__thinpack__/main-error.mjs",
        "import { total } from './esm/registry.mjs';\nimport './esm/missing-export.mjs';\nif (total !== 120) throw new Error(`unexpected total: ${total}`);\n",
    ),
    (
        "/__thinpack__/esm/registry.mjs",
        "import { groupA } from './groups/a.mjs';\nimport { groupB } from './groups/b.mjs';\nimport { groupC } from './groups/c.mjs';\nimport { groupD } from './groups/d.mjs';\nexport const total = groupA + groupB + groupC + groupD;\n",
    ),
    (
        "/__thinpack__/esm/groups/a.mjs",
        "import { part00 } from '../parts/part-00.mjs';\nimport { part01 } from '../parts/part-01.mjs';\nimport { part02 } from '../parts/part-02.mjs';\nimport { part03 } from '../parts/part-03.mjs';\nexport const groupA = part00 + part01 + part02 + part03;\n",
    ),
    (
        "/__thinpack__/esm/groups/b.mjs",
        "import { part04 } from '../parts/part-04.mjs';\nimport { part05 } from '../parts/part-05.mjs';\nimport { part06 } from '../parts/part-06.mjs';\nimport { part07 } from '../parts/part-07.mjs';\nexport const groupB = part04 + part05 + part06 + part07;\n",
    ),
    (
        "/__thinpack__/esm/groups/c.mjs",
        "import { part08 } from '../parts/part-08.mjs';\nimport { part09 } from '../parts/part-09.mjs';\nimport { part10 } from '../parts/part-10.mjs';\nimport { part11 } from '../parts/part-11.mjs';\nexport const groupC = part08 + part09 + part10 + part11;\n",
    ),
    (
        "/__thinpack__/esm/groups/d.mjs",
        "import { part12 } from '../parts/part-12.mjs';\nimport { part13 } from '../parts/part-13.mjs';\nimport { part14 } from '../parts/part-14.mjs';\nimport { part15 } from '../parts/part-15.mjs';\nexport const groupD = part12 + part13 + part14 + part15;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-00.mjs",
        "export const part00 = 0;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-01.mjs",
        "export const part01 = 1;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-02.mjs",
        "export const part02 = 2;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-03.mjs",
        "export const part03 = 3;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-04.mjs",
        "export const part04 = 4;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-05.mjs",
        "export const part05 = 5;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-06.mjs",
        "export const part06 = 6;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-07.mjs",
        "export const part07 = 7;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-08.mjs",
        "export const part08 = 8;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-09.mjs",
        "export const part09 = 9;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-10.mjs",
        "export const part10 = 10;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-11.mjs",
        "export const part11 = 11;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-12.mjs",
        "export const part12 = 12;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-13.mjs",
        "export const part13 = 13;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-14.mjs",
        "export const part14 = 14;\n",
    ),
    (
        "/__thinpack__/esm/parts/part-15.mjs",
        "export const part15 = 15;\n",
    ),
    (
        "/__thinpack__/esm/missing-export.mjs",
        "// The error variant reaches the full graph before this deliberate link error.\nimport { missingPart } from './parts/part-15.mjs';\nexport const value = missingPart;\n",
    ),
];

pub(super) const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::module-paths",
        directory: "module-paths",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');

// Payload paths are POSIX paths on every platform, so the ids JS reports must
// not pick up the host separators of a Windows build.
assert.deepEqual(
  {
    dirname: __dirname,
    filename: module.filename,
    relative: require.resolve('./main.js'),
    absolute: require.resolve('/__thinpack__/main.js'),
  },
  {
    dirname: '/__thinpack__',
    filename: '/__thinpack__/main.js',
    relative: '/__thinpack__/main.js',
    absolute: '/__thinpack__/main.js',
  },
);

// Node answers null only for a built-in, including built-ins that this template
// does not contain. `test` is a package name; Node exposes that built-in as
// `node:test`.
assert.equal(require.resolve.paths('fs'), null);
assert.equal(require.resolve.paths('node:fs'), null);
assert.equal(require.resolve.paths('node:test'), null);
assert.notEqual(require.resolve.paths('test'), null);
assert.notEqual(require.resolve.paths('node:missing'), null);

// Relative requests look in their own directory; bare and absolute requests
// stop walking node_modules at the virtual root (never probing host /node_modules)
// and then append the global paths.
assert.deepEqual(require.resolve.paths('./main.js'), ['/__thinpack__']);
assert.deepEqual(require.resolve.paths('../__thinpack__/main.js'), ['/__thinpack__']);
const lookup = require.resolve.paths('lodash');
assert.equal(lookup[0], '/__thinpack__/node_modules');
assert.ok(!lookup.includes('/node_modules'));
assert.ok(lookup.length > 1);

assert.throws(() => require.resolve.paths(), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => require.resolve.paths(null), { code: 'ERR_INVALID_ARG_TYPE' });
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::module-global-paths",
        directory: "module-global-paths",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');
const Module = require('node:module');
const path = require('node:path');

assert.ok(Array.isArray(Module.globalPaths));
assert.ok(Module.globalPaths.length > 0);
assert.ok(Module.globalPaths.every((entry) => typeof entry === 'string'));
const prefix = process.platform === 'win32'
  ? path.resolve(process.execPath, '..')
  : path.resolve(process.execPath, '..', '..');
assert.equal(Module.globalPaths.at(-1), path.resolve(prefix, 'lib', 'node'));

// Module.globalPaths is a mutable introspection copy; resolving reads the
// internal paths, as Node does.
const lookup = require.resolve.paths('lodash');
assert.deepEqual(lookup.slice(-Module.globalPaths.length), Module.globalPaths);
const original = Module.globalPaths;
Module.globalPaths = ['/custom'];
assert.deepEqual(
  require.resolve.paths('lodash').slice(-original.length),
  original,
);
Module._initPaths();
assert.deepEqual(Module.globalPaths, original);

// createRequire scopes the lookup to the file it names.
const custom = Module.createRequire('/__thinpack__/sub/main.js');
assert.deepEqual(custom.resolve.paths('./x'), ['/__thinpack__/sub']);
assert.deepEqual(custom.resolve.paths('../x'), ['/__thinpack__/sub']);
assert.deepEqual(
  custom.resolve.paths('lodash').slice(0, 2),
  ['/__thinpack__/sub/node_modules', '/__thinpack__/node_modules'],
);
assert.ok(!custom.resolve.paths('lodash').includes('/node_modules'));
assert.deepEqual(
  custom.resolve.paths('lodash').slice(-original.length),
  original,
);
assert.equal(custom.resolve.paths('fs'), null);
console.log('module global paths ok');
",
        )],
        capabilities: &["assert", "module"],
        error: None,
    },
    // The analyzer's format check rests on this: a packed `package.json` makes the
    // runtime read `.js` files as ES modules.
    PackedTest {
        name: "packed::esm-js-in-module-package",
        directory: "esm-js-in-module-package",
        entry: "/__thinpack__/main.js",
        files: &[
            ("/__thinpack__/package.json", r#"{"type": "module"}"#),
            (
                "/__thinpack__/main.js",
                "import { value } from './value.js';\n\
                 if (value !== 42) throw new Error(`unexpected value: ${value}`);\n",
            ),
            ("/__thinpack__/value.js", "export const value = 42;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    // TypeScript reaches the payload already stripped, so the loader only has to
    // read the extensions as the formats Node assigns them.
    PackedTest {
        name: "packed::typescript-module-formats",
        directory: "typescript-module-formats",
        entry: "/__thinpack__/main.ts",
        files: &[
            ("/__thinpack__/package.json", r#"{"type": "module"}"#),
            (
                "/__thinpack__/main.ts",
                r"
import { value } from './lib.mts';
import legacy from './legacy.cts';
if (value !== 41 || legacy !== 1) {
  throw new Error(`unexpected values: ${value} ${legacy}`);
}
console.log('startup complete');
",
            ),
            (
                "/__thinpack__/lib.mts",
                "export const value         = 41;\n",
            ),
            ("/__thinpack__/legacy.cts", "module.exports = 1;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    // When the ts_strip capability is linked (as in the full test template),
    // host .ts/.mts/.cts files are stripped on load while .tsx still fails with
    // ERR_UNKNOWN_FILE_EXTENSION. Absence of ts_strip is covered by thinpack-loader
    // unit tests in crates/thinpack-loader/src/tests/ts_strip.rs.
    PackedTest {
        name: "packed::host-typescript-diagnostic",
        directory: "host-typescript-diagnostic",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r"
import assert from 'node:assert/strict';
import fs from 'node:fs';
import Module from 'node:module';
import path from 'node:path';

const require = Module.createRequire(import.meta.url);
const { pathToFileURL } = require('node:url');
const tsFile = path.join(process.cwd(), 'host-typescript.ts');
const mtsFile = path.join(process.cwd(), 'host-typescript.mts');
const tsxFile = path.join(process.cwd(), 'host-typescript.tsx');
fs.writeFileSync(tsFile, 'const value: number = 41;\nmodule.exports = value;\n');
fs.writeFileSync(mtsFile, 'export const answer: number = 42;\n');
fs.writeFileSync(tsxFile, 'export const x = <div />;\n');

assert.equal(require(tsFile), 41);
assert.equal((await import(pathToFileURL(mtsFile).href)).answer, 42);
const checkTsx = (error) => {
  assert.equal(error.code, 'ERR_UNKNOWN_FILE_EXTENSION');
  return true;
};
assert.throws(() => require(tsxFile), checkTsx);
await assert.rejects(import(pathToFileURL(tsxFile).href), checkTsx);
console.log('startup complete');
",
        )],
        capabilities: &["assert", "fs", "module", "path", "ts_strip", "url"],
        error: None,
    },
    // A directory manifest may point outside its own directory; the payload Vfs
    // knows only normalized paths, so the resolver has to normalize the target.
    PackedTest {
        name: "packed::directory-main-outside-directory",
        directory: "directory-main-outside-directory",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                "const value = require('./lib');\n\
                 if (value !== 1) throw new Error(`unexpected value: ${value}`);\n",
            ),
            (
                "/__thinpack__/lib/package.json",
                r#"{"main": "../shared/entry.js"}"#,
            ),
            ("/__thinpack__/shared/entry.js", "module.exports = 1;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    // A packed app owns `/__thinpack__`, but a path outside it is a real path on the
    // machine, as the `fs` module has always treated it: a tool that loads a
    // file the user already has (ESLint's project flat config) gets it.
    PackedTest {
        name: "packed::host-module-paths",
        directory: "host-module-paths",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');

const directory = process.cwd();
const helper = path.join(directory, 'host-helper.cjs');
const cjsConfig = path.join(directory, 'host.config.cjs');
const esmHelper = path.join(directory, 'host-helper.mjs');
const esmConfig = path.join(directory, 'host.config.mjs');
fs.writeFileSync(helper, 'module.exports = "no-undef";\n');
fs.writeFileSync(
  cjsConfig,
  'module.exports = [{ rules: { [require("./host-helper.cjs")]: "error" } }];\n',
);
fs.writeFileSync(esmHelper, 'export const rule = "no-undef";\n');
fs.writeFileSync(
  esmConfig,
  'import { rule } from "./host-helper.mjs";\n' +
    'export default [{ rules: { [rule]: "error" } }];\n',
);

// CommonJS loaded by absolute path, resolving its own relative require.
const cjs = require(cjsConfig);
assert.equal(cjs[0].rules['no-undef'], 'error');

// A relative specifier in the payload still resolves inside `/__thinpack__`, even when
// the working directory has a file with that name.
fs.writeFileSync(path.join(directory, 'shadowed.cjs'), 'module.exports = 1;\n');
assert.throws(() => require('./shadowed.cjs'), /Cannot find module '\.\/shadowed\.cjs'/);

// The ES module equivalent, through the loader dynamic `import()` uses. The
// timer fails the test if the import never settles instead of exiting early.
const timer = setTimeout(() => {
  console.error('the host ES module import never settled');
  process.exit(1);
}, 2000);
import(`${pathToFileURL(esmConfig).href}?mtime=1`)
  .then(({ default: config }) => {
    clearTimeout(timer);
    assert.equal(config[0].rules['no-undef'], 'error');
  })
  .catch((error) => {
    console.error(error);
    process.exit(1);
  });
"#,
        )],
        capabilities: &["assert", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::commonjs-esm-diagnostic",
        directory: "commonjs-esm-diagnostic",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
import { readFileSync } from 'node:fs';
console.log(readFileSync);
",
        )],
        capabilities: &[],
        error: Some(&[
            "/__thinpack__/main.js is loaded as CommonJS; if it is an ES module, rename it to .mjs \
             or add \"type\": \"module\" to the nearest package.json.",
        ]),
    },
    PackedTest {
        name: "packed::commonjs-callsite-paths",
        directory: "commonjs-callsite-paths",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const path = require('node:path');
const { captureCallerFrame, getCallerFile } = require('./lib/caller.js');

const frame = captureCallerFrame();
assert.equal(frame.getFileName(), '/__thinpack__/lib/caller.js');
assert.equal(String(frame).includes('file:///'), false);

const callerFile = getCallerFile();
assert.equal(callerFile, '/__thinpack__/main.js');

// yargs.commandDir/get-caller-file derives the command directory from the
// caller frame and resolves it. A file:// URL becomes a relative `file:/__thinpack__`
// path under cwd instead of the payload directory.
const commandDir = path.resolve(path.dirname(callerFile), 'cmds');
assert.equal(commandDir.startsWith('file:'), false);
assert.equal(require(path.join(commandDir, 'hello.js')).command, 'hello');

(async () => {
  const esm = await import('./esm.mjs');
  assert.equal(esm.esmFileName, 'file:///__thinpack__/esm.mjs');
  assert.equal(esm.default, 'esm-default');
  let esmError;
  try { esm.fail(); } catch (error) { esmError = error; }
  assert.match(esmError.stack, /file:\/\/\/__thinpack__\/esm\.mjs:\d+/);

  // A Function-constructed dynamic import resolves relative to the CommonJS
  // module that created it, preserving Node's eval behavior for path frames.
  const dynamicImport = new Function('specifier', 'return import(specifier)');
  assert.equal((await dynamicImport('./esm.mjs')).default, 'esm-default');
  console.log('commonjs callsite paths ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/__thinpack__/lib/caller.js",
                r"
const getStack = () => {
  const previous = Error.prepareStackTrace;
  try {
    Error.prepareStackTrace = (_, frames) => frames;
    return new Error('probe').stack;
  } finally {
    Error.prepareStackTrace = previous;
  }
};

exports.captureCallerFrame = () => {
  const frame = getStack().find((entry) => entry.getFileName() === __filename);
  if (!frame) throw new Error('missing caller frame');
  return frame;
};

// Mirrors get-caller-file used by yargs.commandDir.
exports.getCallerFile = () => {
  const frame = getStack().find((entry) => {
    const file = entry.getFileName();
    return file !== undefined && file !== __filename && file.startsWith('/');
  });
  return frame?.getFileName();
};
",
            ),
            (
                "/__thinpack__/cmds/hello.js",
                "exports.command = 'hello';\n",
            ),
            (
                "/__thinpack__/esm.mjs",
                r"
const capture = () => {
  const previous = Error.prepareStackTrace;
  try {
    Error.prepareStackTrace = (_, frames) => frames;
    return new Error('probe').stack;
  } finally {
    Error.prepareStackTrace = previous;
  }
};
const frame = capture().find((entry) => (entry.getFileName() ?? '').endsWith('/esm.mjs'));
export const esmFileName = frame.getFileName();
export function fail() {
  throw new Error('esm boom');
}
export default 'esm-default';
",
            ),
        ],
        capabilities: &["assert", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::callsite-capture-stack",
        directory: "callsite-capture-stack",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const {
  captureCallSites,
  captureSkippingInner,
  captureStringStack,
  getCallerFile,
} = require('./lib/bindings.js');

// bindings@1.5.0 reads st[i].getFileName() with Error.captureStackTrace and
// assumes the top frame is the current script rather than a null native frame
// from the runtime's captureStackTrace wrapper.
const frames = captureCallSites();
assert.equal(frames[0].getFileName(), '/__thinpack__/lib/bindings.js');
assert.equal(frames[0].getFunctionName(), 'captureCallSites');
assert.equal(frames[0].isNative(), false);
assert.equal(frames.some((frame) => frame.getFileName() === 'eval_script'), false);
assert.equal(getCallerFile(), '/__thinpack__/main.js');

const skipped = captureSkippingInner();
assert.equal(skipped[0].getFileName(), '/__thinpack__/lib/bindings.js');
assert.equal(skipped[0].getFunctionName(), 'captureSkippingInner');

const stringStack = captureStringStack();
assert.equal(stringStack.startsWith('Error\n'), true);
assert.equal(stringStack.includes('eval_script'), false);
assert.equal(stringStack.includes('/__thinpack__/lib/bindings.js'), true);
console.log('callsite capture stack ok');
",
            ),
            (
                "/__thinpack__/lib/bindings.js",
                r"
function captureCallSites() {
  const dummy = {};
  const previous = Error.prepareStackTrace;
  Error.prepareStackTrace = (_, frames) => frames;
  try {
    Error.captureStackTrace(dummy);
    return dummy.stack;
  } finally {
    Error.prepareStackTrace = previous;
  }
}
exports.captureCallSites = captureCallSites;

// Mirrors bindings@1.5.0 getFileName(): walk past frames from the same file
// and return the first caller from another module.
function getFileName() {
  let fileName;
  const dummy = {};
  const previous = Error.prepareStackTrace;
  const previousLimit = Error.stackTraceLimit;
  Error.stackTraceLimit = 10;
  Error.prepareStackTrace = function (_, frames) {
    for (let index = 0; index < frames.length; index++) {
      fileName = frames[index].getFileName();
      if (fileName !== __filename) return;
    }
  };
  try {
    Error.captureStackTrace(dummy);
    void dummy.stack;
  } finally {
    Error.prepareStackTrace = previous;
    Error.stackTraceLimit = previousLimit;
  }
  return fileName;
}

function innerBindingCaller() {
  return getFileName();
}
exports.getCallerFile = function getCallerFile() {
  return innerBindingCaller();
};

function captureSkipping(target) {
  Error.captureStackTrace(target, captureSkipping);
}
function captureSkippingInner() {
  const dummy = {};
  const previous = Error.prepareStackTrace;
  Error.prepareStackTrace = (_, frames) => frames;
  try {
    captureSkipping(dummy);
    return dummy.stack;
  } finally {
    Error.prepareStackTrace = previous;
  }
}
exports.captureSkippingInner = captureSkippingInner;

function captureStringStack() {
  const dummy = {};
  Error.captureStackTrace(dummy);
  return dummy.stack;
}
exports.captureStringStack = captureStringStack;
",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-large-bundle",
        directory: "esm-large-bundle",
        entry: "/__thinpack__/main.mjs",
        files: LARGE_ESM_FILES,
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::esm-large-link-error",
        directory: "esm-large-link-error",
        entry: "/__thinpack__/main-error.mjs",
        files: LARGE_ESM_FILES,
        capabilities: &[],
        error: Some(&[
            "SyntaxError: The requested module './parts/part-15.mjs' does not provide an export named 'missingPart'",
            "file:///__thinpack__/esm/missing-export.mjs:2",
        ]),
    },
    PackedTest {
        name: "packed::esm-resolution-error",
        directory: "esm-resolution-error",
        entry: "/__thinpack__/main.mjs",
        files: &[
            ("/__thinpack__/main.mjs", "import './importer.mjs';"),
            ("/__thinpack__/importer.mjs", "import './missing.mjs';"),
        ],
        capabilities: &[],
        error: Some(&[
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '/__thinpack__/missing.mjs' imported from /__thinpack__/importer.mjs",
        ]),
    },
    PackedTest {
        name: "packed::esm-invalid-specifier-nul",
        directory: "esm-invalid-specifier-nul",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';

for (const [specifier, location] of [
  ['./raw.mjs', 'file:///__thinpack__/raw.mjs:2'],
  ['./escaped.mjs', 'file:///__thinpack__/escaped.mjs:2'],
]) {
  await assert.rejects(import(specifier), (error) => {
    assert.ok(error instanceof SyntaxError);
    assert.ok(error.message.includes('Invalid ESM import specifier'), error.message);
    assert.ok(error.message.includes(location), error.message);
    return true;
  });
}
",
            ),
            (
                "/__thinpack__/raw.mjs",
                "// Keep the invalid import on line two.\nimport './dependency.mjs\0';",
            ),
            (
                "/__thinpack__/escaped.mjs",
                r"// Keep the invalid import on line two.
import './dependency.mjs\u0000';",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-valid-undefined-package",
        directory: "esm-valid-undefined-package",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                "import value from 'undefined';\nif (value !== 'resolved package') throw new Error('wrong package value');\n",
            ),
            (
                "/__thinpack__/node_modules/undefined/index.js",
                "module.exports = 'resolved package';",
            ),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::esm-dynamic-resolution-error",
        directory: "esm-dynamic-resolution-error",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r#"
import assert from 'node:assert/strict';

await assert.rejects(import('./missing.mjs'), {
  name: 'Error',
  code: 'ERR_MODULE_NOT_FOUND',
  message: "Cannot find module '/__thinpack__/missing.mjs' imported from /__thinpack__/main.mjs",
  url: 'file:///__thinpack__/missing.mjs',
});
await assert.rejects(import('node:thinpack-missing'), {
  name: 'Error',
  code: 'ERR_UNKNOWN_BUILTIN_MODULE',
  message: 'No such built-in module: node:thinpack-missing',
});
"#,
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-dynamic-link-error",
        directory: "esm-dynamic-link-error",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r#"
import assert from 'node:assert/strict';

for (let i = 0; i < 2; i++) {
  await assert.rejects(import('./root.mjs'), (error) => {
    assert.ok(error instanceof SyntaxError);
    assert.equal(error.message,
      "The requested module './dependency.mjs' does not provide an export named 'missing'");
    assert.equal(error.code, undefined);
    assert.match(error.stack, /file:\/\/\/__thinpack__\/importer\.mjs:1/);
    return true;
  });
}
assert.equal(globalThis.dependencyEvaluated, undefined);
"#,
            ),
            ("/__thinpack__/root.mjs", "import './importer.mjs';"),
            (
                "/__thinpack__/importer.mjs",
                "import { missing } from './dependency.mjs';",
            ),
            (
                "/__thinpack__/dependency.mjs",
                "globalThis.dependencyEvaluated = true; export const present = 1;",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::import-meta-main",
        directory: "import-meta-main",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { depMain, nestedMain } from './dep.mjs';

assert.equal(typeof import.meta.main, 'boolean');
assert.equal(import.meta.main, true);
assert.equal(depMain, false);
assert.equal(nestedMain, false);
const dynamic = await import('./dynamic.mjs');
assert.equal(dynamic.main, false);

const cjs = spawnSync(process.execPath, ['/__thinpack__/cjs-entry.cjs'], { encoding: 'utf8' });
assert.equal(cjs.status, 0, cjs.stderr);
assert.equal(cjs.stdout.trim(), 'import meta cjs entry ok');
console.log('import meta main ok');
",
            ),
            (
                "/__thinpack__/dep.mjs",
                r"
import { main as nestedMain } from './nested.mjs';
export const depMain = import.meta.main;
export { nestedMain };
",
            ),
            (
                "/__thinpack__/nested.mjs",
                "export const main = import.meta.main;\n",
            ),
            (
                "/__thinpack__/dynamic.mjs",
                "export const main = import.meta.main;\n",
            ),
            (
                "/__thinpack__/cjs-entry.cjs",
                r"
const assert = require('node:assert/strict');

const required = require('./nested.mjs');
assert.equal(required.main, false);
import('./nested.mjs').then((module) => {
  assert.equal(module.main, false);
  console.log('import meta cjs entry ok');
}).catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::import-meta-resolve",
        directory: "import-meta-resolve",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';

assert.equal(import.meta.resolve('./dep.mjs'), new URL('./dep.mjs', import.meta.url).href);
assert.equal(import.meta.resolve('./missing.mjs'), new URL('./missing.mjs', import.meta.url).href);
assert.equal(import.meta.resolve('/abs.js'), new URL('/abs.js', import.meta.url).href);
assert.equal(import.meta.resolve('https://example.com/a.js'), 'https://example.com/a.js');
assert.equal(import.meta.resolve('node:fs'), 'node:fs');
assert.equal(import.meta.resolve('fs'), 'node:fs');
assert.equal(import.meta.resolve('pkg'), 'file:///__thinpack__/node_modules/pkg/index.js');
assert.equal(import.meta.resolve('pkg/sub'), 'file:///__thinpack__/node_modules/pkg/sub.js');
assert.equal(import.meta.resolve('pkg/package.json'), 'file:///__thinpack__/node_modules/pkg/package.json');
assert.throws(
  () => import.meta.resolve('pkg/private'),
  (error) => error.code === 'ERR_PACKAGE_PATH_NOT_EXPORTED',
);
assert.throws(
  () => import.meta.resolve('missing-pkg'),
  (error) => error.code === 'ERR_MODULE_NOT_FOUND',
);
console.log('import meta resolve ok');
",
            ),
            ("/__thinpack__/dep.mjs", "export {};\n"),
            (
                "/__thinpack__/node_modules/pkg/package.json",
                r#"{"name":"pkg","exports":{".":"./index.js","./sub":"./sub.js","./package.json":"./package.json"}}"#,
            ),
            (
                "/__thinpack__/node_modules/pkg/index.js",
                "export default 1;\n",
            ),
            (
                "/__thinpack__/node_modules/pkg/sub.js",
                "export default 2;\n",
            ),
            (
                "/__thinpack__/node_modules/pkg/private.js",
                "export default 3;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hook-awaits-io",
        directory: "esm-hook-awaits-io",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import module from 'node:module';

module.register('./hooks.mjs', import.meta.url, { data: { label: 'packed' } });
assert.equal((await import('./lib.mjs')).value, 'from async hook');
console.log('async loader hooks ok');
",
            ),
            (
                "/__thinpack__/hooks.mjs",
                r#"
import assert from 'node:assert/strict';
import fs from 'node:fs';

// Reading the running executable is genuine pending disk I/O, unlike a virtual
// `/__thinpack__` read or an already-settled promise.
const readHostFile = async () => {
  const handle = await fs.promises.open(process.execPath, 'r');
  try {
    const { bytesRead } = await handle.read(new Uint8Array(1), 0, 1, 0);
    assert.equal(bytesRead, 1);
  } finally {
    await handle.close();
  }
};

export async function initialize(data) {
  assert.deepEqual(data, { label: 'packed' });
  await readHostFile();
}

export async function resolve(specifier, context, nextResolve) {
  await readHostFile();
  return nextResolve(specifier, context);
}

export async function load(url, context, nextLoad) {
  await readHostFile();
  const result = await nextLoad(url, context);
  if (url.endsWith('/lib.mjs')) {
    return {
      format: 'module',
      source: "export const value = 'from async hook';",
      shortCircuit: true,
    };
  }
  return result;
}
"#,
            ),
            (
                "/__thinpack__/lib.mjs",
                "export const value = 'from the payload';\n",
            ),
        ],
        capabilities: &["assert", "fs", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-register-require-stays-sync",
        directory: "esm-register-require-stays-sync",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import { createRequire, register } from 'node:module';

register('./hooks.mjs', import.meta.url);
const require = createRequire(import.meta.url);
assert.equal(require('./lib.mjs').value, 'plain');
",
            ),
            (
                "/__thinpack__/hooks.mjs",
                r"
async function fail() {
  throw new Error('async hook ran during require()');
}

export { fail as resolve, fail as load };
",
            ),
            ("/__thinpack__/lib.mjs", "export const value = 'plain';\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hook-error",
        directory: "esm-hook-error",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import module from 'node:module';

module.register('./hooks.mjs', import.meta.url);

assert.equal((await import('./lib.mjs')).value, 'from the hook');

await assert.rejects(import('./veto.mjs'), (error) => {
  assert.ok(error instanceof SyntaxError);
  assert.equal(error.code, undefined);
  assert.equal(error.message, 'the hook refused ./veto.mjs');
  assert.match(error.stack, /\/__thinpack__\/hooks\.mjs/);
  return true;
});
",
            ),
            (
                "/__thinpack__/hooks.mjs",
                r#"
export function load(url, context, nextLoad) {
  if (url.endsWith('/lib.mjs')) {
    return { format: 'module', source: "export const value = 'from the hook';\n" };
  }
  return nextLoad(url, context);
}

export function resolve(specifier, context, nextResolve) {
  if (specifier === './veto.mjs') throw new SyntaxError('the hook refused ./veto.mjs');
  return nextResolve(specifier, context);
}
"#,
            ),
            (
                "/__thinpack__/lib.mjs",
                "export const value = 'from the payload';\n",
            ),
            ("/__thinpack__/veto.mjs", "export const value = 2;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::require-resolve-errors",
        directory: "require-resolve-errors",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');
assert.throws(() => require.resolve('./missing'), (error) => {
  assert.equal(error.code, 'MODULE_NOT_FOUND');
  assert.match(error.message, /^Cannot find module '\.\/missing'/);
  return true;
});
console.log('require.resolve errors ok');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::require-resolve-paths",
        directory: "require-resolve-paths",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

// The ordinary lookup still uses the caller.
assert.equal(require.resolve('caller-dep'), '/__thinpack__/node_modules/caller-dep/index.js');
assert.equal(
  require.resolve('caller-dep', { paths: undefined }),
  '/__thinpack__/node_modules/caller-dep/index.js',
);

// A supplied list replaces the caller's search paths and can point at the payload.
assert.equal(
  require.resolve('sub-dep', { paths: ['/__thinpack__/sub'] }),
  '/__thinpack__/sub/node_modules/sub-dep/index.js',
);
assert.equal(
  require.resolve('sub-dep', { paths: ['/__thinpack__/sub/../sub'] }),
  '/__thinpack__/sub/node_modules/sub-dep/index.js',
);
assert.equal(require.resolve('./local.js', { paths: ['/__thinpack__/sub'] }), '/__thinpack__/sub/local.js');

// A host directory outside the payload is read from the machine, not /__thinpack__.
const host = process.cwd();
const empty = path.join(host, 'empty');
fs.mkdirSync(empty);
fs.mkdirSync(path.join(host, 'node_modules/hostdep'), { recursive: true });
fs.writeFileSync(path.join(host, 'node_modules/hostdep/index.js'), 'module.exports = 1;\n');
assert.equal(
  require.resolve('hostdep', { paths: ['.'] }),
  path.join(host, 'node_modules/hostdep/index.js'),
);

// A missing explicit target does not fall back to the package beside the caller.
assert.throws(
  () => require.resolve('caller-dep', { paths: [empty] }),
  { code: 'MODULE_NOT_FOUND' },
);
assert.throws(() => require.resolve('caller-dep', { paths: [] }), { code: 'MODULE_NOT_FOUND' });
assert.throws(() => require.resolve('caller-dep', { paths: ['.'] }), { code: 'MODULE_NOT_FOUND' });

assert.throws(
  () => require.resolve('caller-dep', { paths: '/__thinpack__/sub' }),
  { code: 'ERR_INVALID_ARG_VALUE' },
);
assert.throws(
  () => require.resolve('caller-dep', { paths: [undefined] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
assert.throws(
  () => require.resolve('caller-dep', { paths: [,] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
// A bare request validates the whole list before resolving.
assert.throws(
  () => require.resolve('sub-dep', { paths: ['/__thinpack__/sub', 5] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
// A relative request walks the list, so a later invalid entry is never read.
assert.equal(
  require.resolve('./local.js', { paths: ['/__thinpack__/sub', 5] }),
  '/__thinpack__/sub/local.js',
);
assert.throws(
  () => require.resolve('./missing.js', { paths: ['/__thinpack__/sub', 5] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
// Node returns a builtin before validating the options object.
assert.equal(require.resolve('node:path', { paths: '/__thinpack__/sub' }), 'node:path');
assert.equal(require.resolve('node:path', { paths: [,] }), 'node:path');
console.log('require.resolve paths ok');
",
            ),
            (
                "/__thinpack__/node_modules/caller-dep/index.js",
                "module.exports = 'caller';\n",
            ),
            (
                "/__thinpack__/sub/node_modules/sub-dep/index.js",
                "module.exports = 'sub';\n",
            ),
            ("/__thinpack__/sub/local.js", "module.exports = 'local';\n"),
        ],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::babel-config-resolution",
        directory: "babel-config-resolution",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

// A JSON Babel config in a host directory resolves its preset from the packed
// Babel module's node_modules; an unrelated host directory still follows Node's
// explicit-paths contract and does not fall back.
const host = process.cwd();
const configDir = path.join(host, 'babel-config');
const emptyDir = path.join(host, 'empty');
fs.mkdirSync(configDir);
fs.mkdirSync(emptyDir);
fs.writeFileSync(path.join(configDir, '.babelrc'), 'config');
assert.equal(
  require.resolve('packed-preset', { paths: [configDir] }),
  '/__thinpack__/node_modules/packed-preset/index.js',
);
assert.throws(
  () => require.resolve('packed-preset', { paths: [emptyDir] }),
  { code: 'MODULE_NOT_FOUND' },
);
console.log('babel config resolution ok');
",
            ),
            (
                "/__thinpack__/node_modules/packed-preset/index.js",
                "module.exports = {};\n",
            ),
        ],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::module-parent",
        directory: "module-parent",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');
assert.equal(module.parent, null);
const child = require('./child.cjs');
assert.equal(child.parent, module);
assert.equal(require('./child.cjs').parent, module);
console.log('module.parent ok');
",
            ),
            (
                "/__thinpack__/child.cjs",
                "exports.parent = module.parent;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::module-require",
        directory: "module-require",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
assert.equal(typeof module.require, 'function');
assert.equal(Object.keys(module).includes('require'), false);
assert.equal(module.require('node:path').basename('/a/b.txt'), 'b.txt');
assert.equal(module.require('./child.cjs'), 42);
const childModule = require.cache[require.resolve('./child.cjs')];
assert.equal(typeof childModule.require, 'function');
assert.equal(childModule.require('./grandchild.cjs'), 7);
let missing;
try { module.require('./missing.cjs'); } catch (error) { missing = error; }
assert.equal(missing.code, 'MODULE_NOT_FOUND');
assert.ok(missing.message.includes('Require stack:'));
assert.ok(missing.message.includes('/__thinpack__/main.cjs'));
console.log('module.require ok');
",
            ),
            ("/__thinpack__/child.cjs", "module.exports = 42;\n"),
            ("/__thinpack__/grandchild.cjs", "module.exports = 7;\n"),
        ],
        capabilities: &["assert", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::module-preload",
        directory: "module-preload",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const Module = require('node:module');
assert.equal(typeof Module._preloadModules, 'function');
Module._preloadModules(undefined);
Module._preloadModules(null);
Module._preloadModules('ignored');
Module._preloadModules([]);
Module._preloadModules(['/__thinpack__/preload.cjs']);
assert.equal(globalThis.__preloaded, 42);
assert.throws(
  () => Module._preloadModules([7]),
  (error) => error.code === 'ERR_INVALID_ARG_TYPE',
);
console.log('module preload ok');
",
            ),
            (
                "/__thinpack__/preload.cjs",
                "globalThis.__preloaded = (globalThis.__preloaded ?? 0) + 42;\n",
            ),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::module-run-main",
        directory: "module-run-main",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');

assert.equal(typeof Module.runMain, 'function');
const savedArgv = process.argv;
process.argv = [savedArgv[0]];
assert.throws(
  () => Module.runMain(),
  (error) => error.code === 'ERR_MISSING_ARGS',
);
process.argv = savedArgv;

const file = path.join(process.cwd(), 'host-script.ts');
fs.writeFileSync(file, 'const value: number = 41;\nglobalThis.__ranMain = value + 1;\n');
Module._extensions['.ts'] = function (module, filename) {
  const source = fs.readFileSync(filename, 'utf8').replace(/: number/g, '');
  module._compile(source, filename);
};
process.argv = [savedArgv[0], file];
Module.runMain();
assert.equal(globalThis.__ranMain, 42);
console.log('module.runMain ok');
",
        )],
        capabilities: &["assert", "fs", "module", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::module-compile",
        directory: "module-compile",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r#"
const assert = require('node:assert/strict');
const Module = require('node:module');

const filename = '/__thinpack__/sub/generated.cjs';
const generated = new Module(filename, module);
generated.filename = filename;
const initial = generated.exports;
generated._compile(
  `"use strict";
const assert = require('node:assert/strict');
const initial = exports;
module.initialExports = initial;
module.compiledThis = this;
assert.equal(this, initial);
assert.equal(module.exports, initial);
assert.equal(require('./dep.cjs'), 42);
assert.equal(require('./dep.cjs'), 42);
assert.equal(require.cache['/__thinpack__/sub/dep.cjs'].exports, 42);
assert.equal(require.cache['/__thinpack__/sub/generated.cjs'], undefined);
module.exports = {
  value: require('./dep.cjs'),
  filename: __filename,
  dirname: __dirname,
  sameThis: this === initial,
};
module.compiledThisAfter = this;`,
  filename,
);

assert.equal(generated.initialExports, initial);
assert.equal(generated.compiledThis, initial);
assert.equal(generated.compiledThisAfter, initial);
assert.deepEqual(generated.exports, {
  value: 42,
  filename,
  dirname: '/__thinpack__/sub',
  sameThis: true,
});
assert.equal(generated.loaded, false);
assert.equal(Module._cache[filename], undefined);
assert.equal(Module._cache['/__thinpack__/sub/dep.cjs'].exports, 42);
console.log('module compile ok');
"#,
            ),
            ("/__thinpack__/sub/dep.cjs", "module.exports = 42;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::builtin-named-exports",
        directory: "builtin-named-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"import { createRequire, register } from 'node:module';
import { join, sep } from 'node:path';
import { Readable } from 'node:stream';
if (typeof createRequire !== 'function' || typeof register !== 'function') {
  throw new Error('builtin named exports are missing');
}
if (typeof Readable !== 'function') throw new Error('stream.Readable is missing');
if (join('a', 'b') !== `a${sep}b`) throw new Error('path.join mismatch');
if (typeof createRequire(import.meta.url).resolve('node:path') !== 'string') {
  throw new Error('createRequire mismatch');
}
// `events` names EventEmitter only through an alias assignment; a pass-through load hook
// must keep the names the runtime discovered when the import was resolved.
register(new URL('./hooks.mjs', import.meta.url));
const { EventEmitter } = await import('node:events');
if (typeof EventEmitter !== 'function') {
  throw new Error('load hook dropped builtin named exports');
}
console.log('builtin named exports ok');
",
            ),
            (
                "/__thinpack__/hooks.mjs",
                "export function load(url, context, nextLoad) {\n  return nextLoad(url, context);\n}\n",
            ),
        ],
        capabilities: &["events"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-named-exports",
        directory: "fs-named-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"import {
  Dir,
  FileReadStream,
  FileWriteStream,
  ReadStream,
  Utf8Stream,
  WriteStream,
  opendir,
  opendirSync,
  promises,
  promises as promisesAgain,
} from 'node:fs';
import { createRequire } from 'node:module';

if (promises !== promisesAgain) throw new Error('fs.promises identity mismatch');
for (const [name, value] of Object.entries({
  Dir, FileReadStream, FileWriteStream, ReadStream, Utf8Stream, WriteStream, opendir, opendirSync,
})) {
  if (typeof value !== 'function') throw new Error(`fs.${name} is not a function`);
}

// The named export must not have replaced Node's lazy getter.
const fs = createRequire(import.meta.url)('node:fs');
const descriptor = Object.getOwnPropertyDescriptor(fs, 'promises');
if (typeof descriptor.get !== 'function' || 'value' in descriptor) {
  throw new Error('fs.promises is no longer a getter');
}
if (fs.promises !== promises) throw new Error('fs.promises differs from the named export');
if ((await promises.readFile('/__thinpack__/fixture.txt', 'utf8')).trim() !== 'fs named exports ok') {
  throw new Error('fs.promises.readFile mismatch');
}
console.log('fs named exports ok');
",
            ),
            ("/__thinpack__/fixture.txt", "fs named exports ok\n"),
        ],
        capabilities: &["fs", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-named-exports-missing",
        directory: "fs-named-exports-missing",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            "import { notAnExport } from 'node:fs';\nconsole.log(notAnExport);\n",
        )],
        capabilities: &["fs"],
        error: Some(&[
            "The requested module 'node:fs' does not provide an export named 'notAnExport'",
        ]),
    },
    PackedTest {
        name: "packed::util-named-exports",
        directory: "util-named-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r"import util, { MIMEType, parseArgs } from 'node:util';
import { createRequire } from 'node:module';
const cjs = createRequire(import.meta.url)('node:util');
if (util !== cjs || parseArgs !== cjs.parseArgs || MIMEType !== cjs.MIMEType) {
  throw new Error('util export identity mismatch');
}
const { values } = parseArgs({ args: ['--flag'], options: { flag: { type: 'boolean' } } });
if (values.flag !== true) throw new Error('parseArgs mismatch');
",
        )],
        capabilities: &["util", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::cjs-named-exports",
        directory: "cjs-named-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                "import value, { a, b, c } from './lib.cjs';\nif (a !== 1 || b !== 2 || c !== 3 || value.default !== 4 || value['a-b'] !== 5 || value.class !== 6) throw new Error('named exports');\nconsole.log('cjs named exports ok');\n",
            ),
            (
                "/__thinpack__/lib.cjs",
                "module.exports = require('./inner.cjs');\n",
            ),
            (
                "/__thinpack__/inner.cjs",
                "exports.a = 1;\nexports.b = 2;\nexports.c = 3;\nexports.default = 4;\nexports['a-b'] = 5;\nexports.class = 6;\n",
            ),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::node-scheme-only-builtin-aliases",
        directory: "node-scheme-only-builtin-aliases",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');

assert.equal(require('sqlite').name, 'npm-sqlite');
for (const name of ['test', 'sea']) {
  assert.throws(() => require(name), { code: 'MODULE_NOT_FOUND' }, `bare ${name} alias`);
}
assert.equal(typeof require('node:sqlite').DatabaseSync, 'function');
assert.equal(typeof require('node:test'), 'function');
assert.equal(typeof require('node:sea'), 'object');
console.log('node scheme only builtins ok');
",
            ),
            (
                "/__thinpack__/node_modules/sqlite/package.json",
                r#"{ "name": "sqlite", "main": "index.js" }"#,
            ),
            (
                "/__thinpack__/node_modules/sqlite/index.js",
                "module.exports = { name: 'npm-sqlite' };\n",
            ),
        ],
        capabilities: &["assert", "sea", "sqlite", "test"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-dynamic-import-after-tla-graph",
        directory: "esm-dynamic-import-after-tla-graph",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/dep.mjs",
                "await Promise.resolve();\nexport const value = 7;\n",
            ),
            (
                "/__thinpack__/mid.mjs",
                "import { value } from './dep.mjs';\nexport const doubled = value * 2;\n",
            ),
            (
                "/__thinpack__/later.mjs",
                "import { doubled } from './mid.mjs';\nexport const value = doubled;\n",
            ),
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import { doubled } from './mid.mjs';
assert.equal(doubled, 14);
const module = await import('./mid.mjs');
assert.equal(module.doubled, 14);
const later = await import('./later.mjs');
assert.equal(later.value, 14);
console.log('esm dynamic import tla graph ok');
",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hashbang-nested-require-hooks",
        directory: "esm-hashbang-nested-require-hooks",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import Module from 'node:module';
import hashbangValue from './hashbang.cjs';

assert.equal(hashbangValue, 'hashbang loaded');
let resolvedHookedEsm = false;
Module.registerHooks({
  resolve(specifier, context, nextResolve) {
    const result = nextResolve(specifier, context);
    if (specifier === './hooked.mjs') resolvedHookedEsm = true;
    return result;
  },
});
const require = Module.createRequire(import.meta.url);
assert.equal(require('./outer.cjs'), 42);
assert.equal((await import('./hooked.mjs')).value, 'sync hook import');
assert.equal(resolvedHookedEsm, true);
console.log('esm hashbang nested require hooks ok');
",
            ),
            (
                "/__thinpack__/hooked.mjs",
                "export const value = 'sync hook import';\n",
            ),
            (
                "/__thinpack__/hashbang.cjs",
                "#!/usr/bin/env node\nmodule.exports = 'hashbang loaded';\n",
            ),
            (
                "/__thinpack__/outer.cjs",
                "module.exports = require('./inner.cjs');\n",
            ),
            (
                "/__thinpack__/inner.cjs",
                "module.exports = require('./dep.mjs').value;\n",
            ),
            ("/__thinpack__/dep.mjs", "export const value = 42;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::module-source-map-surface",
        directory: "module-source-map-surface",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r"
import assert from 'node:assert/strict';
import {
  SourceMap,
  findPackageJSON,
  findSourceMap,
  getSourceMapsSupport,
  setSourceMapsSupport,
} from 'node:module';
assert.equal(typeof SourceMap, 'function');
assert.equal(typeof findSourceMap, 'function');
assert.equal(findSourceMap('file:///__thinpack__/main.mjs'), undefined);
assert.equal(findPackageJSON('node:path'), undefined);
const map = new SourceMap({ version: 3, sources: [], names: [], mappings: '' });
assert.deepEqual(map.payload, { version: 3, sources: [], names: [], mappings: '' });
assert.deepEqual(map.findEntry(1, 1), {});
const support = getSourceMapsSupport();
assert.equal(support.enabled, false);
assert.equal(support.nodeModules, false);
assert.equal(support.generatedCode, false);
setSourceMapsSupport(true, { nodeModules: true, generatedCode: true });
assert.deepEqual({ ...getSourceMapsSupport() }, {
  enabled: true,
  nodeModules: true,
  generatedCode: true,
});
assert.throws(() => setSourceMapsSupport(1), { code: 'ERR_INVALID_ARG_TYPE' });
console.log('module source maps ok');
",
        )],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::require-cache-excludes-builtins",
        directory: "require-cache-excludes-builtins",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
assert.equal('node:fs' in require.cache, false);
assert.equal('fs' in require.cache, false);
assert.equal('node:path' in require.cache, false);
for (const key of Object.keys(require.cache)) {
  assert.ok(key.startsWith('/__thinpack__/'), key);
  delete require.cache[key];
}
assert.equal(require('node:fs'), fs);
assert.equal(require('node:path'), path);
assert.equal(typeof fs.readFileSync, 'function');
console.log('builtin cache separation ok');
",
        )],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::module-named-exports",
        directory: "module-named-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
                r"
import assert from 'node:assert/strict';
import Module, {
  _findPath,
  _pathCache,
  _resolveLookupPaths,
  constants,
  stripTypeScriptTypes,
} from 'node:module';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const cjs = require('module');
assert.equal(Module, cjs);
assert.equal(Module._findPath, _findPath);
assert.equal(Module._pathCache, _pathCache);
assert.equal(Module._resolveLookupPaths, _resolveLookupPaths);
assert.equal(Module.constants, constants);
assert.equal(Module.stripTypeScriptTypes, stripTypeScriptTypes);
assert.equal(Object.getPrototypeOf(constants), null);
assert.deepEqual({ ...constants.compileCacheStatus }, {
  FAILED: 0,
  ENABLED: 1,
  ALREADY_ENABLED: 2,
  DISABLED: 3,
});

assert.equal(_resolveLookupPaths('node:fs', {}), null);
assert.deepEqual(_resolveLookupPaths('./sibling.js', {}), ['.']);
assert.deepEqual(
  _resolveLookupPaths('./sibling.js', { id: '/__thinpack__/main.mjs', filename: '/__thinpack__/main.mjs' }),
  ['/__thinpack__'],
);
const lookup = _resolveLookupPaths('lodash', { id: '/__thinpack__/sub/main.cjs', filename: '/__thinpack__/sub/main.cjs' });
assert.ok(Array.isArray(lookup));
assert.equal(lookup[0], '/__thinpack__/sub/node_modules');

assert.equal(_findPath('./fixture.cjs', ['/__thinpack__']), '/__thinpack__/fixture.cjs');
assert.equal(_findPath('/__thinpack__/fixture.cjs', []), '/__thinpack__/fixture.cjs');
assert.equal(_findPath('./missing.cjs', ['/__thinpack__']), false);
assert.equal(_findPath('./fixture.cjs', []), false);
assert.ok(Object.keys(_pathCache).length > 0);
assert.throws(() => _findPath('./fixture.cjs', [7]), { code: 'ERR_INVALID_ARG_TYPE' });

const originalEmitWarning = process.emitWarning;
process.emitWarning = () => {};
try {
  assert.equal(stripTypeScriptTypes('let value: number = 1;'), 'let value         = 1;');
  assert.equal(
    stripTypeScriptTypes('let value: number = 1;', { sourceUrl: 'value.ts' }),
    'let value         = 1;\n\n//# sourceURL=value.ts',
  );
  assert.throws(
    () => stripTypeScriptTypes('enum Choice { A }'),
    (error) => error instanceof SyntaxError &&
      error.code === 'ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX',
  );
  assert.throws(
    () => stripTypeScriptTypes('const value: number = ;'),
    (error) => error instanceof SyntaxError && error.code === 'ERR_INVALID_TYPESCRIPT_SYNTAX',
  );
  assert.throws(() => stripTypeScriptTypes('let value: number = 1;', { mode: 'transform' }),
    { code: 'ERR_INVALID_ARG_VALUE' });
  assert.throws(() => stripTypeScriptTypes('let value: number = 1;', { sourceUrl: 1 }),
    { code: 'ERR_INVALID_ARG_TYPE' });
  assert.throws(() => stripTypeScriptTypes('let value: number = 1;', { sourceMap: true }),
    { code: 'ERR_INVALID_ARG_VALUE' });
} finally {
  process.emitWarning = originalEmitWarning;
}
console.log('module named exports ok');
",
            ),
            ("/__thinpack__/fixture.cjs", "module.exports = 42;\n"),
        ],
        capabilities: &["assert", "module", "ts_strip"],
        error: None,
    },
    PackedTest {
        name: "packed::require-esm-esmodule-interop",
        directory: "require-esm-esmodule-interop",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');

const envPaths = require('./env-paths.mjs');
const __importDefault = (mod) => mod && mod.__esModule ? mod : { default: mod };
const wrapped = __importDefault(envPaths);
assert.equal(typeof wrapped.default, 'function');
assert.equal(wrapped.default('cache'), '/tmp/cache');
assert.deepEqual(
  Object.keys(envPaths),
  ['__esModule', 'bump', 'count', 'default', 'named'],
);
assert.deepEqual(
  Object.getOwnPropertyDescriptor(envPaths, '__esModule'),
  { value: true, writable: true, enumerable: true, configurable: false },
);
assert.equal(Object.getPrototypeOf(envPaths), null);
assert.equal(Object.isExtensible(envPaths), false);
assert.equal(Object.prototype.toString.call(envPaths), '[object Module]');
assert.equal(envPaths.count, 0);
envPaths.bump();
assert.equal(envPaths.count, 1);

const noDefault = require('./no-default.mjs');
assert.deepEqual(Object.keys(noDefault), ['value']);
assert.equal(Object.hasOwn(noDefault, '__esModule'), false);

const override = require('./override.mjs');
assert.equal(override.__esModule, false);
assert.deepEqual(Object.keys(override), ['__esModule', 'default']);

const direct = require('./direct.mjs');
assert.deepEqual(direct, { answer: 9 });

console.log('require(esm) esModule interop ok');
",
            ),
            (
                "/__thinpack__/env-paths.mjs",
                r"
export let count = 0;
export function bump() { count += 1; }
export const named = 'named';
export default function envPaths(name) { return '/tmp/' + name; }
",
            ),
            ("/__thinpack__/no-default.mjs", "export const value = 7;\n"),
            (
                "/__thinpack__/override.mjs",
                "export const __esModule = false;\nexport default 3;\n",
            ),
            (
                "/__thinpack__/direct.mjs",
                "const value = { answer: 9 };\nexport { value as 'module.exports' };\nexport default 1;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::uncaught-exception-formatting",
        directory: "uncaught-exception-formatting",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r#"
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');

const cjs = spawnSync(process.execPath, ['/__thinpack__/boom.js'], { encoding: 'utf8' });
assert.notEqual(cjs.status, 0);
assert.equal(cjs.stderr.split('Error: boom').length - 1, 1, cjs.stderr);
assert.match(
  cjs.stderr,
  /^\/__thinpack__\/boom\.js:1\nthrow new Error\("boom"\)\n {10}\^\n\nError: boom\n    at Object\.<anonymous> \(\/__thinpack__\/boom\.js:1:11\)\n$/,
  cjs.stderr,
);

const indented = spawnSync(process.execPath, ['/__thinpack__/indented.js'], { encoding: 'utf8' });
assert.notEqual(indented.status, 0);
assert.equal(indented.stderr.split('Error: indented').length - 1, 1, indented.stderr);
assert.match(
  indented.stderr,
  /^\/__thinpack__\/indented\.js:2\n\t  throw new Error\("indented"\)\n\t {12}\^\n\nError: indented\n    at Object\.<anonymous> \(\/__thinpack__\/indented\.js:2:14\)\n$/,
  indented.stderr,
);

const esm = spawnSync(process.execPath, ['/__thinpack__/boom.mjs'], { encoding: 'utf8' });
assert.notEqual(esm.status, 0);
assert.equal(esm.stderr.split('Error: esm boom').length - 1, 1, esm.stderr);
assert.match(
  esm.stderr,
  /^file:\/\/\/__thinpack__\/boom\.mjs:1\nthrow new Error\("esm boom"\)\n {10}\^\n\nError: esm boom\n    at <anonymous> \(file:\/\/\/__thinpack__\/boom\.mjs:1:11\)\n$/,
  esm.stderr,
);

const evalRun = spawnSync(process.execPath, ['-e', 'throw new Error("eval boom")'], {
  encoding: 'utf8',
});
assert.notEqual(evalRun.status, 0);
assert.equal(evalRun.stderr.split('Error: eval boom').length - 1, 1, evalRun.stderr);
assert.match(
  evalRun.stderr,
  /^\[eval\]:1\nthrow new Error\("eval boom"\)\n {10}\^\n\nError: eval boom\n    at \[eval\]:1:11\n$/,
  evalRun.stderr,
);

// Non-Error thrown values must not fabricate `Error: `.
for (const [expr, expected] of [
  ['throw "oops"', 'oops\n'],
  ['throw 42', '42\n'],
  ['throw { a: 1 }', '{ a: 1 }\n'],
  ['throw null', 'null\n'],
  ['throw undefined', 'undefined\n'],
]) {
  const res = spawnSync(process.execPath, ['-e', expr], { encoding: 'utf8' });
  assert.notEqual(res.status, 0);
  assert.equal(res.stderr, expected, expr + ' -> ' + JSON.stringify(res.stderr));
}

// Error with custom enumerable properties renders them in `{ ... }` (not `Error [E_CUSTOM]:`).
const customProps = spawnSync(
  process.execPath,
  ['-e', 'const e = new Error("fail"); e.code = "E_CUSTOM"; e.extra = { x: 1 }; throw e'],
  { encoding: 'utf8' },
);
assert.notEqual(customProps.status, 0);
assert.match(
  customProps.stderr,
  /^\[eval\]:1\nconst e = new Error\("fail"\); e\.code = "E_CUSTOM"; e\.extra = \{ x: 1 \}; throw e\n {14}\^\n\nError: fail\n    at \[eval\]:1:15 \{\n  code: 'E_CUSTOM',\n  extra: \{ x: 1 \}\n\}\n$/,
  customProps.stderr,
);

// Error with `cause` renders `[cause]:`.
const withCause = spawnSync(
  process.execPath,
  ['-e', 'const inner = new Error("inner");\nthrow new Error("outer", { cause: inner });'],
  { encoding: 'utf8' },
);
assert.notEqual(withCause.status, 0);
assert.match(
  withCause.stderr,
  /^\[eval\]:2\nthrow new Error\("outer", \{ cause: inner \}\);\n +\^\n\nError: outer\n    at \[eval\]:2:\d+ \{\n  \[cause\]: Error: inner\n      at \[eval\]:1:19\n\}\n$/,
  withCause.stderr,
);

// Node internal `ERR_*` preserves `Name [ERR_...]: message` header and `{ code }` property.
const internalErr = spawnSync(
  process.execPath,
  ['-e', 'require("node:buffer").Buffer.from(123)'],
  { encoding: 'utf8' },
);
assert.notEqual(internalErr.status, 0);
assert.ok(internalErr.stderr.includes('TypeError [ERR_INVALID_ARG_TYPE]: '), internalErr.stderr);
assert.ok(internalErr.stderr.includes("  code: 'ERR_INVALID_ARG_TYPE'\n"), internalErr.stderr);
assert.equal(internalErr.stderr.includes('thinpack:loader'), false, internalErr.stderr);

// AggregateError renders `[errors]: [...]`.
const agg = spawnSync(
  process.execPath,
  ['-e', 'throw new AggregateError([new Error("a"), new TypeError("b")], "many")'],
  { encoding: 'utf8' },
);
assert.notEqual(agg.status, 0);
assert.ok(agg.stderr.includes('AggregateError: many\n'), agg.stderr);
assert.ok(agg.stderr.includes('[errors]: [\n'), agg.stderr);
assert.ok(agg.stderr.includes('Error: a\n'), agg.stderr);
assert.ok(agg.stderr.includes('TypeError: b\n'), agg.stderr);
assert.equal(agg.stderr.includes('thinpack:loader'), false, agg.stderr);

// Unhandled promise rejection with Error renders snippet + clean stack.
const rej = spawnSync(process.execPath, ['-e', 'Promise.reject(new Error("rej"))'], {
  encoding: 'utf8',
});
assert.notEqual(rej.status, 0);
assert.match(
  rej.stderr,
  /^\[eval\]:1\nPromise\.reject\(new Error\("rej"\)\)\n {19}\^\n\nError: rej\n    at \[eval\]:1:20\n$/,
  rej.stderr,
);

// SyntaxError renders source line + caret with no internal loader/engine frames.
const syn = spawnSync(process.execPath, ['/__thinpack__/syn.js'], { encoding: 'utf8' });
assert.notEqual(syn.status, 0);
assert.match(syn.stderr, /^\/__thinpack__\/syn\.js:2\nconst x = ;\n {10}\^\n\nSyntaxError:/, syn.stderr);
assert.equal(syn.stderr.includes('thinpack:loader'), false, syn.stderr);
assert.equal(syn.stderr.includes('thinpack:engine/'), false, syn.stderr);

console.log('uncaught exception formatting ok');
"#,
            ),
            ("/__thinpack__/boom.js", "throw new Error(\"boom\")\n"),
            (
                "/__thinpack__/indented.js",
                "const ok = true;\n\t  throw new Error(\"indented\")\n",
            ),
            ("/__thinpack__/boom.mjs", "throw new Error(\"esm boom\")\n"),
            ("/__thinpack__/syn.js", "const a = 1;\nconst x = ;\n"),
        ],
        capabilities: &["assert", "buffer", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::callsite-is-toplevel-and-global-hygiene",
        directory: "callsite-is-toplevel-and-global-hygiene",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');

// 1. CallSite.isToplevel() reports true for top-level script/function frames and false for constructors.
const prev = Error.prepareStackTrace;
let topSite = null;
let fnSite = null;
let ctorSite = null;
try {
  Error.prepareStackTrace = (_, sites) => { topSite = sites[0]; return ''; };
  void new Error().stack;

  function plainFn() {
    Error.prepareStackTrace = (_, sites) => { fnSite = sites[0]; return ''; };
    void new Error().stack;
  }
  plainFn();

  class Sample {
    constructor() {
      Error.prepareStackTrace = (_, sites) => { ctorSite = sites[0]; return ''; };
      void new Error().stack;
    }
  }
  new Sample();
} finally {
  Error.prepareStackTrace = prev;
}

assert.equal(topSite.isToplevel(), true);
assert.equal(fnSite.isToplevel(), true);
assert.equal(ctorSite.isToplevel(), false);
assert.equal(ctorSite.isConstructor(), true);

// 2. Engine/loader internal globals must not be enumerable in Object.keys(globalThis),
//    even after loading built-in modules.
for (const mod of [
  'node:url',
  'node:timers',
  'node:async_hooks',
  'node:process',
  'node:module',
  'node:crypto',
]) {
  require(mod);
}
const leaked = Object.keys(globalThis).filter(
  (k) => k.startsWith('__thinpack') || k === '__engineCore',
);
assert.deepEqual(leaked, [], `unexpected enumerable internal globals: ${leaked.join(', ')}`);
const enumerable = new Set(Object.keys(globalThis));
for (const hidden of [
  '__engineCore',
  '__thinpack',
  '__thinpack_url',
  '__thinpack_timers',
  '__thinpack_async_hooks_active',
  '__thinpack_run_main',
  '__thinpack_builtin_modules',
  '__thinpack_create_require__',
  '__thinpack_require__',
  '__thinpack_declare_builtin_exports__',
  '__thinpack_builtin_exports__',
  '__thinpack_on_finish',
  '__thinpack_finish',
  '__thinpack_require_resolved__',
  '__thinpack_require_source__',
  '__thinpack_has_ts_strip__',
  '__thinpack_strip_typescript__',
  '__thinpack_esm_hooks__',
  '__thinpack_esm_resolve__',
  '__thinpack_hook_runtime__',
]) {
  assert.equal(enumerable.has(hidden), false, `${hidden} must not be enumerable on globalThis`);
}

// 3. The 7 node:module-only internals were consolidated behind a Symbol and removed from globalThis string keys.
const ownNames = new Set(Object.getOwnPropertyNames(globalThis));
for (const removed of [
  '__thinpack_module_extensions',
  '__thinpack_run_main_file',
  '__thinpack_require_cache',
  '__thinpack_module_lookup_paths__',
  '__thinpack_module_global_paths__',
  '__thinpack_module_init_paths__',
  '__thinpack_module_compile__',
]) {
  assert.equal(ownNames.has(removed), false, `${removed} should be removed from globalThis`);
}

console.log('callsite and global hygiene ok');
",
        )],
        capabilities: &["assert", "async_hooks", "crypto", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::source-maps-v3",
        directory: "source-maps-v3",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r#"
const assert = require('node:assert/strict');
const moduleApi = require('node:module');
const { spawnSync } = require('node:child_process');

// 1. SourceMap constructor: VLQ decoding, findEntry (0-based), findOrigin (1-based), unmapped segments.
const manual = new moduleApi.SourceMap({
  version: 3,
  file: 'out.js',
  sources: ['src/orig.ts'],
  names: ['origBoom'],
  mappings: 'AAAA,SAASA,QAAQ;AACjB,MAAM,IAAI,KAAK,CAAC,MAAM,CAAC;AACvB',
});
assert.equal(manual.payload.version, 3);
assert.deepEqual(manual.findEntry(0, 0), {
  generatedLine: 0,
  generatedColumn: 0,
  originalSource: 'src/orig.ts',
  originalLine: 0,
  originalColumn: 0,
  name: undefined,
});
assert.deepEqual(manual.findOrigin(1, 10), {
  name: 'origBoom',
  fileName: 'src/orig.ts',
  lineNumber: 1,
  columnNumber: 10,
});
assert.deepEqual(manual.findOrigin(2, 1), {
  name: undefined,
  fileName: 'src/orig.ts',
  lineNumber: 2,
  columnNumber: 1,
});

// Indexed sections source map.
const indexed = new moduleApi.SourceMap({
  version: 3,
  sections: [
    {
      offset: { line: 0, column: 0 },
      map: { version: 3, sources: ['a.ts'], names: [], mappings: 'AAAA' },
    },
    {
      offset: { line: 5, column: 0 },
      map: { version: 3, sources: ['b.ts'], names: ['inB'], mappings: 'AAECA' },
    },
  ],
});
assert.equal(indexed.findOrigin(1, 1).fileName, 'a.ts');
assert.deepEqual(indexed.findOrigin(6, 1), {
  name: 'inB',
  fileName: 'b.ts',
  lineNumber: 3,
  columnNumber: 2,
});

// 2. findSourceMap() parses both inline base64 data URLs and external relative `.map` files in VFS.
const inlineMod = require('./inline-mapped.js');
const externalMod = require('./dist/external-mapped.js');

const inlineMap = moduleApi.findSourceMap('/__thinpack__/inline-mapped.js');
assert.ok(inlineMap instanceof moduleApi.SourceMap, 'inline source map must load');
assert.equal(inlineMap.payload.sources[0], 'file:///__thinpack__/inline-orig.ts');

const extMap = moduleApi.findSourceMap('/__thinpack__/dist/external-mapped.js');
assert.ok(extMap instanceof moduleApi.SourceMap, 'external .map must load from VFS');
assert.equal(extMap.payload.sourceRoot, '');
assert.equal(extMap.payload.sources[0], 'file:///__thinpack__/src/real.ts');

// 3. Disabled by default: stacks stay unmapped.
assert.equal(process.sourceMapsEnabled, false);
assert.deepEqual(moduleApi.getSourceMapsSupport(), {
  __proto__: null,
  enabled: false,
  nodeModules: false,
  generatedCode: false,
});
let unmappedStack = '';
try { inlineMod.failInline(); } catch (e) { unmappedStack = String(e.stack); }
assert.ok(unmappedStack.includes('/__thinpack__/inline-mapped.js:1:'), unmappedStack);
assert.equal(unmappedStack.includes('inline-orig.ts'), false, unmappedStack);

// 4. Enabled via process.setSourceMapsEnabled(true): remaps both inline & external maps.
process.setSourceMapsEnabled(true);
assert.equal(process.sourceMapsEnabled, true);
assert.deepEqual(moduleApi.getSourceMapsSupport(), {
  __proto__: null,
  enabled: true,
  nodeModules: true,
  generatedCode: true,
});

let mappedInlineStack = '';
try { inlineMod.failInline(); } catch (e) { mappedInlineStack = String(e.stack); }
assert.ok(
  mappedInlineStack.includes('at originalInlineBoom (/__thinpack__/inline-orig.ts:10:5)'),
  mappedInlineStack,
);

let mappedExtStack = '';
try { externalMod.failExternal(); } catch (e) { mappedExtStack = String(e.stack); }
assert.ok(
  mappedExtStack.includes('at originalExternalBoom (/__thinpack__/src/real.ts:20:3)'),
  mappedExtStack,
);

// 5. setSourceMapsSupport() resets omitted options to false, honors nodeModules filtering, and validates arguments.
const depMod = require('./node_modules/pkg/index.js');
moduleApi.setSourceMapsSupport(true, { nodeModules: true, generatedCode: true });
assert.deepEqual(moduleApi.getSourceMapsSupport(), {
  __proto__: null,
  enabled: true,
  nodeModules: true,
  generatedCode: true,
});
let mappedDepStack = '';
try { depMod.failDep(); } catch (e) { mappedDepStack = String(e.stack); }
assert.ok(mappedDepStack.includes('dep-orig.ts:10:5'), mappedDepStack);

moduleApi.setSourceMapsSupport(true);
assert.deepEqual(moduleApi.getSourceMapsSupport(), {
  __proto__: null,
  enabled: true,
  nodeModules: false,
  generatedCode: false,
});
let unmappedDepStack = '';
try { depMod.failDep(); } catch (e) { unmappedDepStack = String(e.stack); }
assert.ok(unmappedDepStack.includes('/__thinpack__/node_modules/pkg/index.js:1:'), unmappedDepStack);
assert.equal(unmappedDepStack.includes('dep-orig.ts'), false, unmappedDepStack);

for (const badArgs of [
  [true, null],
  [true, 'bad'],
  [true, []],
  [true, { nodeModules: 1 }],
  [true, { generatedCode: 'yes' }],
]) {
  assert.throws(
    () => moduleApi.setSourceMapsSupport(...badArgs),
    { code: 'ERR_INVALID_ARG_TYPE' },
  );
}

// _compile with a file:// URL filename registers inline source maps under canonicalSourceKey.
const dynMod = new moduleApi.Module('file:///__thinpack__/virtual-compile.js');
dynMod._compile(
  "exports.boom = function(){ throw new Error('dyn'); };\n" +
  "//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpbImR5bi1vcmlnLnRzIl0sIm5hbWVzIjpbImR5bkJvb20iXSwibWFwcGluZ3MiOiJpQ0FTSUEifQ==\n",
  'file:///__thinpack__/virtual-compile.js',
);
const dynMap = moduleApi.findSourceMap('file:///__thinpack__/virtual-compile.js');
assert.ok(dynMap instanceof moduleApi.SourceMap);
assert.equal(dynMap.payload.sources[0], 'file:///__thinpack__/dyn-orig.ts');

// 6. Re-disabling via process.setSourceMapsEnabled(false) stops remapping immediately.
moduleApi.setSourceMapsSupport(true);
process.setSourceMapsEnabled(false);
assert.equal(process.sourceMapsEnabled, false);
let disabledAgain = '';
try { inlineMod.failInline(); } catch (e) { disabledAgain = String(e.stack); }
assert.ok(disabledAgain.includes('/__thinpack__/inline-mapped.js:1:'), disabledAgain);

// 7. Uncaught error with source maps enabled renders original sourcesContent snippet.
const child = spawnSync(process.execPath, ['/__thinpack__/uncaught-mapped.js'], {
  encoding: 'utf8',
});
assert.notEqual(child.status, 0);
assert.ok(
  child.stderr.includes('/__thinpack__/src/real.ts:20\n  throw new Error("from real.ts");\n  ^\n'),
  child.stderr,
);
assert.ok(
  child.stderr.includes('at originalExternalBoom (/__thinpack__/src/real.ts:20:3)'),
  child.stderr,
);

console.log('source maps v3 ok');
"#,
            ),
            (
                // Line 1 col 34 (0-based 0,33) = `Error` mapped to inline-orig.ts line 10 col 5 (0-based 9,4) name `originalInlineBoom`.
                // JSON: {"version":3,"sources":["inline-orig.ts"],"names":["originalInlineBoom"],"mappings":"iCASIA"}
                "/__thinpack__/inline-mapped.js",
                "function failInline(){ throw new Error('inline'); }\nmodule.exports = { failInline };\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpbImlubGluZS1vcmlnLnRzIl0sIm5hbWVzIjpbIm9yaWdpbmFsSW5saW5lQm9vbSJdLCJtYXBwaW5ncyI6ImlDQVNJQSJ9\n",
            ),
            (
                // Line 2 col 13 (0-based 1,12) = `Error` mapped to src/real.ts line 20 col 3 (0-based 19,2) name `originalExternalBoom`.
                "/__thinpack__/dist/external-mapped.js",
                "function failExternal() {\n  throw new Error('external');\n}\nmodule.exports = { failExternal };\n//# sourceMappingURL=external-mapped.js.map\n",
            ),
            (
                "/__thinpack__/dist/external-mapped.js.map",
                r#"{"version":3,"sourceRoot":"../src","sources":["real.ts"],"sourcesContent":["\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n  throw new Error(\"from real.ts\");\n"],"names":["originalExternalBoom"],"mappings":";YAmBEA"}"#,
            ),
            (
                "/__thinpack__/node_modules/pkg/index.js",
                "function failDep(){    throw new Error('dep'); }\nmodule.exports = { failDep };\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpbImRlcC1vcmlnLnRzIl0sIm5hbWVzIjpbImRlcEJvb20iXSwibWFwcGluZ3MiOiJpQ0FTSUEifQ==\n",
            ),
            (
                "/__thinpack__/uncaught-mapped.js",
                "process.setSourceMapsEnabled(true);\nrequire('./dist/external-mapped.js').failExternal();\n",
            ),
        ],
        capabilities: &["assert", "child_process", "module"],
        error: None,
    },
];
