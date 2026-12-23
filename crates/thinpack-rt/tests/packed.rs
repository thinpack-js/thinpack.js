use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use thinpack_pack::{AssetRecord, Compression, FileRecord, Manifest, Template};

mod intl;
mod require_extensions;
mod sea;
mod stdin;
mod warm_cache;

#[cfg(unix)]
mod signals;
#[cfg(unix)]
mod tty;

// A packed test normally finishes in under a second, but a debug-build RSA key generation
// can spend several seconds searching for primes.
const TEST_TIMEOUT: Duration = Duration::from_secs(30);
// Windows CI runs the large minified fixture on shared runners where process
// startup and file I/O are slower; keep a bounded guard below the ~6 s
// quadratic-parser regression this test exists to catch.
#[cfg(windows)]
const MINIFIED_STARTUP_LIMIT: Duration = Duration::from_secs(3);
#[cfg(not(windows))]
const MINIFIED_STARTUP_LIMIT: Duration = Duration::from_secs(1);
const STARTUP_MARKER: &str = "startup complete";
const BYTECODE_CACHE_TEST_NAME: &str = "packed::bytecode-cache-env";
const PROCESS_ARGV_TEST_NAME: &str = "packed::process-argv";
const SELF_EXEC_GUARD_TEST_NAME: &str = "packed::self-exec-guard";
const SELF_SCRIPT_TEST_NAME: &str = "packed::self-spawn-script";
const SELF_EXEC_GUARD_ERROR: &[&str] = &["nested self-re-exec", "Node CLI options"];

struct PackedTest {
    name: &'static str,
    directory: &'static str,
    entry: &'static str,
    files: &'static [(&'static str, &'static str)],
    capabilities: &'static [&'static str],
    /// An expected failure must exit non-zero and print every listed fragment.
    error: Option<&'static [&'static str]>,
}

const LARGE_ESM_FILES: &[(&str, &str)] = &[
    (
        "/app/main.mjs",
        "import { total } from './esm/registry.mjs';\nif (total !== 120) throw new Error(`unexpected total: ${total}`);\n",
    ),
    (
        "/app/main-error.mjs",
        "import { total } from './esm/registry.mjs';\nimport './esm/missing-export.mjs';\nif (total !== 120) throw new Error(`unexpected total: ${total}`);\n",
    ),
    (
        "/app/esm/registry.mjs",
        "import { groupA } from './groups/a.mjs';\nimport { groupB } from './groups/b.mjs';\nimport { groupC } from './groups/c.mjs';\nimport { groupD } from './groups/d.mjs';\nexport const total = groupA + groupB + groupC + groupD;\n",
    ),
    (
        "/app/esm/groups/a.mjs",
        "import { part00 } from '../parts/part-00.mjs';\nimport { part01 } from '../parts/part-01.mjs';\nimport { part02 } from '../parts/part-02.mjs';\nimport { part03 } from '../parts/part-03.mjs';\nexport const groupA = part00 + part01 + part02 + part03;\n",
    ),
    (
        "/app/esm/groups/b.mjs",
        "import { part04 } from '../parts/part-04.mjs';\nimport { part05 } from '../parts/part-05.mjs';\nimport { part06 } from '../parts/part-06.mjs';\nimport { part07 } from '../parts/part-07.mjs';\nexport const groupB = part04 + part05 + part06 + part07;\n",
    ),
    (
        "/app/esm/groups/c.mjs",
        "import { part08 } from '../parts/part-08.mjs';\nimport { part09 } from '../parts/part-09.mjs';\nimport { part10 } from '../parts/part-10.mjs';\nimport { part11 } from '../parts/part-11.mjs';\nexport const groupC = part08 + part09 + part10 + part11;\n",
    ),
    (
        "/app/esm/groups/d.mjs",
        "import { part12 } from '../parts/part-12.mjs';\nimport { part13 } from '../parts/part-13.mjs';\nimport { part14 } from '../parts/part-14.mjs';\nimport { part15 } from '../parts/part-15.mjs';\nexport const groupD = part12 + part13 + part14 + part15;\n",
    ),
    ("/app/esm/parts/part-00.mjs", "export const part00 = 0;\n"),
    ("/app/esm/parts/part-01.mjs", "export const part01 = 1;\n"),
    ("/app/esm/parts/part-02.mjs", "export const part02 = 2;\n"),
    ("/app/esm/parts/part-03.mjs", "export const part03 = 3;\n"),
    ("/app/esm/parts/part-04.mjs", "export const part04 = 4;\n"),
    ("/app/esm/parts/part-05.mjs", "export const part05 = 5;\n"),
    ("/app/esm/parts/part-06.mjs", "export const part06 = 6;\n"),
    ("/app/esm/parts/part-07.mjs", "export const part07 = 7;\n"),
    ("/app/esm/parts/part-08.mjs", "export const part08 = 8;\n"),
    ("/app/esm/parts/part-09.mjs", "export const part09 = 9;\n"),
    ("/app/esm/parts/part-10.mjs", "export const part10 = 10;\n"),
    ("/app/esm/parts/part-11.mjs", "export const part11 = 11;\n"),
    ("/app/esm/parts/part-12.mjs", "export const part12 = 12;\n"),
    ("/app/esm/parts/part-13.mjs", "export const part13 = 13;\n"),
    ("/app/esm/parts/part-14.mjs", "export const part14 = 14;\n"),
    ("/app/esm/parts/part-15.mjs", "export const part15 = 15;\n"),
    (
        "/app/esm/missing-export.mjs",
        "// The error variant reaches the full graph before this deliberate link error.\nimport { missingPart } from './parts/part-15.mjs';\nexport const value = missingPart;\n",
    ),
];

const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::text-encoder",
        directory: "text-encoder",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const encoder = new TextEncoder();
for (const text of ['', 'abc\0é中😀\ud800', 'a'.repeat(2 ** 20), 'a'.repeat(2 ** 20 + 1)]) {
  const bytes = encoder.encode(text);
  assert.equal(bytes.byteOffset, 0);
  assert.equal(bytes.buffer.byteLength, bytes.byteLength);
  assert.ok(Buffer.from(bytes).equals(Buffer.from(text, 'utf8')));
}
",
        )],
        capabilities: &["assert", "buffer"],
        error: None,
    },
    PackedTest {
        name: "packed::unicode-sets-regexp",
        directory: "unicode-sets-regexp",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import cjs from './literal.cjs';
import literal from './literal.mjs';

assert.equal(cjs, true);
assert.equal(literal, true);
assert.equal(new RegExp('-256(?:color)?$', 'iv').test('-256color'), true);
assert.equal(/-256(?:color)?$/iv.test('-256'), true);
assert.equal(/a&&b/v.test('a&&b'), true);
assert.equal(new RegExp('a&&b', 'v').test('a&&b'), true);
assert.throws(() => new RegExp('[--]', 'v'), SyntaxError);
",
            ),
            (
                "/app/literal.cjs",
                "module.exports = /-256(?:color)?$/iv.test('-256');\n",
            ),
            (
                "/app/literal.mjs",
                "export default /-256(?:color)?$/iv.test('-256');\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::regexp-legacy-statics",
        directory: "regexp-legacy-statics",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"
const assert = require('node:assert/strict');

assert.equal(RegExp.input, '');
assert.equal(RegExp.$1, '');

const match = '--config'.match(/^\-+(.+)$/);
assert.ok(match);
assert.equal(RegExp.$1, 'config');
assert.equal(RegExp.$2, '');
assert.equal(RegExp.$9, '');
assert.equal(RegExp.input, '--config');
assert.equal(RegExp.$_, '--config');
assert.equal(RegExp.lastMatch, '--config');
assert.equal(RegExp['$&'], '--config');
assert.equal(RegExp.lastParen, 'config');
assert.equal(RegExp['$+'], 'config');
assert.equal(RegExp.leftContext, '');
assert.equal(RegExp['$`'], '');
assert.equal(RegExp.rightContext, '');
assert.equal(RegExp["$'"], '');

/(a)(b)?/.exec('xa');
assert.equal(RegExp.$1, 'a');
assert.equal(RegExp.$2, '');
assert.equal(RegExp.lastParen, '');
assert.equal(RegExp.leftContext, 'x');
assert.equal(RegExp.rightContext, '');

/(z)/.exec('abc');
assert.equal(RegExp.input, 'xa');
assert.equal(RegExp.$1, 'a');

'a1b2'.replace(/(\d)/g, 'x');
assert.equal(RegExp.input, 'a1b2');
assert.equal(RegExp.lastMatch, '2');
assert.equal(RegExp.$1, '2');
assert.equal(RegExp.leftContext, 'a1b');
assert.equal(RegExp.rightContext, '');

'xa'.split(/(a)/);
assert.equal(RegExp.input, 'xa');
assert.equal(RegExp.$1, 'a');
assert.equal(RegExp.leftContext, 'x');
assert.equal(RegExp.rightContext, '');

RegExp.input = 'manual';
assert.equal(RegExp.input, 'manual');
assert.equal(RegExp.$_, 'manual');
assert.equal(RegExp.lastMatch, 'a');
assert.equal(RegExp.leftContext, 'x');
RegExp.$_ = 42;
assert.equal(RegExp.input, '42');
RegExp.$1 = 'ignored';
assert.equal(RegExp.$1, 'a');
"#,
        )],
        capabilities: &["assert"],
        error: None,
    },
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
        name: "packed::error-paths",
        directory: "error-paths",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');

// Resolver errors name the path the payload records, not a host rendering of it.
assert.throws(
  () => require('/app/native.node'),
  (error) => {
    assert.match(error.message, /\/app\/native\.node/);
    assert.doesNotMatch(error.message, /\\/);
    return true;
  },
);
",
            ),
            ("/app/native.node", ""),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::module-paths",
        directory: "module-paths",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');

// Payload paths are POSIX paths on every platform, so the ids JS reports must
// not pick up the host separators of a Windows build.
assert.deepEqual(
  {
    dirname: __dirname,
    filename: module.filename,
    relative: require.resolve('./main.js'),
    absolute: require.resolve('/app/main.js'),
  },
  {
    dirname: '/app',
    filename: '/app/main.js',
    relative: '/app/main.js',
    absolute: '/app/main.js',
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
// walk node_modules to the root and then the global paths.
assert.deepEqual(require.resolve.paths('./main.js'), ['/app']);
assert.deepEqual(require.resolve.paths('../app/main.js'), ['/app']);
const lookup = require.resolve.paths('lodash');
assert.deepEqual(lookup.slice(0, 2), ['/app/node_modules', '/node_modules']);
assert.ok(lookup.length > 2);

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
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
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
const custom = Module.createRequire('/app/sub/main.js');
assert.deepEqual(custom.resolve.paths('./x'), ['/app/sub']);
assert.deepEqual(custom.resolve.paths('../x'), ['/app/sub']);
assert.deepEqual(
  custom.resolve.paths('lodash').slice(0, 3),
  ['/app/sub/node_modules', '/app/node_modules', '/node_modules'],
);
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
    PackedTest {
        name: "packed::dns-flags",
        directory: "dns-flags",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import dns, { promises, lookup, V4MAPPED, ADDRCONFIG, ALL } from 'node:dns';

assert.equal(typeof promises.lookup, 'function');
assert.equal(typeof lookup, 'function');

// Node re-exports the platform's AI_* values: glibc/musl number the flags
// differently from the BSD and Winsock headers.
const expected = process.platform === 'linux'
  ? [8, 32, 16]
  : [0x800, 0x400, 0x100];
assert.deepEqual([V4MAPPED, ADDRCONFIG, ALL], expected);
assert.deepEqual([dns.V4MAPPED, dns.ADDRCONFIG, dns.ALL], expected);
console.log('dns flags ok');
",
        )],
        capabilities: &["assert", "dns"],
        error: None,
    },
    PackedTest {
        name: "packed::dns-promisify",
        directory: "dns-promisify",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const dns = require('node:dns');
const { promisify } = require('node:util');

const symbols = Object.getOwnPropertySymbols(dns.lookup);
assert.equal(symbols.length, 1);
assert.equal(String(symbols[0]), 'Symbol(customPromisifyArgs)');
const descriptor = Object.getOwnPropertyDescriptor(dns.lookup, symbols[0]);
assert.deepEqual(descriptor.value, ['address', 'family']);
assert.equal(descriptor.enumerable, false);
assert.equal(descriptor.writable, false);
assert.equal(descriptor.configurable, false);

const lookupServiceSymbols = Object.getOwnPropertySymbols(dns.lookupService);
assert.equal(lookupServiceSymbols.length, 1);
assert.equal(String(lookupServiceSymbols[0]), 'Symbol(customPromisifyArgs)');
assert.deepEqual(
  Object.getOwnPropertyDescriptor(dns.lookupService, lookupServiceSymbols[0]).value,
  ['hostname', 'service'],
);

promisify(dns.lookup)('localhost', { family: 4 }).then((result) => {
  assert.equal(typeof result, 'object');
  assert.equal(typeof result.address, 'string');
  assert.equal(result.family, 4);
  console.log('dns promisify ok');
});
",
        )],
        capabilities: &["assert", "dns", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::dns-lookup-hints",
        directory: "dns-lookup-hints",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const dns = require('node:dns');

(async () => {
  // Node short-circuits numeric literals before dispatching to getaddrinfo.
  const numeric = await dns.promises.lookup('127.0.0.1', {
    family: 6,
    hints: dns.V4MAPPED,
  });
  assert.deepEqual(numeric, { address: '127.0.0.1', family: 4 });
  const numericAll = await dns.promises.lookup('127.0.0.1', {
    family: 6,
    hints: dns.V4MAPPED | dns.ALL,
    all: true,
  });
  assert.deepEqual(numericAll, [{ address: '127.0.0.1', family: 4 }]);
  const numericCallback = await new Promise((resolve, reject) => {
    dns.lookup(
      '127.0.0.1',
      { family: 6, hints: dns.V4MAPPED },
      (error, address, family) => {
        if (error) reject(error);
        else resolve({ address, family });
      },
    );
  });
  assert.deepEqual(numericCallback, { address: '127.0.0.1', family: 4 });

  // V4MAPPED | ALL turns IPv4 localhost answers into IPv4-mapped IPv6.
  const ipv4 = await dns.promises.lookup('localhost', {
    family: 4,
    all: true,
  });
  assert.ok(ipv4.length > 0);
  const mapped = await dns.promises.lookup('localhost', {
    family: 6,
    hints: dns.V4MAPPED | dns.ALL,
    all: true,
  });
  assert.ok(mapped.length >= ipv4.length);
  for (const entry of mapped) assert.equal(entry.family, 6);
  for (const entry of ipv4) {
    assert.ok(mapped.some((result) =>
      result.address === `::ffff:${entry.address}` && result.family === 6));
  }
  const mappedSingle = await dns.promises.lookup('localhost', {
    family: 6,
    hints: dns.V4MAPPED | dns.ALL,
  });
  assert.equal(mappedSingle.family, 6);
  const viaCallback = await new Promise((resolve, reject) => {
    dns.lookup(
      'localhost',
      { family: 6, hints: dns.V4MAPPED | dns.ALL, all: true },
      (error, addresses) => {
        if (error) reject(error);
        else resolve(addresses);
      },
    );
  });
  assert.deepEqual(viaCallback, mapped);

  assert.throws(
    () => dns.lookup('localhost', { hints: 1 << 30 }, () => {}),
    { code: 'ERR_INVALID_ARG_VALUE' },
  );
  assert.throws(
    () => dns.promises.lookup('localhost', { hints: 'V4MAPPED' }),
    { code: 'ERR_INVALID_ARG_TYPE' },
  );
  console.log('dns hints ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "dns"],
        error: None,
    },
    PackedTest {
        name: "packed::lexical-scope-lookup-semantics",
        directory: "lexical-scope-lookup-semantics",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const captured = (() => {
  const value = 'outer';
  return () => value;
})();
if (captured() !== 'outer') throw new Error('closure lookup failed');

function blockShadowing() {
  const value = 'function';
  {
    const value = 'block';
    if (value !== 'block') throw new Error('block lookup failed');
  }
  return value;
}
if (blockShadowing() !== 'function') throw new Error('shadowing failed');

function defaultParameter(value = 5) {
  const result = value + 2;
  return () => result;
}
if (defaultParameter()() !== 7) throw new Error('parameter scope lookup failed');

const environment = { value: 'with' };
let withClosure;
with (environment) {
  withClosure = () => value;
}
if (withClosure() !== 'with') throw new Error('with scope lookup failed');

const padding = Array.from({ length: 32 }, (_, i) => `let v${i} = ${i};`).join('\n');
const compileScoped = (body) => new Function(`${padding}\n${body}`);
const values = Array.from({ length: 32 }, (_, i) => i);
const siblings = values.map((i) => `{ let x = ${i}; out.push(x); }`).join('\n');
if (compileScoped(`const out = []; ${siblings} return out.join(',');`)() !== values.join(','))
  throw new Error('same-name sibling lookup failed');
const nested = '{'.repeat(64) + 'return v31;' + '}'.repeat(64);
if (compileScoped(nested)() !== 31) throw new Error('empty scope outer lookup failed');
",
        )],
        capabilities: &[],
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
    // The analyzer's format check rests on this: a packed `package.json` makes the
    // runtime read `.js` files as ES modules.
    PackedTest {
        name: "packed::esm-js-in-module-package",
        directory: "esm-js-in-module-package",
        entry: "/app/main.js",
        files: &[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/main.js",
                "import { value } from './value.js';\n\
                 if (value !== 42) throw new Error(`unexpected value: ${value}`);\n",
            ),
            ("/app/value.js", "export const value = 42;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    // TypeScript reaches the payload already stripped, so the loader only has to
    // read the extensions as the formats Node assigns them.
    PackedTest {
        name: "packed::typescript-module-formats",
        directory: "typescript-module-formats",
        entry: "/app/main.ts",
        files: &[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/main.ts",
                r"
import { value } from './lib.mts';
import legacy from './legacy.cts';
if (value !== 41 || legacy !== 1) {
  throw new Error(`unexpected values: ${value} ${legacy}`);
}
console.log('startup complete');
",
            ),
            ("/app/lib.mts", "export const value         = 41;\n"),
            ("/app/legacy.cts", "module.exports = 1;\n"),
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
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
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
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                "const value = require('./lib');\n\
                 if (value !== 1) throw new Error(`unexpected value: ${value}`);\n",
            ),
            ("/app/lib/package.json", r#"{"main": "../shared/entry.js"}"#),
            ("/app/shared/entry.js", "module.exports = 1;\n"),
        ],
        capabilities: &[],
        error: None,
    },
    // A packed app owns `/app`, but a path outside it is a real path on the
    // machine, as the `fs` module has always treated it: a tool that loads a
    // file the user already has (ESLint's project flat config) gets it.
    PackedTest {
        name: "packed::host-module-paths",
        directory: "host-module-paths",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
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

// A relative specifier in the payload still resolves inside `/app`, even when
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
        name: "packed::commonjs-esm-diagnostic",
        directory: "commonjs-esm-diagnostic",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
import { readFileSync } from 'node:fs';
console.log(readFileSync);
",
        )],
        capabilities: &[],
        error: Some(&[
            "/app/main.js is loaded as CommonJS; if it is an ES module, rename it to .mjs \
             or add \"type\": \"module\" to the nearest package.json.",
        ]),
    },
    PackedTest {
        name: "packed::commonjs-callsite-paths",
        directory: "commonjs-callsite-paths",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const path = require('node:path');
const { captureCallerFrame, getCallerFile } = require('./lib/caller.js');

const frame = captureCallerFrame();
assert.equal(frame.getFileName(), '/app/lib/caller.js');
assert.equal(String(frame).includes('file:///'), false);

const callerFile = getCallerFile();
assert.equal(callerFile, '/app/main.js');

// yargs.commandDir/get-caller-file derives the command directory from the
// caller frame and resolves it. A file:// URL becomes a relative `file:/app`
// path under cwd instead of the payload directory.
const commandDir = path.resolve(path.dirname(callerFile), 'cmds');
assert.equal(commandDir.startsWith('file:'), false);
assert.equal(require(path.join(commandDir, 'hello.js')).command, 'hello');

(async () => {
  const esm = await import('./esm.mjs');
  assert.equal(esm.esmFileName, 'file:///app/esm.mjs');
  assert.equal(esm.default, 'esm-default');
  let esmError;
  try { esm.fail(); } catch (error) { esmError = error; }
  assert.match(esmError.stack, /file:\/\/\/app\/esm\.mjs:\d+/);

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
                "/app/lib/caller.js",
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
            ("/app/cmds/hello.js", "exports.command = 'hello';\n"),
            (
                "/app/esm.mjs",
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
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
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
assert.equal(frames[0].getFileName(), '/app/lib/bindings.js');
assert.equal(frames[0].getFunctionName(), 'captureCallSites');
assert.equal(frames[0].isNative(), false);
assert.equal(frames.some((frame) => frame.getFileName() === 'eval_script'), false);
assert.equal(getCallerFile(), '/app/main.js');

const skipped = captureSkippingInner();
assert.equal(skipped[0].getFileName(), '/app/lib/bindings.js');
assert.equal(skipped[0].getFunctionName(), 'captureSkippingInner');

const stringStack = captureStringStack();
assert.equal(stringStack.startsWith('Error\n'), true);
assert.equal(stringStack.includes('eval_script'), false);
assert.equal(stringStack.includes('/app/lib/bindings.js'), true);
console.log('callsite capture stack ok');
",
            ),
            (
                "/app/lib/bindings.js",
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
        name: "packed::esm-link-error",
        directory: "esm-link-error",
        entry: "/app/main.mjs",
        files: &[
            ("/app/main.mjs", "import './importer.mjs';"),
            (
                "/app/importer.mjs",
                "import { missing } from './dependency.mjs';",
            ),
            ("/app/dependency.mjs", "export const present = 1;"),
        ],
        capabilities: &[],
        error: Some(&[
            "SyntaxError: The requested module './dependency.mjs' does not provide an export named 'missing'",
            "file:///app/importer.mjs:1",
        ]),
    },
    PackedTest {
        name: "packed::esm-large-bundle",
        directory: "esm-large-bundle",
        entry: "/app/main.mjs",
        files: LARGE_ESM_FILES,
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::esm-large-link-error",
        directory: "esm-large-link-error",
        entry: "/app/main-error.mjs",
        files: LARGE_ESM_FILES,
        capabilities: &[],
        error: Some(&[
            "The requested module './parts/part-15.mjs' does not provide an export named 'missingPart'",
            "file:///app/esm/missing-export.mjs:2",
        ]),
    },
    PackedTest {
        name: "packed::esm-resolution-error",
        directory: "esm-resolution-error",
        entry: "/app/main.mjs",
        files: &[
            ("/app/main.mjs", "import './importer.mjs';"),
            ("/app/importer.mjs", "import './missing.mjs';"),
        ],
        capabilities: &[],
        error: Some(&[
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '/app/missing.mjs' imported from /app/importer.mjs",
        ]),
    },
    PackedTest {
        name: "packed::esm-invalid-specifier-raw-nul",
        directory: "esm-invalid-specifier-raw-nul",
        entry: "/app/main.mjs",
        files: &[
            ("/app/main.mjs", "import './importer.mjs';"),
            (
                "/app/importer.mjs",
                "// Keep the invalid import on line two.\nimport './dependency.mjs\0';",
            ),
            (
                "/app/node_modules/undefined/index.js",
                "module.exports = {};",
            ),
        ],
        capabilities: &[],
        error: Some(&["Invalid ESM import specifier", "file:///app/importer.mjs:2"]),
    },
    PackedTest {
        name: "packed::esm-invalid-specifier-escaped-nul",
        directory: "esm-invalid-specifier-escaped-nul",
        entry: "/app/main.mjs",
        files: &[
            ("/app/main.mjs", "import './importer.mjs';"),
            (
                "/app/importer.mjs",
                r"// Keep the invalid import on line two.
import './dependency.mjs\u0000';",
            ),
            (
                "/app/node_modules/undefined/index.js",
                "module.exports = {};",
            ),
        ],
        capabilities: &[],
        error: Some(&["Invalid ESM import specifier", "file:///app/importer.mjs:2"]),
    },
    PackedTest {
        name: "packed::esm-valid-undefined-package",
        directory: "esm-valid-undefined-package",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                "import value from 'undefined';\nif (value !== 'resolved package') throw new Error('wrong package value');\n",
            ),
            (
                "/app/node_modules/undefined/index.js",
                "module.exports = 'resolved package';",
            ),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::esm-dynamic-resolution-error",
        directory: "esm-dynamic-resolution-error",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r#"
import assert from 'node:assert/strict';

await assert.rejects(import('./missing.mjs'), {
  name: 'Error',
  code: 'ERR_MODULE_NOT_FOUND',
  message: "Cannot find module '/app/missing.mjs' imported from /app/main.mjs",
  url: 'file:///app/missing.mjs',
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
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r#"
import assert from 'node:assert/strict';

for (let i = 0; i < 2; i++) {
  await assert.rejects(import('./root.mjs'), (error) => {
    assert.ok(error instanceof SyntaxError);
    assert.equal(error.message,
      "The requested module './dependency.mjs' does not provide an export named 'missing'");
    assert.equal(error.code, undefined);
    assert.match(error.stack, /file:\/\/\/app\/importer\.mjs:1/);
    return true;
  });
}
assert.equal(globalThis.dependencyEvaluated, undefined);
"#,
            ),
            ("/app/root.mjs", "import './importer.mjs';"),
            (
                "/app/importer.mjs",
                "import { missing } from './dependency.mjs';",
            ),
            (
                "/app/dependency.mjs",
                "globalThis.dependencyEvaluated = true; export const present = 1;",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::import-meta-main",
        directory: "import-meta-main",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import { depMain, nestedMain } from './dep.mjs';

assert.equal(typeof import.meta.main, 'boolean');
assert.equal(import.meta.main, true);
assert.equal(depMain, false);
assert.equal(nestedMain, false);
const dynamic = await import('./dynamic.mjs');
assert.equal(dynamic.main, false);
console.log('import meta main ok');
",
            ),
            (
                "/app/dep.mjs",
                r"
import { main as nestedMain } from './nested.mjs';
export const depMain = import.meta.main;
export { nestedMain };
",
            ),
            ("/app/nested.mjs", "export const main = import.meta.main;\n"),
            (
                "/app/dynamic.mjs",
                "export const main = import.meta.main;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::import-meta-main-cjs",
        directory: "import-meta-main-cjs",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');

const required = require('./dep.mjs');
assert.equal(required.main, false);
import('./dep.mjs').then((module) => {
  assert.equal(module.main, false);
  console.log('import meta cjs entry ok');
}).catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            ("/app/dep.mjs", "export const main = import.meta.main;\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::import-meta-resolve",
        directory: "import-meta-resolve",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';

assert.equal(import.meta.resolve('./dep.mjs'), new URL('./dep.mjs', import.meta.url).href);
assert.equal(import.meta.resolve('./missing.mjs'), new URL('./missing.mjs', import.meta.url).href);
assert.equal(import.meta.resolve('/abs.js'), new URL('/abs.js', import.meta.url).href);
assert.equal(import.meta.resolve('https://example.com/a.js'), 'https://example.com/a.js');
assert.equal(import.meta.resolve('node:fs'), 'node:fs');
assert.equal(import.meta.resolve('fs'), 'node:fs');
assert.equal(import.meta.resolve('pkg'), 'file:///app/node_modules/pkg/index.js');
assert.equal(import.meta.resolve('pkg/sub'), 'file:///app/node_modules/pkg/sub.js');
assert.equal(import.meta.resolve('pkg/package.json'), 'file:///app/node_modules/pkg/package.json');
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
            ("/app/dep.mjs", "export {};\n"),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"name":"pkg","exports":{".":"./index.js","./sub":"./sub.js","./package.json":"./package.json"}}"#,
            ),
            ("/app/node_modules/pkg/index.js", "export default 1;\n"),
            ("/app/node_modules/pkg/sub.js", "export default 2;\n"),
            ("/app/node_modules/pkg/private.js", "export default 3;\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hook-awaits-io",
        directory: "esm-hook-awaits-io",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import module from 'node:module';

module.register('./hooks.mjs', import.meta.url, { data: { label: 'packed' } });
assert.equal((await import('./lib.mjs')).value, 'from async hook');
console.log('async loader hooks ok');
",
            ),
            (
                "/app/hooks.mjs",
                r#"
import assert from 'node:assert/strict';
import fs from 'node:fs';

// Reading the running executable is genuine pending disk I/O, unlike a virtual
// `/app` read or an already-settled promise.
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
            ("/app/lib.mjs", "export const value = 'from the payload';\n"),
        ],
        capabilities: &["assert", "fs", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-register-require-stays-sync",
        directory: "esm-register-require-stays-sync",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import { createRequire, register } from 'node:module';

register('./hooks.mjs', import.meta.url);
const require = createRequire(import.meta.url);
assert.equal(require('./lib.mjs').value, 'plain');
",
            ),
            (
                "/app/hooks.mjs",
                r"
async function fail() {
  throw new Error('async hook ran during require()');
}

export { fail as resolve, fail as load };
",
            ),
            ("/app/lib.mjs", "export const value = 'plain';\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hook-error",
        directory: "esm-hook-error",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import module from 'node:module';

module.register('./hooks.mjs', import.meta.url);

assert.equal((await import('./lib.mjs')).value, 'from the hook');

await assert.rejects(import('./veto.mjs'), (error) => {
  assert.ok(error instanceof SyntaxError);
  assert.equal(error.code, undefined);
  assert.equal(error.message, 'the hook refused ./veto.mjs');
  assert.match(error.stack, /\/app\/hooks\.mjs/);
  return true;
});
",
            ),
            (
                "/app/hooks.mjs",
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
            ("/app/lib.mjs", "export const value = 'from the payload';\n"),
            ("/app/veto.mjs", "export const value = 2;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-keypair-diffie-hellman",
        directory: "crypto-keypair-diffie-hellman",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
(async () => {
  const assert = require('node:assert/strict');
  const crypto = require('node:crypto');
  const { promisify } = require('node:util');
  const generateKeyPair = promisify(crypto.generateKeyPair);

  function callbackKeyPair(type, options) {
    return new Promise((resolve, reject) => {
      crypto.generateKeyPair(type, options, (error, publicKey, privateKey) => {
        if (error) reject(error);
        else resolve({ publicKey, privateKey });
      });
    });
  }

  function importPair(pair) {
    assert.equal(pair.publicKey.type, 'public');
    assert.equal(pair.privateKey.type, 'private');
    const publicPem = pair.publicKey.export({ type: 'spki', format: 'pem' });
    const privatePem = pair.privateKey.export({ type: 'pkcs8', format: 'pem' });
    return {
      publicKey: crypto.createPublicKey(publicPem),
      privateKey: crypto.createPrivateKey(privatePem),
    };
  }

  function assertSharedSecret(left, right) {
    const leftSecret = crypto.diffieHellman({
      privateKey: left.privateKey,
      publicKey: right.publicKey,
    });
    const rightSecret = crypto.diffieHellman({
      privateKey: right.privateKey,
      publicKey: left.publicKey,
    });
    assert.ok(leftSecret.equals(rightSecret));
    assert.ok(leftSecret.length > 0);
  }

  const ecOptions = { namedCurve: 'prime256v1' };
  const ecSync = crypto.generateKeyPairSync('ec', ecOptions);
  const ecCallback = await callbackKeyPair('ec', ecOptions);
  const ecLeft = importPair(ecSync);
  const ecRight = importPair(ecCallback);
  assertSharedSecret(ecLeft, ecRight);

  const message = Buffer.from('packed EC signing compatibility');
  const signature = crypto.createSign('SHA256').update(message).sign(ecLeft.privateKey);
  assert.equal(
    crypto.createVerify('SHA256').update(message).verify(ecLeft.publicKey, signature),
    true,
  );

  const x25519Sync = crypto.generateKeyPairSync('x25519');
  const x25519Promisified = await generateKeyPair('x25519');
  const x25519Left = importPair(x25519Sync);
  const x25519Right = importPair(x25519Promisified);
  assertSharedSecret(x25519Left, x25519Right);
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "crypto", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-key-formats",
        directory: "crypto-key-formats",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');

const keyTypes = [
  ['rsa', { modulusLength: 2048 }],
  ['ec', { namedCurve: 'prime256v1' }],
  ['ec', { namedCurve: 'secp384r1' }],
  ['ec', { namedCurve: 'secp521r1' }],
  ['ec', { namedCurve: 'secp256k1' }],
  ['ed25519', {}],
  ['x25519', {}],
];

let rsaPair;
for (const [type, options] of keyTypes) {
  const pair = crypto.generateKeyPairSync(type, options);
  if (type === 'rsa') rsaPair = pair;
  const privateDer = pair.privateKey.export({ format: 'der', type: 'pkcs8' });
  const publicDer = pair.publicKey.export({ format: 'der', type: 'spki' });
  assert.ok(privateDer.length > 0);
  assert.ok(publicDer.length > 0);
  assert.ok(crypto.createPrivateKey({ key: privateDer, format: 'der', type: 'pkcs8' })
    .export({ format: 'der', type: 'pkcs8' }).equals(privateDer));
  assert.ok(crypto.createPublicKey({ key: publicDer, format: 'der', type: 'spki' })
    .export({ format: 'der', type: 'spki' }).equals(publicDer));
  assert.ok(crypto.createPublicKey(pair.privateKey).export({ format: 'der', type: 'spki' }).equals(publicDer));

  const jwk = pair.privateKey.export({ format: 'jwk' });
  const imported = crypto.createPrivateKey({ key: jwk, format: 'jwk' });
  assert.equal(imported.asymmetricKeyType, pair.privateKey.asymmetricKeyType);
  assert.deepEqual(imported.export({ format: 'jwk' }), jwk);
  assert.ok(crypto.createPublicKey({ key: pair.publicKey.export({ format: 'jwk' }), format: 'jwk' })
    .export({ format: 'der', type: 'spki' }).equals(publicDer));

  if (type === 'ec') {
    const sec1 = pair.privateKey.export({ format: 'pem', type: 'sec1' });
    assert.ok(sec1.includes('BEGIN EC PRIVATE KEY'));
    const sec1Key = crypto.createPrivateKey(sec1);
    assert.equal(sec1Key.asymmetricKeyDetails.namedCurve, pair.privateKey.asymmetricKeyDetails.namedCurve);
    assert.ok(sec1Key.export({ format: 'der', type: 'pkcs8' }).equals(privateDer));
  }

  const encrypted = pair.privateKey.export({
    format: 'pem', type: 'pkcs8', cipher: 'aes-256-cbc', passphrase: 'secret',
  });
  assert.ok(crypto.createPrivateKey({ key: encrypted, passphrase: 'secret' })
    .export({ format: 'der', type: 'pkcs8' }).equals(privateDer));
}

const rsa = rsaPair;
const rsaSignature = crypto.sign('RSA-SHA256', Buffer.from('hello'), rsa.privateKey);
assert.equal(crypto.verify('RSA-SHA256', Buffer.from('hello'), rsa.publicKey, rsaSignature), true);
assert.equal(rsa.privateKey.asymmetricKeyDetails.modulusLength, 2048);
assert.equal(rsa.privateKey.asymmetricKeyDetails.publicExponent, 65537n);

const ec = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
const ecSignature = crypto.sign('SHA256', Buffer.from('hello'), ec.privateKey);
assert.equal(crypto.verify('SHA256', Buffer.from('hello'), ec.publicKey, ecSignature), true);
assert.equal(ec.privateKey.asymmetricKeyDetails.namedCurve, 'prime256v1');
assert.ok(ec.privateKey.export({ format: 'pem', type: 'sec1' }).includes('BEGIN EC PRIVATE KEY'));

const other = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
const otherJwk = other.publicKey.export({ format: 'jwk' });
assert.throws(() => crypto.createPrivateKey({
  key: { ...ec.privateKey.export({ format: 'jwk' }), x: otherJwk.x, y: otherJwk.y },
  format: 'jwk',
}));

const alice = crypto.generateKeyPairSync('x25519');
const bob = crypto.generateKeyPairSync('x25519');
assert.ok(crypto.diffieHellman({ privateKey: alice.privateKey, publicKey: bob.publicKey })
  .equals(crypto.diffieHellman({ privateKey: bob.privateKey, publicKey: alice.publicKey })));

const lowOrder = Buffer.from(bob.publicKey.export({ format: 'der', type: 'spki' }));
lowOrder.fill(0, lowOrder.length - 32);
const lowOrderKey = crypto.createPublicKey({ key: lowOrder, format: 'der', type: 'spki' });
assert.throws(() => crypto.diffieHellman({ privateKey: alice.privateKey, publicKey: lowOrderKey }));

for (const [type, options] of [
  ['dsa', { modulusLength: 2048 }],
  ['dh', { group: 'modp14' }],
  ['ed448', {}],
  ['x448', {}],
]) {
  let thrown;
  try {
    crypto.generateKeyPairSync(type, options);
  } catch (error) {
    thrown = error;
  }
  assert.ok(thrown, `${type} key generation must fail`);
  assert.match(thrown.message, /not supported/);
  assert.equal(thrown.code, 'ERR_CRYPTO_OPERATION_FAILED');
}
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-x509-certificate",
        directory: "crypto-x509-certificate",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');

const x509 = new crypto.X509Certificate(fs.readFileSync('/app/cert.pem'));
const subject = [
  'C=US',
  'ST=California',
  'L=San Francisco',
  'O=Example Org',
  'OU=Test Unit',
  'CN=rich.example.com',
  'emailAddress=admin@example.com',
].join('\n');
assert.equal(x509.subject, subject);
assert.equal(x509.issuer, subject);
assert.equal(x509.validFrom, 'Dec 21 15:36:43 2026 GMT');
assert.equal(x509.validTo, 'Dec 21 15:36:43 2027 GMT');
assert.equal(x509.serialNumber, '80A1B2');
assert.equal(
  x509.fingerprint256,
  'AB:09:F7:96:56:8A:E5:B9:1E:47:EE:37:BE:78:F4:14:A9:59:33:48:F7:' +
  '81:E8:B9:A3:FC:92:DC:D5:26:C9:2A',
);
assert.equal(x509.ca, true);
assert.equal(
  x509.infoAccess,
  'OCSP - URI:http://ocsp.example.com/ocsp\n' +
  'CA Issuers - URI:http://example.com/ca.crt',
);
assert.deepEqual(x509.keyUsage, ['1.3.6.1.5.5.7.3.1', '1.3.6.1.5.5.7.3.2']);
assert.equal(
  x509.subjectAltName,
  'DNS:rich.example.com, DNS:*.rich.example.com, IP Address:127.0.0.1, ' +
  'IP Address:2001:DB8:0:0:0:0:0:1, email:admin@example.com, ' +
  'email:other@example.com, URI:https://rich.example.com/',
);
assert.equal(x509.publicKey.type, 'public');
assert.equal(x509.publicKey.asymmetricKeyType, 'rsa');
assert.equal(x509.checkHost('sub.rich.example.com'), '*.rich.example.com');
assert.equal(x509.checkEmail('admin@example.com'), 'admin@example.com');
assert.equal(x509.checkIP('2001:db8::1'), '2001:db8::1');
assert.equal(x509.checkIssued(x509), true);
assert.equal(x509.verify(x509.publicKey), true);
assert.equal(x509.raw[0], 0x30);
assert.ok(x509.toString().startsWith('-----BEGIN CERTIFICATE-----\n'));
assert.equal(x509.toLegacyObject().subject.CN, 'rich.example.com');
for (const width of [64, 72, 76, 80]) {
  const body = fs.readFileSync('/app/cert.pem', 'utf8')
    .split(/\r?\n/)
    .filter((line) => line && !line.startsWith('-----'))
    .join('');
  const lines = ['-----BEGIN CERTIFICATE-----'];
  for (let index = 0; index < body.length; index += width) {
    lines.push(body.slice(index, index + width));
  }
  lines.push('-----END CERTIFICATE-----');
  const wrapped = new crypto.X509Certificate(lines.join('\n') + '\n');
  assert.equal(wrapped.fingerprint256, x509.fingerprint256);
}
console.log('crypto X509Certificate packed ok');
",
            ),
            (
                "/app/cert.pem",
                include_str!("../../../tests/fixtures/crypto/rich.pem"),
            ),
        ],
        capabilities: &["assert", "crypto", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-signing-algorithms",
        directory: "crypto-signing-algorithms",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const data = Buffer.from('crypto signing regression payload');

const rsa = crypto.generateKeyPairSync('rsa', { modulusLength: 2048 });
for (const algorithm of ['sha256', 'SHA256', 'sha-256', 'RSA-SHA256']) {
  const signature = crypto.sign(algorithm, data, rsa.privateKey);
  assert.equal(crypto.verify(algorithm, data, rsa.publicKey, signature), true);
  assert.equal(crypto.verify('sha256', data, rsa.publicKey, signature), true);
  const streamed = crypto.createSign(algorithm).update(data).sign(rsa.privateKey);
  assert.equal(crypto.createVerify(algorithm).update(data).verify(rsa.publicKey, streamed), true);
}
for (const algorithm of ['sha384', 'sha512']) {
  const signature = crypto.sign(algorithm, data, rsa.privateKey);
  assert.equal(crypto.verify(algorithm, data, rsa.publicKey, signature), true);
}
const rsaPem = rsa.privateKey.export({ format: 'pem', type: 'pkcs8' });
const rsaPubPem = rsa.publicKey.export({ format: 'pem', type: 'spki' });
const pemSignature = crypto.sign('sha256', data, rsaPem);
assert.equal(crypto.verify('sha256', data, rsaPubPem, pemSignature), true);
assert.equal(crypto.verify('sha256', data, rsa.privateKey, pemSignature), true);

const pss = crypto.generateKeyPairSync('rsa-pss', { modulusLength: 2048 });
for (const algorithm of ['sha256', 'SHA256']) {
  const signature = crypto.sign(algorithm, data, pss.privateKey);
  assert.equal(crypto.verify(algorithm, data, pss.publicKey, signature), true);
  const streamed = crypto.createSign(algorithm).update(data).sign(pss.privateKey);
  assert.equal(crypto.createVerify(algorithm).update(data).verify(pss.publicKey, streamed), true);
}
assert.equal(crypto.verify('sha384', data, pss.publicKey, crypto.sign('sha384', data, pss.privateKey)), true);
assert.equal(crypto.verify('sha512', data, pss.publicKey, crypto.sign('sha512', data, pss.privateKey)), true);

for (const [curve, digest] of [['prime256v1', 'sha256'], ['secp384r1', 'sha384']]) {
  const pair = crypto.generateKeyPairSync('ec', { namedCurve: curve });
  for (const algorithm of [digest, digest.toUpperCase(), `RSA-${digest.toUpperCase()}`]) {
    const signature = crypto.sign(algorithm, data, pair.privateKey);
    assert.equal(crypto.verify(algorithm, data, pair.publicKey, signature), true);
    const streamed = crypto.createSign(algorithm).update(data).sign(pair.privateKey);
    assert.equal(crypto.createVerify(algorithm).update(data).verify(pair.publicKey, streamed), true);
  }
}

const ed = crypto.generateKeyPairSync('ed25519');
for (const algorithm of [null, undefined]) {
  const signature = crypto.sign(algorithm, data, ed.privateKey);
  assert.equal(signature.length, 64);
  assert.equal(crypto.verify(algorithm, data, ed.publicKey, signature), true);
  assert.equal(crypto.verify(algorithm, data, ed.privateKey, signature), true);
  assert.equal(crypto.verify(algorithm, Buffer.from('tampered'), ed.publicKey, signature), false);
  assert.equal(crypto.verify(algorithm, data, ed.publicKey, Buffer.alloc(64)), false);
}
const edPrivatePem = ed.privateKey.export({ format: 'pem', type: 'pkcs8' });
const edPublicPem = ed.publicKey.export({ format: 'pem', type: 'spki' });
const edPemSignature = crypto.sign(null, data, edPrivatePem);
assert.equal(crypto.verify(null, data, edPublicPem, edPemSignature), true);

assert.throws(() => crypto.createSign(null), { name: 'TypeError', code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => crypto.createVerify(null), { name: 'TypeError', code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => crypto.createSign(undefined), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => crypto.createVerify(42), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => crypto.createSign('RSA-PSS'), { code: 'ERR_CRYPTO_INVALID_DIGEST' });
assert.throws(
  () => crypto.createSign('sha256').update(data).sign(ed.privateKey),
  { code: 'ERR_CRYPTO_UNSUPPORTED_OPERATION' },
);
assert.throws(
  () => crypto.createVerify('sha256').update(data).verify(ed.publicKey, Buffer.alloc(64)),
  { code: 'ERR_CRYPTO_UNSUPPORTED_OPERATION' },
);
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-secret-key-commonjs",
        directory: "crypto-secret-key-commonjs",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');

const raw = Buffer.from('thinpack secret key');
const key = crypto.createSecretKey(raw);
raw.fill(0);

assert.equal(key.type, 'secret');
assert.equal(key.symmetricKeySize, 19);
assert.equal(key.asymmetricKeyType, undefined);
assert.equal(key.asymmetricKeyDetails, undefined);
assert.ok(key instanceof crypto.KeyObject);
assert.equal(key.export().toString(), 'thinpack secret key');
assert.equal(key.export({ format: 'buffer' }).toString(), 'thinpack secret key');
assert.deepEqual(key.export({ format: 'jwk' }), {
  kty: 'oct',
  k: 'dGhpbnBhY2sgc2VjcmV0IGtleQ',
});
assert.ok(key.equals(crypto.createSecretKey('thinpack secret key')));
assert.ok(!key.equals(crypto.createSecretKey('another secret key')));

assert.equal(
  crypto.createHmac('sha256', key).update('garden hmac payload').digest('hex'),
  'a0f071602f4e0f82f13d5aaa490cc3f82f3a10672abf6f1db12340d2f4b0c2bf',
);
assert.equal(
  crypto.hkdfSync('sha256', key, Buffer.from('salt'), Buffer.from('info'), 16).toString('hex'),
  'c4f08cf4a2c1fa1b18c2fb2aebdfd569',
);

const cipher = crypto.createCipheriv(
  'aes-128-gcm',
  crypto.createSecretKey(Buffer.from('0123456789abcdef')),
  Buffer.alloc(12),
);
cipher.setAAD(Buffer.from('aad'));
assert.equal(Buffer.concat([cipher.update('payload'), cipher.final()]).toString('hex'), '3283532996ebe8');
assert.equal(cipher.getAuthTag().toString('hex'), '9f2f2c0cfff096b71237c8671b0a4c54');

const privateKey = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' }).privateKey;
assert.throws(
  () => crypto.createHmac('sha256', privateKey),
  { code: 'ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE' },
);
assert.throws(() => crypto.createSecretKey(42), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => key.export({ format: 'pem' }), { code: 'ERR_INVALID_ARG_VALUE' });
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-rsa-cipher-and-blake2",
        directory: "crypto-rsa-cipher-and-blake2",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import {
  constants,
  createHash,
  createHmac,
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  getHashes,
  hash as oneShotHash,
  privateDecrypt,
  privateEncrypt,
  publicDecrypt,
  publicEncrypt,
  sign,
  verify,
} from 'node:crypto';

for (const name of [
  'privateEncrypt', 'publicDecrypt', 'publicEncrypt', 'privateDecrypt',
]) {
  assert.equal(typeof {
    privateEncrypt, publicDecrypt, publicEncrypt, privateDecrypt,
  }[name], 'function', name);
}
assert.equal(constants.RSA_PKCS1_PADDING, 1);
assert.equal(constants.RSA_NO_PADDING, 3);
assert.equal(constants.RSA_PKCS1_OAEP_PADDING, 4);

const privatePem = `-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQCX3lP00fKrbDyn
p/aww1zCKVLPyzucWr/0+ij3tcMav2EuuAy0X+7IjycYX9u4aKaa+7V6MzDsL8bJ
94bF3Je113CZ5PPctDIA9d40xBmUHmLwwMboHCXutYIwnZfOsLFjZPgI5aykzxti
DOQ0JufiA82r5Jcpt6v0y56SkquQyT2xdYGI8Cnj9VI5NsTGmDH+HllRZ0rp4HjA
OzP2h25mRTZ/P6kM3hxYYsxvamr/DIv8Q1Iuh9TyQo7oa/c+SCijVajCuvI9p7tt
kxlb9bHDtwDUEP/iRIuy25pb672Qap54cG5PIF34UZXSdD49S05R96mNTb4NnwVI
Ob2VCfT7AgMBAAECggEASG2cfcSJJu8qaE0HLlslyGW73GURK2ruZG/QDP9PKtj+
CLF3QakE8PqwywOgfuzOFFkaPkreuK26cUUPLhsb8XnrdkHGecoolOOtk1240zbA
uhA+bKFMB/HhwrzOEyGaoAwd7ORYd4tchGEgjqzFZzmoI6QT4a36oPdhS4cOsrBC
xKj3CY6l82yQoEnwI3J4RaUk1aIdIUi8mqeJuQFIVZggCjHPge0OP4BVAtwFSKOW
J+Byke/R+Abbm8zut7kSzZZ1RFxOKr/JGli2h5skUh/jcrhbtr37afA1E2Kdj82X
gLjjqdZPKd//+DjTSiLf2Rel5Pu/+N/tQ9/lopkpIQKBgQDRcPegiHKjE5EUH1cv
TlFTyA+Rvti29GZkSJtJ+5uC2zHGYkemQzb/vjwbBw5Cf3XAmFDs3Zc+pQ/JytIo
zfDEkPl+YZJ7S4h1QfuUo1emxjl2RRUGuTK9nfeVxDVE1fDxeM/akPCwwifsxWsZ
igTzdK/ZCwHkCl3oagTsRaWa2wKBgQC5oPdlgjLXSBWMGuR/sSvxoD2mdK6rpqK5
/LEAIIhWJPbt+pxR7VJ4FQAsNhLkeXjFA62j+6s1swMxqvtW5Gtv5Lpwp++psrk5
nPJVD9EVPycC8UXGXJxzDF0DSiFXqe7mkDU3Wf/ie0C690iEiMO1HMDXpmpcn1e3
shxyT91YYQKBgQDJMwrPzwTBoJRojksFCOmb4L8ENiCecV7Dy/RSOEGGjefdOqC2
GjAFssyu8jJCs4t9P1XOlnkrFwp5wjvuMxiu3M6xGC7N/xvR+VcjzV7wudCNy4ON
d/BEtDIaT+kUfan/bx3OTBrM01fjXyup1ys2bcxYZvikB0l7cg3UpHuYrQKBgQC0
qSN+SJwAh+hophey6xTQodq+cRs6dgAzsOn3LLJj3K/yZxDSb33u3sl/PdVfRZWz
cOQDD8HOjn3STg01wTOK//owAFGxP/8jQktbW/xqiD8IjxcQejvNgL/ZnsEal4mq
HbmdOFtg6gHStS5/xrdqQiSw/QbRREdTweYLnwzWoQKBgQCvlj88DTFKMZJkIrrO
kiOwyY6cp73LJ80YBY3swGW5efUtMtVATV4H08euTK13Tr0v0WD6waBpO6PFLmjz
F8wHXjpdV/CFbzH81s9Y+E0v0d+mWZSUvQOPHhr59+pqhNSBeNvmnQY8afDZ9BBa
vPTVNeWw9fheH4XJ8ES6vvxDvA==
-----END PRIVATE KEY-----`;
const publicPem = `-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAl95T9NHyq2w8p6f2sMNc
wilSz8s7nFq/9Poo97XDGr9hLrgMtF/uyI8nGF/buGimmvu1ejMw7C/GyfeGxdyX
tddwmeTz3LQyAPXeNMQZlB5i8MDG6Bwl7rWCMJ2XzrCxY2T4COWspM8bYgzkNCbn
4gPNq+SXKber9MuekpKrkMk9sXWBiPAp4/VSOTbExpgx/h5ZUWdK6eB4wDsz9odu
ZkU2fz+pDN4cWGLMb2pq/wyL/ENSLofU8kKO6Gv3Pkgoo1WowrryPae7bZMZW/Wx
w7cA1BD/4kSLstuaW+u9kGqeeHBuTyBd+FGV0nQ+PUtOUfepjU2+DZ8FSDm9lQn0
+wIDAQAB
-----END PUBLIC KEY-----`;

const message = Buffer.from('thinpack rsa compatibility vector');
const privateKey = createPrivateKey(privatePem);
const publicKey = createPublicKey(publicPem);
const encrypted = privateEncrypt(privateKey, message);
assert.equal(
  encrypted.toString('base64'),
  'VQ1pg+lVCfQVytkA7qm/oDUA1AlXWi16DXb9c8TcTX7TpeNF17wojXjFVaLVnavt4ag2UQ8jx139nr2d2vhbb6k61PjNTKZ9Ux8g8wgF3trPCpo+L4gQozitCjfb/+Qsb+PPtU+Ih4lhNTJgFCE5Hups5WMQX/pRhD3NHnSs+/dSO6j6IsHAGO8VYFPvYYxRTnWyOXCSmZc0/60rjqyZzlANSiZYM0bB2HsBmmqBAVpq2mjrPrbYnhN5NsURN7cfu2HdVztYVeDcOkGnaWz28pEEMpiIdgGhNlzGa5m9/que+bWWYGK5kxklxG2ySZI8xlA/f0EtJHoVWhr/4YGa9Q==',
);
assert.deepEqual(publicDecrypt(publicKey, encrypted), message);
assert.deepEqual(publicDecrypt(privateKey, encrypted), message);
assert.deepEqual(
  publicDecrypt(publicKey, privateEncrypt(
    { key: privateKey, padding: constants.RSA_PKCS1_PADDING },
    message,
  )),
  message,
);

// Ciphertexts produced by Node for the same key.
const nodePkcs1 = 'LhnY9o6dTnEna+TxN6aRGZt25YrJm1VfOP/f33OcvnPR7sdttOMKnxlJwyZAHymSicm8cLCda5l5hAeMYZ5RPDtZBF/05wM6vLIVPXRrb6ZBGXLFxuqJyDiWGx4BV0V4EjNZTbAr1WVV3KfDPE4djOPN1bZMRqbxvQPAut4G1ldj5lHsxxSriiYvEgoHGwkMPveyrWV+zFc0LeRTBxWQxi84ALVKggK9e7FYHQQX2Pu+A5kILjFgD2ojzvcGi2tKiAfsxL8m6BDbP14IxvO4M/fLfwXPS4g+APN90um+wH6sICI2lJjOQf2+EXr28ru2NuNC4qQjoVzcQqF1PXZ0yg==';
const nodeOaep = 'XMvBjUvi/CxKVywpRVg3ttzCi2V9dkH59f6rLB5xuuJ2TYZMA3PWkrONteiydDikRkvPJcfgx5WpUWg6I3mtaBtMG2vXB4EgUme/vlHrzud4R2qqQSgI3uBSiE+wqg8U8HLds3GmQ7srNE/yCXNBgLrhtYE++qVuDPsHH47yciDNf9JUnWgMYG95lop58fC43R+mCTWmYNEF6Uvv5vzX39uYKUGnlVYHeL9CYxwcHl0Mt2HqxolJsmFWAGj8LELy+WGc/wI6ocDurVgTcvYmv8lGl298O/utJ8CsO70vuI6ZVpmt8VqNjO6sjKv4FsfstgzZe1UcloYMyvreXQBVEg==';
assert.deepEqual(
  privateDecrypt({ key: privateKey, padding: constants.RSA_PKCS1_PADDING }, Buffer.from(nodePkcs1, 'base64')),
  message,
);
assert.deepEqual(privateDecrypt(privateKey, Buffer.from(nodeOaep, 'base64')), message);
assert.deepEqual(
  privateDecrypt({
    key: privateKey,
    oaepHash: 'sha256',
    mgf1Hash: 'sha1',
  }, Buffer.from(
    'lghP/4NvvZMcdHMDHzx8Cx1UJStL1E7WKqBxVLzCyzhH5gtWRKOZCmjzKVS5DwWmwUpY/v48+N3lj03rC22Lv5bi0J2teUDmWh5x5g6jgwN+vaeFt9pDS2oGBsPsnQ4/nn/o49LuoHYzJKmBhiyQfcaUoact8h3TrZ8I/HNSBPuj2H4udG0r/ii9xhI2hIRaWmCsGJJ+lvOzid5EnQ2zZTBpNlBv9SDD2BNyKK0Vn0JDdyKpHiVGr10+uO12Vh3xbgUhjH1JgqTRJqASbSd8nNEFL1446WFqNedfv+XdR1OrnntQ4F4od7yIoV50ZhSDsgPxXU7htRtsHVpWuCs7uQ==',
    'base64',
  )),
  message,
);
assert.deepEqual(
  privateDecrypt({
    key: privateKey,
    oaepHash: 'blake2b512',
  }, Buffer.from(
    'ZsqKCTK7X8qDs8Fd1MpEYwG6EsTpbdSRbN56//YuEvsefBjeemwzct3cva+wasfBZMxjkWHxxCeRorYGO290lmxLqF10f6yFwERhktIUNufKrKA6HPKXmT0pAB08G4iLpRLnOWPU3YOk8+xdZ9poXDjYN3bq9hXHDEsU1i+y2aIFlLbVVN/FT8NyiK1nSTl+TzJjcZHVDXLQB3i7ECJKibPX6esxb/hRePZGR7ZGwQtHEbLJBsxP8hPlCsfbbkxenEP5VqLYvyQZJFqsMZP5QJsGVuLuKihxiS/HW5p5vxSBWZMDr1RjjHwOd1VsVBA24hU9TnCDgsD6CAGdVGb8+g==',
    'base64',
  )),
  message,
);

// Roundtrips in every padding mode.
assert.deepEqual(
  privateDecrypt(
    { key: privateKey, padding: constants.RSA_PKCS1_PADDING },
    publicEncrypt({ key: publicKey, padding: constants.RSA_PKCS1_PADDING }, message),
  ),
  message,
);
assert.deepEqual(
  privateDecrypt(
    { key: privateKey, oaepHash: 'sha256', mgf1Hash: 'sha512', oaepLabel: 'label' },
    publicEncrypt(
      { key: publicKey, oaepHash: 'sha256', mgf1Hash: 'sha512', oaepLabel: 'label' },
      message,
    ),
  ),
  message,
);
const modulusBytes = 256;
const block = Buffer.concat([
  Buffer.from([0, 1]),
  Buffer.alloc(modulusBytes - 3 - message.length, 0xff),
  Buffer.from([0]),
  message,
]);
const noPadPrivate = privateEncrypt(
  { key: privateKey, padding: constants.RSA_NO_PADDING },
  block,
);
assert.deepEqual(publicDecrypt(
  { key: publicKey, padding: constants.RSA_NO_PADDING },
  noPadPrivate,
), block);
const noPadPublic = publicEncrypt(
  { key: publicKey, padding: constants.RSA_NO_PADDING },
  block,
);
assert.deepEqual(privateDecrypt(
  { key: privateKey, padding: constants.RSA_NO_PADDING },
  noPadPublic,
), block);

assert.deepEqual(
  privateEncrypt({
    key: privateKey.export({ type: 'pkcs1', format: 'der' }),
    format: 'der',
    type: 'pkcs1',
  }, message),
  encrypted,
);
assert.deepEqual(
  publicDecrypt({
    key: publicKey.export({ type: 'pkcs1', format: 'der' }),
    format: 'der',
    type: 'pkcs1',
  }, encrypted),
  message,
);

assert.throws(() => privateEncrypt(publicKey, message), {
  code: 'ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE',
});
assert.throws(() => privateDecrypt(publicKey, encrypted), {
  code: 'ERR_CRYPTO_INVALID_KEY_OBJECT_TYPE',
});
assert.throws(
  () => publicEncrypt({ key: publicKey, padding: 999 }, message),
  { code: 'ERR_OSSL_RSA_UNKNOWN_PADDING_TYPE' },
);
assert.throws(
  () => privateEncrypt({
    key: privateKey,
    padding: constants.RSA_PKCS1_OAEP_PADDING,
  }, message),
  { code: 'ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE' },
);
assert.throws(
  () => privateDecrypt({ key: privateKey, oaepHash: 'nope' }, Buffer.alloc(modulusBytes)),
  { code: 'ERR_OSSL_EVP_INVALID_DIGEST' },
);
assert.throws(
  () => publicEncrypt(publicKey, Buffer.alloc(215)),
  { code: 'ERR_OSSL_RSA_DATA_TOO_LARGE_FOR_KEY_SIZE' },
);
assert.throws(
  () => privateDecrypt(privateKey, Buffer.alloc(10)),
  { code: 'ERR_OSSL_RSA_OAEP_DECODING_ERROR' },
);
const tampered = Buffer.from(encrypted);
tampered[modulusBytes - 1] ^= 1;
assert.throws(() => publicDecrypt(publicKey, tampered), {
  code: 'ERR_OSSL_RSA_INVALID_PADDING',
});

// BLAKE2 hashes and HMACs match Node's OpenSSL vectors.
const blake2bAbc =
  'ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d' +
  '17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923';
assert.equal(createHash('blake2b512').update('abc').digest('hex'), blake2bAbc);
assert.equal(createHash('blake2b-512').update('abc').digest('hex'), blake2bAbc);
assert.equal(createHash('BLAKE2B512').update('abc').digest('hex'), blake2bAbc);
assert.equal(oneShotHash('blake2b512', 'abc'), blake2bAbc);
assert.equal(
  createHash('blake2b512').digest('hex'),
  '786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419' +
  'd25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce',
);
assert.equal(
  createHash('blake2s256').update('abc').digest('hex'),
  '508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982',
);
assert.equal(
  createHash('blake2s-256').update('abc').digest('hex'),
  '508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982',
);
assert.equal(
  createHmac('blake2b512', 'key').update('abc').digest('hex'),
  '05cc4815438d5cfe68fff446b8df57828cc96189de4b4e928e3f06d815d64e5b' +
  'c15124a02ffd39859b3e2476da03bc0235ca86df623af2a5631779809e9fd04a',
);
assert.equal(
  createHmac('blake2s256', 'key').update('abc').digest('hex'),
  '0018bfddc0c878b3e270c6e59b35af01e164a42d89499c9447a90b58a4d60eb3',
);
assert.equal(
  createHash('blake2b512', { outputLength: 64 }).update('abc').digest('hex'),
  blake2bAbc,
);
assert.throws(
  () => createHash('blake2b512', { outputLength: 32 }).update('abc').digest(),
  { code: 'ERR_OSSL_EVP_NOT_XOF_OR_INVALID_LENGTH' },
);
for (const name of ['blake2b512', 'blake2b-512', 'blake2s256', 'blake2s-256']) {
  assert.ok(getHashes().includes(name), name);
}

// Minisign-style ED signature verification hashes the message with BLAKE2b-512.
const ed = generateKeyPairSync('ed25519');
const digest = createHash('blake2b512').update('checksums').digest();
const signature = sign(null, digest, ed.privateKey);
assert.equal(verify(null, digest, ed.publicKey, signature), true);
assert.equal(verify(null, Buffer.from('other'), ed.publicKey, signature), false);

console.log('crypto rsa cipher and blake2 ok');
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-secret-key-esm",
        directory: "crypto-secret-key-esm",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import { KeyObject, createHmac, createSecretKey } from 'node:crypto';

const key = createSecretKey('thinpack secret key');
assert.equal(key.type, 'secret');
assert.equal(key.symmetricKeySize, 19);
assert.ok(key instanceof KeyObject);
assert.equal(key.export().toString(), 'thinpack secret key');
assert.equal(key.export({ format: 'jwk' }).k, 'dGhpbnBhY2sgc2VjcmV0IGtleQ');
assert.equal(
  createHmac('sha256', key).update('garden hmac payload').digest('hex'),
  'a0f071602f4e0f82f13d5aaa490cc3f82f3a10672abf6f1db12340d2f4b0c2bf',
);
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-hash-streams",
        directory: "crypto-hash-streams",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const { Readable } = require('node:stream');

const sha256abc = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad';
const sha256abcdef = 'bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721';
const hmacAbc = '9c196e32dc0175f86f4b1cb89289d6619de6bee699e4c378e68309ed97a1a6ab';

const base = crypto.createHash('sha256').update('abc');
const copy = base.copy();
assert.equal(base.update('def').digest('hex'), sha256abcdef);
assert.equal(copy.update('def').digest('hex'), sha256abcdef);
assert.throws(() => base.digest(), { code: 'ERR_CRYPTO_HASH_FINALIZED' });
assert.throws(() => base.copy(), { code: 'ERR_CRYPTO_HASH_FINALIZED' });

assert.equal(crypto.createHash('sha256').update('abc', 'nope').digest('hex'), sha256abc);
assert.ok(Buffer.isBuffer(crypto.createHash('sha256').update('abc').digest('nope')));
assert.ok(Buffer.isBuffer(crypto.createHash('sha256').update('abc').digest('BUFFER')));
assert.equal(
  crypto.createHash('sha256').update('abc').digest('base64'),
  'ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=',
);
assert.throws(
  () => crypto.createHash('sha256').update(new ArrayBuffer(3)),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
assert.throws(
  () => crypto.createHash('sha256').update(1),
  { code: 'ERR_INVALID_ARG_TYPE' },
);

// update() snapshots the bytes, as the native handle does.
const mutable = Buffer.from('abc');
const snapshot = crypto.createHash('sha256').update(mutable);
mutable.fill(0);
assert.equal(snapshot.digest('hex'), sha256abc);

const backing = new Uint8Array([0, 97, 98, 99, 0]);
const snapshotView = crypto.createHash('sha256')
  .update(new DataView(backing.buffer, 1, 3));
backing.fill(0);
assert.equal(snapshotView.digest('hex'), sha256abc);

const mutableHmac = Buffer.from('abc');
const hmacSnapshot = crypto.createHmac('sha256', 'key').update(mutableHmac);
mutableHmac.fill(0);
assert.equal(hmacSnapshot.digest('hex'), hmacAbc);

// A stream flush caches the digest: read() and one public digest() both work.
const streamed = crypto.createHash('sha256');
streamed.setEncoding('hex');
streamed.end('abc');
assert.equal(streamed.read(), sha256abc);
assert.equal(streamed.digest('hex'), sha256abc);
assert.throws(() => streamed.digest('hex'), { code: 'ERR_CRYPTO_HASH_FINALIZED' });

const flushed = crypto.createHash('sha256');
flushed.end('abc');
assert.equal(flushed.digest('hex'), sha256abc);
assert.throws(() => flushed.update('x'), { code: 'ERR_CRYPTO_HASH_FINALIZED' });

const flushedOnly = crypto.createHash('sha256');
flushedOnly.end('abc');
assert.throws(() => flushedOnly.update('x'), { code: 'ERR_CRYPTO_HASH_UPDATE_FAILED' });
// Node 26 defers the failure of a copy of a flushed hash to digest(); the
// flushed digest is already final here, so copy() fails eagerly.
assert.throws(() => flushedOnly.copy(), { code: 'ERR_CRYPTO_HASH_FINALIZED' });

// HMAC finalizes on flush, so a later public digest returns an empty result.
const hmac = crypto.createHmac('sha256', 'key');
hmac.setEncoding('hex');
hmac.end('abc');
assert.equal(hmac.read(), hmacAbc);
assert.equal(hmac.digest('hex'), '');
assert.equal(hmac.digest('nope'), '');
assert.ok(Buffer.isBuffer(hmac.digest()));
assert.throws(() => hmac.update('x'), { code: 'ERR_CRYPTO_HASH_FINALIZED' });
assert.equal(
  crypto.createHmac('sha256', '6b6579', { encoding: 'hex' }).update('abc').digest('hex'),
  hmacAbc,
);
assert.equal(
  crypto.createHmac('sha256', crypto.createSecretKey(Buffer.from('key')))
    .update('abc').digest('hex'),
  hmacAbc,
);

const piped = crypto.createHash('sha256');
piped.setEncoding('hex');
Readable.from(['ab', 'c']).pipe(piped);
let pipedDigest;
piped.on('finish', () => { pipedDigest = piped.read(); });

// A stream write after a public digest fails inside the transform, as in Node.
const lateHash = crypto.createHash('sha256');
const lateHmac = crypto.createHmac('sha256', 'key');
let lateHashCode;
let lateHmacCode;
lateHash.digest();
lateHmac.digest();
lateHash.on('error', (error) => { lateHashCode = error.code; });
lateHmac.on('error', (error) => { lateHmacCode = error.code; });
lateHash.write('abc');
lateHmac.write('abc');

process.on('exit', () => {
  assert.equal(pipedDigest, sha256abc);
  assert.equal(lateHashCode, 'ERR_CRYPTO_HASH_UPDATE_FAILED');
  assert.equal(lateHmacCode, 'ERR_CRYPTO_HASH_UPDATE_FAILED');
});
",
        )],
        capabilities: &["assert", "crypto", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-random-bytes-alias",
        directory: "crypto-random-bytes-alias",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');

const initial = Object.getOwnPropertyDescriptor(crypto, 'pseudoRandomBytes');
assert.equal(typeof initial.get, 'function');
assert.equal(typeof initial.set, 'function');
assert.equal(initial.enumerable, false);
assert.equal(initial.configurable, true);
assert.equal(typeof crypto.pseudoRandomBytes, 'function');
assert.equal(crypto.pseudoRandomBytes, crypto.randomBytes);
assert.equal(Object.keys(crypto).includes('pseudoRandomBytes'), false);
const bytes = crypto.pseudoRandomBytes(16);
assert.ok(Buffer.isBuffer(bytes));
assert.equal(bytes.length, 16);
const own = Object.getOwnPropertyDescriptor(crypto, 'pseudoRandomBytes');
assert.equal(own.enumerable, false);
assert.equal(own.writable, true);
assert.equal(own.value, crypto.randomBytes);
crypto.pseudoRandomBytes(8, (error, value) => {
  assert.equal(error, null);
  assert.ok(Buffer.isBuffer(value));
  assert.equal(value.length, 8);
  const replacement = () => 'replaced';
  crypto.pseudoRandomBytes = replacement;
  assert.equal(crypto.pseudoRandomBytes, replacement);
  console.log('crypto pseudoRandomBytes alias ok');
});
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::ffi-dlopen",
        directory: "ffi-dlopen",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const ffi = require('node:ffi');

const library = process.platform === 'win32'
  ? 'kernel32.dll'
  : process.platform === 'darwin' ? 'libSystem.B.dylib' : 'libc.so.6';
const symbol = process.platform === 'win32' ? 'GetCurrentProcessId' : 'getpid';
const { lib, functions } = ffi.dlopen(library, {
  [symbol]: {
    arguments: [],
    return: process.platform === 'win32' ? 'u32' : 'i32',
  },
});
assert.ok(functions[symbol]() > 0);
lib.close();
",
        )],
        capabilities: &["assert", "ffi"],
        error: None,
    },
    PackedTest {
        name: "packed::zlib-constructors",
        directory: "zlib-constructors",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const zlib = require('node:zlib');

// Dependencies such as crc32-stream subclass the named compression streams:
// they override `_transform`/`push`, call the inherited implementations, and
// run their own bookkeeping alongside the compressed output.
class DeflateCRC32Stream extends zlib.DeflateRaw {
  constructor(options) {
    super(options);
    this.checksum = 0;
    this.rawSize = 0;
    this.compressedSize = 0;
  }

  push(chunk, encoding) {
    if (chunk) this.compressedSize += chunk.length;
    return super.push(chunk, encoding);
  }

  _transform(chunk, encoding, callback) {
    this.checksum = zlib.crc32(chunk, this.checksum);
    this.rawSize += chunk.length;
    super._transform(chunk, encoding, callback);
  }
}

const input = Buffer.from('thinpack zlib constructor compatibility');
const stream = new DeflateCRC32Stream();
const chunks = [];
stream.on('data', (chunk) => chunks.push(chunk));
stream.on('end', () => {
  const compressed = Buffer.concat(chunks);
  assert.equal(stream.rawSize, input.length);
  assert.equal(stream.compressedSize, compressed.length);
  assert.equal(stream.checksum, zlib.crc32(input));
  assert.ok(zlib.inflateRawSync(compressed).equals(input));

  const pairs = [
    ['Gzip', 'createGzip'],
    ['Gunzip', 'createGunzip'],
    ['Deflate', 'createDeflate'],
    ['Inflate', 'createInflate'],
    ['DeflateRaw', 'createDeflateRaw'],
    ['InflateRaw', 'createInflateRaw'],
    ['Unzip', 'createUnzip'],
    ['BrotliCompress', 'createBrotliCompress'],
    ['BrotliDecompress', 'createBrotliDecompress'],
    ['ZstdCompress', 'createZstdCompress'],
    ['ZstdDecompress', 'createZstdDecompress'],
  ];
  for (const [name, factory] of pairs) {
    assert.equal(typeof zlib[name], 'function', name);
    assert.ok(zlib[factory]() instanceof zlib[name], factory);
  }
});
stream.end(input);

const gzip = Buffer.concat([zlib.gzipSync('first'), zlib.gzipSync('second')]);
const padded = Buffer.concat([gzip, Buffer.alloc(4)]);
assert.equal(zlib.gunzipSync(gzip).toString(), 'firstsecond');
assert.equal(zlib.unzipSync(padded).toString(), 'firstsecond');

// minizlib (minipass-fetch, tar) drives Node's sync zlib handle directly:
// it swaps Buffer.concat for a passthrough around `_processChunk` and requires
// a closeable `_handle` object.
const handle = new zlib.Gunzip({
  flush: zlib.constants.Z_SYNC_FLUSH,
  finishFlush: zlib.constants.Z_SYNC_FLUSH,
});
assert.equal(typeof handle._handle.close, 'function');
const compressedHandleInput = zlib.gzipSync('minizlib handle mode');
const handleOutput = [];
const savedConcat = Buffer.concat;
try {
  Buffer.concat = (pieces) => pieces;
  for (let index = 0; index < compressedHandleInput.length; index += 7) {
    handleOutput.push(handle._processChunk(
      compressedHandleInput.subarray(index, index + 7),
      zlib.constants.Z_SYNC_FLUSH,
    ));
  }
  handleOutput.push(handle._processChunk(
    Buffer.alloc(0),
    zlib.constants.Z_SYNC_FLUSH,
  ));
} finally {
  Buffer.concat = savedConcat;
}
assert.equal(Buffer.concat(handleOutput).toString(), 'minizlib handle mode');

const gunzip = zlib.createGunzip();
const members = [];
gunzip.on('data', (chunk) => members.push(chunk));
gunzip.on('end', () => {
  assert.equal(Buffer.concat(members).toString(), 'firstsecond');
});
gunzip.end(gzip);
",
        )],
        capabilities: &["assert", "zlib"],
        error: None,
    },
    PackedTest {
        name: "packed::util-diff-without-assert",
        directory: "util-diff-without-assert",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
// `util.diff` uses the private myers_diff helper. The helper is registered by
// the always-linked internals extension, so a template selected with `util`
// alone can load it without pulling in the public `assert` capability.
const { diff } = require('node:util');

const check = (actual, expected) => {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`unexpected diff: ${JSON.stringify(actual)}`);
  }
};

check(diff('12345678', '12!!5!7!'), [
  [0, '1'],
  [0, '2'],
  [1, '3'],
  [1, '4'],
  [-1, '!'],
  [-1, '!'],
  [0, '5'],
  [1, '6'],
  [-1, '!'],
  [0, '7'],
  [1, '8'],
  [-1, '!'],
]);
check(diff(['1', '2', '3'], ['1', '3', '4']), [
  [0, '1'],
  [1, '2'],
  [0, '3'],
  [-1, '4'],
]);
check(diff('foo', 'foo'), []);
",
        )],
        capabilities: &["util"],
        error: None,
    },
    PackedTest {
        name: "packed::node-test-late-registration",
        directory: "node-test-late-registration",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const test = require('node:test');

test('before the timer', () => {});

// The runner drains on the next tick, so this registration lands after the
// first drain finished. It must still run: a dropped test lets a failing
// suite exit 0. A timer rather than a top-level await keeps the entry a
// CommonJS module, which packed ESM entries do not support on Windows.
setTimeout(() => {
  test('late', () => {
    throw new Error('late boom');
  });
}, 20);
",
        )],
        capabilities: &["test"],
        error: Some(&["late boom"]),
    },
    PackedTest {
        name: "packed::os-host-metrics",
        directory: "os-host-metrics",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const os = require('node:os');
const total = os.totalmem();
const free = os.freemem();
const uptime = os.uptime();
assert.ok(Number.isFinite(total) && total > 0);
assert.ok(Number.isFinite(free) && free >= 0 && free <= total);
assert.ok(Number.isFinite(uptime) && uptime >= 0);
const loads = os.loadavg();
assert.equal(loads.length, 3);
assert.ok(loads.every(value => Number.isFinite(value) && value >= 0));
if (process.platform === 'win32') assert.deepEqual(loads, [0, 0, 0]);
const cpus = os.cpus();
assert.ok(cpus.length > 0);
for (const cpu of cpus) {
  assert.equal(typeof cpu.model, 'string');
  assert.ok(Number.isFinite(cpu.speed) && cpu.speed >= 0);
  for (const key of ['user', 'nice', 'sys', 'idle', 'irq']) {
    assert.ok(Number.isFinite(cpu.times[key]) && cpu.times[key] >= 0);
  }
}
",
        )],
        capabilities: &["assert", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::signals-shared-table",
        directory: "signals-shared-table",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const os = require('node:os');
const signals = os.constants.signals;
if (process.platform === 'win32') {
  if (signals.SIGBREAK !== 21) throw new Error('SIGBREAK');
} else {
  const sigbus = process.platform === 'darwin' ? 10 : 7;
  if (signals.SIGBUS !== sigbus) throw new Error('SIGBUS ' + signals.SIGBUS);
  if (typeof signals.SIGURG !== 'number') throw new Error('SIGURG');
  process.kill(process.pid, 'SIGURG');
  process.kill(process.pid, 'SIGWINCH');
}
console.log('signals shared');
",
        )],
        capabilities: &["os"],
        error: None,
    },
    PackedTest {
        name: "packed::fetch-request-body",
        directory: "fetch-request-body",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');

(async () => {
  const request = new Request('https://example.test', { method: 'POST', body: 'hello' });
  assert.equal(request.method, 'POST');
  assert.equal(request.headers.get('content-type'), 'text/plain;charset=UTF-8');
  assert.equal(await request.text(), 'hello');

  const streamed = new Request('https://example.test', {
    method: 'POST',
    body: new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode('streamed'));
        controller.close();
      },
    }),
    duplex: 'half',
  });
  assert.equal(await streamed.text(), 'streamed');

  assert.equal(await new Response('body').text(), 'body');
  console.log('fetch request body ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "fetch"],
        error: None,
    },
    PackedTest {
        name: "packed::fetch-content-encoding",
        directory: "fetch-content-encoding",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const http = require('node:http');
const zlib = require('node:zlib');

const payload = JSON.stringify({
  items: Array.from({ length: 256 }, (_, index) => ({ index, value: `item-${index}` })),
});
const routes = {
  '/gzip': ['gzip', zlib.gzipSync(payload)],
  '/deflate': ['deflate', zlib.deflateSync(payload)],
  '/deflate-raw': ['deflate', zlib.deflateRawSync(payload)],
  '/br': ['br', zlib.brotliCompressSync(payload)],
  '/multi': ['deflate, gzip', zlib.gzipSync(zlib.deflateSync(payload))],
};

(async () => {
  const server = http.createServer((request, response) => {
    const [encoding, body] = routes[request.url];
    response.writeHead(200, {
      'content-type': 'application/json',
      'content-encoding': encoding,
    });
    response.end(body);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  try {
    const base = `http://127.0.0.1:${server.address().port}`;
    for (const path of Object.keys(routes)) {
      const response = await fetch(base + path);
      assert.equal(response.status, 200, path);
      const bytes = Buffer.from(await response.arrayBuffer());
      assert.equal(bytes.length, Buffer.byteLength(payload), path);
      assert.equal(bytes.toString(), payload, path);
    }
  } finally {
    server.close();
  }
  console.log('fetch content encoding ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "fetch", "http", "zlib"],
        error: None,
    },
    PackedTest {
        name: "packed::fetch-http2-secure",
        directory: "fetch-http2-secure",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http2 = require('node:http2');
const tls = require('node:tls');

// The fixture CA is not in the host trust store, so give fetch's TLS
// connector the same `ca` the fixture uses.
const connectTls = tls.connect;
tls.connect = (options, ...rest) =>
  connectTls({ ca: fs.readFileSync('/app/ca.pem'), ...options }, ...rest);

(async () => {
  const server = http2.createSecureServer({
    key: fs.readFileSync('/app/server.key'),
    cert: fs.readFileSync('/app/server.pem'),
  });
  const sessions = new Set();
  server.on('session', (session) => {
    sessions.add(session);
    session.on('close', () => sessions.delete(session));
  });
  server.on('stream', (stream, headers) => {
    stream.respond({ ':status': 200, 'content-type': 'text/plain' });
    stream.end(`h2-ok:${headers[':method']}:${headers[':path']}`);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  try {
    const response = await fetch(`https://127.0.0.1:${server.address().port}/hello`);
    assert.equal(response.status, 200);
    assert.equal(await response.text(), 'h2-ok:GET:/hello');
  } finally {
    for (const session of sessions) session.destroy();
    server.close();
  }
  console.log('fetch http2 secure ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/app/ca.pem",
                include_str!("../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../tests/fixtures/tls/server.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../tests/fixtures/tls/server.key"),
            ),
        ],
        capabilities: &["assert", "fetch", "fs", "http2", "tls"],
        error: None,
    },
    PackedTest {
        name: "packed::websocket-undici",
        directory: "websocket-undici",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const http = require('node:http');
const crypto = require('node:crypto');
const assert = require('node:assert/strict');

let connections = 0;
const server = http.createServer();
server.on('upgrade', (request, socket) => {
  const invalid = connections++ === 1;
  const key = request.headers['sec-websocket-key'];
  const accept = crypto
    .createHash('sha1')
    .update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11')
    .digest('base64');
  socket.write(
    'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n' +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
  let buffer = Buffer.alloc(0);
  socket.on('data', (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    while (buffer.length >= 2) {
      const opcode = buffer[0] & 0x0f;
      const masked = (buffer[1] & 0x80) !== 0;
      let length = buffer[1] & 0x7f;
      let offset = 2;
      if (length === 126) {
        if (buffer.length < 4) return;
        length = buffer.readUInt16BE(2);
        offset = 4;
      }
      const maskOffset = offset;
      if (masked) offset += 4;
      if (buffer.length < offset + length) return;
      const payload = Buffer.from(buffer.subarray(offset, offset + length));
      if (masked) {
        for (let i = 0; i < payload.length; i += 1) payload[i] ^= buffer[maskOffset + (i % 4)];
      }
      buffer = buffer.subarray(offset + length);
      if (opcode === 0x8) {
        socket.write(Buffer.from([0x88, 0x00]));
        socket.end();
        return;
      }
      if (opcode === 0x1 || opcode === 0x2) {
        if (invalid) {
          socket.write(Buffer.from([0x81, 0x02, 0xc3, 0x28]));
        } else {
          socket.write(Buffer.concat([Buffer.from([0x80 | opcode, length]), payload]));
        }
      }
    }
  });
});

const connect = (port, invalid) =>
  new Promise((resolve) => {
    const socket = new WebSocket(`ws://127.0.0.1:${port}`);
    let message = null;
    socket.onopen = () => socket.send('ping');
    socket.onmessage = (event) => {
      message = event.data;
      socket.close();
    };
    socket.onerror = () => {};
    socket.onclose = () => resolve(message);
  });

server.listen(0, '127.0.0.1', async () => {
  const { port } = server.address();
  assert.equal(await connect(port, false), 'ping');
  assert.equal(await connect(port, true), null);
  server.close();
  console.log('websocket parity ok');
});
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::require-resolve-errors",
        directory: "require-resolve-errors",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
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
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

// The ordinary lookup still uses the caller.
assert.equal(require.resolve('caller-dep'), '/app/node_modules/caller-dep/index.js');
assert.equal(
  require.resolve('caller-dep', { paths: undefined }),
  '/app/node_modules/caller-dep/index.js',
);

// A supplied list replaces the caller's search paths and can point at the payload.
assert.equal(
  require.resolve('sub-dep', { paths: ['/app/sub'] }),
  '/app/sub/node_modules/sub-dep/index.js',
);
assert.equal(
  require.resolve('sub-dep', { paths: ['/app/sub/../sub'] }),
  '/app/sub/node_modules/sub-dep/index.js',
);
assert.equal(require.resolve('./local.js', { paths: ['/app/sub'] }), '/app/sub/local.js');

// A host directory outside the payload is read from the machine, not /app.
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
  () => require.resolve('caller-dep', { paths: '/app/sub' }),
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
  () => require.resolve('sub-dep', { paths: ['/app/sub', 5] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
// A relative request walks the list, so a later invalid entry is never read.
assert.equal(
  require.resolve('./local.js', { paths: ['/app/sub', 5] }),
  '/app/sub/local.js',
);
assert.throws(
  () => require.resolve('./missing.js', { paths: ['/app/sub', 5] }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
// Node returns a builtin before validating the options object.
assert.equal(require.resolve('node:path', { paths: '/app/sub' }), 'node:path');
assert.equal(require.resolve('node:path', { paths: [,] }), 'node:path');
console.log('require.resolve paths ok');
",
            ),
            (
                "/app/node_modules/caller-dep/index.js",
                "module.exports = 'caller';\n",
            ),
            (
                "/app/sub/node_modules/sub-dep/index.js",
                "module.exports = 'sub';\n",
            ),
            ("/app/sub/local.js", "module.exports = 'local';\n"),
        ],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::babel-config-resolution",
        directory: "babel-config-resolution",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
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
  '/app/node_modules/packed-preset/index.js',
);
assert.throws(
  () => require.resolve('packed-preset', { paths: [emptyDir] }),
  { code: 'MODULE_NOT_FOUND' },
);
console.log('babel config resolution ok');
",
            ),
            (
                "/app/node_modules/packed-preset/index.js",
                "module.exports = {};\n",
            ),
        ],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::node-test-only",
        directory: "node-test-only",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const test = require('node:test');

test.only('runs', () => {});
// If `only` is ignored this throws and the packed process exits 1.
test('skipped sibling', () => {
  throw new Error('sibling ran');
});
",
        )],
        capabilities: &["test"],
        error: None,
    },
    PackedTest {
        name: "packed::node-test-runner-api",
        directory: "node-test-runner-api",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
const { test, run } = require('node:test');
const { tap } = require('node:test/reporters');
const { pathToFileURL, fileURLToPath } = require('node:url');

assert.strictEqual(pathToFileURL('/app/child.cjs').href, 'file:///app/child.cjs');
assert.strictEqual(fileURLToPath(pathToFileURL('/app/child.cjs')), '/app/child.cjs');

test('packed context and mock trackers', async (t) => {
  t.plan(4);
  t.assert.ok(true);
  const target = { _value: 1, get value() { return this._value; }, label: 'real' };
  const getter = t.mock.getter(target, 'value');
  t.assert.strictEqual(target.value, 1);
  t.assert.strictEqual(getter.mock.callCount(), 1);
  getter.mock.restore();
  const property = t.mock.property(target, 'label', 'mocked');
  t.assert.strictEqual(target.label, 'mocked');
  property.mock.restore();

  t.mock.timers.enable({ apis: ['setTimeout'] });
  const fired = t.mock.fn();
  setTimeout(fired, 10);
  t.mock.timers.tick(10);
  t.mock.timers.reset();
  assert.strictEqual(fired.mock.callCount(), 1);

  const stream = run({ files: ['/app/child.cjs'] });
  let passed = 0;
  let failed = 0;
  stream.on('test:pass', () => passed++);
  stream.on('test:fail', () => failed++);
  const chunks = await stream.compose(tap).toArray();
  assert.strictEqual(passed, 1);
  assert.strictEqual(failed, 0);
  assert.match(chunks.map((chunk) => chunk.toString()).join(''), /ok 1 - child pass/);
});
",
            ),
            (
                "/app/child.cjs",
                r"
const { test } = require('node:test');
test('child pass', (t) => { t.plan(1); t.assert.strictEqual(2 + 2, 4); });
",
            ),
        ],
        capabilities: &["test"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-ipc",
        directory: "child-process-ipc",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { spawn } = require('node:child_process');

if (process.argv[2] === 'child') {
  process.on('message', (message) => {
    fs.writeSync(1, 'out line\n');
    fs.writeSync(2, 'err line\n');
    process.send({
      from: 'child',
      echo: message.ping,
      connected: process.connected,
      channelFd: process.channel.fd,
    });
    process.disconnect();
  });
} else {
  // Windows has no descriptor sharing in this runtime yet, so the same round trip uses
  // pipes there; unix covers the descriptor slots the issue reports.
  const windows = process.platform === 'win32';
  let outFd;
  let errFd;
  let stdio;
  if (windows) {
    stdio = [null, 'pipe', 'pipe', 'ipc'];
  } else {
    fs.writeFileSync('child.out', '');
    fs.writeFileSync('child.err', '');
    outFd = fs.openSync('child.out', 'a');
    errFd = fs.openSync('child.err', 'a');
    stdio = [null, outFd, errFd, 'ipc'];
  }
  const messages = [];
  let disconnected = false;
  let stdout = '';
  let stderr = '';
  const child = spawn(process.execPath, ['child'], { stdio });
  child.stdout?.setEncoding('utf8');
  child.stderr?.setEncoding('utf8');
  child.stdout?.on('data', (chunk) => {
    stdout += chunk;
  });
  child.stderr?.on('data', (chunk) => {
    stderr += chunk;
  });
  const timer = setTimeout(() => {
    console.error('IPC round trip timed out');
    child.kill('SIGKILL');
    process.exit(1);
  }, 5000);
  child.on('message', (message) => messages.push(message));
  child.on('disconnect', () => {
    disconnected = true;
  });
  child.on('error', (error) => {
    console.error(error);
    process.exit(1);
  });
  child.on('close', (code, signal) => {
    clearTimeout(timer);
    if (!windows) {
      fs.closeSync(outFd);
      fs.closeSync(errFd);
    }
    assert.equal(code, 0);
    assert.equal(signal, null);
    assert.equal(disconnected, true);
    assert.equal(child.connected, false);
    assert.equal(messages.length, 1);
    assert.equal(messages[0].from, 'child');
    assert.equal(messages[0].echo, 'hello');
    assert.equal(messages[0].connected, true);
    assert.equal(typeof messages[0].channelFd, 'number');
    assert.equal(windows ? stdout : fs.readFileSync('child.out', 'utf8'), 'out line\n');
    assert.equal(windows ? stderr : fs.readFileSync('child.err', 'utf8'), 'err line\n');
    console.log('child_process ipc ok');
  });
  child.send({ ping: 'hello' });
}
",
        )],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-env",
        directory: "child-process-env",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
if (process.argv[2] === 'child') {
  console.log(process.env.THINPACK_CHILD_ENV ?? 'missing');
} else {
  process.env.THINPACK_CHILD_ENV = 'mutated';
  const explicit = spawnSync(process.execPath, ['child'], {
    encoding: 'utf8',
    env: { ...process.env, THINPACK_CHILD_ENV: 'explicit' },
  });
  assert.equal(explicit.status, 0);
  assert.equal(explicit.stdout.trim(), 'explicit');
  const child = spawn(process.execPath, ['child'], { stdio: ['ignore', 'pipe', 'inherit'] });
  let output = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { output += chunk; });
  child.on('close', (code) => {
    assert.equal(code, 0);
    assert.equal(output.trim(), 'mutated');
    console.log('child process env ok');
  });
}
",
        )],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-fork",
        directory: "child-process-fork",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { fork } = require('node:child_process');

assert.throws(
  () => fork('/app/worker.cjs', [], { stdio: ['ignore', 'pipe', 'pipe'] }),
  (error) => error.code === 'ERR_CHILD_PROCESS_IPC_REQUIRED',
);
assert.throws(
  () => fork(123),
  (error) => error.code === 'ERR_INVALID_ARG_TYPE' && error.message.includes('modulePath'),
);

const collect = (child) => new Promise((resolve, reject) => {
  let stdout = '';
  let stderr = '';
  let message;
  child.stdout?.setEncoding('utf8');
  child.stderr?.setEncoding('utf8');
  child.stdout?.on('data', (chunk) => { stdout += chunk; });
  child.stderr?.on('data', (chunk) => { stderr += chunk; });
  child.on('message', (value) => { message = value; });
  child.on('error', reject);
  child.on('close', (code, signal) => {
    resolve({ child, code, signal, stdout, stderr, message });
  });
});

(async () => {
  const child = fork('/app/worker.cjs', ['-e', 'two words'], {
    stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
    env: { ...process.env, FORK_MARK: 'yes' },
    argv0: 'custom-fork',
    execArgv: ['--title=worker'],
  });
  assert.deepEqual(child.spawnargs, [
    'custom-fork', '--title=worker', '/app/worker.cjs', '-e', 'two words',
  ]);
  child.send({ ping: 'ping' });
  const result = await collect(child);
  assert.equal(result.code, 0, result.stderr);
  assert.equal(result.signal, null);
  assert.match(result.stdout, /worker-stdout/);
  assert.deepEqual(result.message, {
    echo: 'ping',
    argv: [process.execPath, '/app/worker.cjs', '-e', 'two words'],
    argv0: 'custom-fork',
    execArgv: ['--title=worker'],
    execPath: process.execPath,
    cwd: process.cwd(),
    mark: 'yes',
    hidden: [],
    connected: true,
  });

  fs.writeFileSync('host-worker.cjs', `
    console.log('host-worker-stdout');
    process.on('message', (message) => {
      process.send({ hostEcho: message.ping, argv: process.argv });
      process.disconnect();
    });
  `);
  const hostChild = fork('./host-worker.cjs', ['host-arg'], { silent: true });
  hostChild.send({ ping: 'host' });
  const hostResult = await collect(hostChild);
  assert.equal(hostResult.code, 0, hostResult.stderr);
  assert.match(hostResult.stdout, /host-worker-stdout/);
  assert.deepEqual(hostResult.message, {
    hostEcho: 'host',
    argv: [process.execPath, fs.realpathSync('host-worker.cjs'), 'host-arg'],
  });

  const esmChild = fork('/app/worker.mjs', [], { silent: true });
  esmChild.send({ ping: 'esm' });
  const esmResult = await collect(esmChild);
  assert.equal(esmResult.code, 0, esmResult.stderr);
  assert.equal(esmResult.message.echo, 'esm');

  // Stream objects in a stdio slot (nodemon's default fork shape) forward
  // the stream's descriptor to the child.
  const streamChild = fork('/app/worker-quiet.cjs', [], {
    stdio: [process.stdin, process.stderr, process.stderr, 'ipc'],
  });
  assert.equal(streamChild.stdin, null);
  assert.equal(streamChild.stdout, null);
  assert.equal(streamChild.stderr, null);
  streamChild.send({ ping: 'streams' });
  const streamResult = await collect(streamChild);
  assert.equal(streamResult.code, 0, streamResult.stderr);
  assert.equal(streamResult.message.echo, 'streams');

  // A forked child with no message listeners exits instead of staying alive
  // on its IPC read.
  const exitChild = fork('/app/worker-exit.cjs', [], { silent: true });
  const exitResult = await collect(exitChild);
  assert.equal(exitResult.code, 0, exitResult.stderr);
  assert.match(exitResult.stdout, /worker-exit/);

  // A child that only sends and returns still flushes its message before exit.
  const sendChild = fork('/app/worker-send.cjs', [], { silent: true });
  const sendResult = await collect(sendChild);
  assert.equal(sendResult.code, 0, sendResult.stderr);
  assert.deepEqual(sendResult.message, { echo: 'send-only' });

  console.log('child_process fork ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/app/worker.cjs",
                r"
console.log('worker-stdout');
process.on('message', (message) => {
  process.send({
    echo: message.ping,
    argv: process.argv,
    argv0: process.argv0,
    execArgv: process.execArgv,
    execPath: process.execPath,
    cwd: process.cwd(),
    mark: process.env.FORK_MARK,
    hidden: Object.keys(process.env).filter((key) => key.startsWith('THINPACK_INTERNAL_FORK_')),
    connected: process.connected,
  });
  process.disconnect();
});
",
            ),
            (
                "/app/worker.mjs",
                r"
process.on('message', (message) => {
  process.send({ echo: message.ping });
  process.disconnect();
});
",
            ),
            (
                "/app/worker-quiet.cjs",
                r"
process.on('message', (message) => {
  process.send({ echo: message.ping });
  process.disconnect();
});
",
            ),
            ("/app/worker-exit.cjs", "console.log('worker-exit');\n"),
            (
                "/app/worker-send.cjs",
                "process.send({ echo: 'send-only' });\n",
            ),
        ],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-shell",
        directory: "child-process-shell",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');

(async () => {
  const sync = spawnSync('echo sync-shell', [], { shell: true, encoding: 'utf8' });
  assert.equal(sync.status, 0, sync.stderr ?? 'shell spawn failed');
  assert.equal(sync.stdout.trim(), 'sync-shell');

  const customShell = process.platform === 'win32'
    ? (process.env.ComSpec ?? 'cmd.exe')
    : '/bin/sh';
  const custom = spawnSync('echo custom-shell', [], {
    shell: customShell,
    encoding: 'utf8',
  });
  assert.equal(custom.status, 0, custom.stderr ?? 'custom shell spawn failed');
  assert.equal(custom.stdout.trim(), 'custom-shell');

  const child = spawn('echo async-shell', [], { shell: true, stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { stdout += chunk; });
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  const code = await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', resolve);
  });
  assert.equal(code, 0, stderr || 'async shell failed');
  assert.equal(stdout.trim(), 'async-shell');
  console.log('child_process shell ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-payload-executable",
        directory: "child-process-payload-executable",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync, spawn, spawnSync } = require('node:child_process');

if (process.platform === 'win32') {
  console.log('child_process payload executable ok');
} else {
  const tool = '/app/bin/echo-tool';
  // Platform package loaders such as ghusage restore a missing execute bit
  // with chmod before spawning; the virtual payload mode must skip that path.
  if ((fs.statSync(tool).mode & 0o111) === 0) {
    fs.chmodSync(tool, 0o755);
  }
  const sync = spawnSync(tool, ['alpha', 'two words'], { encoding: 'utf8' });
  assert.equal(sync.status, 0, sync.stderr);
  assert.equal(sync.stdout, 'tool:alpha:two words');
  assert.equal(execFileSync(tool, ['beta'], { encoding: 'utf8' }), 'tool:beta:');
  // A second spawn reuses the staged file for the same payload path.
  assert.equal(execFileSync(tool, ['gamma'], { encoding: 'utf8' }), 'tool:gamma:');

  // A staged native child cannot read the virtual /app tree, so payload file
  // arguments are materialized to host paths for the child.
  const readTool = '/app/bin/read-tool';
  const payloadData = '/app/data/input.txt';
  const readPayload = spawnSync(readTool, [payloadData], { encoding: 'utf8' });
  assert.equal(readPayload.status, 0, readPayload.stderr);
  assert.equal(readPayload.stdout, 'payload file argument\n');

  // Host arguments and ordinary flags keep their spelling.
  const hostInput = path.resolve('host-input.txt');
  fs.writeFileSync(hostInput, 'host file argument\n');
  const readHost = spawnSync(readTool, [hostInput], { encoding: 'utf8' });
  assert.equal(readHost.status, 0, readHost.stderr);
  assert.equal(readHost.stdout, 'host file argument\n');
  const echoPayloadArg = spawnSync(tool, [payloadData], { encoding: 'utf8' });
  assert.equal(echoPayloadArg.status, 0, echoPayloadArg.stderr);
  assert.notEqual(echoPayloadArg.stdout, `tool:${payloadData}:`);

  // Staged payload paths preserve their hierarchy and carry existing ancestor
  // package.json manifests for package-root lookups.
  const readVersion = '/app/bin/read-version';
  const deepScript = '/app/node_modules/payload-pkg/lib/deep/script.js';
  const deepVersion = spawnSync(readVersion, [deepScript], { encoding: 'utf8' });
  assert.equal(deepVersion.status, 0, deepVersion.stderr);
  assert.equal(
    deepVersion.stdout.trim(),
    JSON.stringify({ name: 'payload-pkg', version: '9.8.7' }),
  );
  const rootVersion = spawnSync(readVersion, [payloadData], { encoding: 'utf8' });
  assert.equal(rootVersion.status, 0, rootVersion.stderr);
  assert.equal(
    rootVersion.stdout.trim(),
    JSON.stringify({ name: 'root', version: '0.0.1' }),
  );

  const child = spawn(tool, ['delta'], { stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { stdout += chunk; });
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  child.on('error', (error) => {
    console.error(error);
    process.exit(1);
  });
  child.on('close', (code) => {
    assert.equal(code, 0, stderr);
    assert.equal(stdout, 'tool:delta:');
    const readChild = spawn(readTool, [payloadData], { stdio: ['ignore', 'pipe', 'pipe'] });
    let readOut = '';
    let readErr = '';
    readChild.stdout.setEncoding('utf8');
    readChild.stderr.setEncoding('utf8');
    readChild.stdout.on('data', (chunk) => { readOut += chunk; });
    readChild.stderr.on('data', (chunk) => { readErr += chunk; });
    readChild.on('error', (error) => {
      console.error(error);
      process.exit(1);
    });
    readChild.on('close', (readCode) => {
      assert.equal(readCode, 0, readErr);
      assert.equal(readOut, 'payload file argument\n');
      console.log('child_process payload executable ok');
    });
  });
}
",
            ),
            (
                "/app/bin/echo-tool",
                "#!/bin/sh\nprintf 'tool:%s:%s' \"$1\" \"$2\"\n",
            ),
            ("/app/bin/read-tool", "#!/bin/sh\ncat \"$1\"\n"),
            (
                "/app/bin/read-version",
                "#!/bin/sh\ndir=$(dirname \"$1\")\nwhile [ \"$dir\" != \"/\" ] && [ ! -f \"$dir/package.json\" ]; do\n  dir=$(dirname \"$dir\")\ndone\ncat \"$dir/package.json\"\n",
            ),
            ("/app/data/input.txt", "payload file argument\n"),
            ("/app/package.json", r#"{"name":"root","version":"0.0.1"}"#),
            (
                "/app/node_modules/payload-pkg/package.json",
                r#"{"name":"payload-pkg","version":"9.8.7"}"#,
            ),
            (
                "/app/node_modules/payload-pkg/lib/deep/script.js",
                "console.log('payload pkg script');\n",
            ),
        ],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-advanced-ipc",
        directory: "child-process-advanced-ipc",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork } = require('node:child_process');

(async () => {
  const child = fork('/app/worker.cjs', [], {
    serialization: 'advanced',
    silent: true,
  });
  const circular = { name: 'circle' };
  circular.self = circular;
  const payload = {
    big: 1234567890123456789n,
    map: new Map([['a', 1], ['b', 2]]),
    set: new Set([1, 2, 3]),
    date: new Date(123456),
    regexp: /abc/gi,
    bytes: new Uint8Array([4, 5, 6]),
    circular,
    missing: undefined,
  };
  child.send(payload);
  const reply = await new Promise((resolve, reject) => {
    child.once('message', resolve);
    child.once('error', reject);
  });
  assert.equal(reply.ok, true);
  assert.equal(reply.echo.big, 1234567890123456789n);
  assert.equal(reply.echo.map.get('b'), 2);
  assert.equal(reply.echo.set.has(3), true);
  assert.equal(reply.echo.date.getTime(), 123456);
  assert.equal(reply.echo.regexp.source, 'abc');
  assert.equal(reply.echo.regexp.flags, 'gi');
  assert.equal(reply.echo.bytes[1], 5);
  assert.equal(reply.echo.circular.self, reply.echo.circular);
  const code = await new Promise((resolve, reject) => {
    child.once('close', resolve);
    child.once('error', reject);
  });
  assert.equal(code, 0);
  assert.equal(process.env.NODE_CHANNEL_SERIALIZATION_MODE, undefined);
  console.log('child process advanced ipc ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/app/worker.cjs",
                r"
process.on('message', (message) => {
  const ok = message.big === 1234567890123456789n &&
    message.map instanceof Map &&
    message.map.get('a') === 1 &&
    message.set instanceof Set &&
    message.set.has(2) &&
    message.date instanceof Date &&
    message.date.getTime() === 123456 &&
    message.regexp instanceof RegExp &&
    message.regexp.source === 'abc' &&
    message.bytes instanceof Uint8Array &&
    message.bytes[2] === 6 &&
    message.circular.self === message.circular &&
    Object.hasOwn(message, 'missing') &&
    message.missing === undefined &&
    process.env.NODE_CHANNEL_SERIALIZATION_MODE === undefined;
  process.send({ ok, echo: message }, () => process.disconnect());
});
",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-advanced-spawn",
        directory: "child-process-advanced-spawn",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');

if (process.argv[2] === 'advanced-child') {
  process.on('message', (message) => {
    const ok = message.big === 9876543210123456789n &&
      message.map instanceof Map &&
      message.map.get('k') === 'v' &&
      message.bytes instanceof Uint8Array &&
      message.bytes[2] === 9 &&
      process.env.NODE_CHANNEL_SERIALIZATION_MODE === undefined;
    process.send(
      { ok, back: new Map([['n', 7]]), big: 55n },
      () => process.disconnect(),
    );
  });
} else {
  (async () => {
    assert.throws(
      () => spawn(process.execPath, ['advanced-child'], { serialization: 'bad' }),
      (error) => error.code === 'ERR_INVALID_ARG_VALUE',
    );
    const child = spawn(process.execPath, ['advanced-child'], {
      stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
      serialization: 'advanced',
    });
    let stderr = '';
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', (chunk) => { stderr += chunk; });
    const message = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('message', resolve);
      child.send({
        big: 9876543210123456789n,
        map: new Map([['k', 'v']]),
        bytes: new Uint8Array([7, 8, 9]),
      });
    });
    assert.equal(message.ok, true);
    assert.equal(message.big, 55n);
    assert.equal(message.back.get('n'), 7);
    const code = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('close', resolve);
    });
    assert.equal(code, 0, stderr);
    console.log('child process advanced spawn ok');
  })().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
",
        )],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-extra-stdio",
        directory: "child-process-extra-stdio",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { spawn, spawnSync } = require('node:child_process');

const mode = process.argv[2];
if (mode === 'extra-child') {
  fs.writeSync(3, 'pipe-out');
  const buffer = Buffer.alloc(32);
  const bytes = fs.readSync(4, buffer, 0, buffer.length, null);
  fs.writeSync(3, '|' + buffer.toString('utf8', 0, bytes));
  process.exit(0);
}
if (mode === 'fd-child') {
  fs.writeSync(3, 'fd-out');
  process.exit(0);
}
if (mode === 'sync-child') {
  fs.writeSync(3, 'sync-out');
  process.exit(0);
}

if (process.platform === 'win32') {
  assert.throws(
    () => spawn(process.execPath, ['extra-child'], {
      stdio: ['ignore', 'ignore', 'ignore', 'pipe'],
    }),
    (error) => error.code === 'ERR_NOT_IMPLEMENTED',
  );
  assert.throws(
    () => spawn(process.execPath, ['fd-child'], {
      stdio: ['ignore', 'ignore', 'ignore', 1],
    }),
    (error) => error.code === 'ERR_NOT_IMPLEMENTED',
  );
  console.log('child_process extra stdio windows guard ok');
} else {
  (async () => {
    const child = spawn(process.execPath, ['extra-child'], {
      stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'],
    });
    assert.equal(child.stdio.length, 5);
    assert.equal(child.stdio[0], null);
    assert.equal(child.stdin, null);
    assert.equal(child.stdio[3].readable, true);
    assert.equal(child.stdio[3].writable, true);
    const chunks = [];
    child.stdio[3].on('data', (chunk) => chunks.push(chunk));
    child.stdio[4].end('pipe-in');
    const code = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('close', resolve);
    });
    assert.equal(code, 0);
    assert.equal(Buffer.concat(chunks).toString('utf8'), 'pipe-out|pipe-in');

    const fd = fs.openSync('extra-fd.txt', 'w');
    const fdChild = spawn(process.execPath, ['fd-child'], {
      stdio: ['ignore', 'ignore', 'ignore', fd],
    });
    const fdCode = await new Promise((resolve, reject) => {
      fdChild.once('error', reject);
      fdChild.once('close', resolve);
    });
    fs.closeSync(fd);
    assert.equal(fdCode, 0);
    assert.equal(fs.readFileSync('extra-fd.txt', 'utf8'), 'fd-out');

    const sync = spawnSync(process.execPath, ['sync-child'], {
      stdio: ['ignore', 'ignore', 'ignore', 'pipe'],
    });
    assert.equal(sync.status, 0, sync.error?.message);
    assert.equal(sync.output.length, 4);
    assert.equal(sync.output[3].toString('utf8'), 'sync-out');
    console.log('child_process extra stdio ok');
  })().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
",
        )],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::node-environment-flags",
        directory: "node-environment-flags",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork, spawn, spawnSync } = require('node:child_process');

(async () => {
  const flags = process.allowedNodeEnvironmentFlags;
  assert.ok(flags instanceof Set);
  assert.ok(Array.from(flags).includes('--preserve-symlinks'));
  assert.equal(flags.has('--preserve-symlinks'), true);
  assert.equal(flags.has('--no-warnings'), true);

  const v8 = spawnSync(process.execPath, ['--v8-options'], {
    encoding: 'utf8',
    env: {},
  });
  assert.equal(v8.status, 0, v8.stderr ?? 'v8 options failed');
  assert.match(v8.stdout, /\nOptions:/);

  const child = fork('/app/worker.cjs', ['--v8-options'], { silent: true });
  let message;
  child.on('message', (value) => { message = value; });
  const code = await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', resolve);
  });
  assert.equal(code, 0);
  assert.deepEqual(message, { args: ['--v8-options'] });
  console.log('node environment flags ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/app/worker.cjs",
                "process.send({ args: process.argv.slice(2) });\n",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::cluster-fork",
        directory: "cluster-fork",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const cluster = require('node:cluster');

assert.equal(process.argv[1], '/app/main.cjs');
if (cluster.isPrimary) {
  const worker = cluster.fork();
  const messages = [];
  worker.on('message', (message) => messages.push(message));
  worker.once('exit', (code) => {
    assert.equal(code, 0);
    assert.deepEqual(messages, ['worker-ok']);
    console.log('cluster fork ok');
  });
} else {
  assert.equal(cluster.isWorker, true);
  assert.equal(process.argv[1], '/app/main.cjs');
  process.send('worker-ok', () => process.disconnect());
}
",
        )],
        capabilities: &["assert", "cluster"],
        error: None,
    },
    PackedTest {
        name: "packed::stdin-pipe",
        directory: "stdin-pipe",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
if (process.argv[2] === 'child') {
  const { Writable } = require('node:stream');
  const chunks = [];
  const destination = new Writable({
    write(chunk, _encoding, callback) {
      chunks.push(chunk.toString());
      callback();
    },
  });
  assert.equal(process.stdin.pipe(destination), destination);
  assert.equal(process.stdin.unpipe(destination), process.stdin);
  assert.equal(process.stdin.pipe(destination), destination);
  process.stdin.on('end', () => { console.log(`piped:${chunks.join('')}`); });
} else {
  const child = spawn(process.execPath, ['child'], { stdio: ['pipe', 'pipe', 'inherit'] });
  let output = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { output += chunk; });
  child.on('close', (code) => {
    assert.equal(code, 0);
    assert.equal(output.trim(), 'piped:hello stdin');
    console.log('stdin pipe ok');
  });
  child.stdin.end('hello stdin');
}
",
        )],
        capabilities: &["assert", "child_process", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::module-parent",
        directory: "module-parent",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
assert.equal(module.parent, null);
const child = require('./child.cjs');
assert.equal(child.parent, module);
assert.equal(require('./child.cjs').parent, module);
console.log('module.parent ok');
",
            ),
            ("/app/child.cjs", "exports.parent = module.parent;\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::module-require",
        directory: "module-require",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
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
assert.ok(missing.message.includes('/app/main.cjs'));
console.log('module.require ok');
",
            ),
            ("/app/child.cjs", "module.exports = 42;\n"),
            ("/app/grandchild.cjs", "module.exports = 7;\n"),
        ],
        capabilities: &["assert", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::module-preload",
        directory: "module-preload",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const Module = require('node:module');
assert.equal(typeof Module._preloadModules, 'function');
Module._preloadModules(undefined);
Module._preloadModules(null);
Module._preloadModules('ignored');
Module._preloadModules([]);
Module._preloadModules(['/app/preload.cjs']);
assert.equal(globalThis.__preloaded, 42);
assert.throws(
  () => Module._preloadModules([7]),
  (error) => error.code === 'ERR_INVALID_ARG_TYPE',
);
console.log('module preload ok');
",
            ),
            (
                "/app/preload.cjs",
                "globalThis.__preloaded = (globalThis.__preloaded ?? 0) + 42;\n",
            ),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::module-run-main",
        directory: "module-run-main",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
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
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r#"
const assert = require('node:assert/strict');
const Module = require('node:module');

const filename = '/app/sub/generated.cjs';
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
assert.equal(require.cache['/app/sub/dep.cjs'].exports, 42);
assert.equal(require.cache['/app/sub/generated.cjs'], undefined);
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
  dirname: '/app/sub',
  sameThis: true,
});
assert.equal(generated.loaded, false);
assert.equal(Module._cache[filename], undefined);
assert.equal(Module._cache['/app/sub/dep.cjs'].exports, 42);
console.log('module compile ok');
"#,
            ),
            ("/app/sub/dep.cjs", "module.exports = 42;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::process-env-export",
        directory: "process-env-export",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            "import { env, pid } from 'node:process';\nif (env !== process.env) throw new Error('env mismatch');\nif (pid !== process.pid) throw new Error('pid mismatch');\nconsole.log('process exports ok');\n",
        )],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: SELF_EXEC_GUARD_TEST_NAME,
        directory: "self-exec-guard",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork, spawn, spawnSync } = require('node:child_process');

const args = process.argv.slice(2);
if (args.length === 2 && args[0] === '--require' && args[1] === 'app-owned') {
  console.log('app-arg --require app-owned');
} else if (args.length === 2 && args[0] === '--require' && args[1] === 'child-owned') {
  console.log('child-arg ok');
} else if (args.length === 1 && args[0] === '--self-arg-check') {
  const child = spawnSync(process.execPath, ['--require', 'child-owned'], { encoding: 'utf8' });
  assert.equal(child.status, 0, child.stderr);
  assert.match(child.stdout, /child-arg ok/);
  console.log('self-arg ok');
} else if (args.length === 1 && args[0] === '--fork-arg-check') {
  const child = fork('/app/worker.cjs', ['--require', 'fork-owned'], { silent: true });
  let output = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => { output += chunk; });
  child.on('close', (code) => {
    assert.equal(code, 0);
    assert.equal(output, 'fork --require fork-owned\n');
    console.log('fork-arg ok');
  });
} else {
  // A capped imitation of tsx: every generation prepends Node loader flags and
  // re-executes process.execPath. The cap keeps a broken guard bounded.
  if (args.filter((arg) => arg === '--require').length >= 4) {
    console.error('RECURSION-LIMIT-REACHED');
    process.exit(99);
  }
  const child = spawn(process.execPath, [
    '--require',
    '/app/preflight.cjs',
    '--import',
    'file:///app/loader.mjs',
    ...args,
  ], { stdio: 'inherit' });
  child.on('error', (error) => {
    console.error(error.message);
    process.exit(1);
  });
  child.on('close', (code, signal) => {
    process.exit(code ?? (signal ? 1 : 0));
  });
}
",
            ),
            (
                "/app/worker.cjs",
                r"
if (process.argv[2] === '--require' && process.argv[3] === 'fork-owned') {
  console.log('fork --require fork-owned');
}
",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: SELF_SCRIPT_TEST_NAME,
        directory: "self-spawn-script",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn, spawnSync } = require('node:child_process');

if (process.argv.includes('--direct-arg')) {
  console.log('MAIN_ARGS', process.argv.slice(2).join(' '));
} else {
  const sub = path.join(__dirname, 'sub.cjs');
  const sync = spawnSync(process.argv[0], [sub, 'hello', 'two words'], { encoding: 'utf8' });
  assert.equal(sync.status, 0, sync.stderr);
  assert.equal(sync.stdout.trim(), 'SUB_RAN hello two words');

  const collect = (args) => new Promise((resolve, reject) => {
    const child = spawn(process.argv[0], args, { stdio: ['ignore', 'pipe', 'pipe'] });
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
    const esm = await collect([path.join(__dirname, 'sub.mjs'), 'esm']);
    assert.equal(esm.code, 0, esm.stderr);
    assert.equal(esm.stdout.trim(), 'ESM_SUB esm');

    fs.writeFileSync('host-sub.cjs', `
      const assert = require('node:assert/strict');
      const path = require('node:path');
      assert.equal(path.isAbsolute(process.argv[1]), true);
      assert.equal(path.basename(process.argv[1]), 'host-sub.cjs');
      console.log('HOST_SUB', process.argv.slice(2).join(' '));
    `);
    const host = await collect(['./host-sub.cjs', 'host']);
    assert.equal(host.code, 0, host.stderr);
    assert.equal(host.stdout.trim(), 'HOST_SUB host');
    console.log('self spawn script ok');
  })().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
",
            ),
            (
                "/app/sub.cjs",
                r"
const assert = require('node:assert/strict');
assert.equal(process.argv[1], '/app/sub.cjs');
assert.equal(__filename, '/app/sub.cjs');
assert.equal(__dirname, '/app');
assert.equal(require.main, module);
console.log('SUB_RAN', process.argv.slice(2).join(' '));
",
            ),
            (
                "/app/sub.mjs",
                r"
import assert from 'node:assert/strict';
assert.equal(process.argv[1], '/app/sub.mjs');
console.log('ESM_SUB', process.argv.slice(2).join(' '));
",
            ),
        ],
        capabilities: &["assert", "child_process", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::self-exec-script-resolution",
        directory: "self-exec-script-resolution",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

if (process.argv.length > 2) {
  console.log('MAIN_UNEXPECTED', JSON.stringify(process.argv.slice(2)));
  process.exit(0);
}

const run = (args) => {
  const result = spawnSync(process.execPath, args, { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
};

const child = '/app/child.js';
const noext = '/app/child';
const cases = [
  [['--', child, 'HELLO'], 'CHILD|HELLO|/app/child.js|/app/child.js'],
  [[child, 'HELLO'], 'CHILD|HELLO|/app/child.js|/app/child.js'],
  [['--', noext, 'HELLO'], 'CHILD|HELLO|/app/child|/app/child.js'],
  [[noext, 'HELLO'], 'CHILD|HELLO|/app/child|/app/child.js'],
  [['--', child, 'HELLO', '--', 'TAIL'], 'CHILD|HELLO|/app/child.js|/app/child.js|--|TAIL'],
];
for (const [args, expected] of cases) {
  assert.equal(run(args), expected, `spawn ${JSON.stringify(args)}`);
}

// @babel/node re-executes process.execPath with `-- <extensionless> --version`.
const chain = run(['--', '/app/entry', '--version', '--', 'null']);
assert.equal(chain, 'ENTRY|/app/entry|/app/entry.js|--version|--|null');

// A self-spawn may also dispatch to an extensionless host script, keeping the
// unresolved path in process.argv[1] like Node.
fs.writeFileSync('host-noext.js', `
  console.log(JSON.stringify({ argv1: process.argv[1], filename: __filename, arg: process.argv[2] }));
`);
const host = JSON.parse(run(['./host-noext', 'hostarg']));
assert.equal(host.argv1, path.resolve('host-noext'));
assert.equal(host.filename, path.resolve('host-noext.js'));
assert.equal(host.arg, 'hostarg');
console.log('self-exec script resolution ok');
",
            ),
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/child.js",
                r"
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
console.log(
  ['CHILD', process.argv[2], process.argv[1], fileURLToPath(import.meta.url), ...process.argv.slice(3)].join('|'),
);
",
            ),
            (
                "/app/entry.js",
                r"
import { fileURLToPath } from 'node:url';
console.log(
  ['ENTRY', process.argv[1], fileURLToPath(import.meta.url), ...process.argv.slice(2)].join('|'),
);
",
            ),
        ],
        capabilities: &["assert", "child_process", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: PROCESS_ARGV_TEST_NAME,
        directory: "process-argv",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');

assert.equal('Deno' in globalThis, false);
assert.equal(globalThis.Deno, undefined);
assert.equal(Object.getOwnPropertyDescriptor(globalThis, 'Deno'), undefined);
const thinpack = Object.getOwnPropertyDescriptor(globalThis, '__thinpack');
assert.ok(thinpack);
assert.equal(thinpack.enumerable, false);
assert.equal(thinpack.writable, false);
assert.equal(thinpack.configurable, false);
assert.equal(Object.keys(globalThis).includes('__thinpack'), false);
assert.equal(typeof __thinpack.core, 'object');
assert.equal(typeof __thinpack.core.ops, 'object');
assert.equal(__thinpack.core.ops.op_loader_is_packed(), true);
assert.ok(Array.isArray(process.argv));
assert.equal(process.argv[1], '/app/main.js');
if (process.argv.length === 2) {
  assert.deepEqual(process.argv.slice(2), []);
} else {
  assert.equal(process.argv.length, 4);
  assert.deepEqual(process.argv.slice(2), ['--flag', 'value']);
  assert.equal(process.argv.indexOf('--flag'), 2);
}
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::process-listeners",
        directory: "process-listeners",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const seen = [];
process.on('uncaughtExceptionMonitor', (error, origin) => seen.push(`monitor ${origin}`));
process.on('uncaughtException', (error, origin) => seen.push(`${origin} ${error.message}`));
process.on('unhandledRejection', (error) => seen.push(`rejection ${error.message}`));
process.nextTick(() => {
  seen.push('first tick');
  throw new Error('tick');
});
process.nextTick(() => seen.push('second tick'));
Promise.reject(new Error('boom'));
setTimeout(() => {
  assert.deepEqual(seen, [
    'first tick',
    'monitor uncaughtException',
    'uncaughtException tick',
    'second tick',
    'rejection boom',
  ]);
  console.log('process listeners ok');
}, 50);
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::process-identity",
        directory: "process-identity",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const EventEmitter = require('node:events');

assert.equal(Object.prototype.toString.call(process), '[object process]');
assert.equal(process.constructor.name, 'process');
assert.ok(process instanceof EventEmitter);
assert.ok(process instanceof process.constructor);
assert.equal(Object.getPrototypeOf(process).constructor, process.constructor);
assert.equal(Object.getPrototypeOf(Object.getPrototypeOf(process)), EventEmitter.prototype);
assert.equal(process.emit('missing'), false);

const calls = [];
const listener = (value) => calls.push(value);
process.on('custom', listener);
assert.equal(process.emit('custom', 7), true);
assert.deepEqual(calls, [7]);
process.removeListener('custom', listener);
assert.equal(process.emit('custom', 8), false);
console.log('process identity ok');
",
        )],
        capabilities: &["assert", "events"],
        error: None,
    },
    // An `unhandledRejection` listener must not see a main-module evaluation
    // failure: Node reports it as an uncaught exception with the rejection
    // origin, exactly like this assertion records.
    PackedTest {
        name: "packed::esm-entry-listeners",
        directory: "esm-entry-listeners",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
const seen = [];
process.on('uncaughtExceptionMonitor', (error, origin) => seen.push(`monitor ${origin}`));
process.on('uncaughtException', (error, origin) => seen.push(`${origin} ${error.message}`));
process.on('unhandledRejection', () => seen.push('rejection'));
setTimeout(() => {
  assert.deepEqual(seen, ['monitor unhandledRejection', 'unhandledRejection top']);
  console.log('esm entry listeners ok');
}, 50);
throw new Error('top');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    // A rejection listener receives the raw reason, primitives included, before
    // the runtime decides the error-like cases; nothing converts the value.
    PackedTest {
        name: "packed::rejection-raw-reasons",
        directory: "rejection-raw-reasons",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const seen = [];
const poison = { toString() { throw new Error('converted'); } };
process.on('unhandledRejection', (reason) => seen.push(reason));
Promise.reject('nope');
Promise.reject(poison);
setTimeout(() => {
  assert.equal(seen.length, 2);
  assert.equal(seen[0], 'nope');
  assert.equal(seen[1], poison);
  console.log('raw rejection reasons ok');
}, 50);
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    // `events` loads its internal async-hooks implementation lazily for
    // EventEmitterAsyncResource without adding the public async_hooks capability.
    PackedTest {
        name: "packed::events-async-resource",
        directory: "events-async-resource",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { EventEmitterAsyncResource } = require('node:events');

const resource = new EventEmitterAsyncResource('Issue532');
let seen;
resource.on('ping', (value) => { seen = value; });
assert.equal(resource.emit('ping', 532), true);
assert.equal(seen, 532);
assert.equal(resource.asyncResource.eventEmitter, resource);
assert.equal(typeof resource.asyncId, 'number');
assert.equal(typeof resource.triggerAsyncId, 'number');
resource.emitDestroy();
console.log('events async resource ok');
",
        )],
        capabilities: &["assert", "events"],
        error: None,
    },
    // `stream` binds finished callbacks through its internal AsyncResource when
    // an async context or hook is active, without requiring public async_hooks.
    PackedTest {
        name: "packed::stream-finished-async-context",
        directory: "stream-finished-async-context",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const domain = require('node:domain');
const { Readable, finished } = require('node:stream');

const active = domain.create();
active.run(() => {
  const stream = Readable.from(['stream finished ok']);
  finished(stream, (error) => {
    assert.ifError(error);
    console.log('stream finished async context ok');
  });
  stream.resume();
});
",
        )],
        capabilities: &["assert", "domain", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::stdio-writable-sink",
        directory: "stdio-writable-sink",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { Writable } = require('node:stream');

assert.equal(typeof process.stdout._write, 'function');
assert.equal(typeof process.stderr._write, 'function');

let stdoutWrites = 0;
let stderrWrites = 0;
const forward = (target, onwrite) => new Writable({
  write(chunk, encoding, callback) {
    onwrite();
    target._write(chunk, encoding, callback);
  },
});

const stdout = forward(process.stdout, () => stdoutWrites++);
const stderr = forward(process.stderr, () => stderrWrites++);
stdout.write('stdout string\n');
stdout.write(Buffer.from('stdout buffer\n'));
stderr.write('stderr string\n');
stderr.write(Buffer.from('stderr buffer\n'));
stdout.end();
stderr.end();

setImmediate(() => {
  assert.equal(stdoutWrites, 2);
  assert.equal(stderrWrites, 2);
  process.stdout.write('stdio writable sink ok\n');
});
",
        )],
        capabilities: &["assert", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::stdio-event-emitter",
        directory: "stdio-event-emitter",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { Readable } = require('node:stream');

for (const name of ['stdin', 'stdout', 'stderr']) {
  const stream = process[name];
  for (const method of [
    'on', 'once', 'addListener', 'prependListener', 'prependOnceListener',
    'off', 'removeListener', 'removeAllListeners', 'emit', 'listeners',
    'rawListeners', 'listenerCount', 'eventNames', 'getMaxListeners', 'setMaxListeners',
  ]) {
    assert.equal(typeof stream[method], 'function', `${name}.${method}`);
  }
  assert.equal(stream.listenerCount('custom'), 0);
  const calls = [];
  const first = (...args) => calls.push(['first', ...args]);
  const second = (...args) => calls.push(['second', ...args]);
  stream.on('custom', second);
  stream.prependListener('custom', first);
  assert.equal(stream.emit('custom', 1), true);
  assert.deepEqual(calls, [['first', 1], ['second', 1]]);
  assert.equal(stream.listenerCount('custom'), 2);
  assert.deepEqual(stream.listeners('custom'), [first, second]);
  assert.equal(stream.rawListeners('custom').length, 2);
  assert.ok(stream.eventNames().includes('custom'));
  let onceCalls = 0;
  stream.once('once-custom', () => { onceCalls += 1; });
  stream.emit('once-custom');
  stream.emit('once-custom');
  assert.equal(onceCalls, 1);
  let prependOnceCalls = 0;
  const prependOnce = () => { prependOnceCalls += 1; };
  stream.prependOnceListener('prepend-once', prependOnce);
  assert.deepEqual(stream.listeners('prepend-once'), [prependOnce]);
  stream.emit('prepend-once');
  stream.emit('prepend-once');
  assert.equal(prependOnceCalls, 1);
  stream.removeAllListeners('custom');
  assert.equal(stream.listenerCount('custom'), 0);
  assert.equal(stream.emit('custom'), false);
  assert.equal(stream.setMaxListeners(20), stream);
  assert.equal(stream.getMaxListeners(), 20);
}
process.stdin.on('end', () => {});
process.stdin.emit('end');
const piped = [];
process.stdout.on('pipe', (source) => piped.push(source));
let prepended = false;
process.stdout.prependOnceListener('pipe', () => { prepended = true; });
const source = Readable.from(['stdio emitter pipe ok\n']);
source.pipe(process.stdout);
assert.equal(prepended, true);
assert.equal(piped.length, 1);
assert.equal(process.stdout.emit('unpipe', source), true);
setTimeout(() => console.log('stdio event emitter ok'), 20);
",
        )],
        capabilities: &["assert", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::repl-module",
        directory: "repl-module",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { PassThrough } = require('node:stream');
const repl = require('repl');
const nodeRepl = require('node:repl');
assert.equal(repl, nodeRepl);
assert.equal(typeof repl.start, 'function');
assert.equal(typeof repl.REPLServer, 'function');
assert.equal(typeof repl.Recoverable, 'function');
assert.equal(typeof repl.writer, 'function');
assert.equal(typeof repl.isValidSyntax, 'function');
const cause = new SyntaxError('incomplete');
const recoverable = new repl.Recoverable(cause);
assert.ok(recoverable instanceof SyntaxError);
assert.equal(recoverable.err, cause);
assert.equal(typeof repl.writer({ value: 1 }), 'string');
assert.equal(repl.isValidSyntax('1 + 1'), true);
assert.equal(repl.isValidSyntax('function f() {'), false);

const input = new PassThrough();
let text = '';
const output = { write(chunk) { text += chunk; } };
const server = repl.start({ input, output, terminal: false, prompt: 'R> ' });
server.context.answer = 41;
server.defineCommand('hello', {
  help: 'say hello',
  action(name) {
    this.output.write(`hello ${name}\n`);
    this.displayPrompt();
  },
});
server.on('exit', () => {
  assert.match(text, /R> 42\n/);
  assert.match(text, /\.hello\s+say hello/);
  assert.match(text, /hello world\n/);
  assert.match(text, /R> 7\n/);
  console.log('repl module ok');
  assert.equal(server.close(), server);
});
input.write('answer + 1\n');
input.write('function f() {\n');
input.write('return 7;\n');
input.write('}\n');
input.write('f()\n');
input.write('.help\n');
input.write('.hello world\n');
input.write('.exit\n');
input.end();
",
        )],
        capabilities: &["assert", "repl", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::repl-interactive",
        directory: "repl-interactive",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { PassThrough } = require('node:stream');
const repl = require('node:repl');

const run = (options, lines) => new Promise((resolve) => {
  const input = new PassThrough();
  let text = '';
  const output = { write(chunk) { text += chunk; } };
  const server = repl.start({ input, output, terminal: false, ...options });
  server.on('exit', () => resolve({ server, text }));
  for (const line of lines) input.write(`${line}\n`);
  input.end();
});

(async () => {
  const custom = await run({
    prompt: 'C> ',
    writer: (value) => `<<${String(value)}>>`,
  }, ['2 + 3', '.exit']);
  assert.match(custom.text, /C> <<5>>\n/);

  const seen = [];
  const customEval = await run({
    prompt: 'E> ',
    eval(code, context, file, callback) {
      seen.push({ code, file, context });
      callback(null, code.trim() === 'custom' ? 123 : 456);
    },
  }, ['first', 'custom', '.exit']);
  assert.equal(seen.length, 2);
  assert.equal(seen[0].file, '<repl>');
  assert.equal(seen[0].context.foo, undefined);
  assert.match(customEval.text, /E> 456\n/);
  assert.match(customEval.text, /E> 123\n/);

  const ignored = await run({ prompt: 'I> ', ignoreUndefined: true }, [
    'undefined',
    'void 0',
    '40 + 2',
    '.exit',
  ]);
  assert.equal(ignored.text.includes('undefined\n'), false, ignored.text);
  assert.match(ignored.text, /42\n/);
  assert.equal(typeof ignored.server.context.require, 'function');
  assert.equal(typeof ignored.server.context.module, 'object');

  const globalRepl = await run({ prompt: 'G> ', useGlobal: true }, [
    'globalThis.replMarker = 41',
    'replMarker + 1',
    '.exit',
  ]);
  assert.equal(globalRepl.server.context, globalThis);
  assert.equal(globalThis.replMarker, 41);
  assert.match(globalRepl.text, /G> 42\n/);

  const cleared = await run({}, ['saved = 1', '.clear', 'typeof saved', '.exit']);
  assert.match(cleared.text, /Clearing context\.\.\./);
  assert.match(cleared.text, /'undefined'/);
  console.log('repl interactive ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "repl", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::builtin-named-exports",
        directory: "builtin-named-exports",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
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
                "/app/hooks.mjs",
                "export function load(url, context, nextLoad) {\n  return nextLoad(url, context);\n}\n",
            ),
        ],
        capabilities: &["events"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-named-exports",
        directory: "fs-named-exports",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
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
if ((await promises.readFile('/app/fixture.txt', 'utf8')).trim() !== 'fs named exports ok') {
  throw new Error('fs.promises.readFile mismatch');
}
console.log('fs named exports ok');
",
            ),
            ("/app/fixture.txt", "fs named exports ok\n"),
        ],
        capabilities: &["fs", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::fs-named-exports-missing",
        directory: "fs-named-exports-missing",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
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
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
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
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
                "import value, { a, b, c } from './lib.cjs';\nif (a !== 1 || b !== 2 || c !== 3 || value.default !== 4 || value['a-b'] !== 5 || value.class !== 6) throw new Error('named exports');\nconsole.log('cjs named exports ok');\n",
            ),
            ("/app/lib.cjs", "module.exports = require('./inner.cjs');\n"),
            (
                "/app/inner.cjs",
                "exports.a = 1;\nexports.b = 2;\nexports.c = 3;\nexports.default = 4;\nexports['a-b'] = 5;\nexports.class = 6;\n",
            ),
        ],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: "packed::domain",
        directory: "domain",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const assert = require('node:assert/strict');
const domain = require('node:domain');
const d = domain.create();
let caught;
d.on('error', (error) => { caught = error; });
d.run(() => { throw new Error('boom'); });
assert.equal(caught.message, 'boom');
assert.equal(caught.domainThrown, true);
d.run(() => { assert.equal(process.domain, d); });
assert.equal(process.domain, null);
assert.equal(d.bind(() => 42)(), 42);
console.log('domain ok');
",
        )],
        capabilities: &["assert", "domain"],
        error: None,
    },
    PackedTest {
        name: "packed::dgram-roundtrip",
        directory: "dgram-roundtrip",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const assert = require('node:assert/strict');
// The bare name is what aws-sdk and Node-RED use.
const dgram = require('dgram');
const server = dgram.createSocket('udp4');
server.on('message', (message, rinfo) => {
  assert.equal(message.toString(), 'thinpack-dgram');
  assert.equal(rinfo.address, '127.0.0.1');
  assert.equal(rinfo.family, 'IPv4');
  server.send('pong', rinfo.port, rinfo.address, (error, bytes) => {
    assert.ifError(error);
    assert.equal(bytes, 4);
    server.close(() => console.log('dgram ok'));
  });
});
server.bind(0, '127.0.0.1', () => {
  const client = dgram.createSocket('udp4');
  client.on('message', (message, rinfo) => {
    assert.equal(message.toString(), 'pong');
    assert.equal(rinfo.address, '127.0.0.1');
    client.close();
  });
  client.send('thinpack-dgram', server.address().port, '127.0.0.1', (error, bytes) => {
    assert.ifError(error);
    assert.equal(bytes, 14);
  });
});
",
        )],
        capabilities: &["assert", "dgram"],
        error: None,
    },
    PackedTest {
        name: "packed::dgram-sync-blocklist-diagnostics",
        directory: "dgram-sync-blocklist-diagnostics",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const dgram = require('node:dgram');
const dc = require('node:diagnostics_channel');
const fs = require('node:fs');
const { BlockList } = require('node:net');

const nextTick = () => new Promise((resolve) => process.nextTick(resolve));
const nextMessage = (socket) =>
  new Promise((resolve) => socket.once('message', (message, rinfo) => resolve({ message, rinfo })));

(async () => {
  const published = [];
  const onSocket = ({ socket }) => published.push(socket);
  dc.subscribe('udp.socket', onSocket);
  const receiver = dgram.createSocket('udp4');
  dc.unsubscribe('udp.socket', onSocket);
  assert.equal(published.length, 1);
  assert.equal(published[0], receiver);

  let listening = 0;
  receiver.on('listening', () => { listening += 1; });
  const address = receiver.bindSync({ port: 0, address: '127.0.0.1' });
  assert.equal(address.address, '127.0.0.1');
  assert.equal(address.family, 'IPv4');
  assert.ok(address.port > 0);
  assert.equal(listening, 0);
  await nextTick();
  assert.equal(listening, 1);
  assert.throws(() => receiver.bindSync(), { code: 'ERR_SOCKET_ALREADY_BOUND' });
  assert.throws(
    () => dgram.createSocket('udp4').bindSync({ address: 'localhost' }),
    { code: 'ERR_INVALID_ARG_VALUE' },
  );
  assert.throws(
    () => dgram.createSocket({ type: 'udp4', sendBlockList: {} }),
    { code: 'ERR_INVALID_ARG_TYPE' },
  );

  const fileFd = fs.openSync('/app/main.js', 'r');
  const invalidFd = dgram.createSocket('udp4');
  let fdError;
  try {
    invalidFd.bind({ fd: fileFd });
  } catch (error) {
    fdError = error;
  }
  assert.ok(fdError);
  if (process.platform === 'win32') {
    assert.equal(fdError.code, 'ENOTSUP');
  } else {
    assert.equal(fdError.code, 'ERR_INVALID_FD_TYPE');
    assert.equal(fdError.name, 'TypeError');
    assert.match(fdError.message, /^Unsupported fd type: /);
  }
  invalidFd.close();
  fs.closeSync(fileFd);

  const blocked = new BlockList();
  blocked.addAddress('127.0.0.1', 'ipv4');
  const blockedSender = dgram.createSocket({ type: 'udp4', sendBlockList: blocked });
  blockedSender.bindSync({ port: 0, address: '127.0.0.1' });
  const sendError = await new Promise((resolve) => {
    blockedSender.send('blocked', address.port, '127.0.0.1', (error) => resolve(error));
  });
  assert.equal(sendError.code, 'ERR_IP_BLOCKED');
  blockedSender.close();

  const blockedConnect = dgram.createSocket({ type: 'udp4', sendBlockList: blocked });
  assert.throws(
    () => blockedConnect.connectSync(address.port, '127.0.0.1'),
    { code: 'ERR_IP_BLOCKED' },
  );
  blockedConnect.close();

  const filtered = dgram.createSocket({ type: 'udp4', receiveBlockList: blocked });
  filtered.bindSync({ port: 0, address: '127.0.0.1' });
  let filteredMessages = 0;
  filtered.on('message', () => { filteredMessages += 1; });

  const sender = dgram.createSocket('udp4');
  sender.bindSync({ port: 0, address: '127.0.0.1' });
  await new Promise((resolve, reject) => {
    sender.send('dropped', filtered.address().port, '127.0.0.1', (error) => {
      if (error) reject(error);
      else resolve();
    });
  });

  const received = nextMessage(receiver);
  sender.send('visible', address.port, '127.0.0.1');
  const { message, rinfo } = await received;
  assert.equal(message.toString(), 'visible');
  assert.equal(rinfo.address, '127.0.0.1');
  assert.equal(rinfo.family, 'IPv4');
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(filteredMessages, 0);

  const connected = dgram.createSocket('udp4');
  let connectEvents = 0;
  connected.on('connect', () => { connectEvents += 1; });
  assert.equal(connected.connectSync(address.port, '127.0.0.1'), undefined);
  await nextTick();
  await nextTick();
  assert.equal(connectEvents, 1);
  const connectedMessage = nextMessage(receiver);
  connected.send('connected');
  assert.equal((await connectedMessage).message.toString(), 'connected');
  connected.disconnect();
  connected.close();
  assert.throws(
    () => dgram.createSocket('udp4').connectSync(address.port, 'localhost'),
    { code: 'ERR_INVALID_ARG_VALUE' },
  );

  sender.close();
  filtered.close();
  receiver.close(() => console.log('dgram extras ok'));
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "dgram", "diagnostics_channel", "fs", "net"],
        error: None,
    },
    PackedTest {
        name: "packed::net-early-write",
        directory: "net-early-write",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!(
                "../../../tests/node/compat/test/parallel/test-thinpack-net-early-write.js"
            ),
        )],
        capabilities: &["assert", "net"],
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
        name: "packed::vm-context",
        directory: "vm-context",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const vm = require('node:vm');

// The options webpack's magic-comment parser passes when it creates its context.
const context = vm.createContext(undefined, {
  name: 'Webpack Magic Comment Parser',
  codeGeneration: { strings: false, wasm: false },
});
assert.equal(vm.isContext(context), true);

const parsed = vm.runInContext(
  '(function(){return {chunkName: "lazy", regexp: /^x/};})()',
  context,
);
assert.equal(parsed.chunkName, 'lazy');
assert.equal(parsed.regexp.constructor.name, 'RegExp');
assert.equal(JSON.parse(JSON.stringify(parsed)).chunkName, 'lazy');

assert.equal(vm.runInContext('var isolated = 1; isolated', context), 1);
assert.equal(context.isolated, 1);
assert.equal(globalThis.isolated, undefined);
assert.equal(vm.runInContext('typeof require + typeof process', context), 'undefinedundefined');

assert.throws(() => vm.runInContext('1', {}), { code: 'ERR_INVALID_ARG_TYPE' });
const sandbox = { seed: 41 };
assert.equal(vm.createContext(sandbox), sandbox);
assert.equal(vm.isContext(sandbox), true);
assert.equal(vm.runInContext('seed + 1', sandbox), 42);
assert.equal(vm.runInContext('added = seed + 1', sandbox), 42);
assert.equal(sandbox.added, 42);
sandbox.seed = 9;
assert.equal(vm.runInContext('seed', sandbox), 9);
assert.equal(vm.runInNewContext('6 * 7'), 42);
const script = new vm.Script('40 + 2', { filename: 'unit.js' });
assert.equal(script.runInContext(context), 42);

// A thrown value reaches the caller unchanged. A thrown null or undefined must
// not be confused with a normal return, and returning null is not a throw.
const calls = [
  ['runInContext', (source) => vm.runInContext(source, context)],
  ['runInNewContext', (source) => vm.runInNewContext(source)],
  ['Script.runInContext', (source) => new vm.Script(source).runInContext(context)],
  ['Script.runInNewContext', (source) => new vm.Script(source).runInNewContext()],
  ['runInThisContext', (source) => vm.runInThisContext(source)],
  ['Script.runInThisContext', (source) => new vm.Script(source).runInThisContext()],
];
for (const [api, call] of calls) {
  assert.throws(() => call('throw null'), (thrown) => thrown === null, api);
  assert.throws(() => call('throw undefined'), (thrown) => thrown === undefined, api);
  assert.equal(call('null'), null, api);
}
assert.throws(() => vm.runInThisContext('throw new TypeError("boom")'), TypeError);
console.log('vm context ok');
"#,
        )],
        capabilities: &["assert", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-timeout",
        directory: "vm-timeout",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"const assert = require('node:assert/strict');
const vm = require('node:vm');

const expectTimeout = (call, timeout) => {
  const started = Date.now();
  assert.throws(call, (error) => {
    assert.equal(error.name, 'Error');
    assert.equal(error.code, 'ERR_SCRIPT_EXECUTION_TIMEOUT');
    assert.equal(error.message, `Script execution timed out after ${timeout}ms`);
    return true;
  });
  const elapsed = Date.now() - started;
  assert.ok(elapsed < 2000, `timeout took too long: ${elapsed}ms`);
};

expectTimeout(() => vm.runInNewContext('while (true) {}', {}, { timeout: 40 }), 40);
expectTimeout(() => vm.runInThisContext('while (true) {}', { timeout: 40 }), 40);
const context = vm.createContext({});
expectTimeout(() => vm.runInContext('while (true) {}', context, { timeout: 40 }), 40);
expectTimeout(() => new vm.Script('while (true) {}').runInContext(context, { timeout: 40 }), 40);
expectTimeout(() => new vm.Script('while (true) {}').runInNewContext({}, { timeout: 40 }), 40);
expectTimeout(() => new vm.Script('while (true) {}').runInThisContext({ timeout: 40 }), 40);
// An in-script catch cannot swallow the uncatchable interrupt; the wrapper
// surfaces the Node-shaped timeout error instead.
expectTimeout(
  () => vm.runInNewContext(
    'try { while (true) {} } catch (error) { error }',
    {},
    { timeout: 40 },
  ),
  40,
);

// The timeout error belongs to the target realm, and no interrupt handler or
// stale deadline is left behind for the next script.
let contextError;
try {
  vm.runInContext('while (true) {}', context, { timeout: 40 });
} catch (error) {
  contextError = error;
}
assert.equal(contextError instanceof Error, false);
assert.equal(contextError instanceof vm.runInContext('Error', context), true);
assert.equal(vm.runInNewContext('6 * 7'), 42);
assert.equal(vm.runInContext('1 + 1', context), 2);
assert.equal(vm.runInThisContext('2 ** 5'), 32);

// A nested run cannot extend the outer deadline.
const nested = vm.createContext({
  recurse() {
    return vm.runInContext('while (true) {}', vm.createContext({}), { timeout: 5000 });
  },
});
expectTimeout(() => vm.runInContext('recurse()', nested, { timeout: 40 }), 40);

assert.throws(
  () => vm.runInNewContext('1', {}, { timeout: 0 }),
  { code: 'ERR_OUT_OF_RANGE' },
);
assert.throws(
  () => vm.runInNewContext('1', {}, { timeout: 1.5 }),
  { code: 'ERR_OUT_OF_RANGE' },
);
assert.throws(
  () => vm.runInNewContext('1', {}, { timeout: '5' }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
console.log('vm timeout ok');
",
        )],
        capabilities: &["assert", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-compile-function",
        directory: "vm-compile-function",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const vm = require('node:vm');

// jest-environment-node creates this context, then jest-runtime compiles every
// module wrapper in it with vm.compileFunction and parsingContext.
const context = vm.createContext();
vm.runInContext('var frameworkMarker = "from-context";', context);

const params = ['module', 'exports', 'require', '__dirname', '__filename', 'jest'];
const compiled = vm.compileFunction(
  'module.exports = [frameworkMarker, this === globalThis, Object, globalThis, __filename, typeof jest];',
  params,
  { filename: '/app/example.test.js', parsingContext: context },
);
assert.equal(compiled.length, params.length);
assert.equal(
  Object.getPrototypeOf(compiled),
  vm.runInContext('Function.prototype', context),
);

const wrapper = { exports: undefined };
compiled(wrapper, {}, require, '/app', '/app/example.test.js', { marker: true });
const [marker, globalThisIsRealm, object, global, filename, jestType] = wrapper.exports;
assert.equal(marker, 'from-context');
assert.equal(globalThisIsRealm, true);
assert.equal(object, vm.runInContext('Object', context));
assert.equal(global, vm.runInContext('this', context));
assert.equal(filename, '/app/example.test.js');
assert.equal(jestType, 'object');

// A compile error is the parsing context's SyntaxError, not the caller's.
let syntaxError;
try {
  vm.compileFunction('return )', [], { parsingContext: context });
} catch (error) {
  syntaxError = error;
}
assert.equal(syntaxError.name, 'SyntaxError');
assert.equal(syntaxError instanceof SyntaxError, false);
assert.equal(syntaxError instanceof vm.runInContext('SyntaxError', context), true);

// Without parsingContext the caller's realm and global are the defaults.
assert.equal(vm.compileFunction('return globalThis')(), globalThis);
assert.equal(vm.compileFunction('return typeof frameworkMarker')(), 'undefined');
assert.throws(
  () => vm.compileFunction('return 1', [], { parsingContext: {} }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
console.log('vm compileFunction ok');
"#,
        )],
        capabilities: &["assert", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-compile-function-options",
        directory: "vm-compile-function-options",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const vm = require('node:vm');

const context = vm.createContext();

// contextExtensions are extra scopes for the compiled body.
const extension = vm.runInContext('({ extensionValue: 21 })', context);
assert.equal(
  vm.compileFunction('return extensionValue * 2', [], {
    parsingContext: context,
    contextExtensions: [extension],
  })(),
  42,
);

// filename and lineOffset reach a stack trace from the compiled function.
const thrower = vm.compileFunction('throw new Error("boom")', [], {
  filename: '/app/example.test.js',
  lineOffset: 10,
  parsingContext: context,
});
let runtimeError;
try {
  thrower();
} catch (error) {
  runtimeError = error;
}
assert.equal(runtimeError instanceof Error, false);
assert.equal(runtimeError instanceof vm.runInContext('Error', context), true);
assert.match(runtimeError.stack, /\/app\/example\.test\.js:11/);
console.log('vm compileFunction options ok');
"#,
        )],
        capabilities: &["assert", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-compile-function-cached-data",
        directory: "vm-compile-function-cached-data",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const vm = require('node:vm');

const context = vm.createContext();
vm.runInContext('var marker = "cached";', context);
const extension = vm.runInContext('({ ext: 21 })', context);

const first = vm.compileFunction(
  'return [marker, ext * 2, filename]',
  ['filename'],
  {
    filename: '/app/cached.js',
    lineOffset: 3,
    produceCachedData: true,
    parsingContext: context,
    contextExtensions: [extension],
  },
);
assert.equal(first('/app/x.js').join('|'), 'cached|42|/app/x.js');
assert.equal(first.cachedDataProduced, true);
assert.equal(Object.prototype.hasOwnProperty.call(first, 'cachedDataRejected'), false);
assert.ok(Buffer.isBuffer(first.cachedData));
const cachedData = first.cachedData;

const compileWithCache = (overrides = {}) =>
  vm.compileFunction(
    overrides.code ?? 'return [marker, ext * 2, filename]',
    overrides.params ?? ['filename'],
    {
      filename: overrides.filename ?? '/app/cached.js',
      lineOffset: 3,
      cachedData: overrides.cachedData ?? cachedData,
      parsingContext: context,
      contextExtensions: [extension],
      ...(overrides.extra ?? {}),
    },
  );

const second = compileWithCache();
assert.equal(second.cachedDataRejected, false);
assert.equal(Object.prototype.hasOwnProperty.call(second, 'cachedDataProduced'), false);
assert.equal(second('/app/y.js').join('|'), 'cached|42|/app/y.js');
assert.equal(
  Object.getPrototypeOf(second),
  vm.runInContext('Function.prototype', context),
);

// A sliced view with a non-zero byteOffset is accepted.
const padded = Buffer.concat([
  Buffer.from([1, 2, 3]),
  cachedData,
  Buffer.from([4, 5]),
]);
const view = compileWithCache({
  cachedData: padded.subarray(3, 3 + cachedData.length),
});
assert.equal(view.cachedDataRejected, false);
const dataView = compileWithCache({
  cachedData: new DataView(
    padded.buffer,
    padded.byteOffset + 3,
    cachedData.length,
  ),
});
assert.equal(dataView.cachedDataRejected, false);

// Filename and line offset survive the cached bytecode.
const thrower = vm.compileFunction('throw new Error("cached boom")', [], {
  filename: '/app/cached-throw.js',
  lineOffset: 5,
  produceCachedData: true,
  parsingContext: context,
});
const throwerCached = vm.compileFunction('throw new Error("cached boom")', [], {
  filename: '/app/cached-throw.js',
  lineOffset: 5,
  cachedData: thrower.cachedData,
  parsingContext: context,
});
assert.equal(throwerCached.cachedDataRejected, false);
let cachedError;
try {
  throwerCached();
} catch (error) {
  cachedError = error;
}
assert.equal(cachedError instanceof Error, false);
assert.equal(cachedError instanceof vm.runInContext('Error', context), true);
assert.match(cachedError.stack, /\/app\/cached-throw\.js:6/);

// A cached compilation requested with produceCachedData emits a fresh cache.
const acceptedWithProduce = compileWithCache({
  extra: { produceCachedData: true },
});
assert.equal(acceptedWithProduce.cachedDataRejected, false);
assert.equal(acceptedWithProduce.cachedDataProduced, true);
const acceptedRoundTrip = compileWithCache({
  cachedData: acceptedWithProduce.cachedData,
});
assert.equal(acceptedRoundTrip.cachedDataRejected, false);

// Mismatched compilation inputs and malformed caches are rejected and recompiled.
const changedSource = compileWithCache({ code: 'return "fresh";' });
assert.equal(changedSource.cachedDataRejected, true);
assert.equal(changedSource(), 'fresh');
const mismatches = [
  compileWithCache({ filename: '/app/other.js' }),
  compileWithCache({ params: ['other'] }),
  compileWithCache({ extra: { contextExtensions: [extension, extension] } }),
  compileWithCache({ cachedData: Buffer.from('not bytecode') }),
  compileWithCache({ cachedData: Buffer.alloc(0) }),
];
for (const mismatched of mismatches) {
  assert.equal(mismatched.cachedDataRejected, true);
}

// A rejected cache with produceCachedData emits a fresh usable cache.
const rejectedWithProduce = compileWithCache({
  cachedData: Buffer.from('bad cache'),
  extra: { produceCachedData: true },
});
assert.equal(rejectedWithProduce.cachedDataRejected, true);
assert.equal(rejectedWithProduce.cachedDataProduced, true);
assert.ok(Buffer.isBuffer(rejectedWithProduce.cachedData));
const roundTrip = compileWithCache({
  cachedData: rejectedWithProduce.cachedData,
});
assert.equal(roundTrip.cachedDataRejected, false);
assert.equal(roundTrip('/app/z.js').join('|'), 'cached|42|/app/z.js');

assert.throws(
  () => vm.compileFunction('1', [], { cachedData: 'not a buffer' }),
  { name: 'TypeError', code: 'ERR_INVALID_ARG_TYPE' },
);
assert.throws(
  () => vm.compileFunction('1', [], { produceCachedData: 1 }),
  { name: 'TypeError', code: 'ERR_INVALID_ARG_TYPE' },
);
assert.throws(
  () => vm.compileFunction('1', [], { importModuleDynamically: 1 }),
  { name: 'TypeError', code: 'ERR_INVALID_ARG_TYPE' },
);
console.log('vm compileFunction cached data ok');
"#,
        )],
        capabilities: &["assert", "buffer", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-compile-function-dynamic-import",
        directory: "vm-compile-function-dynamic-import",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const vm = require('node:vm');

(async () => {
  const context = vm.createContext();
  let calls = 0;
  let compiled;
  compiled = vm.compileFunction(
    'return import("virtual:thing", { with: { type: "json" } })',
    [],
    {
      filename: '/app/vm-callback.js',
      parsingContext: context,
      importModuleDynamically: async (specifier, referrer, attributes) => {
        calls += 1;
        assert.equal(specifier, 'virtual:thing');
        assert.equal(referrer, compiled);
        assert.equal(attributes.type, 'json');
        return { default: { answer: 42 }, named: 'value' };
      },
    },
  );
  const namespace = await compiled();
  assert.equal(namespace.default.answer, 42);
  assert.equal(namespace.named, 'value');
  assert.equal(calls, 1);

  const sync = vm.compileFunction('return import("sync:module")', [], {
    importModuleDynamically: (specifier) => {
      assert.equal(specifier, 'sync:module');
      return { value: 7 };
    },
  });
  assert.equal((await sync()).value, 7);

  const failure = new Error('import rejected');
  const rejecting = vm.compileFunction('return import("reject:module")', [], {
    importModuleDynamically: () => Promise.reject(failure),
  });
  await assert.rejects(rejecting(), (error) => error === failure);

  const throwing = vm.compileFunction('return import("throw:module")', [], {
    importModuleDynamically: () => {
      throw failure;
    },
  });
  await assert.rejects(throwing(), (error) => error === failure);

  const primitive = vm.compileFunction('return import("primitive:module")', [], {
    importModuleDynamically: () => 42,
  });
  await assert.rejects(primitive(), {
    name: 'TypeError',
    code: 'ERR_VM_MODULE_NOT_MODULE',
    message: 'Provided module is not an instance of Module',
  });

  const source = 'return import("cached:module")';
  const cachedCompiled = vm.compileFunction(source, [], {
    filename: '/app/vm-cached-callback.js',
    importModuleDynamically: () => ({ fromCached: true }),
    produceCachedData: true,
  });
  const restored = vm.compileFunction(source, [], {
    filename: '/app/vm-cached-callback.js',
    cachedData: cachedCompiled.cachedData,
    importModuleDynamically: () => ({ restored: true }),
  });
  assert.equal(restored.cachedDataRejected, false);
  assert.equal((await restored()).restored, true);

  const missing = vm.compileFunction('return import("missing:callback")', [], {
    filename: '/app/vm-missing-callback.js',
    parsingContext: context,
  });
  await assert.rejects(missing(), (error) => {
    assert.equal(error.name, 'TypeError');
    assert.equal(error.code, 'ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING');
    assert.equal(error.message, 'A dynamic import callback was not specified.');
    return true;
  });

  const sentinel = vm.compileFunction('return 1', [], {
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  });
  assert.equal(sentinel(), 1);
  console.log('vm compileFunction dynamic import ok');
})().catch((error) => {
  console.log(String((error && error.stack) || error));
  process.exit(1);
});
"#,
        )],
        capabilities: &["assert", "buffer", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::require-extensions",
        directory: "require-extensions",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const assert = require('node:assert/strict');
require.extensions['.foo'] = (module, filename) => {
  module.exports = { kind: 'foo', filename };
};
const value = require('./data.foo');
assert.equal(value.kind, 'foo');
assert.equal(value.filename, '/app/data.foo');
require.extensions['.js'] = (module) => {
  module.exports = 'overridden';
};
assert.equal(require('./lib.js'), 'overridden');
console.log('require.extensions ok');
",
            ),
            (
                "/app/data.foo",
                "module.exports = 'the handler replaces this';\n",
            ),
            ("/app/lib.js", "module.exports = 'compiled';\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::tls-duplex-client",
        directory: "tls-duplex-client",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                r"
const { main } = require('./duplex.cjs');
main('/app').catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/app/duplex.cjs",
                include_str!("../../../tests/fixtures/tls/duplex.cjs"),
            ),
            (
                "/app/ca.pem",
                include_str!("../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../tests/fixtures/tls/server.key"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../tests/fixtures/tls/server.pem"),
            ),
        ],
        capabilities: &["assert", "events", "fs", "net", "stream", "tls"],
        error: None,
    },
    PackedTest {
        name: "packed::globals-encoding-and-blob-slice",
        directory: "globals-encoding-and-blob-slice",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const {
  Blob,
  Buffer,
  atob: bufferAtob,
  btoa: bufferBtoa,
} = require('node:buffer');

assert.equal(globalThis.atob(globalThis.btoa('thinpack ASCII')), 'thinpack ASCII');
const latin1 = String.fromCharCode(0, 0x41, 0x7f, 0x80, 0xff);
assert.equal(globalThis.atob(globalThis.btoa(latin1)), latin1);
assert.equal(bufferAtob(bufferBtoa(latin1)), latin1);
assert.throws(() => globalThis.atob('%%%'), { name: 'InvalidCharacterError' });
assert.throws(() => globalThis.btoa('\u0100'), { name: 'InvalidCharacterError' });

const repeated = Buffer.alloc(1024 * 64).fill('abc');
assert.equal(repeated.length, 1024 * 64);
assert.ok(repeated.subarray(0, 12).equals(Buffer.from('abcabcabcabc')));
assert.equal(repeated[repeated.length - 1], 'a'.charCodeAt(0));
const singleByte = Buffer.alloc(1024 * 64).fill(0x5a);
assert.ok(singleByte.every((byte) => byte === 0x5a));

(async () => {
  const blob = new Blob([Uint8Array.of(0, 1, 2, 3, 4, 5)]);
  assert.equal(blob.size, 6);
  assert.deepEqual(
    [...new Uint8Array(await blob.slice(1, 4).arrayBuffer())],
    [1, 2, 3],
  );
  assert.deepEqual(
    [...new Uint8Array(await blob.slice(-3, -1).arrayBuffer())],
    [3, 4],
  );

  const invalidUtf8 = Uint8Array.of(0xc3, 0x28);
  assert.throws(() => new TextDecoder('utf-8', { fatal: true }).decode(invalidUtf8), TypeError);
  const withBom = Uint8Array.of(0xef, 0xbb, 0xbf, 0x41);
  assert.equal(new TextDecoder().decode(withBom), 'A');
  assert.equal(new TextDecoder('utf-8', { ignoreBOM: true }).decode(withBom), '\ufeffA');

  const windowsBytes = Uint8Array.of(0x80, 0x82, 0x91, 0x9f);
  const decoded = '€‚‘Ÿ';
  assert.equal(new TextDecoder('latin1').decode(windowsBytes), decoded);
  assert.equal(new TextDecoder('windows-1252').decode(windowsBytes), decoded);
  console.log('globals and encoding ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "buffer"],
        error: None,
    },
    PackedTest {
        name: "packed::textdecoder-legacy-encodings",
        directory: "textdecoder-legacy-encodings",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');

const aliases = [
  ['shift_jis', 'shift_jis'],
  ['SHIFT-JIS', 'shift_jis'],
  ['ms932', 'shift_jis'],
  ['windows-31j', 'shift_jis'],
  ['sjis', 'shift_jis'],
  ['euc-jp', 'euc-jp'],
  ['euc-kr', 'euc-kr'],
  ['windows-949', 'euc-kr'],
  ['gbk', 'gbk'],
  ['gb2312', 'gbk'],
  ['gb18030', 'gb18030'],
  ['big5', 'big5'],
  ['big5-hkscs', 'big5'],
  ['iso-2022-jp', 'iso-2022-jp'],
  ['csiso2022jp', 'iso-2022-jp'],
  ['ibm866', 'ibm866'],
  ['cp866', 'ibm866'],
  ['koi8-r', 'koi8-r'],
  ['koi8-u', 'koi8-u'],
  ['macintosh', 'macintosh'],
  ['x-mac-roman', 'macintosh'],
  ['x-mac-cyrillic', 'x-mac-cyrillic'],
  ['windows-874', 'windows-874'],
  ['tis-620', 'windows-874'],
  ['windows-1250', 'windows-1250'],
  ['windows-1251', 'windows-1251'],
  ['windows-1252', 'windows-1252'],
  ['latin1', 'windows-1252'],
  ['ascii', 'windows-1252'],
  ['iso-8859-1', 'windows-1252'],
  ['iso-8859-2', 'iso-8859-2'],
  ['iso-8859-6', 'iso-8859-6'],
  ['iso-8859-8-i', 'iso-8859-8-i'],
  ['logical', 'iso-8859-8-i'],
  ['x-user-defined', 'x-user-defined'],
  ['utf-16be', 'utf-16be'],
  ['unicodefffe', 'utf-16be'],
  ['utf-16', 'utf-16le'],
  ['ucs-2', 'utf-16le'],
  ['unicode', 'utf-16le'],
  ['  UTF-8\n', 'utf-8'],
];
for (const [label, encoding] of aliases) {
  assert.equal(new TextDecoder(label).encoding, encoding, label);
}
for (const label of ['replacement', 'iso-2022-cn', 'hz-gb-2312', 'utf-32', 'windo\u212as-1252']) {
  assert.throws(() => new TextDecoder(label), {
    name: 'RangeError',
    code: 'ERR_ENCODING_NOT_SUPPORTED',
  });
}

const decode = (encoding, bytes, options) =>
  new TextDecoder(encoding, options).decode(Uint8Array.from(bytes));
const assertInvalidData = (callback) => assert.throws(
  callback,
  (error) =>
    error instanceof TypeError &&
    error.code === 'ERR_ENCODING_INVALID_ENCODED_DATA',
);

assert.equal(
  decode('shift_jis', [0x82, 0xb1, 0x82, 0xf1, 0x82, 0xc9, 0x82, 0xbf, 0x82, 0xcd]),
  'こんにちは',
);
assert.equal(decode('euc-jp', [0xc6, 0xfc, 0xcb, 0xdc, 0xb8, 0xec]), '日本語');
assert.equal(decode('euc-jp', [0x8f, 0xa2, 0xaf]), '˘');
assert.equal(decode('big5', [0xa4, 0xa4, 0xa4, 0xe5, 0xb4, 0xfa, 0xb8, 0xd5]), '中文測試');
// `encoding_rs` implements WHATWG Encoding Standard mappings (matching browser `TextDecoder`),
// which differ from ICU 78.3 on these four legacy non-standard/PUA byte pairs.
assert.equal(decode('big5', [0x87, 0x40]), '䏰');
assert.equal(decode('euc-kr', [0xc7, 0xd1, 0xb1, 0xdb]), '한글');
assert.equal(decode('euc-kr', [0x81, 0x41]), '갂');
assert.equal(decode('gbk', [0xd6, 0xd0, 0xce, 0xc4]), '中文');
assert.equal(
  decode('gb18030', [0xd6, 0xd0, 0xce, 0xc4, 0x94, 0x39, 0xfc, 0x36]),
  '中文😀',
);
assert.equal(decode('gb18030', [0x90, 0x30, 0x81, 0x30]), String.fromCodePoint(0x10000));
assert.equal(decode('gb18030', [0x84, 0x31, 0x95, 0x33]), '\ufeff');
assert.equal(
  decode('iso-2022-jp', [0x1b, 0x24, 0x42, 0x24, 0x22, 0x24, 0x24, 0x24, 0x26, 0x1b, 0x28, 0x42]),
  'あいう',
);
assert.equal(decode('windows-874', [0xc0, 0xd2, 0xc9, 0xd2, 0xe4, 0xb7, 0xc2]), 'ภาษาไทย');
assert.equal(decode('windows-1255', [0xf9, 0xec, 0xe5, 0xed]), 'שלום');
assert.equal(decode('iso-8859-7', [0xc5, 0xeb, 0xeb, 0xe7, 0xed, 0xe9, 0xea, 0xdc]), 'Ελληνικά');
assert.equal(decode('koi8-r', [0xf0, 0xd2, 0xc9, 0xd7, 0xc5, 0xd4]), 'Привет');
assert.equal(decode('x-mac-cyrillic', [0x8f, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2]), 'Привет');
assert.equal(decode('macintosh', [0x63, 0x61, 0x66, 0x8e]), 'café');
assert.equal(decode('ibm866', [0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2]), 'Привет');
assert.equal(decode('x-user-defined', [0x41, 0x80, 0xff]), 'A\uf780\uf7ff');
assert.equal(decode('utf-16be', [0xfe, 0xff, 0x00, 0x41]), 'A');
assert.equal(
  decode('utf-16be', [0xfe, 0xff, 0x00, 0x41], { ignoreBOM: true }),
  '\ufeffA',
);
assert.equal(decode('unicodefffe', [0x00, 0x41, 0x00, 0x42]), 'AB');

assert.equal(decode('shift_jis', [0x82, 0x40]), '\ufffd@');
assert.equal(decode('shift_jis', [0x81, 0x7f]), '\ufffd\u007f');
assert.equal(decode('iso-2022-jp', [0x1b, 0x24, 0x4a]), '\ufffd$J');
assert.equal(decode('gb18030', [0x81, 0x30, 0x41]), '\ufffd0A');

assertInvalidData(() => decode('shift_jis', [0x82, 0x40], { fatal: true }));
assertInvalidData(() => decode('euc-jp', [0x8e, 0x41], { fatal: true }));
assertInvalidData(() => decode('euc-kr', [0xff], { fatal: true }));
assertInvalidData(() => decode('big5', [0x81, 0x7f], { fatal: true }));
assertInvalidData(() => decode('gbk', [0xff], { fatal: true }));
assertInvalidData(() => decode('gb18030', [0x81, 0x30, 0x81], { fatal: true }));
assertInvalidData(() => decode('iso-2022-jp', [0x80], { fatal: true }));
assertInvalidData(() => decode('iso-8859-6', [0xa1], { fatal: true }));
assert.equal(decode('x-user-defined', [0xff], { fatal: true }), '\uf7ff');

const sjis = new TextDecoder('shift_jis');
assert.equal(sjis.decode(Uint8Array.of(0x82), { stream: true }), '');
assert.equal(sjis.decode(Uint8Array.of(0xb1)), 'こ');
const sjisFatal = new TextDecoder('shift_jis', { fatal: true });
assert.equal(sjisFatal.decode(Uint8Array.of(0x82), { stream: true }), '');
assertInvalidData(() => sjisFatal.decode());

const iso = new TextDecoder('iso-2022-jp');
assert.deepEqual([
  iso.decode(Uint8Array.of(0x1b, 0x24), { stream: true }),
  iso.decode(Uint8Array.of(0x42, 0x24), { stream: true }),
  iso.decode(Uint8Array.of(0x22, 0x1b, 0x28), { stream: true }),
  iso.decode(Uint8Array.of(0x42)),
], ['', '', 'あ', '']);

const gb = new TextDecoder('gb18030');
assert.deepEqual([
  gb.decode(Uint8Array.of(0x94), { stream: true }),
  gb.decode(Uint8Array.of(0x39), { stream: true }),
  gb.decode(Uint8Array.of(0xfc), { stream: true }),
  gb.decode(Uint8Array.of(0x36)),
], ['', '', '', '😀']);

console.log('legacy textdecoder ok');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::http2-exports",
        directory: "http2-exports",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r#"const assert = require('node:assert/strict');
const http = require('node:http');
const http2 = require('node:http2');
const Stream = require('node:stream');

assert.equal(typeof http2.Http2ServerRequest, 'function');
assert.equal(typeof http2.Http2ServerResponse, 'function');
assert.equal(http2.Http2ServerRequest.name, 'Http2ServerRequest');
assert.equal(http2.Http2ServerResponse.name, 'Http2ServerResponse');
assert.ok(http2.Http2ServerRequest.prototype instanceof Stream.Readable);
assert.ok(http2.Http2ServerResponse.prototype instanceof Stream);
assert.equal(
  Object.getPrototypeOf(http2.Http2ServerRequest.prototype),
  Stream.Readable.prototype,
);
assert.equal(
  Object.getPrototypeOf(http2.Http2ServerResponse.prototype),
  Stream.prototype,
);
assert.equal({} instanceof http2.Http2ServerRequest, false);
assert.equal({} instanceof http2.Http2ServerResponse, false);
assert.throws(() => new http2.Http2ServerRequest(), {
  code: 'ERR_ILLEGAL_CONSTRUCTOR',
});
assert.throws(() => new http2.Http2ServerResponse(), {
  code: 'ERR_ILLEGAL_CONSTRUCTOR',
});

// Reproduces @hono/node-server's instanceof guard on HTTP/1 requests.
const server = http.createServer((incoming, outgoing) => {
  assert.equal(incoming instanceof http2.Http2ServerRequest, false);
  assert.equal(typeof http2.Http2ServerResponse, 'function');
  outgoing.statusCode = 200;
  outgoing.setHeader('content-type', 'application/json');
  outgoing.end(JSON.stringify({ ok: true }));
});
server.listen(0, '127.0.0.1', () => {
  const request = http.get({
    host: '127.0.0.1',
    port: server.address().port,
    path: '/ping',
    headers: { Connection: 'close' },
  }, (response) => {
    let body = '';
    response.setEncoding('utf8');
    response.on('data', (chunk) => { body += chunk; });
    response.on('end', () => {
      try {
        assert.equal(response.statusCode, 200);
        assert.equal(body, '{"ok":true}');
        console.log('http2 exports ok');
      } catch (error) {
        console.error(error);
        process.exitCode = 1;
      } finally {
        server.close();
      }
    });
  });
  request.on('error', (error) => {
    console.error(error);
    process.exit(1);
  });
});
"#,
        )],
        capabilities: &["assert", "http", "http2"],
        error: None,
    },
    PackedTest {
        name: "packed::http2-large-flow-control",
        directory: "http2-large-flow-control",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { Buffer } = require('node:buffer');
const http2 = require('node:http2');

const patternedBytes = (length, multiplier, addend) => {
  const bytes = Buffer.alloc(length);
  for (let index = 0; index < bytes.length; index += 1) {
    bytes[index] = (index * multiplier + addend) & 0xff;
  }
  return bytes;
};
const postBody = patternedBytes(192 * 1024, 17, 3);
const responseBody = patternedBytes(320 * 1024, 31, 9);

new Promise((resolve, reject) => {
  const server = http2.createServer();
  let client;
  let settled = false;
  const fail = (error) => {
    if (settled) return;
    settled = true;
    client?.close();
    if (server.listening) server.close();
    reject(error);
  };

  server.on('error', fail);
  server.on('stream', (stream, headers) => {
    const requestChunks = [];
    stream.on('error', fail);
    stream.on('data', (chunk) => requestChunks.push(Buffer.from(chunk)));
    stream.on('end', () => {
      try {
        assert.equal(headers[':method'], 'POST');
        assert.ok(Buffer.concat(requestChunks).equals(postBody));
        stream.respond({ ':status': 200 });
        stream.end(responseBody);
      } catch (error) {
        fail(error);
      }
    });
  });

  server.listen({ port: 0, host: '127.0.0.1' }, () => {
    try {
      client = http2.connect(new URL(`http://127.0.0.1:${server.address().port}`));
      client.on('error', fail);
      const request = client.request({ ':method': 'POST', ':path': '/' });
      const responseChunks = [];
      request.on('error', fail);
      request.on('response', (headers) => {
        try {
          assert.equal(headers[':status'], 200);
        } catch (error) {
          fail(error);
        }
      });
      request.on('data', (chunk) => responseChunks.push(Buffer.from(chunk)));
      request.on('end', () => {
        try {
          const received = Buffer.concat(responseChunks);
          assert.equal(received.length, responseBody.length);
          assert.ok(received.equals(responseBody));
          settled = true;
          client.close();
          server.close(resolve);
        } catch (error) {
          fail(error);
        }
      });
      request.end(postBody);
    } catch (error) {
      fail(error);
    }
  });
}).then(() => {
  console.log('http2 large flow control ok');
}, (error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "buffer", "http2"],
        error: None,
    },
    PackedTest {
        name: "packed::sqlite-multi-row-types",
        directory: "sqlite-multi-row-types",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { DatabaseSync } = require('node:sqlite');

const database = new DatabaseSync(':memory:');
database.exec(`
  CREATE TABLE values_table (
    id INTEGER PRIMARY KEY,
    nullable_value TEXT,
    integer_value INTEGER,
    bigint_value INTEGER,
    real_value REAL,
    text_value TEXT,
    blob_value BLOB
  )
`);
const insert = database.prepare(`
  INSERT INTO values_table
    (id, nullable_value, integer_value, bigint_value, real_value, text_value, blob_value)
  VALUES (?, ?, ?, ?, ?, ?, ?)
`);
insert.run(1, null, 0, 9007199254740993n, 1.25, '雪だるま🌨', Uint8Array.of(0, 127, 255));
insert.run(2, 'present', -9, -9223372036854775808n, -8.5, '你好，SQLite', Uint8Array.of(4, 5, 6));

const all = database.prepare(`
  SELECT id, nullable_value, integer_value, bigint_value, real_value, text_value, blob_value
  FROM values_table WHERE id >= $minimum ORDER BY id
`);
all.setReadBigInts(true);
const rows = all.all({ minimum: 1 });
assert.equal(rows.length, 2);
assert.equal(rows[0].id, 1n);
assert.equal(rows[0].nullable_value, null);
assert.equal(rows[0].integer_value, 0n);
assert.equal(rows[0].bigint_value, 9007199254740993n);
assert.equal(rows[0].real_value, 1.25);
assert.equal(rows[0].text_value, '雪だるま🌨');
assert.ok(Buffer.from(rows[0].blob_value).equals(Buffer.from([0, 127, 255])));
assert.equal(rows[1].nullable_value, 'present');
assert.equal(rows[1].integer_value, -9n);
assert.equal(rows[1].bigint_value, -9223372036854775808n);
assert.equal(rows[1].real_value, -8.5);
assert.equal(rows[1].text_value, '你好，SQLite');
assert.ok(Buffer.from(rows[1].blob_value).equals(Buffer.from([4, 5, 6])));

const iterate = database.prepare(
  'SELECT id, text_value FROM values_table WHERE id > ? ORDER BY id',
);
iterate.setReadBigInts(true);
assert.deepEqual([...iterate.iterate(1)].map(({ id, text_value }) => [id, text_value]), [
  [2n, '你好，SQLite'],
]);

const byPosition = database.prepare('SELECT id, bigint_value FROM values_table WHERE id = ?');
byPosition.setReadBigInts(true);
const positionalRow = byPosition.get(1);
assert.equal(positionalRow.id, 1n);
assert.equal(positionalRow.bigint_value, 9007199254740993n);
const byName = database.prepare('SELECT id, bigint_value FROM values_table WHERE id = $id');
byName.setReadBigInts(true);
const namedRow = byName.get({ id: 2 });
assert.equal(namedRow.id, 2n);
assert.equal(namedRow.bigint_value, -9223372036854775808n);
database.close();
console.log('sqlite rows and types ok');
",
        )],
        capabilities: &["assert", "buffer", "sqlite"],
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
        name: "packed::vm-cached-data-short-contexts",
        directory: "vm-cached-data-short-contexts",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const vm = require('node:vm');

const script = new vm.Script('globalThis.answer = 6 * 7; answer', {
  filename: 'cached-data.js',
  produceCachedData: true,
});
const cachedData = script.createCachedData();
assert.ok(Buffer.isBuffer(cachedData));
const context = vm.createContext();
assert.equal(script.runInContext(context), 42);
assert.equal(context.answer, 42);

for (let index = 0; index < 64; index += 1) {
  const shortLivedContext = vm.createContext();
  assert.equal(vm.runInContext(`(${index} * 2) + 1`, shortLivedContext), index * 2 + 1);
  assert.equal(vm.runInContext('typeof answer', shortLivedContext), 'undefined');
}
console.log('vm cached data and short contexts ok');
",
        )],
        capabilities: &["assert", "buffer", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::string-decoder-chunk-splits",
        directory: "string-decoder-chunk-splits",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { Buffer } = require('node:buffer');
const { StringDecoder } = require('node:string_decoder');

const utf8 = Buffer.from('A€𐍈Z');
for (const chunkSize of [1, 2]) {
  const decoder = new StringDecoder('utf8');
  let decoded = '';
  for (let offset = 0; offset < utf8.length; offset += chunkSize) {
    decoded += decoder.write(utf8.subarray(offset, offset + chunkSize));
  }
  decoded += decoder.end();
  assert.equal(decoded, 'A€𐍈Z');
}

const binary = Buffer.from([0xfb, 0xff, 0, 1, 0xfe]);
for (const [encoding, expected] of [
  ['base64', binary.toString('base64')],
  ['base64url', binary.toString('base64url')],
]) {
  for (const chunkSize of [1, 2]) {
    const decoder = new StringDecoder(encoding);
    let encoded = '';
    for (let offset = 0; offset < binary.length; offset += chunkSize) {
      encoded += decoder.write(binary.subarray(offset, offset + chunkSize));
    }
    encoded += decoder.end();
    assert.equal(encoded, expected, `${encoding} with ${chunkSize}-byte chunks`);
  }
}
console.log('string decoder chunk splits ok');
",
        )],
        capabilities: &["assert", "buffer", "string_decoder"],
        error: None,
    },
    PackedTest {
        name: "packed::http-agent-response-surface",
        directory: "http-agent-response-surface",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const http = require('node:http');

(async () => {
  const server = http.createServer((req, res) => {
    res.setHeader('connection', 'keep-alive');
    res.end('agent body');
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const agent = new http.Agent({ keepAlive: true });
  const response = await new Promise((resolve, reject) => {
    const request = http.request({
      hostname: '127.0.0.1',
      port: String(server.address().port),
      path: '/',
      method: 'GET',
      agent,
    }, resolve);
    request.on('error', reject);
    request.end();
  });
  assert.deepEqual(response.trailers, {});
  assert.deepEqual(response.rawTrailers, []);
  response.setEncoding('utf8');
  let body = '';
  response.on('data', (chunk) => { body += chunk; });
  await new Promise((resolve) => response.on('end', resolve));
  assert.equal(response.complete, true);
  assert.equal(body, 'agent body');
  // The agent holds the idle keep-alive socket unref'd, so closing the
  // listening server is enough for the process to exit.
  server.close();
  console.log('http agent response surface ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "http"],
        error: None,
    },
    PackedTest {
        name: "packed::http-common-header-validation",
        directory: "http-common-header-validation",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r#"
const assert = require('node:assert/strict');
const httpCommon = require('_http_common');
const nodeHttpCommon = require('node:_http_common');
assert.equal(httpCommon, nodeHttpCommon);

const { _checkIsHttpToken, _checkInvalidHeaderChar } = httpCommon;
assert.equal(typeof _checkIsHttpToken, 'function');
assert.equal(typeof _checkInvalidHeaderChar, 'function');

for (const token of [
  'GET',
  'content-type',
  "!#$%&'*+-.^_`|~",
  'a'.repeat(10),
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789',
]) {
  assert.equal(_checkIsHttpToken(token), true, JSON.stringify(token));
}
for (const token of [
  '',
  'a b',
  'a:b',
  'a/b',
  'a(b)',
  'a\n',
  'é',
  '\u0100',
  `${'a'.repeat(10)} `,
]) {
  assert.equal(_checkIsHttpToken(token), false, JSON.stringify(token));
}

assert.equal(_checkInvalidHeaderChar(''), false);
assert.equal(_checkInvalidHeaderChar('text/plain; charset=utf-8'), false);
assert.equal(_checkInvalidHeaderChar('tab\there'), false);
assert.equal(_checkInvalidHeaderChar('\x80\xff'), false);
for (const invalid of [
  'bad\x00value',
  'bad\nvalue',
  'bad\rvalue',
  'bad\x1fvalue',
  'bad\x7fvalue',
  'bad\u0100value',
]) {
  assert.equal(_checkInvalidHeaderChar(invalid), true, JSON.stringify(invalid));
}

assert.equal(_checkInvalidHeaderChar('bad\x1fvalue', true), false);
assert.equal(_checkInvalidHeaderChar('bad\x7fvalue', true), false);
assert.equal(_checkInvalidHeaderChar('bad\x00value', true), true);
assert.equal(_checkInvalidHeaderChar('bad\nvalue', true), true);
assert.equal(_checkInvalidHeaderChar('bad\rvalue', true), true);
assert.equal(_checkInvalidHeaderChar('bad\u0100value', true), true);

// pixl-request requires these helpers before sending headers.
const validHeader = (name, value) =>
  _checkIsHttpToken(name) && !_checkInvalidHeaderChar(value);
assert.equal(validHeader('content-type', 'application/json'), true);
assert.equal(validHeader('bad name', 'value'), false);
assert.equal(validHeader('x-test', 'bad\r\nvalue'), false);
console.log('http common header validation ok');
"#,
        )],
        capabilities: &["assert", "http"],
        error: None,
    },
    PackedTest {
        name: "packed::http-writehead-headers",
        directory: "http-writehead-headers",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const http = require('node:http');

function request(server, path) {
  return new Promise((resolve, reject) => {
    const req = http.get(
      { hostname: '127.0.0.1', port: server.address().port, path },
      (res) => {
        res.resume();
        res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, rawHeaders: res.rawHeaders }));
      },
    );
    req.on('error', reject);
  });
}

(async () => {
  const shared = ['1', '2'];
  const server = http.createServer((req, res) => {
    if (req.url === '/flat') {
      res.setHeader('x-pre', '0');
      res.setHeader('set-cookie', 'old=0');
      res.writeHead(200, 'OK', [
        'x-custom', 'yes',
        'set-cookie', 'a=1',
        'set-cookie', 'b=2',
        'x-num', 123,
        'x-arr', shared,
        'x-arr', '3',
        'x-mix', '1',
        'x-mix', ['2', '3'],
      ]);
      res.end('ok');
      return;
    }
    if (req.url === '/nested') {
      res.writeHead(200, 'OK', [
        ['x-nest', '1'],
        ['x-nest', '2'],
        ['set-cookie', 'c=3'],
        ['set-cookie', 'd=4'],
      ]);
      res.end('ok');
      return;
    }
    if (req.url === '/empty') {
      res.writeHead(200, 'OK', []);
      res.end('ok');
      return;
    }
    if (req.url === '/odd') {
      assert.throws(
        () => res.writeHead(200, 'OK', ['x-odd']),
        { code: 'ERR_INVALID_ARG_VALUE' },
      );
      res.writeHead(200, { 'x-obj': 'ok', 'set-cookie': ['e=5', 'f=6'] });
      res.end('ok');
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const flat = await request(server, '/flat');
    assert.equal(flat.status, 200);
    assert.equal(flat.headers['x-pre'], '0');
    assert.equal(flat.headers['x-custom'], 'yes');
    assert.equal(flat.headers['x-num'], '123');
    assert.deepEqual(flat.headers['set-cookie'], ['a=1', 'b=2']);
    assert.deepEqual(shared, ['1', '2']);
    const rawPairs = [];
    for (let i = 0; i < flat.rawHeaders.length; i += 2) {
      rawPairs.push([flat.rawHeaders[i].toLowerCase(), flat.rawHeaders[i + 1]]);
    }
    assert.deepEqual(
      rawPairs.filter(([k]) => k === 'x-arr'),
      [['x-arr', '1'], ['x-arr', '2'], ['x-arr', '3']],
    );
    assert.deepEqual(
      rawPairs.filter(([k]) => k === 'x-mix'),
      [['x-mix', '1'], ['x-mix', '2'], ['x-mix', '3']],
    );

    const nested = await request(server, '/nested');
    assert.equal(nested.status, 200);
    assert.deepEqual(nested.headers['set-cookie'], ['c=3', 'd=4']);
    const nestedRaw = [];
    for (let i = 0; i < nested.rawHeaders.length; i += 2) {
      nestedRaw.push([nested.rawHeaders[i].toLowerCase(), nested.rawHeaders[i + 1]]);
    }
    assert.deepEqual(
      nestedRaw.filter(([k]) => k === 'x-nest'),
      [['x-nest', '1'], ['x-nest', '2']],
    );

    const empty = await request(server, '/empty');
    assert.equal(empty.status, 200);

    const odd = await request(server, '/odd');
    assert.equal(odd.status, 200);
    assert.equal(odd.headers['x-obj'], 'ok');
    assert.deepEqual(odd.headers['set-cookie'], ['e=5', 'f=6']);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
  console.log('http writeHead headers ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "http"],
        error: None,
    },
    PackedTest {
        name: "packed::https-global-agent-surface",
        directory: "https-global-agent-surface",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const http = require('node:http');
const https = require('node:https');

for (const [agent, Agent] of [
  [http.globalAgent, http.Agent],
  [https.globalAgent, https.Agent],
]) {
  assert.ok(agent instanceof Agent);
  assert.equal(typeof agent.createConnection, 'function');
  assert.equal(typeof agent.addRequest, 'function');
  assert.equal(typeof agent.getName, 'function');
  assert.equal(typeof agent.createSocket, 'function');
  assert.equal(typeof agent.removeSocket, 'function');
  assert.equal(typeof agent.keepSocketAlive, 'function');
  assert.equal(typeof agent.reuseSocket, 'function');
  assert.equal(typeof agent.destroy, 'function');
}
assert.ok(https.globalAgent instanceof http.Agent);
assert.equal(Object.getPrototypeOf(https.Agent), http.Agent);
assert.equal(https.globalAgent.protocol, 'https:');
assert.equal(https.globalAgent.defaultPort, 443);
assert.equal(https.globalAgent.options.keepAlive, true);
assert.equal(https.globalAgent.getName({ host: 'example.com', port: 443 }),
             'example.com:443:::::::::::::::::::::::::::::');

// cacheable-lookup checks createConnection and wraps it on globalAgent.
const wrappedKey = Symbol('cacheableLookupCreateConnection');
https.globalAgent[wrappedKey] = https.globalAgent.createConnection;
https.globalAgent.createConnection = (options, callback) =>
  https.globalAgent[wrappedKey](options, callback);
assert.equal(typeof https.globalAgent.createConnection, 'function');
https.globalAgent.createConnection = https.globalAgent[wrappedKey];
delete https.globalAgent[wrappedKey];

console.log('https global agent surface ok');
",
        )],
        capabilities: &["assert", "http", "https"],
        error: None,
    },
    PackedTest {
        name: "packed::zlib-crc32-async-compression",
        directory: "zlib-crc32-async-compression",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { Buffer } = require('node:buffer');
const zlib = require('node:zlib');

(async () => {
  const expectedCrc = 0x0d4a1185;
  assert.equal(zlib.crc32('hello world'), expectedCrc);
  const firstHalf = zlib.crc32(Buffer.from('hello '));
  assert.equal(zlib.crc32(Buffer.from('world'), firstHalf), expectedCrc);

  const input = Buffer.from('asynchronous compression keeps all payload bytes');
  const compressed = await new Promise((resolve, reject) => {
    zlib.gzip(input, (error, output) => error ? reject(error) : resolve(output));
  });
  const restored = await new Promise((resolve, reject) => {
    zlib.gunzip(compressed, (error, output) => error ? reject(error) : resolve(output));
  });
  assert.ok(Buffer.from(restored).equals(input));
  console.log('zlib crc32 and async compression ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "buffer", "zlib"],
        error: None,
    },
    PackedTest {
        name: "packed::readline-chunks-and-promises",
        directory: "readline-chunks-and-promises",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const readline = require('node:readline');
const readlinePromises = require('node:readline/promises');
const { PassThrough } = require('node:stream');

const chunks = ['first\r', '\nsec', 'ond\nthird\r', '\nfourth'];
const readLines = async (createInterface) => {
  const lines = [];
  const input = new PassThrough();
  const interface_ = createInterface({ input });
  const reading = (async () => {
    for await (const line of interface_) lines.push(line);
  })();
  for (const chunk of chunks) input.write(chunk);
  input.end();
  await reading;
  return lines;
};

(async () => {
  const [regularLines, promiseLines] = await Promise.all([
    readLines(readline.createInterface),
    readLines(readlinePromises.createInterface),
  ]);
  const expected = ['first', 'second', 'third', 'fourth'];
  assert.deepEqual(regularLines, expected, 'readline.createInterface lines');
  assert.deepEqual(promiseLines, expected, 'readline/promises lines');
  console.log('readline chunk handling ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "readline", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::readline-public-api",
        directory: "readline-public-api",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const readline = require('node:readline');
const readlinePromises = require('node:readline/promises');
const { PassThrough } = require('node:stream');

(async () => {
  const input = new PassThrough();
  const output = new PassThrough();
  const rl = readline.createInterface({ input, output });

  assert.equal(rl.input, input, 'public input identity');
  assert.equal(rl.output, output, 'public output identity');
  for (const property of ['input', 'output']) {
    const descriptor = Object.getOwnPropertyDescriptor(rl, property);
    assert.equal(descriptor.writable, true, `${property} writable`);
    assert.equal(descriptor.enumerable, true, `${property} enumerable`);
    assert.equal(descriptor.configurable, true, `${property} configurable`);
  }
  assert.deepEqual(rl.getCursorPos(), { cols: 2, rows: 0 });
  assert.equal(typeof rl._getCursorPos, 'function');
  assert.equal(rl._getCursorPos, rl.getCursorPos);

  const noOutput = readline.createInterface({ input: new PassThrough() });
  assert.equal(noOutput.output, undefined);
  noOutput.close();

  let written = '';
  output.on('data', (chunk) => { written += chunk; });
  rl.setPrompt('P> ');
  assert.equal(rl.getPrompt(), 'P> ');
  assert.equal(rl._prompt, 'P> ');
  rl.prompt();
  assert.equal(written, 'P> ');

  rl.line = 'abcdef';
  rl.cursor = 3;
  assert.deepEqual(rl.getCursorPos(), { cols: 6, rows: 0 });
  rl.setPrompt('\x1b[31m红\x1b[0m');
  assert.deepEqual(rl.getCursorPos(), { cols: 5, rows: 0 });
  rl.setPrompt('p\nq');
  rl.line = 'rs';
  rl.cursor = 1;
  assert.deepEqual(rl.getCursorPos(), { cols: 2, rows: 1 });
  output.columns = 4;
  rl.setPrompt('abcd');
  rl.line = 'ef';
  rl.cursor = 2;
  assert.deepEqual(rl.getCursorPos(), { cols: 2, rows: 1 });

  rl.setPrompt = function (prompt) {
    this._prompt = prompt;
  };
  rl.setPrompt('H> ');
  assert.equal(rl.getPrompt(), 'H> ');
  assert.equal(rl._prompt, 'H> ');
  written = '';
  rl.prompt();
  assert.equal(written, 'H> ');

  written = '';
  const answer = new Promise((resolve) => rl.question('Q: ', resolve));
  assert.equal(rl.getPrompt(), 'Q: ');
  assert.equal(rl._prompt, 'Q: ');
  assert.equal(written, 'Q: ');
  input.write('yes\n');
  assert.equal(await answer, 'yes');
  assert.equal(rl.getPrompt(), 'H> ');
  assert.equal(written, 'Q: ');
  rl.close();

  const originalSetPrompt = readline.Interface.prototype.setPrompt;
  readline.Interface.prototype.setPrompt = function (prompt) {
    this._prompt = prompt;
  };
  try {
    const protoInput = new PassThrough();
    const protoOutput = new PassThrough();
    let protoWritten = '';
    protoOutput.on('data', (chunk) => { protoWritten += chunk; });
    const protoRl = readline.createInterface({
      input: protoInput,
      output: protoOutput,
      terminal: false,
      prompt: 'INIT> ',
    });
    assert.equal(protoRl.getPrompt(), 'INIT> ');
    assert.equal(protoRl._prompt, 'INIT> ');
    protoRl.prompt();
    assert.equal(protoWritten, 'INIT> ');
    const protoAnswer = new Promise((resolve) =>
      protoRl.question('ASK> ', resolve));
    assert.equal(protoRl.getPrompt(), 'ASK> ');
    assert.equal(protoWritten, 'INIT> ASK> ');
    protoInput.write('ok\n');
    assert.equal(await protoAnswer, 'ok');
    assert.equal(protoRl.getPrompt(), 'INIT> ');
    protoRl.close();
  } finally {
    readline.Interface.prototype.setPrompt = originalSetPrompt;
  }

  const promiseInput = new PassThrough();
  const promiseOutput = new PassThrough();
  let promiseWritten = '';
  promiseOutput.on('data', (chunk) => { promiseWritten += chunk; });
  const promiseRl = readlinePromises.createInterface({
    input: promiseInput,
    output: promiseOutput,
    terminal: false,
  });
  assert.equal(promiseRl.input, promiseInput);
  assert.equal(promiseRl.output, promiseOutput);
  assert.deepEqual(promiseRl.getCursorPos(), { cols: 2, rows: 0 });
  const promiseAnswer = promiseRl.question('P? ');
  assert.equal(promiseRl.getPrompt(), 'P? ');
  assert.equal(promiseWritten, 'P? ');
  promiseInput.write('done\n');
  assert.equal(await promiseAnswer, 'done');
  assert.equal(promiseRl.getPrompt(), '> ');
  promiseRl.close();

  const terminalInput = new PassThrough();
  const terminalOutput = new PassThrough();
  const terminalRl = readline.createInterface({
    input: terminalInput,
    output: terminalOutput,
    terminal: true,
  });
  assert.equal(terminalRl.input, terminalInput);
  assert.equal(terminalRl.output, terminalOutput);
  assert.deepEqual(terminalRl.getCursorPos(), { cols: 2, rows: 0 });
  terminalRl.setPrompt('T> ');
  terminalRl.line = 'x';
  terminalRl.cursor = 1;
  assert.deepEqual(terminalRl.getCursorPos(), { cols: 4, rows: 0 });
  terminalRl.close();

  console.log('readline public api and prompt override ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "readline", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::node-scheme-only-builtin-aliases",
        directory: "node-scheme-only-builtin-aliases",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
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
                "/app/node_modules/sqlite/package.json",
                r#"{ "name": "sqlite", "main": "index.js" }"#,
            ),
            (
                "/app/node_modules/sqlite/index.js",
                "module.exports = { name: 'npm-sqlite' };\n",
            ),
        ],
        capabilities: &["assert", "sea", "sqlite", "test"],
        error: None,
    },
    PackedTest {
        name: "packed::worker-eval",
        directory: "worker-eval",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!("../../../tests/node/compat/test/parallel/test-thinpack-worker-eval.js"),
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
        name: "packed::esm-dynamic-import-after-tla-dependency",
        directory: "esm-dynamic-import-after-tla-dependency",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/dep.mjs",
                "await Promise.resolve();\nexport const value = 7;\n",
            ),
            (
                "/app/mid.mjs",
                "import { value } from './dep.mjs';\nexport const doubled = value * 2;\n",
            ),
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import { doubled } from './mid.mjs';
assert.equal(doubled, 14);
const module = await import('./mid.mjs');
assert.equal(module.doubled, 14);
console.log('esm dynamic tla ok');
",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-dynamic-import-new-module-after-tla-graph",
        directory: "esm-dynamic-import-new-module-after-tla-graph",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/dep.mjs",
                "await Promise.resolve();\nexport const value = 7;\n",
            ),
            (
                "/app/mid.mjs",
                "import { value } from './dep.mjs';\nexport const doubled = value * 2;\n",
            ),
            (
                "/app/later.mjs",
                "import { doubled } from './mid.mjs';\nexport const value = doubled;\n",
            ),
            (
                "/app/main.mjs",
                r"
import assert from 'node:assert/strict';
import { doubled } from './mid.mjs';
assert.equal(doubled, 14);
const later = await import('./later.mjs');
assert.equal(later.value, 14);
console.log('esm dynamic import new tla graph ok');
",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::esm-hashbang-nested-require-hooks",
        directory: "esm-hashbang-nested-require-hooks",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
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
                "/app/hooked.mjs",
                "export const value = 'sync hook import';\n",
            ),
            (
                "/app/hashbang.cjs",
                "#!/usr/bin/env node\nmodule.exports = 'hashbang loaded';\n",
            ),
            (
                "/app/outer.cjs",
                "module.exports = require('./inner.cjs');\n",
            ),
            (
                "/app/inner.cjs",
                "module.exports = require('./dep.mjs').value;\n",
            ),
            ("/app/dep.mjs", "export const value = 42;\n"),
        ],
        capabilities: &["assert", "module"],
        error: None,
    },
    PackedTest {
        name: "packed::bytecode-cache-env",
        directory: "bytecode-cache-env",
        entry: "/app/main.js",
        files: &[
            (
                "/app/main.js",
                "const assert = require('node:assert/strict');\n\
                 const value = require('./dependency.js');\n\
                 assert.equal(value, 42);\n\
                 console.log('bytecode cache app ok');\n",
            ),
            ("/app/dependency.js", "module.exports = 42;\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::process-esm-exports",
        directory: "process-esm-exports",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import process from 'node:process';
import {
  cwd,
  env,
  hrtime,
  setSourceMapsEnabled,
  sourceMapsEnabled,
} from 'node:process';
assert.equal(typeof process, 'object');
assert.equal(cwd(), process.cwd());
assert.equal(typeof env, 'object');
assert.equal(typeof hrtime, 'function');
assert.equal(typeof setSourceMapsEnabled, 'function');
assert.equal(sourceMapsEnabled, false);
console.log('process esm exports ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::v8-serializer-surface",
        directory: "v8-serializer-surface",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const v8 = require('node:v8');
const headerSerializer = new v8.DefaultSerializer();
headerSerializer.writeHeader();
const header = headerSerializer.releaseBuffer();
assert.equal(header.length, 2);
assert.deepEqual([...header], [0xff, 0x0f]);
const serializer = new v8.DefaultSerializer();
serializer.writeHeader();
serializer.writeRawBytes(Buffer.alloc(4));
serializer.writeHeader();
serializer.writeValue({ hello: 'world', values: [1, 2, 3] });
const message = serializer.releaseBuffer();
const size = message.length - 6;
message.writeUInt32BE(size, 2);
const deserializer = new v8.DefaultDeserializer(message.subarray(6));
deserializer.readHeader();
assert.deepEqual(deserializer.readValue(), {
  hello: 'world',
  values: [1, 2, 3],
});
const encoded = v8.serialize({ n: 42, values: [1, 2] });
assert.deepEqual(v8.deserialize(encoded), { n: 42, values: [1, 2] });
const plain = new v8.Serializer();
plain.writeValue('abc');
const plainBytes = plain.releaseBuffer();
assert.deepEqual(new v8.Deserializer(plainBytes).readValue(), 'abc');
console.log('v8 serializer ok');
",
        )],
        capabilities: &["assert", "v8"],
        error: None,
    },
    PackedTest {
        name: "packed::module-source-map-surface",
        directory: "module-source-map-surface",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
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
assert.equal(findSourceMap('file:///app/main.mjs'), undefined);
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
        name: "packed::buffer-esm-exports",
        directory: "buffer-esm-exports",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import {
  Buffer,
  Blob,
  File,
  resolveObjectURL,
  INSPECT_MAX_BYTES,
} from 'node:buffer';
const buffer = Buffer.from('hello');
assert.equal(buffer.toString(), 'hello');
assert.equal(typeof Blob, 'function');
assert.equal(typeof File, 'function');
assert.equal(typeof resolveObjectURL, 'function');
assert.equal(INSPECT_MAX_BYTES, 50);
const file = new File(['abc'], 'test.txt', { type: 'text/plain' });
assert.equal(file.name, 'test.txt');
assert.equal(await file.text(), 'abc');
console.log('buffer esm exports ok');
",
        )],
        capabilities: &["assert", "buffer"],
        error: None,
    },
    PackedTest {
        name: "packed::net-listen-default-address",
        directory: "net-listen-default-address",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!(
                "../../../tests/node/compat/test/parallel/test-thinpack-net-listen-default-address.js"
            ),
        )],
        capabilities: &["assert", "net"],
        error: None,
    },
    PackedTest {
        name: "packed::net-socket-address",
        directory: "net-socket-address",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!(
                "../../../tests/node/compat/test/parallel/test-thinpack-net-socket-address.js"
            ),
        )],
        capabilities: &["assert", "net", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::net-block-list",
        directory: "net-block-list",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { BlockList } = require('node:net');
const block = new BlockList();
block.addSubnet('10.0.0.0', 8, 'ipv4');
block.addSubnet('fc00::', 7, 'ipv6');
assert.equal(block.check('10.1.2.3', 'ipv4'), true);
assert.equal(block.check('11.1.2.3', 'ipv4'), false);
assert.equal(block.check('fd00::1', 'ipv6'), true);
assert.equal(block.check('::ffff:10.1.2.3', 'ipv6'), true);
assert.equal(block.check('10.1.2.3', 'ipv6'), false);
assert.equal(block.check('bogus', 'ipv4'), false);
assert.deepEqual(block.rules, [
  'Subnet: IPv6 fc00::/7',
  'Subnet: IPv4 10.0.0.0/8',
]);
assert.equal(block.size, 2);
block.removeSubnet('10.0.0.0', 8, 'ipv4');
assert.equal(block.size, 1);
const copy = new BlockList();
assert.equal(copy.fromJSON(block.toJSON()), undefined);
assert.equal(copy.check('fc00::1', 'ipv6'), true);
assert.equal(BlockList.isBlockList(block), true);
assert.equal(BlockList.isBlockList({}), false);
assert.equal(BlockList.PRIVATE_RANGES.includes('10.0.0.0/8'), true);
assert.throws(() => block.addSubnet('10.0.0.0', 99, 'ipv4'), { code: 'ERR_OUT_OF_RANGE' });
assert.throws(() => block.addSubnet('10.0.0.0', 8, 'bad'), { code: 'ERR_INVALID_ARG_VALUE' });
console.log('net block list ok');
",
        )],
        capabilities: &["assert", "net"],
        error: None,
    },
    PackedTest {
        name: "packed::process-source-maps-surface",
        directory: "process-source-maps-surface",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
assert.equal(process.sourceMapsEnabled, false);
assert.equal(process.setSourceMapsEnabled(true), undefined);
assert.equal(process.sourceMapsEnabled, true);
process.setSourceMapsEnabled(false);
assert.equal(process.sourceMapsEnabled, false);
assert.throws(() => process.setSourceMapsEnabled(1), { code: 'ERR_INVALID_ARG_TYPE' });
const descriptor = Object.getOwnPropertyDescriptor(process, 'sourceMapsEnabled');
assert.equal(typeof descriptor.get, 'function');
assert.equal(descriptor.enumerable, true);
assert.equal(typeof process.stdout.cork, 'function');
assert.equal(process.stdout.cork(), undefined);
assert.equal(process.stdout.uncork(), undefined);
assert.equal(typeof process.stderr.uncork, 'function');
console.log('process source maps ok');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::process-report",
        directory: "process-report",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import process, { report as exportedReport } from 'node:process';

const descriptor = Object.getOwnPropertyDescriptor(process, 'report');
assert.equal(typeof descriptor.get, 'function');
assert.equal(descriptor.set, undefined);
assert.equal(descriptor.enumerable, true);
assert.equal(descriptor.configurable, true);

const report = process.report;
assert.equal(exportedReport, report);
assert.equal(typeof report, 'object');
assert.deepEqual(Object.keys(report), [
  'writeReport',
  'getReport',
  'directory',
  'filename',
  'compact',
  'excludeNetwork',
  'signal',
  'reportOnFatalError',
  'reportOnSignal',
  'reportOnUncaughtException',
  'excludeEnv',
]);
assert.equal(report.directory, '');
assert.equal(report.filename, '');
assert.equal(report.compact, false);
assert.equal(report.excludeNetwork, false);
assert.equal(report.excludeEnv, false);
assert.equal(report.signal, 'SIGUSR2');
assert.equal(report.reportOnFatalError, false);
assert.equal(report.reportOnSignal, false);
assert.equal(report.reportOnUncaughtException, false);

const snapshot = report.getReport();
assert.deepEqual(Object.keys(snapshot), [
  'header',
  'javascriptStack',
  'javascriptHeap',
  'nativeStack',
  'resourceUsage',
  'uvthreadResourceUsage',
  'libuv',
  'workers',
  'environmentVariables',
  'userLimits',
  'sharedObjects',
]);
assert.equal(snapshot.header.reportVersion, 5);
assert.equal(snapshot.header.event, 'JavaScript API');
assert.equal(snapshot.header.trigger, 'GetReport');
assert.equal(snapshot.header.filename, null);
assert.match(snapshot.header.dumpEventTime, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/);
assert.match(snapshot.header.dumpEventTimeStamp, /^\d+$/);
assert.equal(snapshot.header.processId, process.pid);
assert.equal(snapshot.header.threadId, 0);
assert.equal(snapshot.header.cwd, process.cwd());
assert.deepEqual(snapshot.header.commandLine, process.argv);
assert.equal(snapshot.header.nodejsVersion, process.version);
assert.equal(snapshot.header.wordSize, 64);
assert.equal(snapshot.header.arch, process.arch);
assert.equal(snapshot.header.platform, process.platform);
assert.deepEqual(snapshot.header.componentVersions, { ...process.versions });
assert.deepEqual(snapshot.header.release, { ...process.release });
assert.equal(typeof snapshot.header.osName, 'string');
assert.equal(typeof snapshot.header.osMachine, 'string');
assert.equal(typeof snapshot.header.host, 'string');
assert.ok(Array.isArray(snapshot.header.cpus));
assert.ok(snapshot.header.cpus.length > 0);
assert.ok(Array.isArray(snapshot.header.networkInterfaces));
if (process.platform === 'linux') {
  assert.equal(typeof snapshot.header.glibcVersionRuntime === 'string' ||
    snapshot.header.glibcVersionRuntime === undefined, true);
  assert.ok(Array.isArray(snapshot.sharedObjects));
}
assert.equal(snapshot.javascriptStack.message,
  'Error [ERR_SYNTHETIC]: JavaScript Callstack');
assert.ok(Array.isArray(snapshot.javascriptStack.stack));
assert.ok(snapshot.javascriptStack.stack.length > 0);
assert.deepEqual(snapshot.javascriptStack.errorProperties, { code: 'ERR_SYNTHETIC' });
assert.equal(typeof snapshot.javascriptHeap.totalMemory, 'number');
assert.ok(snapshot.javascriptHeap.memoryLimit >= snapshot.javascriptHeap.usedMemory);
assert.equal(typeof snapshot.javascriptHeap.heapSpaces, 'object');
assert.ok(Array.isArray(snapshot.nativeStack));
assert.equal(typeof snapshot.resourceUsage.userCpuSeconds, 'number');
assert.ok(snapshot.resourceUsage.total_memory > 0);
assert.ok(snapshot.resourceUsage.rss > 0);
assert.equal(typeof snapshot.resourceUsage.pageFaults, 'object');
assert.equal(typeof snapshot.resourceUsage.fsActivity, 'object');
assert.equal(typeof snapshot.uvthreadResourceUsage.cpuConsumptionPercent, 'number');
assert.ok(Array.isArray(snapshot.libuv));
assert.ok(Array.isArray(snapshot.workers));
assert.equal(typeof snapshot.environmentVariables, 'object');
assert.deepEqual(snapshot.environmentVariables, { ...process.env });
assert.equal(typeof snapshot.userLimits, 'object');
assert.ok(Array.isArray(snapshot.sharedObjects));

const error = new Error('boom');
error.code = 'EBOOM';
const errorSnapshot = report.getReport(error);
assert.equal(errorSnapshot.javascriptStack.message, 'Error: boom');
assert.ok(errorSnapshot.javascriptStack.stack.length > 0);
assert.deepEqual(errorSnapshot.javascriptStack.errorProperties, { code: 'EBOOM' });
assert.deepEqual(report.getReport({}).javascriptStack, {
  message: 'No stack.',
  stack: ['Unavailable.'],
  errorProperties: {},
});

report.excludeEnv = true;
report.excludeNetwork = true;
report.compact = true;
const excluded = report.getReport();
assert.equal(Object.hasOwn(excluded, 'environmentVariables'), false);
assert.equal(Object.hasOwn(excluded.header, 'networkInterfaces'), false);
assert.equal(Object.keys(excluded).includes('environmentVariables'), false);
report.excludeEnv = false;
report.excludeNetwork = false;
report.compact = false;

const reports = path.join(process.cwd(), 'reports');
fs.mkdirSync(reports);
report.directory = reports;
report.filename = 'configured.json';
assert.equal(report.writeReport(), 'configured.json');
const configured = JSON.parse(
  fs.readFileSync(path.join(reports, 'configured.json'), 'utf8'),
);
assert.equal(configured.header.filename, 'configured.json');
assert.equal(configured.header.event, 'JavaScript API');
assert.equal(configured.header.trigger, 'API');
assert.equal(configured.header.processId, process.pid);
assert.equal(configured.javascriptStack.message,
  'Error [ERR_SYNTHETIC]: JavaScript Callstack');
assert.equal(report.writeReport('argument.json'), 'argument.json');
assert.ok(fs.existsSync(path.join(reports, 'argument.json')));

report.filename = '';
const generated = report.writeReport();
assert.match(generated, /^report\.\d{8}\.\d{6}\.\d+\.0\.\d{3}\.json$/);
const generatedReport = JSON.parse(
  fs.readFileSync(path.join(reports, generated), 'utf8'),
);
assert.equal(generatedReport.header.filename, generated);

report.compact = true;
assert.equal(report.writeReport('compact.json'), 'compact.json');
const compact = fs.readFileSync(path.join(reports, 'compact.json'), 'utf8');
assert.equal(compact.includes('\n  '), false);
report.compact = false;
assert.equal(report.writeReport('pretty.json'), 'pretty.json');
assert.ok(fs.readFileSync(path.join(reports, 'pretty.json'), 'utf8').includes('\n  '));

report.filename = 'errored.json';
assert.equal(report.writeReport(error), 'errored.json');
const errored = JSON.parse(
  fs.readFileSync(path.join(reports, 'errored.json'), 'utf8'),
);
assert.equal(errored.javascriptStack.message, 'Error: boom');
report.filename = '';

report.directory = path.join(reports, 'missing');
assert.equal(report.writeReport('missing.json'), '');
report.directory = '';
const absolute = path.join(reports, 'absolute.json');
assert.equal(report.writeReport(absolute), absolute);
assert.ok(fs.existsSync(absolute));

assert.throws(() => report.getReport(null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => report.writeReport(null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => report.writeReport('x.json', null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.directory = 1; }, { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.filename = null; }, { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.compact = 1; }, { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.excludeEnv = 1; }, { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.reportOnSignal = 1; }, { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => { report.signal = 'bogus'; }, { code: 'ERR_UNKNOWN_SIGNAL' });
assert.throws(() => { report.signal = 7; }, { code: 'ERR_INVALID_ARG_TYPE' });

report.reportOnFatalError = true;
assert.equal(report.reportOnFatalError, true);
report.reportOnFatalError = false;
report.reportOnSignal = true;
assert.equal(report.reportOnSignal, true);
report.reportOnSignal = false;
report.reportOnUncaughtException = true;
assert.equal(report.reportOnUncaughtException, true);
report.reportOnUncaughtException = false;
console.log('process report ok');
",
        )],
        capabilities: &["assert", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::process-natives-binding",
        directory: "process-natives-binding",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const natives = process.binding('natives');
assert.equal(typeof natives.assert, 'string');
assert.equal(natives['node:assert'], undefined);
assert.ok(!Object.keys(natives).some((name) => name.startsWith('thinpack/')));
assert.throws(() => process.binding('missing'), /No such module: missing/);
console.log('process natives binding ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-constants-binding",
        directory: "process-constants-binding",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const constants = process.binding('constants');
assert.equal(constants, process.binding('constants'));
assert.equal(constants.fs.O_CREAT, fs.constants.O_CREAT);
assert.equal(constants.os.errno.ENOENT, os.constants.errno.ENOENT);
assert.equal(typeof constants.zlib.Z_OK, 'number');
assert.equal(typeof constants.crypto, 'object');
console.log('process constants binding ok');
",
        )],
        capabilities: &["assert", "fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::util-aborted",
        directory: "util-aborted",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import { aborted } from 'node:util';

const controller = new AbortController();
const pending = aborted(controller.signal, {});
assert.ok(pending instanceof Promise);
controller.abort();
const event = await pending;
assert.equal(event.type, 'abort');

const alreadyAborted = new AbortController();
alreadyAborted.abort();
assert.equal(await aborted(alreadyAborted.signal, {}), undefined);
assert.throws(() => aborted(controller.signal), {
  name: 'TypeError',
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => aborted(controller.signal, 1), {
  name: 'TypeError',
  code: 'ERR_INVALID_ARG_TYPE',
});
console.log('util aborted ok');
",
        )],
        capabilities: &["assert", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::timers-promises-scheduler",
        directory: "timers-promises-scheduler",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import { scheduler } from 'node:timers/promises';
assert.equal(typeof scheduler.wait, 'function');
assert.equal(typeof scheduler.yield, 'function');
await scheduler.wait(1);
await scheduler.yield();
console.log('timers promises scheduler ok');
",
        )],
        capabilities: &["assert", "timers"],
        error: None,
    },
    PackedTest {
        name: "packed::perf-hooks-histogram",
        directory: "perf-hooks-histogram",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import {
  createHistogram,
  performance,
  timerify,
} from 'node:perf_hooks';
const histogram = createHistogram();
histogram.record(1000);
histogram.record(3000);
assert.equal(histogram.count, 2);
assert.equal(histogram.min, 1000);
assert.equal(histogram.max, 3000);
assert.equal(histogram.mean, 2000);
assert.equal(histogram.percentile(50), 1000);
assert.equal(histogram.percentiles.get(100), 3000);
const copy = createHistogram();
copy.record(1000);
histogram.subtract(copy);
assert.equal(histogram.count, 1);
assert.equal(histogram.max, 3000);
histogram.reset();
assert.equal(histogram.count, 0);
const timed = createHistogram();
function sum(left, right) {
  return left + right;
}
const add = timerify(sum, { histogram: timed });
assert.equal(add(2, 3), 5);
assert.equal(add.name, 'timerified sum');
assert.equal(timed.count, 1);
assert.equal(typeof performance.timerify, 'function');
assert.equal(typeof performance.now(), 'number');
console.log('perf hooks histogram ok');
",
        )],
        capabilities: &["assert", "perf_hooks"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-undici-omitted",
        directory: "process-versions-undici-omitted",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
// The packed test template has every capability compiled in; remove the fetch
// builtin from the capability list to model a template built without fetch.
const modules = globalThis.__thinpack_builtin_modules;
const index = modules.indexOf('node:thinpack/internal/undici');
assert.notEqual(index, -1);
modules.splice(index, 1);
assert.equal(process.versions.undici, undefined);
assert.equal(Object.hasOwn(process.versions, 'undici'), false);
assert.equal(process.versions.modules, '147');
assert.equal(process.versions.napi, '10');
assert.equal(process.versions.uv, '1.52.1');
assert.equal(process.versions.v8, '14.6.202.34-node.40');
console.log('undici version omitted ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-undici-present",
        directory: "process-versions-undici-present",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const expected = {
  node: '26.13.1',
  thinpack: '0.8.8',
  acorn: '8.19.0',
  ada: '4.0.0',
  amaro: '1.1.11',
  ares: '1.34.9',
  brotli: '1.2.1',
  cldr: '48.0',
  icu: '78.3',
  libffi: '3.8.0',
  lief: '1.0.0',
  llhttp: '9.4.4',
  merve: '1.2.2',
  modules: '147',
  napi: '10',
  nbytes: '0.1.4',
  ncrypto: '0.0.1',
  nghttp2: '1.70.0',
  nghttp3: '',
  ngtcp2: '',
  openssl: '3.5.9',
  simdjson: '5.0.3',
  simdutf: '7.7.0',
  sqlite: '3.54.1',
  tz: '2026e',
  undici: '8.12.4',
  unicode: '17.0',
  uv: '1.52.1',
  uvwasi: '0.0.23',
  v8: '14.6.202.34-node.40',
  zlib: '1.3.2.1-motley-456ae73',
  zstd: '1.5.7',
};
for (const [name, value] of Object.entries(expected)) {
  assert.equal(process.versions[name], value, name);
}
console.log('undici version present ok');
",
        )],
        capabilities: &["assert", "fetch"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-openssl-omitted",
        directory: "process-versions-openssl-omitted",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
// Model a template compiled without the crypto capability.
const modules = globalThis.__thinpack_builtin_modules;
const index = modules.indexOf('node:crypto');
assert.notEqual(index, -1);
modules.splice(index, 1);
assert.equal(process.versions.openssl, undefined);
assert.equal(process.versions.ncrypto, undefined);
assert.equal(Object.hasOwn(process.versions, 'openssl'), false);
assert.equal(Object.hasOwn(process.versions, 'ncrypto'), false);
// Capability-independent fields stay available.
assert.equal(process.versions.modules, '147');
assert.equal(process.versions.napi, '10');
assert.equal(process.versions.uv, '1.52.1');
assert.equal(process.versions.icu, '78.3');
console.log('openssl version omitted ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-optional-libs-omitted",
        directory: "process-versions-optional-libs-omitted",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const modules = globalThis.__thinpack_builtin_modules;
for (const builtin of [
  'node:crypto',
  'node:ffi',
  'node:sqlite',
  'node:thinpack/internal/undici',
]) {
  const index = modules.indexOf(builtin);
  assert.notEqual(index, -1, builtin);
  modules.splice(index, 1);
}
for (const name of ['openssl', 'ncrypto', 'libffi', 'sqlite', 'undici']) {
  assert.equal(process.versions[name], undefined, name);
  assert.equal(Object.hasOwn(process.versions, name), false, name);
}
assert.equal(process.versions.modules, '147');
assert.equal(process.versions.napi, '10');
assert.equal(process.versions.uv, '1.52.1');
assert.equal(process.versions.zlib, '1.3.2.1-motley-456ae73');
console.log('optional library versions omitted ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-node-gyp-build-discovery",
        directory: "process-versions-node-gyp-build-discovery",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
// Compute the target tags node-gyp-build@4 derives from process.versions and
// select the matching N-API prebuild filename for usb@2.19.2.
const abi = process.versions.modules;
const uv = (process.versions.uv || '').split('.')[0];
const platform = process.platform;
const arch = process.arch;
const libc = process.env.LIBC || 'glibc';
const target = [
  'platform=' + platform,
  'arch=' + arch,
  'runtime=node',
  'abi=' + abi,
  'uv=' + uv,
  'libc=' + libc,
  'node=' + process.versions.node,
].join(' ');
assert.match(target, /(?:^| )abi=147(?: |$)/);
assert.match(target, /(?:^| )uv=1(?: |$)/);
assert.doesNotMatch(target, /undefined/);
const parseTags = (file) => {
  const parts = file.split('.');
  if (parts.pop() !== 'node') return null;
  const tags = { file, specificity: 0 };
  for (const tag of parts) {
    if (tag === 'node' || tag === 'electron' || tag === 'node-webkit') tags.runtime = tag;
    else if (tag === 'napi') tags.napi = true;
    else if (tag.slice(0, 3) === 'abi') tags.abi = tag.slice(3);
    else if (tag.slice(0, 2) === 'uv') tags.uv = tag.slice(2);
    else if (tag.slice(0, 4) === 'armv') tags.armv = tag.slice(4);
    else if (tag === 'glibc' || tag === 'musl') tags.libc = tag;
    else continue;
    tags.specificity++;
  }
  return tags;
};
const matches = (tags) => {
  if (tags.runtime && tags.runtime !== 'node' && !(tags.runtime === 'node' && tags.napi)) {
    return false;
  }
  if (tags.abi && tags.abi !== abi && !tags.napi) return false;
  if (tags.uv && tags.uv !== uv) return false;
  if (tags.libc && tags.libc !== libc) return false;
  return true;
};
const files = ['node.napi.glibc.node', 'node.napi.musl.node'];
const winner = files
  .map(parseTags)
  .filter((tags) => tags !== null && matches(tags))
  .sort((left, right) => right.specificity - left.specificity)[0];
assert.equal(
  winner && winner.file,
  libc === 'musl' ? 'node.napi.musl.node' : 'node.napi.glibc.node',
  target,
);
console.log('node-gyp-build discovery ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-memory-usage",
        directory: "process-memory-usage",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const before = process.memoryUsage();
for (const key of ['rss', 'heapTotal', 'heapUsed', 'external', 'arrayBuffers']) {
  assert.equal(typeof before[key], 'number', key);
  assert.ok(Number.isFinite(before[key]) && before[key] >= 0, key);
}
assert.ok(before.rss > 0);
assert.ok(before.heapTotal > 0);
assert.ok(before.heapUsed > 0);
assert.ok(process.memoryUsage.rss() > 0);
const arrayBuffer = new ArrayBuffer(1024 * 1024);
const typed = new Uint8Array(1024 * 1024);
const buffer = Buffer.alloc(1024 * 1024);
const after = process.memoryUsage();
assert.ok(after.arrayBuffers - before.arrayBuffers >= 3 * 1024 * 1024);
assert.ok(after.external - before.external >= 3 * 1024 * 1024);
assert.ok(after.heapUsed >= before.heapUsed);
const shared = new SharedArrayBuffer(1024 * 1024);
const withShared = process.memoryUsage();
assert.ok(withShared.arrayBuffers - after.arrayBuffers >= 1024 * 1024);
assert.equal(withShared.external, after.external);
assert.ok(arrayBuffer.byteLength === 1024 * 1024 && typed.length === 1024 * 1024 &&
  buffer.length === 1024 * 1024 && shared.byteLength === 1024 * 1024);
console.log('memory usage ok');
",
        )],
        capabilities: &["assert", "buffer"],
        error: None,
    },
    PackedTest {
        name: "packed::v8-heap-statistics",
        directory: "v8-heap-statistics",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const v8 = require('node:v8');
const stats = v8.getHeapStatistics();
assert.deepEqual(Object.keys(stats), [
  'total_heap_size',
  'total_heap_size_executable',
  'total_physical_size',
  'total_available_size',
  'used_heap_size',
  'heap_size_limit',
  'malloced_memory',
  'peak_malloced_memory',
  'does_zap_garbage',
  'number_of_native_contexts',
  'number_of_detached_contexts',
  'total_global_handles_size',
  'used_global_handles_size',
  'external_memory',
  'total_allocated_bytes',
]);
for (const value of Object.values(stats)) {
  assert.equal(typeof value, 'number');
  assert.ok(Number.isFinite(value) && value >= 0);
}
assert.ok(stats.total_heap_size > 0);
assert.ok(stats.used_heap_size > 0);
assert.ok(stats.heap_size_limit > 0);
assert.ok(stats.heap_size_limit >= stats.used_heap_size);
assert.ok(stats.total_available_size >= 0);
assert.equal(stats.external_memory, process.memoryUsage().external);
console.log('v8 heap statistics ok');
",
        )],
        capabilities: &["assert", "v8"],
        error: None,
    },
    PackedTest {
        name: "packed::os-process-priority",
        directory: "os-process-priority",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const os = require('node:os');
assert.deepEqual(os.constants.priority, {
  PRIORITY_LOW: 19,
  PRIORITY_BELOW_NORMAL: 10,
  PRIORITY_NORMAL: 0,
  PRIORITY_ABOVE_NORMAL: -7,
  PRIORITY_HIGH: -14,
  PRIORITY_HIGHEST: -20,
});
const { PRIORITY_LOW } = os.constants.priority;
const current = os.getPriority();
assert.ok(Number.isInteger(current) && current >= -20 && current <= 19);
assert.equal(os.getPriority(process.pid), current);
assert.throws(() => os.getPriority(null), {
  name: 'TypeError',
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => os.getPriority(3.14), {
  name: 'RangeError',
  code: 'ERR_OUT_OF_RANGE',
});
assert.throws(() => os.setPriority(0, 'foo'), {
  name: 'TypeError',
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => os.setPriority(0, 20), {
  name: 'RangeError',
  code: 'ERR_OUT_OF_RANGE',
});
assert.throws(() => os.setPriority(0, -21), {
  name: 'RangeError',
  code: 'ERR_OUT_OF_RANGE',
});
try {
  os.getPriority(-1);
  assert.fail('expected getPriority(-1) to throw');
} catch (error) {
  assert.equal(error.name, 'SystemError');
  assert.equal(error.code, 'ERR_SYSTEM_ERROR');
  assert.equal(error.syscall, 'uv_os_getpriority');
  assert.match(error.message, /A system error occurred: uv_os_getpriority returned /);
}
os.setPriority(PRIORITY_LOW);
assert.equal(os.getPriority(), PRIORITY_LOW);
os.setPriority(process.pid, PRIORITY_LOW);
assert.equal(os.getPriority(process.pid), PRIORITY_LOW);
console.log('os priority ok');
",
        )],
        capabilities: &["assert", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::domain-async",
        directory: "domain-async",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const domain = require('node:domain');
const d = domain.create();
const errors = [];
let timerSawDomain = false;
let promiseSawDomain = false;
let asyncSawDomain = false;
d.on('error', (error) => {
  errors.push(error.message);
  assert.equal(error.domain, d);
  assert.equal(error.domainThrown, true);
  assert.equal(process.domain, null);
});
d.run(() => {
  setTimeout(() => {
    timerSawDomain = process.domain === d;
    throw new Error('timer boom');
  }, 1);
});
d.run(() => {
  Promise.resolve().then(() => {
    promiseSawDomain = process.domain === d;
    throw new Error('promise boom');
  });
});
d.run(() => {
  Promise.reject(new Error('rejection boom'));
});
d.run(async () => {
  await new Promise((resolve) => setTimeout(resolve, 5));
  asyncSawDomain = process.domain === d;
  throw new Error('async boom');
});
setTimeout(() => {
  assert.equal(timerSawDomain, true);
  assert.equal(promiseSawDomain, true);
  assert.equal(asyncSawDomain, true);
  assert.ok(errors.includes('timer boom'));
  assert.ok(errors.includes('promise boom'));
  assert.ok(errors.includes('rejection boom'));
  assert.ok(errors.includes('async boom'));
  assert.equal(process.domain, null);
  console.log('domain async ok');
}, 60);
",
        )],
        capabilities: &["assert", "domain"],
        error: None,
    },
    PackedTest {
        name: "packed::async-hooks-destroy-deferred",
        directory: "async-hooks-destroy-deferred",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const { AsyncResource, createHook } = require('node:async_hooks');
const order = [];
let sync = true;
let resourceDestroyed = false;
let timerDestroyed = false;
const timerIds = new WeakMap();
let resource;
const hook = createHook({
  init(asyncId, type, _triggerAsyncId, handle) {
    if (type === 'Timeout') timerIds.set(handle, asyncId);
  },
  destroy(asyncId) {
    if (resource !== undefined && asyncId === resource.asyncId()) {
      assert.equal(sync, false);
      resourceDestroyed = true;
      order.push('resource');
    }
    if (asyncId === timerIds.get(timer)) {
      assert.equal(sync, false);
      timerDestroyed = true;
      order.push('timer');
    }
  },
}).enable();
const timer = setTimeout(() => {}, 1000);
const timerId = timerIds.get(timer);
assert.equal(typeof timerId, 'number');
resource = new AsyncResource('DeferredDestroy');
resource.emitDestroy();
clearTimeout(timer);
assert.equal(resourceDestroyed, false);
assert.equal(timerDestroyed, false);
sync = false;
queueMicrotask(() => order.push('microtask'));
Promise.resolve().then(() => order.push('promise'));
setImmediate(() => {
  assert.equal(resourceDestroyed, true);
  assert.equal(timerDestroyed, true);
  assert.ok(order.indexOf('microtask') < order.indexOf('resource'));
  assert.ok(order.indexOf('promise') < order.indexOf('resource'));
  assert.ok(order.includes('timer'));
  hook.disable();
  console.log('async hooks destroy deferred ok');
});
",
        )],
        capabilities: &["assert", "async_hooks"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-cipher-streaming",
        directory: "crypto-cipher-streaming",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const { Readable, Writable, pipeline } = require('node:stream');
const { promisify } = require('node:util');
const pipelineAsync = promisify(pipeline);

function collect(stream) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    stream.on('data', (chunk) => chunks.push(Buffer.from(chunk)));
    stream.on('error', reject);
    stream.on('end', () => resolve(Buffer.concat(chunks)));
  });
}

const tick = () => new Promise((resolve) => setImmediate(resolve));

(async () => {
  const key = Buffer.alloc(16, 0x11);
  const iv = Buffer.alloc(16, 0x22);
  const plaintext = Buffer.from(
    Array.from({ length: 101 }, (_, index) => (index * 31) & 0xff),
  );

  // CBC encryption flushes complete blocks from update() and pads in final().
  const oneShot = crypto.createCipheriv('aes-128-cbc', key, iv);
  const expected = Buffer.concat([oneShot.update(plaintext), oneShot.final()]);
  const cipher = crypto.createCipheriv('aes-128-cbc', key, iv);
  assert.equal(cipher.update(plaintext.subarray(0, 5)).length, 0);
  const second = cipher.update(plaintext.subarray(5, 25));
  assert.equal(second.length, 16);
  assert.equal(cipher.update(Buffer.alloc(0)).length, 0);
  const remainder = Buffer.concat([
    second,
    cipher.update(plaintext.subarray(25)),
    cipher.final(),
  ]);
  assert.ok(remainder.equals(expected));

  // CBC decryption holds the last complete block for unpadding.
  const short = Buffer.alloc(22, 7);
  const shortCipher = crypto.createCipheriv('aes-128-cbc', key, iv);
  const shortCiphertext = Buffer.concat([shortCipher.update(short), shortCipher.final()]);
  assert.equal(shortCiphertext.length, 32);
  const decipher = crypto.createDecipheriv('aes-128-cbc', key, iv);
  assert.equal(decipher.update(shortCiphertext.subarray(0, 16)).length, 0);
  const decryptedFirst = decipher.update(shortCiphertext.subarray(16));
  assert.equal(decryptedFirst.length, 16);
  const decryptedLast = decipher.final();
  assert.equal(decryptedLast.length, 6);
  assert.ok(Buffer.concat([decryptedFirst, decryptedLast]).equals(short));

  // Disabled padding emits aligned blocks immediately and rejects leftovers.
  const aligned = Buffer.alloc(32, 9);
  const noPadEnc = crypto.createCipheriv('aes-128-cbc', key, iv);
  noPadEnc.setAutoPadding(false);
  const alignedFirst = noPadEnc.update(aligned.subarray(0, 17));
  assert.equal(alignedFirst.length, 16);
  const alignedRest = Buffer.concat([
    alignedFirst,
    noPadEnc.update(aligned.subarray(17)),
    noPadEnc.final(),
  ]);
  assert.equal(alignedRest.length, 32);
  const noPadDec = crypto.createDecipheriv('aes-128-cbc', key, iv);
  noPadDec.setAutoPadding(false);
  const noPadPlain = Buffer.concat([
    noPadDec.update(alignedRest.subarray(0, 16)),
    noPadDec.update(alignedRest.subarray(16)),
    noPadDec.final(),
  ]);
  assert.ok(noPadPlain.equals(aligned));
  const badNoPad = crypto.createDecipheriv('aes-128-cbc', key, iv);
  badNoPad.setAutoPadding(false);
  badNoPad.update(alignedRest.subarray(0, 31));
  assert.throws(() => badNoPad.final(), { code: 'ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH' });

  // CTR is a stream cipher and emits output for every update().
  const ctr = crypto.createCipheriv('aes-128-ctr', key, iv);
  assert.equal(ctr.update(plaintext.subarray(0, 5)).length, 5);
  assert.equal(ctr.update(plaintext.subarray(5, 25)).length, 20);
  const ctrCiphertext = Buffer.concat([
    ctr.update(plaintext.subarray(25)),
    ctr.final(),
  ]);
  const ctrFull = crypto.createCipheriv('aes-128-ctr', key, iv);
  const ctrExpected = Buffer.concat([ctrFull.update(plaintext), ctrFull.final()]);
  assert.equal(ctrCiphertext.length, 101 - 25);
  assert.equal(ctrExpected.length, 101);

  // GCM streams ciphertext per update and authenticates at final().
  const gcmKey = Buffer.alloc(16, 0x33);
  const gcmIv = Buffer.alloc(12, 0x44);
  const gcm = crypto.createCipheriv('aes-128-gcm', gcmKey, gcmIv);
  gcm.setAAD(Buffer.from('header'));
  const gcmPart1 = gcm.update(plaintext.subarray(0, 37));
  const gcmPart2 = gcm.update(plaintext.subarray(37));
  assert.equal(gcmPart1.length, 37);
  assert.equal(gcmPart2.length, plaintext.length - 37);
  assert.equal(gcm.final().length, 0);
  const tag = gcm.getAuthTag();
  assert.equal(tag.length, 16);
  const gcmOne = crypto.createCipheriv('aes-128-gcm', gcmKey, gcmIv);
  gcmOne.setAAD(Buffer.from('header'));
  const gcmExpected = Buffer.concat([gcmOne.update(plaintext), gcmOne.final()]);
  assert.ok(gcmExpected.equals(Buffer.concat([gcmPart1, gcmPart2])));
  assert.ok(gcmOne.getAuthTag().equals(tag));

  const gcmDec = crypto.createDecipheriv('aes-128-gcm', gcmKey, gcmIv);
  gcmDec.setAAD(Buffer.from('header'));
  const gcmDecPart = gcmDec.update(Buffer.concat([gcmPart1, gcmPart2]));
  assert.ok(gcmDecPart.equals(plaintext));
  gcmDec.setAuthTag(tag);
  assert.equal(gcmDec.final().length, 0);

  const gcmDec2 = crypto.createDecipheriv('aes-128-gcm', gcmKey, gcmIv);
  gcmDec2.setAAD(Buffer.from('header'));
  gcmDec2.setAuthTag(tag);
  const gcmDecOut = Buffer.concat([
    gcmDec2.update(gcmPart1),
    gcmDec2.update(gcmPart2),
  ]);
  assert.ok(gcmDecOut.equals(plaintext));
  assert.equal(gcmDec2.final().length, 0);

  const tamperedTag = Buffer.from(tag);
  tamperedTag[0] ^= 1;
  const badGcm = crypto.createDecipheriv('aes-128-gcm', gcmKey, gcmIv);
  badGcm.setAAD(Buffer.from('header'));
  badGcm.update(Buffer.concat([gcmPart1, gcmPart2]));
  badGcm.setAuthTag(tamperedTag);
  assert.throws(() => badGcm.final(), { code: 'ERR_CRYPTO_INVALID_AUTH_TAG' });

  const missingTag = crypto.createDecipheriv('aes-128-gcm', gcmKey, gcmIv);
  missingTag.setAAD(Buffer.from('header'));
  missingTag.update(Buffer.concat([gcmPart1, gcmPart2]));
  assert.throws(() => missingTag.final(), { code: 'ERR_CRYPTO_INVALID_AUTH_TAG' });

  // State errors and padding failures.
  let finalized = crypto.createCipheriv('aes-128-cbc', key, iv);
  finalized.update(Buffer.alloc(16));
  finalized.final();
  assert.throws(() => finalized.update(Buffer.alloc(1)), /Trying to add data in unsupported state/);
  assert.throws(() => finalized.final(), { code: 'ERR_CRYPTO_INVALID_STATE' });
  assert.throws(() => finalized.getAuthTag(), { code: 'ERR_CRYPTO_INVALID_STATE' });

  const wrongPadding = Buffer.from(shortCiphertext);
  wrongPadding[wrongPadding.length - 1] ^= 1;
  const badPadding = crypto.createDecipheriv('aes-128-cbc', key, iv);
  badPadding.update(wrongPadding);
  assert.throws(() => badPadding.final());

  // Transform streams encrypt/decrypt incrementally with empty writes.
  const streamPlain = Buffer.alloc(128 * 1024);
  for (let index = 0; index < streamPlain.length; index += 1) streamPlain[index] = index & 0xff;
  const encryptStream = crypto.createCipheriv('aes-256-ctr', Buffer.alloc(32, 5), iv);
  const encryptOutput = collect(encryptStream);
  encryptStream.write(streamPlain.subarray(0, 32 * 1024));
  await tick();
  assert.ok(encryptStream.readableLength > 0 || encryptStream.readableFlowing);
  encryptStream.write(Buffer.alloc(0));
  for (let offset = 32 * 1024; offset < streamPlain.length; offset += 4096) {
    encryptStream.write(streamPlain.subarray(offset, offset + 4096));
  }
  encryptStream.end();
  const encrypted = await encryptOutput;
  assert.equal(encrypted.length, streamPlain.length);

  const decryptStream = crypto.createDecipheriv('aes-256-ctr', Buffer.alloc(32, 5), iv);
  const decryptOutput = collect(decryptStream);
  decryptStream.write(encrypted.subarray(0, 1000));
  await tick();
  decryptStream.write(Buffer.alloc(0));
  for (let offset = 1000; offset < encrypted.length; offset += 2048) {
    decryptStream.write(encrypted.subarray(offset, offset + 2048));
  }
  decryptStream.end();
  const decrypted = await decryptOutput;
  assert.ok(decrypted.equals(streamPlain));

  // Empty plaintext through CBC encrypts and decrypts as one padding block.
  const emptyEnc = crypto.createCipheriv('aes-128-cbc', key, iv);
  const emptyEncOut = collect(emptyEnc);
  emptyEnc.write(Buffer.alloc(0));
  emptyEnc.end();
  const paddingBlock = await emptyEncOut;
  assert.equal(paddingBlock.length, 16);
  const emptyDec = crypto.createDecipheriv('aes-128-cbc', key, iv);
  const emptyDecOut = collect(emptyDec);
  emptyDec.end(paddingBlock);
  assert.equal((await emptyDecOut).length, 0);

  // Large gzip-style streaming pipeline over cipher streams preserves data.
  const large = Buffer.alloc(512 * 1024);
  for (let index = 0; index < large.length; index += 1) large[index] = (index * 17) & 0xff;
  const chunks = [];
  for (let offset = 0; offset < large.length; offset += 8192) {
    chunks.push(large.subarray(offset, offset + 8192));
  }
  const encryptedLarge = await new Promise((resolve, reject) => {
    const out = [];
    const source = Readable.from(chunks);
    const c = crypto.createCipheriv('aes-256-gcm', Buffer.alloc(32, 9), gcmIv);
    c.on('data', (chunk) => out.push(Buffer.from(chunk)));
    c.on('error', reject);
    c.on('end', () => resolve({ body: Buffer.concat(out), tag: c.getAuthTag() }));
    source.pipe(c);
  });
  assert.equal(encryptedLarge.body.length, large.length);
  const decryptedLarge = await new Promise((resolve, reject) => {
    const out = [];
    const d = crypto.createDecipheriv('aes-256-gcm', Buffer.alloc(32, 9), gcmIv);
    d.setAuthTag(encryptedLarge.tag);
    d.on('data', (chunk) => out.push(Buffer.from(chunk)));
    d.on('error', reject);
    d.on('end', () => resolve(Buffer.concat(out)));
    Readable.from([
      encryptedLarge.body.subarray(0, 10000),
      encryptedLarge.body.subarray(10000),
    ]).pipe(d);
  });
  assert.ok(decryptedLarge.equals(large));

  // Stream final errors are surfaced on the error event.
  const authError = await new Promise((resolve) => {
    const d = crypto.createDecipheriv('aes-128-gcm', gcmKey, gcmIv);
    d.setAAD(Buffer.from('header'));
    d.on('error', (error) => resolve(error));
    d.end(Buffer.concat([gcmPart1, gcmPart2]));
  });
  assert.equal(authError.code, 'ERR_CRYPTO_INVALID_AUTH_TAG');

  console.log('crypto cipher streaming ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "crypto", "stream", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::crypto-format-support",
        directory: "crypto-format-support",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');

const PSS_PRIVATE_PEM = `-----BEGIN PRIVATE KEY-----
MIICpgIBADA8BgkqhkiG9w0BAQowL6APMA0GCWCGSAFlAwQCAgUAoRwwGgYJKoZI
hvcNAQEIMA0GCWCGSAFlAwQCAgUABIICYTCCAl0CAQACgYEAzfIKAVjsji8/qQ4i
Rgce99sgFK4b3aGQUiCBVVr6HPqmqJndl2zSqlRc4fgqEGPNmFe2mt2/hwcl7iOs
ahGyZ4kRnDRKzBO2rE3OvbJLrBPJCr6Y3+NMAvkYBIhaTZ2ZvtmK0UGvB3mVMdom
7G73sLcsd3WhbsugAkWHGKm/RfMCAwEAAQKBgDpJ+CT7ezCfFOCPXIn/d/dk8MaJ
pN9s3AEyrAhxkHrlQohTzFEQfuuwpv1aFOXAqa8lnExm2M+p6UVmmWUIDzsWoAxb
7/vPp8WyspjBgnv+p7Q/U2TdRsuWrmaQL1icHhiQOkj8tz6ZTEROJ+5FKtW+aoLC
Ka/uMsT0pTaLleOBAkEA6x37g8cpb/7FJqSUG0AJSQVn3h/oUfOANcaOgnBJeAXv
QokYRPa+Qn9fM4WPHw0nbsXlFQqcAJFfHq6eXqIQwQJBAOA8wsrs1QhyJXkc1oTE
7MroCBTMUv3z5rueA2xHjOItDQriZ49CObj/osg/O0NXfBzoyNPvIvPfKKVVAQnC
T7MCQAacoj0Tdbvbi0nJ6QxXIau3BjO96/eaBGn+unU6mSZR7GePmWofEjymflPh
lqPF5+z6jbWoxbhSXj1rpbJ9lkECQQCbVnw6x0Xsy+ZZuDiDUUgYaBTxE3qKomO8
pQIKCKb4J+1ZFO5Yt6/1EGJcBjGvvPMls70r1AWKm5U0s2Y8tHcxAkEAn8OmBZ76
JoB9Lyd8N8dYQFmTYpOmsTK/CmjUzoNdkGNm0ztNaYUeo72UIbriJIRsikk8E+UB
o9BkCJ9Muv2PHw==
-----END PRIVATE KEY-----
`;
const PSS_PUBLIC_PEM = `-----BEGIN PUBLIC KEY-----
MIHOMDwGCSqGSIb3DQEBCjAvoA8wDQYJYIZIAWUDBAICBQChHDAaBgkqhkiG9w0B
AQgwDQYJYIZIAWUDBAICBQADgY0AMIGJAoGBAM3yCgFY7I4vP6kOIkYHHvfbIBSu
G92hkFIggVVa+hz6pqiZ3Zds0qpUXOH4KhBjzZhXtprdv4cHJe4jrGoRsmeJEZw0
SswTtqxNzr2yS6wTyQq+mN/jTAL5GASIWk2dmb7ZitFBrwd5lTHaJuxu97C3LHd1
oW7LoAJFhxipv0XzAgMBAAE=
-----END PUBLIC KEY-----
`;
const pssPrivate = crypto.createPrivateKey(PSS_PRIVATE_PEM);
assert.equal(pssPrivate.asymmetricKeyType, 'rsa-pss');
assert.deepEqual(pssPrivate.asymmetricKeyDetails, {
  modulusLength: 1024,
  publicExponent: 65537n,
  hashAlgorithm: 'sha384',
  mgf1HashAlgorithm: 'sha384',
  saltLength: 20,
});
assert.equal(pssPrivate.export({ format: 'pem', type: 'pkcs8' }), PSS_PRIVATE_PEM);
const pssPublic = crypto.createPublicKey(PSS_PUBLIC_PEM);
assert.equal(pssPublic.asymmetricKeyType, 'rsa-pss');
assert.deepEqual(pssPublic.asymmetricKeyDetails, {
  modulusLength: 1024,
  publicExponent: 65537n,
  hashAlgorithm: 'sha384',
  mgf1HashAlgorithm: 'sha384',
  saltLength: 20,
});
assert.equal(pssPublic.export({ format: 'pem', type: 'spki' }), PSS_PUBLIC_PEM);
const pssPrivateDer = pssPrivate.export({ format: 'der', type: 'pkcs8' });
const pssPublicDer = pssPublic.export({ format: 'der', type: 'spki' });
assert.ok(pssPrivateDer.includes(Buffer.from('06092a864886f70d01010a', 'hex')));
assert.ok(pssPublicDer.includes(Buffer.from('06092a864886f70d01010a', 'hex')));
assert.ok(crypto.createPrivateKey({
  key: pssPrivateDer, format: 'der', type: 'pkcs8',
}).export({ format: 'der', type: 'pkcs8' }).equals(pssPrivateDer));
assert.ok(crypto.createPublicKey({
  key: pssPublicDer, format: 'der', type: 'spki',
}).export({ format: 'der', type: 'spki' }).equals(pssPublicDer));
const pssData = Buffer.from('preserve rsa pss parameters');
const generatedPss = crypto.generateKeyPairSync('rsa-pss', { modulusLength: 2048 });
assert.deepEqual(generatedPss.privateKey.asymmetricKeyDetails, {
  modulusLength: 2048,
  publicExponent: 65537n,
});
for (const type of ['pkcs8', 'spki']) {
  const key = type === 'pkcs8' ? generatedPss.privateKey : generatedPss.publicKey;
  const der = key.export({ format: 'der', type });
  assert.ok(der.includes(Buffer.from('06092a864886f70d01010a', 'hex')));
  const imported = type === 'pkcs8'
    ? crypto.createPrivateKey({ key: der, format: 'der', type: 'pkcs8' })
    : crypto.createPublicKey({ key: der, format: 'der', type: 'spki' });
  assert.equal(imported.asymmetricKeyType, 'rsa-pss');
  assert.ok(imported.export({ format: 'der', type }).equals(der));
}
const generatedPssSig = crypto.sign('sha256', pssData, generatedPss.privateKey);
assert.equal(crypto.verify('sha256', pssData, generatedPss.publicKey, generatedPssSig), true);

const ENCRYPTED_RSA_PKCS1 = `-----BEGIN RSA PRIVATE KEY-----
Proc-Type: 4,ENCRYPTED
DEK-Info: AES-256-CBC,836C05783564529CFFA5F957CD1F45AE

O1jip6KhfHYZ6y50mdwTsbQsQ+2ePBAETj/c5LvrhoyOmtI75IQuYBbw5IXLi5rS
CDagejO70oUIaOxW4OoozldxyO3QnS2m1QEzJB6RWIGY6qEXc8NgN032+DROcn6j
Uj20pF7Oe/zyT33wMR+yJdVM8PkoPwBrnslCFPLUGJpwakzCQfCW8EgX3J90C2ZN
xY+i+M3ODyNqRj25XK8Jy5xOUdU0/KWv7661fv+tiB4uNYqVGNjyOjWEEidVL9cn
5uSUiIF7+DY7tV97LMOI4Wn3R8gHcNLOEm/R1cdnQwNnmhM+vAbzPKUMJJj22Tq0
FTr/wJvhDNVYVZECSxVw9uPtIVuSqIvn8rIrQfzcbZxVbgS147AdBBIJhA2XEUpM
T54nAU913JrrzOyl0Nv5rhnbIlahe4yce0rm8/YSVbWICZpEI2Y03nj5GzpKhuJy
2BoX1++JuytYxFGjKyy4XBOmURbAAT+TJohSM/P9e8apZLLe5D67EKlm/J33tM5f
rfZP+ziwHUCVM5slSuusDp5eUHrKxAkkFB/jl3ijBWb9xvwuoN/gHGRJHFbkFuWF
1quI60mSxOiU4oPP2oViGDLlmhiCab5PlNKdNkcamsiw/Y1YIutwqr+qaGiBHtb5
2tJR3QLEWd+Vh4CfnUzcAYuqWpgK3wliSwcqXFY2E+RwpZlnd7GMvaKXRDgO33LZ
7AgIPBaqHJCJuGLX3jSI2Z/lTZ92i62066vsN0Yfrm38qdSdEgChYJdAH87z7/9C
/+CFLgn3V1lUFa2RmkWlnWHb3kR+wNMqgs8CeygcG9o=
-----END RSA PRIVATE KEY-----
`;
const ENCRYPTED_EC_SEC1 = `-----BEGIN EC PRIVATE KEY-----
Proc-Type: 4,ENCRYPTED
DEK-Info: AES-128-CBC,9914C60D8C9B5ACBB5DFB9FFE0F4D0F4

hjYfDpk5BbZ7I89RTxjPCrzajdZF8ipETcUxPaPAHow1JAHM5ZSITZInfzVjJe2R
TLTds8rFigh4ltvZuPGNuKnlVhAU/91WLitN2XJEkw8zuOIjzx+0W+Urz5AixDmp
yNriv/iTBasR4dTW1TGCSCDcLgn2xb+W6vbJqZI6Tc0=
-----END EC PRIVATE KEY-----
`;
const legacyRsa = crypto.createPrivateKey({ key: ENCRYPTED_RSA_PKCS1, format: 'pem', passphrase: 'secret' });
assert.equal(legacyRsa.asymmetricKeyType, 'rsa');
assert.equal(legacyRsa.asymmetricKeyDetails.modulusLength, 1024);
assert.throws(() => crypto.createPrivateKey({
  key: ENCRYPTED_RSA_PKCS1, format: 'pem', passphrase: 'wrong',
}));
const legacyEc = crypto.createPrivateKey({ key: ENCRYPTED_EC_SEC1, format: 'pem', passphrase: 'secret' });
assert.equal(legacyEc.asymmetricKeyType, 'ec');
assert.equal(legacyEc.asymmetricKeyDetails.namedCurve, 'prime256v1');
assert.throws(() => crypto.createPrivateKey({
  key: ENCRYPTED_EC_SEC1, format: 'pem', passphrase: 'wrong',
}));

const rsaPair = crypto.generateKeyPairSync('rsa', { modulusLength: 1024 });
const rsaPkcs8 = rsaPair.privateKey.export({ format: 'der', type: 'pkcs8' });
for (const [cipherName, type, key, label] of [
  ['aes-128-cbc', 'pkcs1', rsaPair.privateKey, 'RSA PRIVATE KEY'],
  ['aes-192-cbc', 'pkcs1', rsaPair.privateKey, 'RSA PRIVATE KEY'],
  ['aes-256-cbc', 'pkcs1', rsaPair.privateKey, 'RSA PRIVATE KEY'],
]) {
  const pem = key.export({ format: 'pem', type, cipher: cipherName, passphrase: 'pass' });
  assert.ok(pem.startsWith(`-----BEGIN ${label}-----\n`));
  assert.ok(pem.includes('Proc-Type: 4,ENCRYPTED'));
  assert.ok(pem.includes(`DEK-Info: ${cipherName.toUpperCase()},`));
  const roundTrip = crypto.createPrivateKey({ key: pem, format: 'pem', passphrase: 'pass' });
  assert.ok(roundTrip.export({ format: 'der', type: 'pkcs8' }).equals(rsaPkcs8));
  assert.throws(() => crypto.createPrivateKey({ key: pem, format: 'pem', passphrase: 'nope' }));
}
assert.throws(() => rsaPair.privateKey.export({
  format: 'pem', type: 'pkcs1', cipher: 'aes-256-ctr', passphrase: 'pass',
}), { code: 'ERR_CRYPTO_UNKNOWN_CIPHER' });

const ecPair = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
const ecPkcs8 = ecPair.privateKey.export({ format: 'der', type: 'pkcs8' });
const encryptedSec1 = ecPair.privateKey.export({
  format: 'pem', type: 'sec1', cipher: 'aes-256-cbc', passphrase: 'pass',
});
assert.ok(encryptedSec1.includes('DEK-Info: AES-256-CBC,'));
const ecRoundTrip = crypto.createPrivateKey({ key: encryptedSec1, format: 'pem', passphrase: 'pass' });
assert.ok(ecRoundTrip.export({ format: 'der', type: 'pkcs8' }).equals(ecPkcs8));
assert.throws(() => crypto.createPrivateKey({
  key: encryptedSec1, format: 'pem', passphrase: 'nope',
}));

for (const [curve, keyName] of [
  ['prime256v1', 'prime256v1'],
  ['secp384r1', 'secp384r1'],
  ['secp521r1', 'secp521r1'],
  ['secp256k1', 'secp256k1'],
]) {
  const pair = crypto.generateKeyPairSync('ec', { namedCurve: curve, paramEncoding: 'explicit' });
  assert.equal(pair.privateKey.asymmetricKeyDetails.namedCurve, keyName);
  assert.equal(pair.publicKey.asymmetricKeyDetails.namedCurve, keyName);
  const pkcs8Der = pair.privateKey.export({ format: 'der', type: 'pkcs8' });
  const spkiDer = pair.publicKey.export({ format: 'der', type: 'spki' });
  const sec1Der = pair.privateKey.export({ format: 'der', type: 'sec1' });
  for (const der of [pkcs8Der, spkiDer, sec1Der]) {
    assert.ok(der.includes(Buffer.from('2a8648ce3d0101', 'hex')));
  }
  const importedPrivate = crypto.createPrivateKey({ key: pkcs8Der, format: 'der', type: 'pkcs8' });
  const importedPublic = crypto.createPublicKey({ key: spkiDer, format: 'der', type: 'spki' });
  assert.equal(importedPrivate.asymmetricKeyDetails.namedCurve, keyName);
  assert.equal(importedPublic.asymmetricKeyDetails.namedCurve, keyName);
  assert.ok(importedPrivate.export({ format: 'der', type: 'pkcs8' }).equals(pkcs8Der));
  assert.ok(importedPublic.export({ format: 'der', type: 'spki' }).equals(spkiDer));
  const importedSec1 = crypto.createPrivateKey({ key: sec1Der, format: 'der', type: 'sec1' });
  assert.equal(importedSec1.asymmetricKeyDetails.namedCurve, keyName);
  assert.equal(importedSec1.export({ format: 'pem', type: 'sec1' }).includes('BEGIN EC PRIVATE KEY'), true);
  const jwk = importedPrivate.export({ format: 'jwk' });
  assert.equal(jwk.kty, 'EC');
  if (curve === 'prime256v1' || curve === 'secp384r1') {
    const digest = curve === 'prime256v1' ? 'sha256' : 'sha384';
    const message = Buffer.from('explicit parameter signing');
    const signature = crypto.sign(digest, message, importedPrivate);
    assert.equal(crypto.verify(digest, message, importedPublic, signature), true);
  }
}
assert.throws(
  () => crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1', paramEncoding: 'custom' }),
  { code: 'ERR_INVALID_ARG_VALUE' },
);
assert.throws(
  () => crypto.generateKeyPairSync('ec', { namedCurve: 'not-a-curve', paramEncoding: 'explicit' }),
  { code: 'ERR_CRYPTO_INVALID_CURVE' },
);

console.log('crypto format support ok');
",
        )],
        capabilities: &["assert", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::zlib-streaming",
        directory: "zlib-streaming",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const zlib = require('node:zlib');
const { Readable, Writable, pipeline } = require('node:stream');
const { promisify } = require('node:util');
const pipelineAsync = promisify(pipeline);
const tick = () => new Promise((resolve) => setImmediate(resolve));

function collect(stream) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    stream.on('data', (chunk) => chunks.push(Buffer.from(chunk)));
    stream.on('error', reject);
    stream.on('end', () => resolve(Buffer.concat(chunks)));
  });
}

async function streamRoundTrip(compressFactory, decompressFactory, input, chunkSize = 4096) {
  const compressor = compressFactory();
  const compressedPromise = collect(compressor);
  for (let offset = 0; offset < input.length; offset += chunkSize) {
    compressor.write(input.subarray(offset, offset + chunkSize));
    if (offset % (chunkSize * 8) === 0) await tick();
  }
  compressor.write(Buffer.alloc(0));
  compressor.end();
  const compressed = await compressedPromise;
  assert.ok(compressed.length > 0);

  const decompressor = decompressFactory();
  const decompressedPromise = collect(decompressor);
  for (let offset = 0; offset < compressed.length; offset += 7) {
    decompressor.write(compressed.subarray(offset, offset + 7));
  }
  decompressor.end();
  const decompressed = await decompressedPromise;
  assert.ok(decompressed.equals(input));
  return { compressed, decompressed };
}

(async () => {
  // Incremental compression with an explicit sync flush emits before end.
  const payload = Buffer.alloc(96 * 1024);
  for (let index = 0; index < payload.length; index += 1) {
    payload[index] = (index * 13 + (index >> 7)) & 0xff;
  }
  const gzip = zlib.createGzip({ flush: zlib.constants.Z_SYNC_FLUSH });
  const gzipChunks = [];
  let firstGzipChunk;
  const firstGzipData = new Promise((resolve) => { firstGzipChunk = resolve; });
  gzip.on('data', (chunk) => {
    gzipChunks.push(Buffer.from(chunk));
    firstGzipChunk();
  });
  gzip.write(payload.subarray(0, 32 * 1024));
  await firstGzipData;
  assert.ok(gzipChunks.length > 0, 'gzip should emit output before end');
  gzip.end(Buffer.concat([payload.subarray(32 * 1024, 64 * 1024), payload.subarray(64 * 1024)]));
  const compressed = await new Promise((resolve, reject) => {
    gzip.on('end', () => resolve(Buffer.concat(gzipChunks)));
    gzip.on('error', reject);
  });
  assert.ok(zlib.gunzipSync(compressed).equals(payload));

  // Large single-write decompression streams 16 KiB chunks before end.
  const decompressor = zlib.createGunzip();
  const outChunks = [];
  let secondChunk;
  const secondChunkSeen = new Promise((resolve) => { secondChunk = resolve; });
  decompressor.on('data', (chunk) => {
    outChunks.push(Buffer.from(chunk));
    if (outChunks.length >= 2) secondChunk();
  });
  decompressor.write(compressed);
  await secondChunkSeen;
  assert.ok(outChunks.length > 1, 'gunzip should chunk large output incrementally');
  assert.ok(Buffer.concat(outChunks).length > 0);
  decompressor.end();
  const restored = await new Promise((resolve, reject) => {
    decompressor.on('end', () => resolve(Buffer.concat(outChunks)));
    decompressor.on('error', reject);
  });
  assert.ok(restored.equals(payload));

  // Empty writes and empty streams still produce valid compressed data.
  const emptyGzip = zlib.createGzip();
  const emptyPromise = collect(emptyGzip);
  emptyGzip.write(Buffer.alloc(0));
  emptyGzip.write(Buffer.alloc(0));
  emptyGzip.end();
  const emptyCompressed = await emptyPromise;
  assert.equal(zlib.gunzipSync(emptyCompressed).length, 0);

  // Public flush() drives a flush through the transform pipeline.
  const flushing = zlib.createGzip();
  const flushChunks = [];
  flushing.on('data', (chunk) => flushChunks.push(Buffer.from(chunk)));
  flushing.write(Buffer.from('flushed streaming payload '.repeat(1000)));
  await new Promise((resolve, reject) => {
    flushing.on('error', reject);
    flushing.flush(resolve);
  });
  assert.ok(flushChunks.length > 0, 'flush() should emit compressed output');
  await new Promise((resolve, reject) => {
    flushing.on('end', resolve);
    flushing.on('error', reject);
    flushing.end();
  });
  assert.equal(
    zlib.gunzipSync(Buffer.concat(flushChunks)).toString(),
    'flushed streaming payload '.repeat(1000),
  );

  // Output backpressure keeps the readable buffer bounded while paused.
  const paused = zlib.createGunzip();
  const pauseInput = zlib.gzipSync(Buffer.alloc(512 * 1024, 65));
  paused.pause();
  paused.write(pauseInput);
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.ok(paused.readableLength <= 128 * 1024, 'paused readable buffer should be bounded');
  const pausedOutput = collect(paused);
  paused.resume();
  paused.end();
  assert.equal((await pausedOutput).length, 512 * 1024);

  const emptyPayload = Buffer.alloc(0);
  await streamRoundTrip(() => zlib.createDeflate(), () => zlib.createInflate(), emptyPayload);
  await streamRoundTrip(
    () => zlib.createDeflateRaw(),
    () => zlib.createInflateRaw(),
    Buffer.from('deflate raw streaming payload '.repeat(1000)),
  );
  await streamRoundTrip(
    () => zlib.createGzip(),
    () => zlib.createGunzip(),
    Buffer.from('gzip streaming payload '.repeat(2000)),
  );
  await streamRoundTrip(
    () => zlib.createDeflate(),
    () => zlib.createInflate(),
    Buffer.from('deflate streaming payload '.repeat(2000)),
  );
  await streamRoundTrip(
    () => zlib.createGzip(),
    () => zlib.createUnzip(),
    Buffer.from('unzip streaming payload '.repeat(2000)),
  );
  await streamRoundTrip(
    () => zlib.createBrotliCompress({ params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 4 } }),
    () => zlib.createBrotliDecompress(),
    Buffer.from('brotli streaming payload '.repeat(1000)),
  );
  await streamRoundTrip(
    () => zlib.createZstdCompress(),
    () => zlib.createZstdDecompress(),
    Buffer.from('zstd streaming payload '.repeat(1000)),
  );

  // Backpressure with a slow consumer preserves every byte.
  const large = Buffer.alloc(256 * 1024);
  for (let index = 0; index < large.length; index += 1) large[index] = (index * 7) & 0xff;
  const largeCompressed = zlib.gzipSync(large);
  const slowInput = new Readable({
    read() {},
  });
  const gunzip = zlib.createGunzip();
  const received = [];
  const slowSink = new Writable({
    highWaterMark: 1024,
    write(chunk, _encoding, callback) {
      received.push(Buffer.from(chunk));
      setImmediate(callback);
    },
  });
  const pipelineDone = pipelineAsync(slowInput, gunzip, slowSink);
  for (let offset = 0; offset < largeCompressed.length; offset += 64) {
    slowInput.push(largeCompressed.subarray(offset, offset + 64));
    if (offset % (64 * 8) === 0) await tick();
  }
  slowInput.push(null);
  await pipelineDone;
  assert.ok(Buffer.concat(received).equals(large));

  // Errors are delivered as stream errors.
  const badDataError = await new Promise((resolve) => {
    const bad = zlib.createGunzip();
    bad.on('error', (error) => resolve(error));
    bad.on('data', () => {});
    bad.end(Buffer.from('this is not a gzip stream'));
  });
  assert.ok(badDataError instanceof Error);

  const truncatedError = await new Promise((resolve) => {
    const truncated = zlib.createGunzip();
    truncated.on('error', (error) => resolve(error));
    truncated.on('data', () => {});
    truncated.end(largeCompressed.subarray(0, largeCompressed.length - 8));
  });
  assert.ok(truncatedError instanceof Error);

  // Sync _processChunk keeps working incrementally across small chunks.
  const handle = new zlib.Gunzip();
  const syncChunks = [];
  for (let offset = 0; offset < largeCompressed.length; offset += 13) {
    syncChunks.push(handle._processChunk(
      largeCompressed.subarray(offset, offset + 13),
      zlib.constants.Z_SYNC_FLUSH,
    ));
  }
  assert.ok(Buffer.concat(syncChunks).equals(large));
  handle.close();

  console.log('zlib streaming ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
        )],
        capabilities: &["assert", "stream", "util", "zlib"],
        error: None,
    },
    PackedTest {
        name: "packed::http-exports-and-https-isolation",
        directory: "http-exports-and-https-isolation",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const https = require('node:https');

assert.equal(typeof http.ClientRequest, 'function');
assert.equal(typeof http.OutgoingMessage, 'function');
assert.equal(Object.getPrototypeOf(http.ClientRequest), http.OutgoingMessage);
assert.equal(Object.getPrototypeOf(http.ServerResponse), http.OutgoingMessage);
assert.ok(http.ClientRequest.prototype instanceof http.OutgoingMessage);
assert.ok(http.ServerResponse.prototype instanceof http.OutgoingMessage);
assert.ok(http.OutgoingMessage.prototype instanceof require('node:stream'));
const outgoing = new http.OutgoingMessage();
outgoing.setHeader('X-Test', 'value');
assert.equal(outgoing.getHeader('x-test'), 'value');
assert.deepEqual({ ...outgoing.getHeaders() }, { 'x-test': 'value' });
assert.equal(outgoing.headersSent, false);
outgoing.destroy();

(async () => {
  const server = https.createServer({
    key: fs.readFileSync('/app/server.key'),
    cert: fs.readFileSync('/app/server.pem'),
  }, (req, res) => res.end(req.url));
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const originalRequest = http.request;
  const originalGet = http.get;
  http.request = () => { throw new Error('patched http.request was called'); };
  http.get = () => { throw new Error('patched http.get was called'); };
  try {
    assert.notEqual(https.get, http.get);
    const port = server.address().port;
    const body = await new Promise((resolve, reject) => {
      const req = https.get({
        host: '127.0.0.1',
        port,
        path: '/secure',
        servername: 'localhost',
        ca: fs.readFileSync('/app/ca.pem'),
      }, (res) => {
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => { text += chunk; });
        res.on('end', () => resolve(text));
      });
      req.on('error', reject);
    });
    assert.equal(body, '/secure');
  } finally {
    http.request = originalRequest;
    http.get = originalGet;
    await new Promise((resolve) => server.close(resolve));
  }
  console.log('packed http exports and https isolation ok');
})().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
",
            ),
            (
                "/app/ca.pem",
                include_str!("../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../tests/fixtures/tls/server.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../tests/fixtures/tls/server.key"),
            ),
        ],
        capabilities: &["assert", "fs", "http", "https", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::readline-keypress-and-tty-binding",
        directory: "readline-keypress-and-tty-binding",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const readline = require('node:readline');
const { PassThrough } = require('node:stream');

assert.equal(typeof readline.emitKeypressEvents, 'function');
const input = new PassThrough();
const events = [];
readline.emitKeypressEvents(input, { escapeCodeTimeout: 20 });
input.on('keypress', (str, key) => {
  events.push([str, key.name, key.ctrl, key.shift]);
});
input.write('\x1b[A');
input.write('\r');
input.write('\x03');
input.write('a');
input.write('A');
input.write('\x1b[1;5C');

const binding = process.binding('tty_wrap');
assert.equal(typeof binding.TTY, 'function');
assert.equal(typeof binding.isTTY, 'function');
assert.equal(binding.UV_TTY_MODE_NORMAL, 0);
assert.equal(binding.UV_TTY_MODE_IO, 2);
assert.equal(binding.UV_TTY_MODE_RAW_VT, 3);
assert.equal(binding.isTTY(-1), false);
assert.equal(binding.isTTY(process.stdout.fd), Boolean(process.stdout.isTTY));
const tty = new binding.TTY(process.stdout.fd, false);
assert.equal(tty.setBlocking(true), 0);
const size = [0, 0];
assert.equal(tty.getWindowSize(size), 0);
assert.equal(typeof tty.setRawMode(false), 'number');
tty.close();

setTimeout(() => {
  assert.deepEqual(events, [
    [undefined, 'up', false, false],
    ['\r', 'return', false, false],
    ['\x03', 'c', true, false],
    ['a', 'a', false, false],
    ['A', 'a', false, true],
    [undefined, 'right', true, false],
  ]);
  console.log('packed readline keypress and tty binding ok');
}, 20);
",
        )],
        capabilities: &["assert", "process", "readline", "stream"],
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
        name: "packed::require-cache-excludes-builtins",
        directory: "require-cache-excludes-builtins",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
assert.equal('node:fs' in require.cache, false);
assert.equal('fs' in require.cache, false);
assert.equal('node:path' in require.cache, false);
for (const key of Object.keys(require.cache)) {
  assert.ok(key.startsWith('/app/'), key);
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
        name: "packed::process-main-module",
        directory: "process-main-module",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
                r"
const assert = require('node:assert/strict');
assert.ok(process.mainModule);
assert.equal(process.mainModule, require.main);
assert.equal(process.mainModule.filename, '/app/main.cjs');
assert.equal(process.mainModule.id, '/app/main.cjs');
assert.equal(require('./child.cjs'), '/app/main.cjs');
console.log('process.mainModule ok');
",
            ),
            (
                "/app/child.cjs",
                "module.exports = require.main ? require.main.filename : null;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::os-freemem-memavailable",
        directory: "os-freemem-memavailable",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
if (process.platform === 'linux') {
  const meminfo = fs.readFileSync('/proc/meminfo', 'utf8');
  const match = /^MemAvailable:\s+(\d+)\s+kB/m.exec(meminfo);
  assert.ok(match, 'MemAvailable is present in /proc/meminfo');
  const available = Number(match[1]) * 1024;
  const free = os.freemem();
  const tolerance = Math.max(64 * 1024 * 1024, os.totalmem() * 0.02);
  assert.ok(
    Math.abs(free - available) <= tolerance,
    `os.freemem() ${free} differs from MemAvailable ${available}`,
  );
}
console.log('os.freemem ok');
",
        )],
        capabilities: &["assert", "fs", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::v8-heap-snapshot",
        directory: "v8-heap-snapshot",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import { getHeapSnapshot } from 'node:v8';
import { Readable } from 'node:stream';
const stream = getHeapSnapshot();
assert.ok(stream instanceof Readable);
let text = '';
for await (const chunk of stream) text += chunk.toString('utf8');
const snapshot = JSON.parse(text);
assert.equal(snapshot.snapshot.node_count, 1);
assert.equal(snapshot.snapshot.edge_count, 0);
assert.equal(snapshot.nodes.length, 6);
assert.equal(snapshot.edges.length, 0);
assert.ok(Array.isArray(snapshot.strings));
assert.throws(() => getHeapSnapshot(null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(
  () => getHeapSnapshot({ exposeInternals: 1 }),
  { code: 'ERR_INVALID_ARG_TYPE' },
);
getHeapSnapshot({ exposeInternals: true });
console.log('v8 heap snapshot ok');
",
        )],
        capabilities: &["assert", "v8"],
        error: None,
    },
    PackedTest {
        name: "packed::module-named-exports",
        directory: "module-named-exports",
        entry: "/app/main.mjs",
        files: &[
            (
                "/app/main.mjs",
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
  _resolveLookupPaths('./sibling.js', { id: '/app/main.mjs', filename: '/app/main.mjs' }),
  ['/app'],
);
const lookup = _resolveLookupPaths('lodash', { id: '/app/sub/main.cjs', filename: '/app/sub/main.cjs' });
assert.ok(Array.isArray(lookup));
assert.equal(lookup[0], '/app/sub/node_modules');

assert.equal(_findPath('./fixture.cjs', ['/app']), '/app/fixture.cjs');
assert.equal(_findPath('/app/fixture.cjs', []), '/app/fixture.cjs');
assert.equal(_findPath('./missing.cjs', ['/app']), false);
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
            ("/app/fixture.cjs", "module.exports = 42;\n"),
        ],
        capabilities: &["assert", "module", "ts_strip"],
        error: None,
    },
    PackedTest {
        name: "packed::require-esm-esmodule-interop",
        directory: "require-esm-esmodule-interop",
        entry: "/app/main.cjs",
        files: &[
            (
                "/app/main.cjs",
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
                "/app/env-paths.mjs",
                r"
export let count = 0;
export function bump() { count += 1; }
export const named = 'named';
export default function envPaths(name) { return '/tmp/' + name; }
",
            ),
            ("/app/no-default.mjs", "export const value = 7;\n"),
            (
                "/app/override.mjs",
                "export const __esModule = false;\nexport default 3;\n",
            ),
            (
                "/app/direct.mjs",
                "const value = { answer: 9 };\nexport { value as 'module.exports' };\nexport default 1;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::stdin-non-tty-surface",
        directory: "stdin-non-tty-surface",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const readline = require('node:readline');

assert.notEqual(process.stdin.isTTY, true);
assert.equal(Object.hasOwn(process.stdin, 'setRawMode'), false);
assert.equal('setRawMode' in process.stdin, false);
assert.equal(typeof process.stdin.setRawMode, 'undefined');
assert.equal(Object.hasOwn(process.stdin, 'isRaw'), false);
assert.equal('isRaw' in process.stdin, false);
assert.equal(typeof process.stdin.isRaw, 'undefined');

const rl = readline.createInterface({ input: process.stdin });
assert.equal(rl.terminal, false);
rl.close();
console.log('non-TTY stdin surface ok');
",
        )],
        capabilities: &["assert", "readline"],
        error: None,
    },
    PackedTest {
        name: "packed::navigator-global",
        directory: "navigator-global",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
'use strict';
const assert = require('node:assert/strict');

const navigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
assert.equal(typeof navigatorDescriptor.get, 'function');
assert.equal(navigatorDescriptor.get.name, 'get navigator');
assert.equal(navigatorDescriptor.get.length, 0);
assert.equal(navigatorDescriptor.set, undefined);
assert.equal(navigatorDescriptor.enumerable, true);
assert.equal(navigatorDescriptor.configurable, true);

const NavigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Navigator');
assert.equal(NavigatorDescriptor.value, Navigator);
assert.equal(NavigatorDescriptor.writable, true);
assert.equal(NavigatorDescriptor.enumerable, false);
assert.equal(NavigatorDescriptor.configurable, true);

// Loading navigator must not read mutable process properties like Node's
// internal/navigator.
const saved = {};
let processRead = false;
for (const name of ['platform', 'arch', 'version']) {
  saved[name] = Object.getOwnPropertyDescriptor(process, name);
  const original = process[name];
  Object.defineProperty(process, name, {
    configurable: true,
    get() { processRead = true; return original; },
  });
}
try {
  void navigator;
} finally {
  for (const name of ['platform', 'arch', 'version']) {
    Object.defineProperty(process, name, saved[name]);
  }
}
assert.equal(processRead, false);

assert.equal(typeof navigator, 'object');
assert.equal(navigator instanceof Navigator, true);
assert.equal(Object.getPrototypeOf(navigator), Navigator.prototype);
assert.deepEqual(Reflect.ownKeys(navigator), []);
assert.equal(Object.prototype.toString.call(navigator), '[object Object]');
assert.equal(typeof navigator.userAgent, 'string');
assert.equal(navigator.userAgent, `Node.js/${process.versions.node.split('.')[0]}`);
assert.equal(typeof navigator.platform, 'string');
let expectedPlatform;
if (process.platform === 'darwin') expectedPlatform = 'MacIntel';
else if (process.platform === 'win32') expectedPlatform = 'Win32';
else if (process.platform === 'linux') {
  expectedPlatform = process.arch === 'ia32' ? 'Linux i686'
    : process.arch === 'x64' ? 'Linux x86_64'
    : `Linux ${process.arch}`;
} else expectedPlatform = navigator.platform;
assert.equal(navigator.platform, expectedPlatform);
assert.equal(typeof navigator.hardwareConcurrency, 'number');
assert.equal(Number.isInteger(navigator.hardwareConcurrency), true);
assert.equal(navigator.hardwareConcurrency, require('node:os').availableParallelism());
assert.equal(typeof navigator.language, 'string');
assert.ok(navigator.language.length > 0);
assert.equal(Array.isArray(navigator.languages), true);
assert.equal(navigator.languages.length, 1);
assert.equal(navigator.languages[0], navigator.language);
assert.equal(Object.isFrozen(navigator.languages), true);
assert.equal(navigator.languages, navigator.languages);
assert.throws(() => { navigator.languages[0] = 'foo'; }, TypeError);

for (const name of ['hardwareConcurrency', 'language', 'languages', 'userAgent', 'platform']) {
  const descriptor = Object.getOwnPropertyDescriptor(Navigator.prototype, name);
  assert.equal(typeof descriptor.get, 'function', name);
  assert.equal(descriptor.set, undefined, name);
  assert.equal(descriptor.enumerable, true, name);
  assert.equal(descriptor.configurable, true, name);
  assert.throws(() => Navigator.prototype[name], { name: 'TypeError' });
  assert.throws(() => Reflect.get(Navigator.prototype, name, {}), { name: 'TypeError' });
}
assert.throws(() => new Navigator(), {
  name: 'TypeError',
  message: 'Illegal constructor',
  code: 'ERR_ILLEGAL_CONSTRUCTOR',
});

// A property override on the instance wins, while languages stays cached.
const languageBeforeOverride = navigator.language;
Object.defineProperty(navigator, 'language', { value: 'for-testing' });
assert.equal(navigator.language, 'for-testing');
assert.equal(navigator.languages[0], languageBeforeOverride);
console.log('navigator global ok');
",
        )],
        capabilities: &["assert", "os"],
        error: None,
    },
    PackedTest {
        name: "packed::sea-default-not-sea",
        directory: "sea-default-not-sea",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            r"
const assert = require('node:assert/strict');
const sea = require('node:sea');

assert.equal(sea.isSea(), false);
for (const call of [
  () => sea.getAsset('config.json'),
  () => sea.getAsset('config.json', 'utf8'),
  () => sea.getRawAsset('config.json'),
  () => sea.getAssetAsBlob('config.json'),
  () => sea.getAssetKeys(),
]) {
  assert.throws(call, { code: 'ERR_NOT_IN_SINGLE_EXECUTABLE_APPLICATION' });
}
assert.throws(() => sea.getAsset(1), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => sea.getAsset('config.json', 1), { code: 'ERR_INVALID_ARG_TYPE' });
assert.equal(process.features.sea, false);
console.log('sea default ok');
",
        )],
        capabilities: &["assert", "sea"],
        error: None,
    },
    PackedTest {
        name: "packed::http-node26-exports",
        directory: "http-node26-exports",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r#"
import assert from 'node:assert/strict';
import http, {
  CloseEvent,
  MessageEvent,
  setGlobalProxyFromEnv,
  setMaxIdleHTTPParsers,
  validateHeaderName,
  validateHeaderValue,
  isValidHeaderName,
  isValidHeaderValue,
  WebSocket,
  websocketMask,
  websocketUnmask,
} from 'node:http';

for (const name of [
  'validateHeaderName',
  'validateHeaderValue',
  'isValidHeaderName',
  'isValidHeaderValue',
  'setMaxIdleHTTPParsers',
  'setGlobalProxyFromEnv',
  'websocketMask',
  'websocketUnmask',
]) {
  assert.equal(typeof http[name], 'function', name);
}
assert.equal(validateHeaderName, http.validateHeaderName);
assert.equal(validateHeaderValue, http.validateHeaderValue);
assert.equal(isValidHeaderName, http.isValidHeaderName);
assert.equal(isValidHeaderValue, http.isValidHeaderValue);
assert.equal(setMaxIdleHTTPParsers, http.setMaxIdleHTTPParsers);
assert.equal(setGlobalProxyFromEnv, http.setGlobalProxyFromEnv);
assert.equal(websocketMask, http.websocketMask);
assert.equal(websocketUnmask, http.websocketUnmask);

validateHeaderName('X-Test');
assert.equal(isValidHeaderName('x-test'), true);
assert.equal(isValidHeaderName('bad name'), false);
assert.equal(isValidHeaderName(''), false);
assert.equal(isValidHeaderName(12), false);
assert.throws(() => validateHeaderName('bad name'), {
  name: 'TypeError',
  code: 'ERR_INVALID_HTTP_TOKEN',
  message: 'Header name must be a valid HTTP token ["bad name"]',
});
assert.throws(() => validateHeaderName('bad name', 'Custom'), {
  code: 'ERR_INVALID_HTTP_TOKEN',
  message: 'Custom must be a valid HTTP token ["bad name"]',
});

validateHeaderValue('X-Test', 'value');
assert.equal(isValidHeaderValue('value'), true);
assert.equal(isValidHeaderValue('bad\nvalue'), false);
assert.equal(isValidHeaderValue('bad\x00value'), false);
assert.equal(isValidHeaderValue('bad\x01value', { httpValidation: 'relaxed' }), true);
assert.equal(isValidHeaderValue(undefined), false);
assert.equal(isValidHeaderValue(null), true);
assert.throws(() => validateHeaderValue('X-Test', undefined), {
  name: 'TypeError',
  code: 'ERR_HTTP_INVALID_HEADER_VALUE',
  message: 'Invalid value "undefined" for header "X-Test"',
});
assert.throws(() => validateHeaderValue('X-Test', 'bad\nvalue'), {
  name: 'TypeError',
  code: 'ERR_INVALID_CHAR',
  message: 'Invalid character in header content ["X-Test"]',
});
assert.throws(() => isValidHeaderValue('a', { httpValidation: 'bad' }), {
  code: 'ERR_INVALID_ARG_VALUE',
});

setMaxIdleHTTPParsers(1);
assert.throws(() => setMaxIdleHTTPParsers(0), { code: 'ERR_OUT_OF_RANGE' });
assert.throws(() => setMaxIdleHTTPParsers('1'), { code: 'ERR_INVALID_ARG_TYPE' });

const key = Buffer.from([1, 2, 3, 4]);
const source = Buffer.from([0xde, 0xad, 0xbe, 0xef]);
const masked = Buffer.alloc(4);
assert.equal(websocketMask(source, key, masked, 0, 4), undefined);
assert.deepEqual([...masked], [0xdf, 0xaf, 0xbd, 0xeb]);
assert.equal(websocketUnmask(masked, key), undefined);
assert.deepEqual([...masked], [...source]);
assert.equal(websocketMask(source, key, masked, 2, 2), undefined);
assert.deepEqual([...masked], [0xde, 0xad, 0xdf, 0xaf]);
assert.throws(() => websocketMask(source, Buffer.alloc(3), masked, 0, 4), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => websocketUnmask(masked, 1), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => websocketMask(source, key, masked, 0, 5), {
  code: 'ERR_OUT_OF_RANGE',
});

assert.equal(Object.hasOwn(http, 'WebSocket'), true);
assert.equal(Object.hasOwn(http, 'CloseEvent'), true);
assert.equal(Object.hasOwn(http, 'MessageEvent'), true);
assert.equal(CloseEvent, http.CloseEvent);
assert.equal(MessageEvent, http.MessageEvent);
assert.equal(WebSocket, http.WebSocket);
assert.equal(typeof CloseEvent, 'function');
assert.equal(typeof MessageEvent, 'function');
assert.equal(typeof WebSocket, 'function');
assert.equal(WebSocket, globalThis.WebSocket);
assert.equal(CloseEvent, globalThis.CloseEvent);
assert.equal(MessageEvent, globalThis.MessageEvent);

assert.equal(typeof setGlobalProxyFromEnv({}), 'function');
const originalAgent = http.globalAgent;
const restore = setGlobalProxyFromEnv({ http_proxy: 'http://127.0.0.1:8080' });
assert.equal(typeof restore, 'function');
assert.notEqual(http.globalAgent, originalAgent);
assert.equal(http.globalAgent.options.proxyEnv.http_proxy, 'http://127.0.0.1:8080');
restore();
assert.equal(http.globalAgent, originalAgent);
assert.throws(() => setGlobalProxyFromEnv(null), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => setGlobalProxyFromEnv({ http_proxy: 'not a url' }), {
  code: 'ERR_PROXY_INVALID_CONFIG',
});
assert.throws(() => setGlobalProxyFromEnv({ http_proxy: 'http://x\r\nInjected: 1' }), {
  code: 'ERR_PROXY_INVALID_CONFIG',
});
console.log('http node26 exports ok');
"#,
        )],
        capabilities: &["assert", "http"],
        error: None,
    },
    PackedTest {
        name: "packed::net-ready-state",
        directory: "net-ready-state",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const net = require('node:net');

(async () => {
  const server = net.createServer({ allowHalfOpen: true }, (peer) => {
    assert.equal(peer.readyState, 'open');
    peer.on('data', () => {});
    peer.on('end', () => {
      assert.equal(peer.readyState, 'writeOnly');
      peer.end('bye\n');
      assert.equal(peer.readyState, 'closed');
    });
    peer.on('finish', () => assert.equal(peer.readyState, 'closed'));
    peer.on('close', () => assert.equal(peer.readyState, 'closed'));
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const client = net.connect({
    port: server.address().port,
    host: '127.0.0.1',
    allowHalfOpen: true,
  });
  assert.equal(client.readyState, 'opening');
  await new Promise((resolve, reject) => {
    client.once('connect', resolve);
    client.once('error', reject);
  });
  assert.equal(client.readyState, 'open');
  const chunks = [];
  client.on('data', (chunk) => chunks.push(chunk));
  let finished = false;
  client.on('finish', () => {
    finished = true;
    assert.equal(client.readyState, 'readOnly');
  });
  client.end('ping\n');
  assert.equal(client.readyState, 'readOnly');
  await new Promise((resolve) => client.once('end', resolve));
  assert.equal(finished, true);
  assert.equal(Buffer.concat(chunks).toString(), 'bye\n');
  assert.equal(client.readyState, 'closed');
  client.destroy();
  assert.equal(client.readyState, 'closed');
  await new Promise((resolve) => server.close(resolve));
  console.log('net ready state ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "net"],
        error: None,
    },
    PackedTest {
        name: "packed::inspector-promises",
        directory: "inspector-promises",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r"
import assert from 'node:assert/strict';
import inspectorPromises, {
  DOMStorage,
  Network,
  NetworkResources,
  Session,
  close,
  console as inspectorConsole,
  open,
  url,
  waitForDebugger,
} from 'node:inspector/promises';
import { Session as InspectorSession } from 'node:inspector';

assert.equal(typeof inspectorPromises.Session, 'function');
assert.equal(typeof Session, 'function');
assert.equal(typeof InspectorSession, 'function');
assert.equal(typeof inspectorConsole.log, 'function');
assert.equal(typeof open, 'function');
assert.equal(typeof close, 'function');
assert.equal(typeof url, 'function');
assert.equal(typeof waitForDebugger, 'function');
assert.equal(typeof Network.requestWillBeSent, 'function');
assert.equal(typeof NetworkResources.put, 'function');
assert.equal(typeof DOMStorage.registerStorage, 'function');
assert.equal(globalThis.__thinpack_builtin_modules.includes('node:inspector/promises'), true);

const session = new Session();
assert.throws(() => session.connect(), { code: 'ERR_NOT_IMPLEMENTED' });
const pending = session.post('Runtime.evaluate');
assert.ok(pending instanceof Promise);
await assert.rejects(pending, { code: 'ERR_NOT_IMPLEMENTED' });
assert.throws(() => open(), { code: 'ERR_NOT_IMPLEMENTED' });
assert.throws(() => Network.requestWillBeSent({}), { code: 'ERR_NOT_IMPLEMENTED' });
console.log('inspector promises ok');
",
        )],
        capabilities: &["assert", "inspector"],
        error: None,
    },
    PackedTest {
        name: "packed::http-proxy-routing",
        directory: "http-proxy-routing",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const http = require('node:http');

(async () => {
  const seen = [];
  const proxy = http.createServer((req, res) => {
    seen.push({ url: req.url, auth: req.headers['proxy-authorization'] });
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('via-proxy:' + req.url);
  });
  const direct = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end('direct:' + req.url);
  });
  await Promise.all([
    new Promise((resolve) => proxy.listen(0, '127.0.0.1', resolve)),
    new Promise((resolve) => direct.listen(0, '127.0.0.1', resolve)),
  ]);
  const proxyPort = proxy.address().port;
  const directPort = direct.address().port;

  const get = (url) => new Promise((resolve, reject) => {
    http.get(url, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (chunk) => { body += chunk; });
      res.on('end', () => resolve(body));
    }).on('error', reject);
  });

  const restore = http.setGlobalProxyFromEnv({
    HTTP_PROXY: `http://alice:s3cr3t@127.0.0.1:${proxyPort}`,
    NO_PROXY: `127.0.0.1:${directPort}`,
  });
  try {
    const proxiedBody = await get('http://example.test:8080/hello?x=1');
    assert.equal(proxiedBody, 'via-proxy:http://example.test:8080/hello?x=1');
    assert.equal(seen.length, 1);
    assert.equal(
      seen[0].auth,
      'Basic ' + Buffer.from('alice:s3cr3t').toString('base64'),
    );

    const directBody = await get(`http://127.0.0.1:${directPort}/bypass`);
    assert.equal(directBody, 'direct:/bypass');
    assert.equal(seen.length, 1);
  } finally {
    restore();
    await Promise.all([
      new Promise((resolve) => proxy.close(resolve)),
      new Promise((resolve) => direct.close(resolve)),
    ]);
  }
  console.log('http proxy routing ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "buffer", "http"],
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
    PackedTest {
        name: "packed::crypto-sha224-and-rsa-pss",
        directory: "crypto-sha224-and-rsa-pss",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const crypto = require('node:crypto');

assert.equal(crypto.getHashes().includes('sha224'), true);
assert.equal(
  crypto.createHash('sha224').update('abc').digest('hex'),
  '23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7',
);
assert.equal(
  crypto.createHmac('sha-224', 'key').update('abc').digest('hex').length,
  56,
);
assert.equal(crypto.pbkdf2Sync('pass', 'salt', 2, 28, 'sha224').length, 28);

const { publicKey, privateKey } = crypto.generateKeyPairSync('rsa-pss', {
  modulusLength: 1024,
  hashAlgorithm: 'sha256',
  mgf1HashAlgorithm: 'sha384',
  saltLength: 20,
});
assert.equal(publicKey.asymmetricKeyType, 'rsa-pss');
assert.equal(publicKey.asymmetricKeyDetails.hashAlgorithm, 'sha256');
assert.equal(publicKey.asymmetricKeyDetails.mgf1HashAlgorithm, 'sha384');
assert.equal(publicKey.asymmetricKeyDetails.saltLength, 20);

const data = Buffer.from('thinpack pss payload');
const sig = crypto.sign('sha256', data, privateKey);
assert.equal(crypto.verify('sha256', data, publicKey, sig), true);
assert.equal(crypto.verify('sha256', Buffer.from('other'), publicKey, sig), false);
assert.throws(
  () => crypto.sign('sha512', data, privateKey),
  { code: 'ERR_OSSL_DIGEST_NOT_ALLOWED' },
);
assert.throws(
  () => crypto.sign('sha256', data, { key: privateKey, saltLength: 10 }),
  { code: 'ERR_OSSL_PSS_SALTLEN_TOO_SMALL' },
);

const rsa = crypto.generateKeyPairSync('rsa', { modulusLength: 1024 });
const pssSig = crypto.sign('sha256', data, {
  key: rsa.privateKey,
  padding: crypto.constants.RSA_PKCS1_PSS_PADDING,
  saltLength: 32,
});
assert.equal(
  crypto.verify('sha256', data, {
    key: rsa.publicKey,
    padding: crypto.constants.RSA_PKCS1_PSS_PADDING,
    saltLength: 32,
  }, pssSig),
  true,
);
console.log('crypto sha224 and rsa-pss ok');
",
        )],
        capabilities: &["assert", "buffer", "crypto"],
        error: None,
    },
    PackedTest {
        name: "packed::vm-script-cached-data",
        directory: "vm-script-cached-data",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');

(async () => {
  assert.throws(() => new vm.Script('const = ;'), SyntaxError);

  const first = new vm.Script('x + 1', {
    filename: 'calc.js',
    produceCachedData: true,
  });
  assert.equal(first.cachedDataProduced, true);
  assert.ok(Buffer.isBuffer(first.cachedData) && first.cachedData.length > 0);
  const created = first.createCachedData();
  assert.ok(Buffer.isBuffer(created) && created.equals(first.cachedData));
  assert.equal(first.runInNewContext({ x: 41 }), 42);

  const hit = new vm.Script('x + 1', {
    filename: 'calc.js',
    cachedData: created,
  });
  assert.equal(hit.cachedDataRejected, false);
  assert.equal(hit.runInNewContext({ x: 99 }), 100);

  const miss = new vm.Script('x + 1', {
    filename: 'calc.js',
    cachedData: Buffer.from('invalid-cache'),
  });
  assert.equal(miss.cachedDataRejected, true);
  assert.equal(miss.runInNewContext({ x: 4 }), 5);

  const withImport = new vm.Script('import("./virtual.js")', {
    importModuleDynamically: async (specifier, referrer) => {
      assert.equal(specifier, './virtual.js');
      assert.equal(referrer, withImport);
      return { value: 7 };
    },
  });
  // Another script sharing the default filename must not clobber withImport's callback.
  const other = new vm.Script('1 + 1');
  assert.equal(other.runInThisContext(), 2);
  assert.deepEqual(await withImport.runInThisContext(), { value: 7 });
  console.log('vm script cached data ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
"#,
        )],
        capabilities: &["assert", "buffer", "vm"],
        error: None,
    },
    PackedTest {
        name: "packed::process-report-uncaught-exception",
        directory: "process-report-uncaught-exception",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

if (process.argv[2] === 'child') {
  process.report.directory = process.argv[3];
  process.report.filename = 'uncaught.json';
  process.report.reportOnUncaughtException = true;
  throw new Error('uncaught-boom');
}

const dir = fs.mkdtempSync(path.join(process.cwd(), 'report-'));
const result = spawnSync(process.execPath, ['child', dir], { encoding: 'utf8' });
assert.notEqual(result.status, 0);
const reportPath = path.join(dir, 'uncaught.json');
assert.equal(fs.existsSync(reportPath), true);
const report = JSON.parse(fs.readFileSync(reportPath, 'utf8'));
assert.equal(report.header.event, 'Exception');
assert.equal(report.header.trigger, 'Exception');
console.log('process report uncaught ok');
",
        )],
        capabilities: &["assert", "child_process", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::self-exec-flags-and-env-file",
        directory: "self-exec-flags-and-env-file",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r#"
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const version = spawnSync(process.execPath, ['-v'], { encoding: 'utf8' });
assert.equal(version.status, 0);
assert.equal(version.stdout.trim(), process.version);

const printed = spawnSync(process.execPath, ['-p', '20 + 22'], { encoding: 'utf8' });
assert.equal(printed.status, 0);
assert.equal(printed.stdout.trim(), '42');

const envFile = path.join(process.cwd(), 'test.env');
fs.writeFileSync(envFile, '# comment\nFROM_DOTENV=hello_sea\nexport QUOTED="line1\\nline2"\n');
const evalRes = spawnSync(
  process.execPath,
  ['-e', 'console.log(process.env.FROM_DOTENV + "|" + JSON.stringify(process.env.QUOTED))'],
  {
    encoding: 'utf8',
    env: { ...process.env, NODE_OPTIONS: `--env-file=${envFile}` },
  },
);
assert.equal(evalRes.status, 0, evalRes.stderr);
assert.equal(evalRes.stdout.trim(), 'hello_sea|"line1\\nline2"');
console.log('self exec flags and env file ok');
"#,
        )],
        capabilities: &["assert", "child_process", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: "packed::intl-format-range-and-day-period",
        directory: "intl-format-range-and-day-period",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');

const dp = new Intl.DateTimeFormat('en-US', {
  timeZone: 'UTC',
  hour: 'numeric',
  dayPeriod: 'short',
});
assert.equal(dp.resolvedOptions().dayPeriod, 'short');
assert.equal(dp.format(new Date('2026-01-15T12:00:00Z')), '12 noon');
assert.equal(dp.format(new Date('2026-01-15T22:00:00Z')), '10 at night');

const rangeFmt = new Intl.DateTimeFormat('en-US', {
  timeZone: 'UTC',
  year: 'numeric',
  month: 'short',
  day: 'numeric',
});
const start = new Date('2026-01-15T00:00:00Z');
const end = new Date('2026-01-20T00:00:00Z');
assert.equal(rangeFmt.formatRange(start, end), 'Jan 15\u2009\u2013\u200920, 2026');
const sameParts = rangeFmt.formatRangeToParts(start, start);
assert.equal(sameParts.every((p) => p.source === 'shared'), true);
const diffParts = rangeFmt.formatRangeToParts(start, end);
assert.equal(diffParts.some((p) => p.source === 'startRange'), true);
assert.equal(diffParts.some((p) => p.source === 'endRange'), true);
console.log('intl formatRange and dayPeriod ok');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::web-locks-and-domain-events",
        directory: "web-locks-and-domain-events",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');

(async () => {
  const order = [];
  let syncAfterRequest = false;
  const p1 = navigator.locks.request('res', async (lock) => {
    assert.equal(syncAfterRequest, true);
    assert.equal(lock.name, 'res');
    assert.equal(lock.mode, 'exclusive');
    order.push('first-start');
    const state = await navigator.locks.query();
    assert.equal(state.held.length, 1);
    const unavailable = await navigator.locks.request('res', { ifAvailable: true }, (l) => l);
    assert.equal(unavailable, null);
    order.push('first-end');
    return 1;
  });
  syncAfterRequest = true;
  const p2 = navigator.locks.request('res', async () => {
    order.push('second');
    return 2;
  });
  assert.deepEqual(await Promise.all([p1, p2]), [1, 2]);
  assert.deepEqual(order, ['first-start', 'first-end', 'second']);

  assert.equal(EventEmitter.usingDomains, false);
  const domain = require('node:domain');
  assert.equal(EventEmitter.usingDomains, true);
  const d = domain.create();
  let caught = null;
  d.on('error', (err) => { caught = err; });
  d.run(() => {
    const ee = new EventEmitter();
    ee.emit('error', new Error('emitter-boom'));
  });
  assert.equal(caught.message, 'emitter-boom');
  assert.equal(caught.domainThrown, false);
  assert.ok(caught.domainEmitter instanceof EventEmitter);
  console.log('web locks and domain events ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "domain", "events"],
        error: None,
    },
    PackedTest {
        name: "packed::atomics-wait-async-notify-and-zlib-finish-flush",
        directory: "atomics-wait-async-notify-and-zlib-finish-flush",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const zlib = require('node:zlib');

(async () => {
  const sab = new SharedArrayBuffer(16);
  const ia = new Int32Array(sab);
  // Wake without changing the memory value (direct Atomics.notify).
  const w1 = Atomics.waitAsync(ia, 0, 0, 5000);
  const w2 = Atomics.waitAsync(ia, 0, 0, 5000);
  assert.equal(w1.async, true);
  assert.equal(w2.async, true);
  assert.equal(Atomics.notify(ia, 0, 1), 1);
  assert.equal(await w1.value, 'ok');
  assert.equal(Atomics.notify(ia, 0, 1), 1);
  assert.equal(await w2.value, 'ok');

  assert.equal(zlib.constants.ZSTD_e_flush, 1);
  const full = zlib.deflateSync(Buffer.from('hello finishFlush'), {
    finishFlush: zlib.constants.Z_FINISH,
  });
  const syncOnly = zlib.deflateSync(Buffer.from('hello finishFlush'), {
    finishFlush: zlib.constants.Z_SYNC_FLUSH,
  });
  assert.notDeepEqual(full, syncOnly);
  assert.equal(
    zlib.inflateSync(syncOnly, { finishFlush: zlib.constants.Z_SYNC_FLUSH }).toString(),
    'hello finishFlush',
  );
  assert.throws(
    () => zlib.deflateSync(Buffer.from('x'), { flush: 999 }),
    { code: 'ERR_OUT_OF_RANGE' },
  );
  console.log('atomics waitAsync and zlib finishFlush ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "buffer", "zlib"],
        error: None,
    },
    PackedTest {
        name: "packed::repl-history-save-load-and-tla",
        directory: "repl-history-save-load-and-tla",
        entry: "/app/main.cjs",
        files: &[(
            "/app/main.cjs",
            r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const repl = require('node:repl');
const { PassThrough } = require('node:stream');

(async () => {
  const input = new PassThrough();
  const output = new PassThrough();
  let printed = '';
  output.on('data', (chunk) => { printed += chunk.toString('utf8'); });

  const server = repl.start({
    input,
    output,
    terminal: false,
    prompt: '> ',
  });

  const histFile = path.join(process.cwd(), 'repl.hist');
  await new Promise((resolve, reject) => {
    server.setupHistory(histFile, (err) => (err ? reject(err) : resolve()));
  });

  const [cmdHits, cmdFilter] = server.completer('.he');
  assert.deepEqual(cmdHits, ['.help']);
  assert.equal(cmdFilter, '.he');

  input.write('const answer = await Promise.resolve(42)\n');
  input.write('answer + 1\n');
  const saveFile = path.join(process.cwd(), 'saved.js');
  input.write(`.save ${saveFile}\n`);
  input.write('.exit\n');
  await new Promise((resolve) => server.once('exit', resolve));

  assert.equal(server.context.answer, 42);
  assert.match(printed, /43/);
  assert.equal(fs.existsSync(saveFile), true);
  assert.match(fs.readFileSync(saveFile, 'utf8'), /answer \+ 1/);
  assert.equal(fs.existsSync(histFile), true);
  console.log('repl enhancements ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
        )],
        capabilities: &["assert", "fs", "path", "repl", "stream"],
        error: None,
    },
    PackedTest {
        name: "packed::test-runner-filters-junit-and-global-setup",
        directory: "test-runner-filters-junit-and-global-setup",
        entry: "/app/main.mjs",
        files: &[(
            "/app/main.mjs",
            r#"
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { run } from 'node:test';
import { junit } from 'node:test/reporters';

const dir = fs.mkdtempSync(path.join(process.cwd(), 'ntest-'));
const setupFile = path.join(dir, 'setup.mjs');
const testFile = path.join(dir, 'sample.test.mjs');
fs.writeFileSync(
  setupFile,
  `export async function globalSetup() { globalThis.__gsetup = (globalThis.__gsetup || 0) + 1; }
   export async function globalTeardown() { globalThis.__gteardown = (globalThis.__gteardown || 0) + 1; }\n`,
);
fs.writeFileSync(
  testFile,
  `import test from 'node:test';
   import assert from 'node:assert/strict';
   test('alpha keep', () => { assert.equal(globalThis.__gsetup, 1); });
   test('beta skip', () => { throw new Error('should be filtered'); });\n`,
);

let xml = '';
const stream = run({
  files: [testFile],
  testNamePatterns: [/alpha/],
  globalSetupPath: setupFile,
}).compose(junit);
for await (const chunk of stream) xml += chunk;

assert.equal(globalThis.__gsetup, 1);
assert.equal(globalThis.__gteardown, 1);
assert.match(xml, /<testsuites>/);
assert.match(xml, /name="alpha keep"/);
assert.match(xml, /<skipped type="skipped"/);
console.log('test runner filters junit globalSetup ok');
"#,
        )],
        capabilities: &["assert", "fs", "path", "test"],
        error: None,
    },
];
/// Packed startup cases whose source is generated because the payload is large.
struct StartupTest {
    name: &'static str,
    directory: &'static str,
    source: fn() -> String,
    limit: Option<Duration>,
}

const STARTUP_TESTS: &[StartupTest] = &[
    // Unmodified QuickJS-NG 0.18 walks a function's variable scope linearly while
    // parsing declarations, so this 50,000-declaration fixture is quadratic (~5 s in a
    // debug build). Thinpack intentionally ships unmodified QuickJS; keep the fixture as
    // a guard against worse regressions rather than enforcing the old patched 1 s target.
    StartupTest {
        name: "packed::large-lexical-scope-startup",
        directory: "large-lexical-scope-startup",
        source: large_scope_source,
        // QuickJS' quadratic function-scope parser takes ~8 s on Linux and can
        // approach 20 s on shared macOS runners; keep a bounded guard with headroom.
        limit: Some(Duration::from_secs(30)),
    },
    StartupTest {
        name: "packed::minified-cold-startup",
        directory: "minified-cold-startup",
        source: minified_source,
        limit: Some(MINIFIED_STARTUP_LIMIT),
    },
];

pub(super) fn print_list(cli: &super::Cli) {
    for test in TESTS {
        if cli.matches(test.name) {
            println!("{}", test.name);
        }
    }
    for test in STARTUP_TESTS {
        if cli.matches(test.name) {
            println!("{}", test.name);
        }
    }
    #[cfg(unix)]
    signals::print_list(cli);
    #[cfg(unix)]
    tty::print_list(cli);
    stdin::print_list(cli);
    warm_cache::print_list(cli);
    require_extensions::print_list(cli);
    intl::print_list(cli);
    sea::print_list(cli);
}

pub(super) fn execute(cli: &super::Cli) -> bool {
    if cli.ignored == super::Ignored::Only {
        return true;
    }

    let selected: Vec<&PackedTest> = TESTS.iter().filter(|test| cli.matches(test.name)).collect();
    let startup: Vec<&StartupTest> = STARTUP_TESTS
        .iter()
        .filter(|test| cli.matches(test.name))
        .collect();
    #[cfg(unix)]
    let signal_count = signals::selected(cli).len();
    #[cfg(not(unix))]
    let signal_count = 0;
    #[cfg(unix)]
    let tty_count = tty::selected(cli).len();
    #[cfg(not(unix))]
    let tty_count = 0;
    let delegate_count = usize::from(require_extensions::matches(cli));
    let warm_count = usize::from(warm_cache::matches(cli));
    let sea_count = usize::from(sea::matches(cli));
    let test_count = selected.len()
        + startup.len()
        + stdin::selected(cli).len()
        + signal_count
        + tty_count
        + warm_count
        + delegate_count
        + sea_count
        + intl::selected(cli).len();
    if test_count == 0 {
        return true;
    }

    println!(
        "running {test_count} packed test{}",
        if test_count == 1 { "" } else { "s" }
    );
    let mut passed = 0;
    let mut failed = 0;
    run_parallel_tests(&selected, cli.threads, &mut passed, &mut failed);
    for test in startup {
        let started = Instant::now();
        report(
            test.name,
            run_startup_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    #[cfg(unix)]
    run_signals(cli, &mut passed, &mut failed);
    #[cfg(unix)]
    for test in tty::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            tty::run_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    for test in stdin::selected(cli) {
        let started = Instant::now();
        report(
            test.name(),
            stdin::run_test(test),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    if warm_cache::matches(cli) {
        let started = Instant::now();
        report(
            warm_cache::NAME,
            warm_cache::run_test(),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    if require_extensions::matches(cli) {
        let started = Instant::now();
        report(
            require_extensions::NAME,
            require_extensions::run_test(),
            started.elapsed(),
            &mut passed,
            &mut failed,
        );
    }
    run_intl_tests(cli, &mut passed, &mut failed);
    run_sea_test(cli, &mut passed, &mut failed);
    println!("packed test result: {passed} passed; {failed} failed");
    failed == 0
}

fn run_parallel_tests(
    selected: &[&PackedTest],
    threads: usize,
    passed: &mut usize,
    failed: &mut usize,
) {
    if selected.is_empty() {
        return;
    }
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(selected.len()));
    let workers = threads.min(selected.len());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(test) = selected.get(index) else {
                        break;
                    };
                    let started = Instant::now();
                    let outcome = run_test(test);
                    results.lock().expect("packed result lock").push((
                        index,
                        outcome,
                        started.elapsed(),
                    ));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("packed result lock");
    results.sort_unstable_by_key(|(index, _, _)| *index);
    for (index, outcome, took) in results {
        report(selected[index].name, outcome, took, passed, failed);
    }
}

fn run_intl_tests(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    for test in intl::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            intl::run_test(test),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

fn run_sea_test(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    if sea::matches(cli) {
        let started = Instant::now();
        report(
            sea::NAME,
            sea::run_test(),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

#[cfg(unix)]
fn run_signals(cli: &super::Cli, passed: &mut usize, failed: &mut usize) {
    for test in signals::selected(cli) {
        let started = Instant::now();
        report(
            test.name,
            signals::run_test(test),
            started.elapsed(),
            passed,
            failed,
        );
    }
}

fn report(
    name: &str,
    outcome: super::Outcome,
    took: Duration,
    passed: &mut usize,
    failed: &mut usize,
) {
    match outcome {
        super::Outcome::Passed => {
            *passed += 1;
            println!("ok {name} ({:.2}s)", took.as_secs_f64());
        }
        super::Outcome::Failed(report) => {
            *failed += 1;
            println!("FAILED {name} ({:.2}s)\n{report}", took.as_secs_f64());
        }
    }
}

fn run_test(test: &PackedTest) -> super::Outcome {
    let directory = match TempDir::new(test.directory) {
        Ok(directory) => directory,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot create test directory: {error}"));
        }
    };
    let binary =
        match build_packed_payload(test.entry, test.files, test.capabilities, directory.path()) {
            Ok(binary) => binary,
            Err(error) => {
                return super::Outcome::Failed(format!(
                    "cannot build packed test executable: {error}"
                ));
            }
        };
    if test.name == BYTECODE_CACHE_TEST_NAME {
        return run_bytecode_cache_test(&binary, directory.path());
    }
    if test.name == PROCESS_ARGV_TEST_NAME {
        return run_process_argv_test(&binary, directory.path());
    }
    if test.name == SELF_EXEC_GUARD_TEST_NAME {
        return run_self_exec_guard_test(&binary, directory.path());
    }
    if test.name == SELF_SCRIPT_TEST_NAME {
        return run_self_script_test(&binary, directory.path());
    }
    run_binary(&binary, directory.path(), test.error, None)
}

fn run_process_argv_test(binary: &Path, directory: &Path) -> super::Outcome {
    let runs: [(&str, &[&str]); 2] = [
        ("zero-argument", &[]),
        ("CLI-argument", &["--flag", "value"]),
    ];
    for (name, args) in runs {
        if let super::Outcome::Failed(report) =
            run_binary_with_args(binary, directory, args, None, None)
        {
            return super::Outcome::Failed(format!("{name} run failed:\n{report}"));
        }
    }
    super::Outcome::Passed
}

fn run_self_exec_guard_test(binary: &Path, directory: &Path) -> super::Outcome {
    let runs: [(&str, &[&str], Option<&str>); 3] = [
        (
            "direct --require argument",
            &["--require", "app-owned"],
            Some("app-arg --require app-owned"),
        ),
        (
            "one self-spawn with an app-owned --require",
            &["--self-arg-check"],
            Some("self-arg ok"),
        ),
        (
            "fork with an app-owned --require",
            &["--fork-arg-check"],
            Some("fork-arg ok"),
        ),
    ];
    for (name, args, expected_stdout) in runs {
        if let super::Outcome::Failed(report) =
            run_binary_with_args(binary, directory, args, None, expected_stdout)
        {
            return super::Outcome::Failed(format!("{name} run failed:\n{report}"));
        }
    }
    match run_binary_with_args(binary, directory, &[], Some(SELF_EXEC_GUARD_ERROR), None) {
        super::Outcome::Passed => super::Outcome::Passed,
        super::Outcome::Failed(report) => {
            super::Outcome::Failed(format!("nested self-exec run failed:\n{report}"))
        }
    }
}

fn run_self_script_test(binary: &Path, directory: &Path) -> super::Outcome {
    if let super::Outcome::Failed(report) =
        run_binary_with_args(binary, directory, &[], None, Some("self spawn script ok"))
    {
        return super::Outcome::Failed(format!("self-spawn run failed:\n{report}"));
    }
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &["/app/sub.cjs", "direct"],
        None,
        Some("SUB_RAN direct"),
    ) {
        return super::Outcome::Failed(format!("direct payload script run failed:\n{report}"));
    }
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &["--", "/app/sub.cjs", "direct-dash"],
        None,
        Some("SUB_RAN direct-dash"),
    ) {
        return super::Outcome::Failed(format!(
            "direct payload script after -- run failed:\n{report}"
        ));
    }
    let host_script = directory.join("host-arg.cjs");
    if let Err(error) = fs::write(&host_script, "console.log('HOST_SHOULD_NOT_RUN');\n") {
        return super::Outcome::Failed(format!("cannot write host script: {error}"));
    }
    let Some(host_script) = host_script.to_str() else {
        return super::Outcome::Failed("host script path is not UTF-8".to_owned());
    };
    let expected = format!("MAIN_ARGS {host_script} --direct-arg");
    if let super::Outcome::Failed(report) = run_binary_with_args(
        binary,
        directory,
        &[host_script, "--direct-arg"],
        None,
        Some(&expected),
    ) {
        return super::Outcome::Failed(format!("host script argument run failed:\n{report}"));
    }
    super::Outcome::Passed
}

fn cache_stamps(directory: &Path) -> io::Result<Vec<(PathBuf, std::time::SystemTime)>> {
    let mut stamps = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_file() && metadata.len() > 0 {
            stamps.push((entry.path(), metadata.modified()?));
        }
    }
    stamps.sort();
    Ok(stamps)
}

fn run_bytecode_cache_test(binary: &Path, directory: &Path) -> super::Outcome {
    let cache_directory = directory.join("bytecode-cache");
    if let Err(error) = fs::create_dir(&cache_directory) {
        return super::Outcome::Failed(format!("cannot create bytecode cache directory: {error}"));
    }

    let mut first_run = Vec::new();
    for run in 1..=2 {
        let mut command = Command::new(binary);
        command
            .current_dir(directory)
            .env("THINPACK_BC_CACHE_DIR", &cache_directory)
            .stdin(Stdio::null());
        if let super::Outcome::Failed(report) =
            run_command(command, None, Some("bytecode cache app ok"), None)
        {
            return super::Outcome::Failed(format!("packed run {run} failed:\n{report}"));
        }
        if run == 1 {
            // A cache hit must leave the files from the first run untouched;
            // rewriting them on every run defeats the cache.
            thread::sleep(Duration::from_millis(20));
            first_run = match cache_stamps(&cache_directory) {
                Ok(stamps) if !stamps.is_empty() => stamps,
                Ok(_) => {
                    return super::Outcome::Failed(
                        "THINPACK_BC_CACHE_DIR had no non-empty cache files after the first packed run"
                            .to_owned(),
                    );
                }
                Err(error) => {
                    return super::Outcome::Failed(format!(
                        "cannot read bytecode cache directory: {error}"
                    ));
                }
            };
        }
    }

    match cache_stamps(&cache_directory) {
        Ok(second_run) if second_run == first_run => super::Outcome::Passed,
        Ok(_) => super::Outcome::Failed(
            "bytecode cache files were rewritten on the second run instead of read".to_owned(),
        ),
        Err(error) => {
            super::Outcome::Failed(format!("cannot read bytecode cache directory: {error}"))
        }
    }
}

fn run_startup_test(test: &StartupTest) -> super::Outcome {
    let directory = match TempDir::new(test.directory) {
        Ok(directory) => directory,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot create test directory: {error}"));
        }
    };
    let source = (test.source)();
    let files = [("/app/main.js", source.as_str())];
    let binary = match build_packed_payload("/app/main.js", &files, &[], directory.path()) {
        Ok(binary) => binary,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot build packed test executable: {error}"));
        }
    };

    let started = Instant::now();
    let outcome = run_binary(&binary, directory.path(), None, Some(STARTUP_MARKER));
    let elapsed = started.elapsed();
    if let Some(limit) = test.limit
        && matches!(outcome, super::Outcome::Passed)
        && elapsed > limit
    {
        return super::Outcome::Failed(format!(
            "startup took {:.2}s, exceeding {} ms",
            elapsed.as_secs_f64(),
            limit.as_millis()
        ));
    }
    outcome
}

fn large_scope_source() -> String {
    let mut source = String::with_capacity(1_100_000);
    source.push_str("function require_coreV1Api(){if(false){\n");
    for index in 0..50_000 {
        writeln!(source, "const value_{index}=0;").expect("writing to a String cannot fail");
    }
    source.push_str("}}\nconsole.log('startup complete');\n");
    source
}

fn minified_source() -> String {
    let mut source = String::with_capacity(700_000);
    source.push_str("function require_coreV1Api(){if(false){");
    for index in 0..50_000 {
        write!(source, "value_{}({index});", index % 16).expect("writing to a String cannot fail");
    }
    source.push_str("}}\nconsole.log('startup complete');\n");
    source
}

fn build_packed_payload(
    entry: &str,
    source_files: &[(&str, &str)],
    capability_roots: &[&str],
    directory: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    build_packed_payload_with_assets(entry, source_files, &[], capability_roots, directory)
}

fn build_packed_payload_with_assets(
    entry: &str,
    source_files: &[(&str, &str)],
    asset_files: &[(&str, &[u8])],
    capability_roots: &[&str],
    directory: &Path,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let runtime = Path::new(env!("CARGO_BIN_EXE_thinpack-rt"));
    let template = runtime_template(runtime)?;
    let mut blob = Vec::new();
    let mut files = Vec::with_capacity(source_files.len());
    for &(path, source) in source_files {
        let offset = u64::try_from(blob.len())?;
        let contents = source.as_bytes();
        let length = u32::try_from(contents.len())?;
        files.push(FileRecord {
            path: path.to_owned(),
            offset,
            length,
        });
        blob.extend_from_slice(contents);
    }
    let mut assets = Vec::with_capacity(asset_files.len());
    for &(key, contents) in asset_files {
        let offset = u64::try_from(blob.len())?;
        let length = u32::try_from(contents.len())?;
        assets.push(AssetRecord {
            key: key.to_owned(),
            offset,
            length,
        });
        blob.extend_from_slice(contents);
    }

    let capabilities = capabilities(capability_roots);
    let manifest = Manifest {
        entry: entry.to_owned(),
        capabilities,
        conditions: Vec::new(),
        template,
        files,
        formats: Vec::new(),
        assets,
    };
    #[cfg(windows)]
    let name = "packed-test.exe";
    #[cfg(not(windows))]
    let name = "packed-test";
    let path = directory.join(name);
    // Stream the template directly into the artifact instead of reading the
    // whole runtime and allocating another full-size buffer per test.
    thinpack_pack::write_artifact(runtime, &manifest, &blob, Compression::None, &path)?;
    fs::set_permissions(&path, fs::metadata(runtime)?.permissions())?;
    Ok(path)
}

struct TemplateCache {
    runtime: PathBuf,
    template: Result<Template, String>,
}

static TEMPLATE_CACHE: OnceLock<TemplateCache> = OnceLock::new();

fn runtime_template(runtime: &Path) -> Result<Template, Box<dyn std::error::Error>> {
    let cache = TEMPLATE_CACHE.get_or_init(|| TemplateCache {
        runtime: runtime.to_owned(),
        template: inspect_template(runtime).map_err(|error| error.to_string()),
    });
    if cache.runtime != runtime {
        return inspect_template(runtime);
    }
    cache.template.clone().map_err(Into::into)
}

fn inspect_template(runtime: &Path) -> Result<Template, Box<dyn std::error::Error>> {
    let output = Command::new(runtime).arg("--template-info").output()?;
    if !output.status.success() {
        return Err(format!(
            "{} --template-info failed: {}",
            runtime.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    let output = String::from_utf8(output.stdout)?;
    let mut version = None;
    let mut backend = None;
    let mut capabilities_hash = None;
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "version" => version = Some(value.to_owned()),
            "backend" => backend = Some(value.to_owned()),
            "capabilities-hash" => {
                capabilities_hash = Some(u64::from_str_radix(value.trim_start_matches("0x"), 16)?);
            }
            _ => {}
        }
    }

    Ok(Template {
        version: version.ok_or("runtime reported no version")?,
        backend: thinpack_pack::Backend::parse(&backend.ok_or("runtime reported no backend")?)
            .ok_or("runtime reported an unknown backend")?,
        capabilities_hash: capabilities_hash.ok_or("runtime reported no capabilities hash")?,
    })
}

fn capabilities(roots: &[&str]) -> Vec<String> {
    let mut names: BTreeSet<String> = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect();
    let roots: Vec<String> = roots.iter().map(|name| (*name).to_owned()).collect();
    names.extend(
        thinpack_caps::closure(&roots)
            .expect("packed test roots are known capabilities")
            .into_iter()
            .map(|module| module.name.to_owned()),
    );
    names.into_iter().collect()
}

fn run_binary(
    binary: &Path,
    directory: &Path,
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
) -> super::Outcome {
    run_binary_with_args(binary, directory, &[], expected, expected_stdout)
}

fn run_binary_with_args(
    binary: &Path,
    directory: &Path,
    args: &[&str],
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
) -> super::Outcome {
    let mut command = Command::new(binary);
    command.args(args);
    command.current_dir(directory).stdin(Stdio::null());
    run_command(command, expected, expected_stdout, None)
}

type StdinWriter = Box<dyn FnOnce(ChildStdin) -> io::Result<()> + Send>;

fn spawn_test_command(command: &mut Command) -> io::Result<std::process::Child> {
    // Another worker may be writing a different packed executable while this
    // thread forks; the forked child briefly inherits that writable descriptor
    // until exec, which can make execve return ETXTBSY. Retry the short race.
    for attempt in 0..200 {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && attempt < 199 => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the retry loop returns on the final attempt")
}

fn run_command(
    mut command: Command,
    expected: Option<&[&str]>,
    expected_stdout: Option<&str>,
    write_stdin: Option<StdinWriter>,
) -> super::Outcome {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    super::configure_process_group(&mut command);
    let mut child = match spawn_test_command(&mut command) {
        Ok(child) => child,
        Err(error) => {
            return super::Outcome::Failed(format!("cannot spawn packed executable: {error}"));
        }
    };
    let pid = child.id();
    let writer = write_stdin.map(|write| {
        let input = child.stdin.take().expect("test stdin is piped");
        thread::spawn(move || write(input))
    });
    let Some(stdout) = child.stdout.take() else {
        return super::Outcome::Failed("packed executable stdout is not piped".to_owned());
    };
    let Some(stderr) = child.stderr.take() else {
        return super::Outcome::Failed("packed executable stderr is not piped".to_owned());
    };
    let stdout = thread::spawn(move || super::read_all(stdout));
    let stderr = thread::spawn(move || super::read_all(stderr));

    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut timed_out = false;
    let mut poll = super::wait::PollDelay::new();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                return super::Outcome::Failed(format!(
                    "cannot wait for packed executable: {error}"
                ));
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            super::kill_process_group(pid);
            if let Err(error) = child.kill() {
                return super::Outcome::Failed(format!(
                    "cannot kill timed-out packed test: {error}"
                ));
            }
            match child.wait() {
                Ok(status) => break status,
                Err(error) => {
                    return super::Outcome::Failed(format!(
                        "cannot reap timed-out packed test: {error}"
                    ));
                }
            }
        }
        poll.sleep();
    };

    super::kill_process_group(pid);
    let stdout = super::read(stdout);
    let stderr = super::read(stderr);
    let output = format!("{stdout}{stderr}");
    if !timed_out {
        match expected {
            Some(fragments)
                if !status.success()
                    && fragments.iter().all(|fragment| output.contains(fragment)) =>
            {
                return super::Outcome::Passed;
            }
            None if status.success()
                && expected_stdout.is_none_or(|fragment| stdout.contains(fragment)) =>
            {
                return finish_stdin(writer);
            }
            _ => {}
        }
    }

    let reason = if timed_out {
        format!("timed out after {} ms", TEST_TIMEOUT.as_millis())
    } else if let Some(fragments) = expected {
        format!(
            "expected a failure whose output contains {fragments:?}, got {}",
            super::describe_status(status)
        )
    } else if let Some(fragment) = expected_stdout.filter(|_| status.success()) {
        format!("expected stdout to contain {fragment:?}")
    } else {
        format!("exited with {}", super::describe_status(status))
    };
    let mut report = format!("{reason}\n");
    if !stdout.is_empty() {
        report.push_str("\n----- stdout -----\n");
        report.push_str(&super::truncate(&stdout));
    }
    if !stderr.is_empty() {
        report.push_str("\n----- stderr -----\n");
        report.push_str(&super::truncate(&stderr));
    }
    super::Outcome::Failed(report)
}

fn finish_stdin(writer: Option<thread::JoinHandle<io::Result<()>>>) -> super::Outcome {
    match writer.map(thread::JoinHandle::join) {
        None | Some(Ok(Ok(()))) => super::Outcome::Passed,
        Some(Ok(Err(error))) => super::Outcome::Failed(format!("cannot write test stdin: {error}")),
        Some(Err(_)) => super::Outcome::Failed("test stdin writer panicked".to_owned()),
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-packed-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
