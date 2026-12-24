use super::super::PackedTest;

pub(super) const TESTS: &[PackedTest] = &[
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
