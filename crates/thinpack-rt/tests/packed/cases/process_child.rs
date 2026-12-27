use super::super::{
    NODE_OPTIONS_ISOLATION_TEST_NAME, PROCESS_ARGV_TEST_NAME, PackedTest,
    SELF_EXEC_GUARD_TEST_NAME, SELF_SCRIPT_TEST_NAME,
};

pub(super) const TESTS: &[PackedTest] = &[
    PackedTest {
        name: "packed::os-host-metrics",
        directory: "os-host-metrics",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::child-process-ipc",
        directory: "child-process-ipc",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::child-process-fork",
        directory: "child-process-fork",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { fork } = require('node:child_process');

assert.throws(
  () => fork('/__thinpack__/worker.cjs', [], { stdio: ['ignore', 'pipe', 'pipe'] }),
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
  const child = fork('/__thinpack__/worker.cjs', ['-e', 'two words'], {
    stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
    env: { ...process.env, FORK_MARK: 'yes' },
    argv0: 'custom-fork',
    execArgv: ['--title=worker'],
  });
  assert.deepEqual(child.spawnargs, [
    'custom-fork', '--title=worker', '/__thinpack__/worker.cjs', '-e', 'two words',
  ]);
  child.send({ ping: 'ping' });
  const result = await collect(child);
  assert.equal(result.code, 0, result.stderr);
  assert.equal(result.signal, null);
  assert.match(result.stdout, /worker-stdout/);
  assert.deepEqual(result.message, {
    echo: 'ping',
    argv: [process.execPath, '/__thinpack__/worker.cjs', '-e', 'two words'],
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

  const esmChild = fork('/__thinpack__/worker.mjs', [], { silent: true });
  esmChild.send({ ping: 'esm' });
  const esmResult = await collect(esmChild);
  assert.equal(esmResult.code, 0, esmResult.stderr);
  assert.equal(esmResult.message.echo, 'esm');

  // Stream objects in a stdio slot (nodemon's default fork shape) forward
  // the stream's descriptor to the child.
  const streamChild = fork('/__thinpack__/worker-quiet.cjs', [], {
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
  const exitChild = fork('/__thinpack__/worker-exit.cjs', [], { silent: true });
  const exitResult = await collect(exitChild);
  assert.equal(exitResult.code, 0, exitResult.stderr);
  assert.match(exitResult.stdout, /worker-exit/);

  // A child that only sends and returns still flushes its message before exit.
  const sendChild = fork('/__thinpack__/worker-send.cjs', [], { silent: true });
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
                "/__thinpack__/worker.cjs",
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
                "/__thinpack__/worker.mjs",
                r"
process.on('message', (message) => {
  process.send({ echo: message.ping });
  process.disconnect();
});
",
            ),
            (
                "/__thinpack__/worker-quiet.cjs",
                r"
process.on('message', (message) => {
  process.send({ echo: message.ping });
  process.disconnect();
});
",
            ),
            (
                "/__thinpack__/worker-exit.cjs",
                "console.log('worker-exit');\n",
            ),
            (
                "/__thinpack__/worker-send.cjs",
                "process.send({ echo: 'send-only' });\n",
            ),
        ],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-shell",
        directory: "child-process-shell",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync, spawn, spawnSync } = require('node:child_process');

if (process.platform === 'win32') {
  console.log('child_process payload executable ok');
} else {
  const tool = '/__thinpack__/bin/echo-tool';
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

  // A staged native child cannot read the virtual /__thinpack__ tree, so payload file
  // arguments are materialized to host paths for the child.
  const readTool = '/__thinpack__/bin/read-tool';
  const payloadData = '/__thinpack__/data/input.txt';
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
  const readVersion = '/__thinpack__/bin/read-version';
  const deepScript = '/__thinpack__/node_modules/payload-pkg/lib/deep/script.js';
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
                "/__thinpack__/bin/echo-tool",
                "#!/bin/sh\nprintf 'tool:%s:%s' \"$1\" \"$2\"\n",
            ),
            ("/__thinpack__/bin/read-tool", "#!/bin/sh\ncat \"$1\"\n"),
            (
                "/__thinpack__/bin/read-version",
                "#!/bin/sh\ndir=$(dirname \"$1\")\nwhile [ \"$dir\" != \"/\" ] && [ ! -f \"$dir/package.json\" ]; do\n  dir=$(dirname \"$dir\")\ndone\ncat \"$dir/package.json\"\n",
            ),
            ("/__thinpack__/data/input.txt", "payload file argument\n"),
            (
                "/__thinpack__/package.json",
                r#"{"name":"root","version":"0.0.1"}"#,
            ),
            (
                "/__thinpack__/node_modules/payload-pkg/package.json",
                r#"{"name":"payload-pkg","version":"9.8.7"}"#,
            ),
            (
                "/__thinpack__/node_modules/payload-pkg/lib/deep/script.js",
                "console.log('payload pkg script');\n",
            ),
        ],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::child-process-advanced-ipc",
        directory: "child-process-advanced-ipc",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork } = require('node:child_process');

(async () => {
  const child = fork('/__thinpack__/worker.cjs', [], {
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
                "/__thinpack__/worker.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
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

  const child = fork('/__thinpack__/worker.cjs', ['--v8-options'], { silent: true });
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
                "/__thinpack__/worker.cjs",
                "process.send({ args: process.argv.slice(2) });\n",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::cluster-fork",
        directory: "cluster-fork",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const cluster = require('node:cluster');

assert.equal(process.argv[1], '/__thinpack__/main.cjs');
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
  assert.equal(process.argv[1], '/__thinpack__/main.cjs');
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        name: "packed::process-env-export",
        directory: "process-env-export",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            "import { env, pid } from 'node:process';\nif (env !== process.env) throw new Error('env mismatch');\nif (pid !== process.pid) throw new Error('pid mismatch');\nconsole.log('process exports ok');\n",
        )],
        capabilities: &[],
        error: None,
    },
    PackedTest {
        name: SELF_EXEC_GUARD_TEST_NAME,
        directory: "self-exec-guard",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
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
  const child = fork('/__thinpack__/worker.cjs', ['--require', 'fork-owned'], { silent: true });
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
    '/__thinpack__/preflight.cjs',
    '--import',
    'file:///__thinpack__/loader.mjs',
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
                "/__thinpack__/worker.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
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
                "/__thinpack__/sub.cjs",
                r"
const assert = require('node:assert/strict');
assert.equal(process.argv[1], '/__thinpack__/sub.cjs');
assert.equal(__filename, '/__thinpack__/sub.cjs');
assert.equal(__dirname, '/__thinpack__');
assert.equal(require.main, module);
console.log('SUB_RAN', process.argv.slice(2).join(' '));
",
            ),
            (
                "/__thinpack__/sub.mjs",
                r"
import assert from 'node:assert/strict';
assert.equal(process.argv[1], '/__thinpack__/sub.mjs');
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
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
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

const child = '/__thinpack__/child.js';
const noext = '/__thinpack__/child';
const cases = [
  [['--', child, 'HELLO'], 'CHILD|HELLO|/__thinpack__/child.js|/__thinpack__/child.js'],
  [[child, 'HELLO'], 'CHILD|HELLO|/__thinpack__/child.js|/__thinpack__/child.js'],
  [['--', noext, 'HELLO'], 'CHILD|HELLO|/__thinpack__/child|/__thinpack__/child.js'],
  [[noext, 'HELLO'], 'CHILD|HELLO|/__thinpack__/child|/__thinpack__/child.js'],
  [['--', child, 'HELLO', '--', 'TAIL'], 'CHILD|HELLO|/__thinpack__/child.js|/__thinpack__/child.js|--|TAIL'],
];
for (const [args, expected] of cases) {
  assert.equal(run(args), expected, `spawn ${JSON.stringify(args)}`);
}

// @babel/node re-executes process.execPath with `-- <extensionless> --version`.
const chain = run(['--', '/__thinpack__/entry', '--version', '--', 'null']);
assert.equal(chain, 'ENTRY|/__thinpack__/entry|/__thinpack__/entry.js|--version|--|null');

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
            ("/__thinpack__/package.json", r#"{"type": "module"}"#),
            (
                "/__thinpack__/child.js",
                r"
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
console.log(
  ['CHILD', process.argv[2], process.argv[1], fileURLToPath(import.meta.url), ...process.argv.slice(3)].join('|'),
);
",
            ),
            (
                "/__thinpack__/entry.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
assert.equal(process.argv[1], '/__thinpack__/main.js');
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
    PackedTest {
        name: "packed::stdio-writable-sink",
        directory: "stdio-writable-sink",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::bytecode-cache-env",
        directory: "bytecode-cache-env",
        entry: "/__thinpack__/main.js",
        files: &[
            (
                "/__thinpack__/main.js",
                "const assert = require('node:assert/strict');\n\
                 const value = require('./dependency.js');\n\
                 assert.equal(value, 42);\n\
                 console.log('bytecode cache app ok');\n",
            ),
            ("/__thinpack__/dependency.js", "module.exports = 42;\n"),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::process-esm-exports",
        directory: "process-esm-exports",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        name: "packed::process-source-maps-surface",
        directory: "process-source-maps-surface",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        name: "packed::process-versions-undici-present",
        directory: "process-versions-undici-present",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');
const proc = require('node:process');
const v8 = require('node:v8');
const expected = {
  amaro: '1.1.11',
  ares: '1.34.9',
  brotli: '1.2.1',
  libffi: '3.8.0',
  llhttp: '9.4.4',
  modules: '147',
  napi: '10',
  ncrypto: '0.0.1',
  nghttp2: '1.70.0',
  node: '26.13.1',
  openssl: '3.5.9',
  sqlite: '3.54.1',
  thinpack: '0.8.14',
  undici: '8.12.4',
  v8: '14.6.202.34-node.40',
  zlib: '1.3.2.1-motley-456ae73',
  zstd: '1.5.7',
};
assert.deepEqual(Object.keys(process.versions).sort(), Object.keys(expected).sort());
for (const [name, value] of Object.entries(expected)) {
  assert.equal(process.versions[name], value, name);
}
assert.equal(process.features.uv, false);
for (const absent of [
  'acorn',
  'ada',
  'cldr',
  'icu',
  'lief',
  'merve',
  'nbytes',
  'nghttp3',
  'ngtcp2',
  'simdjson',
  'simdutf',
  'tz',
  'unicode',
  'uv',
  'uvwasi',
]) {
  assert.equal(process.versions[absent], undefined, absent);
  assert.equal(Object.hasOwn(process.versions, absent), false, absent);
  assert.equal(absent in process.versions, false, absent);
}
assert.equal(proc.versions, process.versions);
assert.equal(v8.getV8Version(), process.versions.v8);
console.log('linked capability versions present ok');
",
        )],
        capabilities: &[
            "assert", "crypto", "dns", "fetch", "ffi", "http", "http2", "napi", "sqlite",
            "ts_strip", "v8", "zlib",
        ],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-optional-libs-omitted",
        directory: "process-versions-optional-libs-omitted",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');
const modules = globalThis.__thinpack_builtin_modules;
for (const builtin of [
  'node:crypto',
  'node:dns',
  'node:ffi',
  'node:http',
  'node:http2',
  'node:sqlite',
  'node:thinpack/internal/undici',
  'node:v8',
  'node:zlib',
]) {
  const index = modules.indexOf(builtin);
  assert.notEqual(index, -1, builtin);
  modules.splice(index, 1);
}
assert.equal(typeof globalThis.__thinpack.core.ops.op_module_strip_typescript_types, 'function');
delete globalThis.__thinpack.core.ops.op_module_strip_typescript_types;
assert.equal(typeof globalThis.__thinpack.core.ops.op_napi_available, 'function');
delete globalThis.__thinpack.core.ops.op_napi_available;

assert.deepEqual(Object.keys(process.versions).sort(), [
  'modules',
  'node',
  'thinpack',
]);
assert.equal(process.features.uv, false);
for (const name of [
  'amaro',
  'ares',
  'brotli',
  'libffi',
  'llhttp',
  'napi',
  'ncrypto',
  'nghttp2',
  'openssl',
  'sqlite',
  'undici',
  'uv',
  'v8',
  'zlib',
  'zstd',
  'acorn',
  'ada',
  'cldr',
  'icu',
  'lief',
  'merve',
  'nbytes',
  'nghttp3',
  'ngtcp2',
  'simdjson',
  'simdutf',
  'tz',
  'unicode',
  'uvwasi',
]) {
  assert.equal(process.versions[name], undefined, name);
  assert.equal(Object.hasOwn(process.versions, name), false, name);
  assert.equal(name in process.versions, false, name);
}
assert.deepEqual({ ...process.versions }, {
  node: '26.13.1',
  thinpack: '0.8.14',
  modules: '147',
});
assert.equal(Object.keys(globalThis).includes('__thinpack_async_hooks_active'), false);
assert.equal(
  Object.getOwnPropertyDescriptor(globalThis, '__thinpack_async_hooks_active')?.enumerable,
  false,
);
console.log('optional library versions omitted ok');
",
        )],
        capabilities: &["assert", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-selective-capabilities",
        directory: "process-versions-selective-capabilities",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r"
import assert from 'node:assert/strict';

const modules = globalThis.__thinpack_builtin_modules;
for (const builtin of [
  'node:crypto',
  'node:ffi',
  'node:sqlite',
  'node:thinpack/internal/undici',
  'node:v8',
]) {
  const index = modules.indexOf(builtin);
  assert.notEqual(index, -1, builtin);
  modules.splice(index, 1);
}
delete globalThis.__thinpack.core.ops.op_napi_available;

const { versions } = await import('node:process');
assert.equal(versions, process.versions);
assert.deepEqual(Object.keys(versions).sort(), [
  'amaro',
  'ares',
  'brotli',
  'llhttp',
  'modules',
  'nghttp2',
  'node',
  'thinpack',
  'zlib',
  'zstd',
]);
assert.equal(versions.amaro, '1.1.11');
assert.equal(versions.ares, '1.34.9');
assert.equal(versions.brotli, '1.2.1');
assert.equal(versions.llhttp, '9.4.4');
assert.equal(versions.nghttp2, '1.70.0');
assert.equal(versions.zlib, '1.3.2.1-motley-456ae73');
assert.equal(versions.zstd, '1.5.7');
for (const absent of ['napi', 'openssl', 'ncrypto', 'libffi', 'sqlite', 'undici', 'uv', 'v8', 'icu', 'uvwasi']) {
  assert.equal(Object.hasOwn(versions, absent), false, absent);
  assert.equal(versions[absent], undefined, absent);
}
console.log('selective capability versions ok');
",
        )],
        capabilities: &[
            "assert", "dns", "http", "http2", "process", "ts_strip", "zlib",
        ],
        error: None,
    },
    PackedTest {
        name: "packed::process-versions-node-gyp-build-discovery",
        directory: "process-versions-node-gyp-build-discovery",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
            r"
const assert = require('node:assert/strict');
// Compute the target tags node-gyp-build@4 derives from process.versions and
// select the matching N-API prebuild filename for usb@2.19.2.
const abi = process.versions.modules;
const uv = (process.versions.uv || '').split('.')[0];
assert.equal(process.versions.uv, undefined);
assert.equal(uv, '');
assert.equal(process.features.uv, false);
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
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::os-process-priority",
        directory: "os-process-priority",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::process-main-module",
        directory: "process-main-module",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
assert.ok(process.mainModule);
assert.equal(process.mainModule, require.main);
assert.equal(process.mainModule.filename, '/__thinpack__/main.cjs');
assert.equal(process.mainModule.id, '/__thinpack__/main.cjs');
assert.equal(require('./child.cjs'), '/__thinpack__/main.cjs');
console.log('process.mainModule ok');
",
            ),
            (
                "/__thinpack__/child.cjs",
                "module.exports = require.main ? require.main.filename : null;\n",
            ),
        ],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::os-freemem-memavailable",
        directory: "os-freemem-memavailable",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        name: "packed::stdin-non-tty-surface",
        directory: "stdin-non-tty-surface",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::sea-default-not-sea",
        directory: "sea-default-not-sea",
        entry: "/__thinpack__/main.js",
        files: &[(
            "/__thinpack__/main.js",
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
        name: "packed::process-report-uncaught-exception",
        directory: "process-report-uncaught-exception",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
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
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r#"
const assert = require('node:assert/strict');
const { fork, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

if (process.argv[2] === '--env-file=/nonexistent.env') {
  console.log('BARE_APP_FLAG', JSON.stringify(process.argv.slice(2)));
  process.exit(0);
}

const version = spawnSync(process.execPath, ['-v'], { encoding: 'utf8' });
assert.equal(version.status, 0);
assert.equal(version.stdout.trim(), process.version);

const printed = spawnSync(process.execPath, ['-p', '20 + 22'], { encoding: 'utf8' });
assert.equal(printed.status, 0);
assert.equal(printed.stdout.trim(), '42');

const envFile = path.join(process.cwd(), 'test.env');
fs.writeFileSync(envFile, '# comment\nFROM_DOTENV=hello_sea\nexport QUOTED="line1\\nline2"\n');

// Explicit CLI `--env-file=<path>` and `--env-file <path>` work on self-exec.
const evalInline = spawnSync(
  process.execPath,
  [`--env-file=${envFile}`, '-e', 'console.log(process.env.FROM_DOTENV + "|" + JSON.stringify(process.env.QUOTED))'],
  { encoding: 'utf8' },
);
assert.equal(evalInline.status, 0, evalInline.stderr);
assert.equal(evalInline.stdout.trim(), 'hello_sea|"line1\\nline2"');

const evalSplit = spawnSync(
  process.execPath,
  ['--env-file', envFile, '--env-file-if-exists=/nonexistent.env', '-e', 'console.log(process.env.FROM_DOTENV)'],
  { encoding: 'utf8' },
);
assert.equal(evalSplit.status, 0, evalSplit.stderr);
assert.equal(evalSplit.stdout.trim(), 'hello_sea');

const scriptRes = spawnSync(
  process.execPath,
  [`--env-file=${envFile}`, '/__thinpack__/sub.cjs', 'extra'],
  { encoding: 'utf8' },
);
assert.equal(scriptRes.status, 0, scriptRes.stderr);
assert.equal(scriptRes.stdout.trim(), 'SUB hello_sea extra');

// A bare `--env-file=...` without an eval/script target stays an ordinary app argument.
const bareFlag = spawnSync(process.execPath, ['--env-file=/nonexistent.env'], { encoding: 'utf8' });
assert.equal(bareFlag.status, 0, bareFlag.stderr);
assert.equal(bareFlag.stdout.trim(), 'BARE_APP_FLAG ["--env-file=/nonexistent.env"]');

// Host NODE_OPTIONS is ignored even on self-exec children (neither crashes nor injects).
const ignoredMissing = spawnSync(
  process.execPath,
  ['-e', 'console.log(String(process.env.FROM_DOTENV))'],
  {
    encoding: 'utf8',
    env: { ...process.env, NODE_OPTIONS: '--env-file=/nonexistent.env' },
  },
);
assert.equal(ignoredMissing.status, 0, ignoredMissing.stderr);
assert.equal(ignoredMissing.stdout.trim(), 'undefined');

const ignoredPresent = spawnSync(
  process.execPath,
  ['-e', 'console.log(String(process.env.FROM_DOTENV))'],
  {
    encoding: 'utf8',
    env: { ...process.env, NODE_OPTIONS: `--env-file=${envFile}` },
  },
);
assert.equal(ignoredPresent.status, 0, ignoredPresent.stderr);
assert.equal(ignoredPresent.stdout.trim(), 'undefined');

// Explicit `fork` execArgv `--env-file` still loads the requested env file.
(async () => {
  const child = fork('/__thinpack__/worker.cjs', [], {
    silent: true,
    execArgv: [`--env-file=${envFile}`, '--env-file-if-exists=/nonexistent.env'],
  });
  let msg;
  child.on('message', (value) => { msg = value; });
  const code = await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', resolve);
  });
  assert.equal(code, 0);
  assert.deepEqual(msg, { fromDotenv: 'hello_sea', quoted: 'line1\nline2' });
  console.log('self exec flags and env file ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
"#,
            ),
            (
                "/__thinpack__/sub.cjs",
                "console.log('SUB', process.env.FROM_DOTENV, process.argv[2]);\n",
            ),
            (
                "/__thinpack__/worker.cjs",
                "process.send({ fromDotenv: process.env.FROM_DOTENV, quoted: process.env.QUOTED });\n",
            ),
        ],
        capabilities: &["assert", "child_process", "fs", "path"],
        error: None,
    },
    PackedTest {
        name: NODE_OPTIONS_ISOLATION_TEST_NAME,
        directory: "node-options-isolation",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork, spawnSync } = require('node:child_process');

assert.equal(process.env.THINPACK_INJECTED_SECRET, undefined);
assert.equal(process.env.FROM_HOST_NODE_OPTIONS, undefined);

const ver = spawnSync(process.execPath, ['-v'], { encoding: 'utf8' });
assert.equal(ver.status, 0, ver.stderr);
assert.equal(ver.stdout.trim(), process.version);

const evalChild = spawnSync(
  process.execPath,
  ['-e', 'console.log(JSON.stringify([process.env.THINPACK_INJECTED_SECRET ?? null, process.env.FROM_HOST_NODE_OPTIONS ?? null]))'],
  { encoding: 'utf8' },
);
assert.equal(evalChild.status, 0, evalChild.stderr);
assert.equal(evalChild.stdout.trim(), '[null,null]');

(async () => {
  const child = fork('/__thinpack__/worker.cjs', [], { silent: true });
  let msg;
  child.on('message', (value) => { msg = value; });
  const code = await new Promise((resolve, reject) => {
    child.on('error', reject);
    child.on('close', resolve);
  });
  assert.equal(code, 0);
  assert.deepEqual(msg, { secret: null, fromHost: null });
  console.log('node options isolation ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/__thinpack__/worker.cjs",
                "process.send({ secret: process.env.THINPACK_INJECTED_SECRET ?? null, fromHost: process.env.FROM_HOST_NODE_OPTIONS ?? null });\n",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::process-exec-path",
        directory: "process-exec-path",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const proc = require('node:process');

const mode = process.argv[2];
if (mode === 'probe') {
  const chdirTarget = process.argv[3];
  const initialExecPath = process.execPath;
  process.chdir(chdirTarget);
  assert.equal(process.execPath, initialExecPath);
  assert.equal(proc.execPath, initialExecPath);
  assert.equal(process.argv[0], initialExecPath);
  assert.equal(path.isAbsolute(process.execPath), true);
  assert.equal(fs.statSync(process.execPath).isFile(), true);
  // Spawning process.execPath after chdir must succeed even when this process
  // was started via relative path, $PATH, or symlink.
  const nested = spawnSync(process.execPath, ['ping'], { encoding: 'utf8' });
  assert.equal(nested.status, 0, nested.stderr);
  assert.equal(nested.stdout.trim(), 'pong');
  console.log(JSON.stringify({
    execPath: process.execPath,
    argv0: process.argv0,
    argvZero: process.argv[0],
  }));
} else if (mode === 'ping') {
  console.log('pong');
} else {
  const exe = process.execPath;
  assert.equal(path.isAbsolute(exe), true);
  assert.equal(fs.statSync(exe).isFile(), true);
  assert.equal(process.argv[0], exe);
  const exeReal = fs.realpathSync(exe);
  const exeDir = path.dirname(exe);
  const exeBase = path.basename(exe);
  const otherDir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-execpath-'));
  try {
    // 1. Invoked via relative path `./<binary>`, then chdir to another directory.
    const relCmd = process.platform === 'win32' ? `.\\${exeBase}` : `./${exeBase}`;
    const rel = spawnSync(relCmd, ['probe', otherDir], {
      cwd: exeDir,
      encoding: 'utf8',
    });
    assert.equal(rel.status, 0, rel.stderr);
    const relData = JSON.parse(rel.stdout.trim());
    assert.equal(path.isAbsolute(relData.execPath), true);
    assert.equal(fs.realpathSync(relData.execPath), exeReal);
    assert.equal(relData.argvZero, relData.execPath);
    assert.equal(relData.argv0, relCmd);

    // 2. Invoked via bare binary name through $PATH, then chdir to another directory.
    const pathSep = process.platform === 'win32' ? ';' : ':';
    const existingPath = process.env.PATH ?? process.env.Path ?? '';
    const pathEnv = {
      ...process.env,
      PATH: `${exeDir}${pathSep}${existingPath}`,
    };
    const viaPath = spawnSync(exeBase, ['probe', otherDir], {
      cwd: otherDir,
      env: pathEnv,
      encoding: 'utf8',
    });
    assert.equal(viaPath.status, 0, viaPath.stderr);
    const pathData = JSON.parse(viaPath.stdout.trim());
    assert.equal(path.isAbsolute(pathData.execPath), true);
    assert.equal(fs.realpathSync(pathData.execPath), exeReal);
    assert.equal(pathData.argvZero, pathData.execPath);
    assert.equal(pathData.argv0, exeBase);

    // 3. Invoked via a symlink on POSIX: execPath resolves to the real executable
    //    while process.argv0 preserves the symlink invocation spelling.
    if (process.platform !== 'win32') {
      const linkDir = fs.mkdtempSync(path.join(os.tmpdir(), 'thinpack-execlink-'));
      try {
        const linkName = 'aliased-cli';
        fs.symlinkSync(exe, path.join(linkDir, linkName));
        const linkCmd = `./${linkName}`;
        const viaLink = spawnSync(linkCmd, ['probe', otherDir], {
          cwd: linkDir,
          encoding: 'utf8',
        });
        assert.equal(viaLink.status, 0, viaLink.stderr);
        const linkData = JSON.parse(viaLink.stdout.trim());
        assert.equal(path.isAbsolute(linkData.execPath), true);
        assert.equal(fs.realpathSync(linkData.execPath), exeReal);
        assert.equal(linkData.argvZero, linkData.execPath);
        assert.equal(linkData.argv0, linkCmd);
      } finally {
        fs.rmSync(linkDir, { recursive: true, force: true });
      }
    }
    console.log('process execPath ok');
  } finally {
    fs.rmSync(otherDir, { recursive: true, force: true });
  }
}
",
        )],
        capabilities: &["assert", "child_process", "fs", "os", "path", "process"],
        error: None,
    },
    PackedTest {
        name: "packed::structured-clone-errors",
        directory: "structured-clone-errors",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const {
  BroadcastChannel,
  MessageChannel,
  Worker,
  markAsUncloneable,
  receiveMessageOnPort,
} = require('node:worker_threads');

(async () => {
  // 1. Ensure unrs-resolver is NOT hijacked in packed binaries.
  assert.throws(
    () => require('unrs-resolver'),
    (error) => error.code === 'MODULE_NOT_FOUND',
  );

  // 2. globalThis.structuredClone for Error, native subclasses, AggregateError,
  //    DOMException, custom Error subclasses, and cycles.
  const domErr = new DOMException('operation aborted', 'AbortError');
  const customDom = new DOMException('custom detail', 'CustomDOMError');
  const rootCause = new RangeError('out of range');
  const cyc = new TypeError('cyclic-type', { cause: rootCause });
  cyc.cause = cyc;
  const agg = new AggregateError([new SyntaxError('bad syntax'), domErr], 'aggregate', {
    cause: rootCause,
  });
  agg.errors.push(agg);

  class CustomError extends Error {
    constructor(msg, opts) {
      super(msg, opts);
      this.name = 'CustomError';
      this.extra = 123;
    }
  }
  const customErr = new CustomError('from custom', { cause: domErr });

  const payload = {
    evalErr: new EvalError('e'),
    refErr: new ReferenceError('r'),
    uriErr: new URIError('u'),
    cyc,
    agg,
    domErr,
    customDom,
    customErr,
  };

  const verifyClone = (out) => {
    assert.ok(out.evalErr instanceof EvalError);
    assert.equal(out.evalErr.message, 'e');
    assert.ok(out.refErr instanceof ReferenceError);
    assert.ok(out.uriErr instanceof URIError);

    assert.ok(out.cyc instanceof TypeError);
    assert.equal(out.cyc.message, 'cyclic-type');
    assert.equal(out.cyc.cause, out.cyc);
    assert.equal(typeof out.cyc.stack, 'string');

    assert.ok(out.agg instanceof AggregateError);
    assert.equal(out.agg.message, 'aggregate');
    assert.equal(out.agg.errors.length, 3);
    assert.ok(out.agg.errors[0] instanceof SyntaxError);
    assert.equal(out.agg.errors[0].message, 'bad syntax');
    assert.equal(out.agg.errors[1], out.domErr);
    assert.equal(out.agg.errors[2], out.agg);
    assert.ok(out.agg.cause instanceof RangeError);
    assert.equal(out.agg.cause.message, 'out of range');

    assert.ok(out.domErr instanceof DOMException);
    assert.equal(out.domErr.name, 'AbortError');
    assert.equal(out.domErr.message, 'operation aborted');
    assert.equal(out.domErr.code, 20);
    assert.equal(typeof out.domErr.stack, 'string');

    assert.ok(out.customDom instanceof DOMException);
    assert.equal(out.customDom.name, 'CustomDOMError');
    assert.equal(out.customDom.message, 'custom detail');
    assert.equal(out.customDom.code, 0);

    assert.equal(Object.getPrototypeOf(out.customErr), Error.prototype);
    assert.equal(out.customErr.name, 'Error');
    assert.equal(out.customErr.message, 'from custom');
    assert.equal(out.customErr.cause, out.domErr);
    assert.equal(out.customErr.extra, undefined);
  };

  verifyClone(structuredClone(payload));

  // markAsUncloneable rejects Error and DOMException.
  const markedErr = new Error('no');
  markAsUncloneable(markedErr);
  assert.throws(() => structuredClone(markedErr), { name: 'DataCloneError', code: 25 });
  const markedDom = new DOMException('no', 'NotFoundError');
  markAsUncloneable(markedDom);
  assert.throws(() => structuredClone(markedDom), { name: 'DataCloneError', code: 25 });

  // 3. MessageChannel roundtrip.
  const { port1, port2 } = new MessageChannel();
  port1.postMessage(payload);
  verifyClone(receiveMessageOnPort(port2).message);
  port1.close();
  port2.close();

  // 4. BroadcastChannel roundtrip.
  const bc1 = new BroadcastChannel('err-clone-bc');
  const bc2 = new BroadcastChannel('err-clone-bc');
  const bcReceived = new Promise((resolve) => {
    bc2.onmessage = (event) => resolve(event.data);
  });
  bc1.postMessage(payload);
  verifyClone(await bcReceived);
  bc1.close();
  bc2.close();

  // 5. Worker thread (workerData + postMessage + parentPort.postMessage) roundtrip.
  const worker = new Worker(`
    const assert = require('node:assert/strict');
    const { parentPort, workerData } = require('node:worker_threads');
    assert.ok(workerData.agg instanceof AggregateError);
    assert.equal(workerData.agg.errors[2], workerData.agg);
    assert.ok(workerData.domErr instanceof DOMException);
    assert.equal(workerData.domErr.code, 20);
    assert.equal(workerData.cyc.cause, workerData.cyc);
    parentPort.once('message', (msg) => {
      assert.ok(msg.agg instanceof AggregateError);
      assert.ok(msg.domErr instanceof DOMException);
      assert.equal(msg.domErr.code, 20);
      parentPort.postMessage(msg);
    });
  `, { eval: true, workerData: payload });

  const workerReply = new Promise((resolve, reject) => {
    worker.once('error', reject);
    worker.once('message', resolve);
  });
  worker.postMessage(payload);
  verifyClone(await workerReply);
  await worker.terminate();

  console.log('structured clone errors ok');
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
        name: "packed::process-next-tick-ordering",
        directory: "process-next-tick-ordering",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
const { AsyncLocalStorage, createHook } = require('node:async_hooks');

// 1. CJS top-level ordering: nextTick before Promise.then and queueMicrotask,
//    plus nested nextTick FIFO and extra arguments.
const topOrder = [];
Promise.resolve().then(() => topOrder.push('promise'));
queueMicrotask(() => topOrder.push('microtask'));
process.nextTick((a, b) => {
  topOrder.push(`nextTick:${a}:${b}`);
  process.nextTick(() => topOrder.push('nextTick-nested'));
}, 'x', 42);

// 2. Rejected promise handled inside process.nextTick must NOT emit unhandledRejection.
let unexpectedUnhandled = false;
process.on('unhandledRejection', () => {
  unexpectedUnhandled = true;
});
const deferredHandled = Promise.reject(new Error('handled-in-tick'));
process.nextTick(() => {
  deferredHandled.catch(() => {});
});

// 3. Inside Promise.then and queueMicrotask: scheduled nextTick drains BEFORE
//    subsequent Promise.then and queueMicrotask jobs.
const promiseOrder = [];
Promise.resolve().then(() => {
  promiseOrder.push('p1');
  Promise.resolve().then(() => promiseOrder.push('p1-then'));
  queueMicrotask(() => promiseOrder.push('p1-qm'));
  process.nextTick(() => {
    promiseOrder.push('p1-nt');
    process.nextTick(() => promiseOrder.push('p1-nt-nested'));
  });
});
Promise.resolve().then(() => promiseOrder.push('p2'));
queueMicrotask(() => {
  promiseOrder.push('qm1');
  process.nextTick(() => promiseOrder.push('qm1-nt'));
});
queueMicrotask(() => promiseOrder.push('qm2'));

// 4. Inside setTimeout and setImmediate.
const timeoutOrder = [];
setTimeout(() => {
  Promise.resolve().then(() => timeoutOrder.push('promise'));
  queueMicrotask(() => timeoutOrder.push('microtask'));
  process.nextTick(() => timeoutOrder.push('nextTick'));
}, 1);

const immediateOrder = [];
setImmediate(() => {
  Promise.resolve().then(() => immediateOrder.push('promise'));
  queueMicrotask(() => immediateOrder.push('microtask'));
  process.nextTick(() => immediateOrder.push('nextTick'));
});

// 5. AsyncLocalStorage propagation across nextTick, nested nextTick,
//    Promise.then -> nextTick, enterWith isolation, and async_hooks TickObject lifecycle.
const als = new AsyncLocalStorage();
const alsResults = [];
const hookEvents = [];
const hook = createHook({
  init(asyncId, type) {
    if (type === 'TickObject') hookEvents.push(`init:${asyncId}`);
  },
  before(asyncId) {
    if (hookEvents.includes(`init:${asyncId}`)) hookEvents.push(`before:${asyncId}`);
  },
  after(asyncId) {
    if (hookEvents.includes(`init:${asyncId}`)) hookEvents.push(`after:${asyncId}`);
  },
});
hook.enable();

als.run('outer-store', () => {
  process.nextTick(() => {
    alsResults.push(`tick:${als.getStore()}`);
    process.nextTick(() => {
      alsResults.push(`nested:${als.getStore()}`);
    });
  });
  Promise.resolve().then(() => {
    alsResults.push(`promise:${als.getStore()}`);
    process.nextTick(() => {
      alsResults.push(`promise-tick:${als.getStore()}`);
    });
  });
});
process.nextTick(() => {
  alsResults.push(`outside:${als.getStore()}`);
});

// 6. Throwing in nextTick still drains remaining queued ticks BEFORE promises
//    when uncaughtException handles the error.
const throwOrder = [];
setTimeout(() => {
  const onUncaught = (error) => {
    throwOrder.push(`uncaught:${error.message}`);
    process.nextTick(() => throwOrder.push('tick-from-uncaught'));
  };
  process.once('uncaughtException', onUncaught);
  Promise.resolve().then(() => throwOrder.push('promise-after-throw'));
  queueMicrotask(() => throwOrder.push('microtask-after-throw'));
  process.nextTick(() => {
    throwOrder.push('tick-1');
    throw new Error('tick-boom');
  });
  process.nextTick(() => throwOrder.push('tick-2'));
}, 20);

// 7. enterWith inside a tick does not leak into sibling ticks,
//    and long nextTick chains compact cleanly.
const enterWithOrder = [];
let chainCount = 0;
setTimeout(() => {
  hook.disable();
  const isolatedAls = new AsyncLocalStorage();
  process.nextTick(() => {
    isolatedAls.enterWith('leaked');
    enterWithOrder.push(`first:${isolatedAls.getStore()}`);
    process.nextTick(() => {
      enterWithOrder.push(`child:${isolatedAls.getStore()}`);
    });
  });
  process.nextTick(() => {
    enterWithOrder.push(`sibling:${isolatedAls.getStore()}`);
  });

  const step = () => {
    chainCount += 1;
    if (chainCount < 5000) process.nextTick(step);
  };
  process.nextTick(step);
}, 40);

setTimeout(() => {
  assert.equal(unexpectedUnhandled, false);
  assert.deepEqual(topOrder, ['nextTick:x:42', 'nextTick-nested', 'promise', 'microtask']);
  assert.deepEqual(promiseOrder, [
    'p1', 'p2', 'qm1', 'qm2', 'p1-then', 'p1-qm', 'p1-nt', 'qm1-nt', 'p1-nt-nested',
  ]);
  assert.deepEqual(timeoutOrder, ['nextTick', 'promise', 'microtask']);
  assert.deepEqual(immediateOrder, ['nextTick', 'promise', 'microtask']);
  assert.deepEqual(alsResults, [
    'tick:outer-store',
    'outside:undefined',
    'nested:outer-store',
    'promise:outer-store',
    'promise-tick:outer-store',
  ]);
  assert.ok(hookEvents.some((e) => e.startsWith('init:')));
  assert.ok(hookEvents.some((e) => e.startsWith('before:')));
  assert.ok(hookEvents.some((e) => e.startsWith('after:')));
  assert.deepEqual(throwOrder, [
    'tick-1',
    'uncaught:tick-boom',
    'tick-2',
    'tick-from-uncaught',
    'promise-after-throw',
    'microtask-after-throw',
  ]);
  assert.deepEqual(enterWithOrder, ['first:leaked', 'sibling:undefined', 'child:leaked']);
  assert.equal(chainCount, 5000);
  console.log('process nextTick ordering ok');
}, 80);
",
        )],
        capabilities: &["assert", "async_hooks", "timers"],
        error: None,
    },
    PackedTest {
        name: "packed::process-next-tick-esm",
        directory: "process-next-tick-esm",
        entry: "/__thinpack__/main.mjs",
        files: &[(
            "/__thinpack__/main.mjs",
            r"
import assert from 'node:assert/strict';
import { AsyncLocalStorage } from 'node:async_hooks';

// 1. ESM top-level ordering before top-level await.
const topOrder = [];
Promise.resolve().then(() => {
  topOrder.push('promise');
  process.nextTick(() => topOrder.push('nextTick-from-promise'));
});
queueMicrotask(() => topOrder.push('microtask'));
process.nextTick(() => topOrder.push('nextTick'));

// 2. AsyncLocalStorage across nextTick in ESM.
const als = new AsyncLocalStorage();
let alsSeen;
als.run('esm-ctx', () => {
  process.nextTick(() => {
    alsSeen = als.getStore();
  });
});

// 3. Ordering after top-level await.
await Promise.resolve();
const afterAwaitOrder = [];
Promise.resolve().then(() => afterAwaitOrder.push('promise'));
queueMicrotask(() => afterAwaitOrder.push('microtask'));
process.nextTick(() => afterAwaitOrder.push('nextTick'));

// 4. Ordering inside setTimeout in ESM.
const timerOrder = [];
setTimeout(() => {
  Promise.resolve().then(() => timerOrder.push('promise'));
  queueMicrotask(() => timerOrder.push('microtask'));
  process.nextTick(() => timerOrder.push('nextTick'));
}, 1);

setTimeout(() => {
  assert.deepEqual(topOrder, ['promise', 'microtask', 'nextTick', 'nextTick-from-promise']);
  assert.equal(alsSeen, 'esm-ctx');
  assert.deepEqual(afterAwaitOrder, ['promise', 'microtask', 'nextTick']);
  assert.deepEqual(timerOrder, ['nextTick', 'promise', 'microtask']);
  console.log('process nextTick esm ok');
}, 30);
",
        )],
        capabilities: &["assert", "async_hooks", "timers"],
        error: None,
    },
    PackedTest {
        name: "packed::process-next-tick-uncaught-fatal",
        directory: "process-next-tick-uncaught-fatal",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
process.nextTick(() => {
  throw new Error('fatal-tick-boom');
});
process.nextTick(() => {
  // Must never run after an unhandled fatal tick exception; exiting 0 here
  // makes the test fail if the second tick executes.
  process.exit(0);
});
",
        )],
        capabilities: &[],
        error: Some(&["fatal-tick-boom"]),
    },
    PackedTest {
        name: "packed::child-process-fork-send-then-exit",
        directory: "child-process-fork-send-then-exit",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const { fork } = require('node:child_process');

const runChild = (script, options, onSpawn) =>
  new Promise((resolve, reject) => {
    const child = fork(script, [], { silent: true, ...options });
    const messages = [];
    let stderr = '';
    child.stderr.on('data', (chunk) => { stderr += chunk; });
    child.on('message', (msg) => messages.push(msg));
    child.on('error', reject);
    child.on('close', (code, signal) => resolve({ code, signal, messages, stderr }));
    onSpawn?.(child);
  });

(async () => {
  // 1. Classic repro: child receives message, calls process.send(reply); process.exit(0);
  const classic = await runChild('/__thinpack__/reply-exit.cjs', {}, (child) => {
    child.send({ ping: 'hello-ipc' });
  });
  assert.equal(classic.code, 0, classic.stderr);
  assert.deepEqual(classic.messages, [{ pong: 'hello-ipc' }]);

  // 2. Burst of rapid messages immediately followed by process.exit(0) preserves FIFO order.
  const burst = await runChild('/__thinpack__/burst-exit.cjs', {});
  assert.equal(burst.code, 0, burst.stderr);
  assert.equal(burst.messages.length, 25);
  for (let i = 0; i < 25; i += 1) {
    assert.deepEqual(burst.messages[i], { seq: i });
  }

  // 3. Large payload exceeding OS socket send buffer immediately followed by process.exit(0).
  const size = 1024 * 1024;
  const large = await runChild('/__thinpack__/large-exit.cjs', {}, (child) => {
    child.send({ size });
  });
  assert.equal(large.code, 0, large.stderr);
  assert.equal(large.messages.length, 1);
  assert.equal(large.messages[0].len, size);
  assert.equal(large.messages[0].payload.length, size);
  assert.equal(large.messages[0].payload[0], 'Z');
  assert.equal(large.messages[0].payload[size - 1], 'Z');

  // 4. Advanced serialization mode with process.send(); process.exit(0).
  const advanced = await runChild(
    '/__thinpack__/advanced-exit.cjs',
    { serialization: 'advanced' },
    (child) => {
      child.send(new Map([['ping', 'binary']]));
    },
  );
  assert.equal(advanced.code, 0, advanced.stderr);
  assert.equal(advanced.messages.length, 1);
  assert.ok(advanced.messages[0] instanceof Map);
  assert.equal(advanced.messages[0].get('echo'), 'binary');
  assert.deepEqual(Array.from(advanced.messages[0].get('bytes')), [1, 2, 3]);

  // 5. Message sent inside process 'exit' listener still reaches parent.
  const fromExit = await runChild('/__thinpack__/exit-listener-send.cjs', {});
  assert.equal(fromExit.code, 0, fromExit.stderr);
  assert.deepEqual(fromExit.messages, [{ fromExit: true }]);

  console.log('child_process fork send+exit ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
",
            ),
            (
                "/__thinpack__/reply-exit.cjs",
                r"
process.on('message', (msg) => {
  process.send({ pong: msg.ping });
  process.exit(0);
});
",
            ),
            (
                "/__thinpack__/burst-exit.cjs",
                r"
for (let i = 0; i < 25; i += 1) {
  process.send({ seq: i });
}
process.exit(0);
",
            ),
            (
                "/__thinpack__/large-exit.cjs",
                r"
process.on('message', (msg) => {
  process.send({ len: msg.size, payload: 'Z'.repeat(msg.size) });
  process.exit(0);
});
",
            ),
            (
                "/__thinpack__/advanced-exit.cjs",
                r"
process.on('message', (msg) => {
  process.send(new Map([['echo', msg.get('ping')], ['bytes', new Uint8Array([1, 2, 3])]]));
  process.exit(0);
});
",
            ),
            (
                "/__thinpack__/exit-listener-send.cjs",
                r"
process.on('exit', () => {
  process.send({ fromExit: true });
});
process.exit(0);
",
            ),
        ],
        capabilities: &["assert", "child_process"],
        error: None,
    },
    PackedTest {
        name: "packed::util-parse-env",
        directory: "util-parse-env",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r#"
const assert = require('node:assert/strict');
const util = require('node:util');

const parsed = util.parseEnv([
  '# leading comment',
  'BASIC=basic',
  '  SPACED_KEY = trimmed value  ',
  'export EXPORTED=yes',
  'export=literal',
  "SINGLE='a # b\\nc'",
  'DOUBLE="expand\\nlines"',
  'BACKTICK=`a "b" \'c\'`',
  'INLINE=foo # trailing comment',
  'INLINE_TIGHT=foo#bar',
  'EMPTY=',
  'EQ=a=b=c',
  'MULTI="line1\r\nline2"',
  'UNCLOSED="',
  'AFTER_UNCLOSED=ok',
  'DUP=first',
  'DUP=second',
  '__proto__=safe',
].join('\r\n'));

assert.equal(Object.getPrototypeOf(parsed), null);
assert.deepEqual(parsed, {
  __proto__: null,
  BASIC: 'basic',
  SPACED_KEY: 'trimmed value',
  EXPORTED: 'yes',
  export: 'literal',
  SINGLE: 'a # b\\nc',
  DOUBLE: 'expand\nlines',
  BACKTICK: 'a "b" \'c\'',
  INLINE: 'foo',
  INLINE_TIGHT: 'foo',
  EMPTY: '',
  EQ: 'a=b=c',
  MULTI: 'line1\nline2',
  UNCLOSED: '"',
  AFTER_UNCLOSED: 'ok',
  DUP: 'second',
  ['__proto__']: 'safe',
});

assert.deepEqual(util.parseEnv(''), { __proto__: null });
for (const bad of [null, undefined, 123, {}, []]) {
  assert.throws(() => util.parseEnv(bad), { code: 'ERR_INVALID_ARG_TYPE' });
}
console.log('util.parseEnv ok');
"#,
        )],
        capabilities: &["assert", "util"],
        error: None,
    },
    PackedTest {
        name: "packed::process-features-capability-gated",
        directory: "process-features-capability-gated",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
// Simulate a minimal linked runtime without `tls` or `ts_strip` (matching
// `packed::process-versions-selective-capabilities` in the all-features debug binary).
const modules = globalThis.__thinpack_builtin_modules;
const tlsIndex = modules.indexOf('node:tls');
assert.notEqual(tlsIndex, -1);
modules.splice(tlsIndex, 1);
delete globalThis.__thinpack.core.ops.op_module_strip_typescript_types;

assert.equal(process.features.tls, false);
assert.equal(process.features.tls_alpn, false);
assert.equal(process.features.tls_sni, false);
assert.equal(process.features.typescript, false);
assert.equal(process.features.require_module, true);
assert.equal(process.features.uv, false);
assert.equal(process.features.sea, false);
assert.equal(process.getBuiltinModule('nonexistent'), undefined);
assert.equal(process.getBuiltinModule('sqlite'), undefined);
console.log('process.features gated ok');
",
        )],
        capabilities: &["assert"],
        error: None,
    },
    PackedTest {
        name: "packed::vfs-fd-spawn-sync-ebadf",
        directory: "vfs-fd-spawn-sync-ebadf",
        entry: "/__thinpack__/main.cjs",
        files: &[
            (
                "/__thinpack__/main.cjs",
                r"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { spawnSync } = require('node:child_process');

if (process.platform === 'win32') {
  console.log('vfs fd spawnSync ok');
} else {
  const vfsFd = fs.openSync('/__thinpack__/data.txt', 'r');
  try {
    const result = spawnSync('/bin/true', [], { stdio: [vfsFd, 'pipe', 'pipe'] });
    assert.ok(result.error instanceof Error, 'expected spawnSync EBADF error');
    assert.equal(result.error.code, 'EBADF');
    assert.equal(result.error.syscall, 'spawnSync /bin/true');
    assert.ok(typeof result.error.errno === 'number' && result.error.errno < 0);
    assert.ok(
      !result.error.message.includes('os error 9'),
      `leaked raw Rust error: ${result.error.message}`,
    );
  } finally {
    fs.closeSync(vfsFd);
  }
  console.log('vfs fd spawnSync ok');
}
",
            ),
            ("/__thinpack__/data.txt", "hello vfs\n"),
        ],
        capabilities: &["assert", "child_process", "fs"],
        error: None,
    },
    PackedTest {
        name: "packed::intl-prototype-methods-packed",
        directory: "intl-prototype-methods-packed",
        entry: "/__thinpack__/main.cjs",
        files: &[(
            "/__thinpack__/main.cjs",
            r"
const assert = require('node:assert/strict');
assert.equal((1234.5).toLocaleString('en-US', { style: 'currency', currency: 'USD' }), '$1,234.50');
assert.equal((1234567.89).toLocaleString('de-DE'), '1.234.567,89');
assert.equal(
  new Date('2026-12-27T12:34:56Z').toLocaleDateString('en-US', {
    weekday: 'long',
    timeZone: 'UTC',
  }),
  'Sunday',
);
assert.equal(
  new Date('2026-12-27T12:34:56Z').toLocaleDateString('zh-CN', {
    weekday: 'long',
    timeZone: 'UTC',
  }),
  '星期日',
);
assert.equal('file2'.localeCompare('file10', 'en', { numeric: true }), -1);
const segs = Array.from(
  new Intl.Segmenter('zh-CN', { granularity: 'word' }).segment('我喜欢编程语言'),
  (s) => s.segment,
);
assert.ok(segs.length > 1, `expected CJK segmentation, got ${JSON.stringify(segs)}`);
console.log('packed intl prototypes ok');
",
        )],
        capabilities: &["assert", "intl"],
        error: None,
    },
];
