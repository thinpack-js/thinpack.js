use super::super::PackedTest;

pub(super) const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::text-encoder",
        directory: "text-encoder",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.mjs",
        files: &[
            (
                "/__thinpack__/main.mjs",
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
                "/__thinpack__/literal.cjs",
                "module.exports = /-256(?:color)?$/iv.test('-256');\n",
            ),
            (
                "/__thinpack__/literal.mjs",
                "export default /-256(?:color)?$/iv.test('-256');\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::regexp-legacy-statics",
        directory: "regexp-legacy-statics",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::error-paths",
        directory: "error-paths",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                r"
const assert = require('node:assert/strict');

// Resolver errors name the path the payload records, not a host rendering of it.
assert.throws(
  () => require('/__thinpack__/native.node'),
  (error) => {
    assert.match(error.message, /\/__thinpack__\/native\.node/);
    assert.doesNotMatch(error.message, /\\/);
    return true;
  },
);
",
            ),
            ("/__thinpack__/native.node", ""),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::lexical-scope-lookup-semantics",
        directory: "lexical-scope-lookup-semantics",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::ffi-dlopen",
        directory: "ffi-dlopen",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::util-diff-without-assert",
        directory: "util-diff-without-assert",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
    // An `unhandledRejection` listener must not see a main-module evaluation
    // failure: Node reports it as an uncaught exception with the rejection
    // origin, exactly like this assertion records.
    PackedTest {
        name: "packed::esm-entry-listeners",
        directory: "esm-entry-listeners",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::domain",
        directory: "domain",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::globals-encoding-and-blob-slice",
        directory: "globals-encoding-and-blob-slice",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::sqlite-multi-row-types",
        directory: "sqlite-multi-row-types",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::string-decoder-chunk-splits",
        directory: "string-decoder-chunk-splits",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::v8-serializer-surface",
        directory: "v8-serializer-surface",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        name: "packed::buffer-esm-exports",
        directory: "buffer-esm-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        name: "packed::util-aborted",
        directory: "util-aborted",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        name: "packed::v8-heap-statistics",
        directory: "v8-heap-statistics",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::domain-async",
        directory: "domain-async",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::v8-heap-snapshot",
        directory: "v8-heap-snapshot",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        name: "packed::navigator-global",
        directory: "navigator-global",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::inspector-promises",
        directory: "inspector-promises",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        name: "packed::intl-format-range-and-day-period",
        directory: "intl-format-range-and-day-period",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
];
