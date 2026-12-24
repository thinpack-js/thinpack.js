use super::super::PackedTest;

pub(super) const TESTS: &[PackedTest] = &[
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
                include_str!("../../../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../../../tests/fixtures/tls/server.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../../../tests/fixtures/tls/server.key"),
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
                "../../../../../tests/node/compat/test/parallel/test-thinpack-net-early-write.js"
            ),
        )],
        capabilities: &["assert", "net"],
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
                include_str!("../../../../../tests/fixtures/tls/duplex.cjs"),
            ),
            (
                "/app/ca.pem",
                include_str!("../../../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../../../tests/fixtures/tls/server.key"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../../../tests/fixtures/tls/server.pem"),
            ),
        ],
        capabilities: &["assert", "events", "fs", "net", "stream", "tls"],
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
        name: "packed::net-listen-default-address",
        directory: "net-listen-default-address",
        entry: "/app/main.js",
        files: &[(
            "/app/main.js",
            include_str!(
                "../../../../../tests/node/compat/test/parallel/test-thinpack-net-listen-default-address.js"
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
                "../../../../../tests/node/compat/test/parallel/test-thinpack-net-socket-address.js"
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
                include_str!("../../../../../tests/fixtures/tls/ca.pem"),
            ),
            (
                "/app/server.pem",
                include_str!("../../../../../tests/fixtures/tls/server.pem"),
            ),
            (
                "/app/server.key",
                include_str!("../../../../../tests/fixtures/tls/server.key"),
            ),
        ],
        capabilities: &["assert", "fs", "http", "https", "stream"],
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
];
