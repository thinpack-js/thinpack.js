'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const tls = require('node:tls');
const http2 = require('node:http2');

if (process.platform === 'win32') {
  console.log('http2 unix socket tests skipped on Windows');
  process.exit(0);
}

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', 'tls', name),
);
const key = fixture('server.key');
const cert = fixture('server.pem');
const ca = fixture('ca.pem');

const request = (session, headers) => new Promise((resolve, reject) => {
  const stream = session.request(headers);
  stream.once('error', reject);
  let body = '';
  stream.on('data', (chunk) => { body += chunk; });
  stream.once('end', () => resolve(body));
  stream.end();
});

(async () => {
  const plainPath = `/tmp/thinpack-h2-${process.pid}-${Date.now()}.sock`;
  try { fs.unlinkSync(plainPath); } catch {}
  const plainServer = http2.createServer();
  plainServer.on('stream', (stream, headers) => {
    stream.respond({ ':status': 200 });
    stream.end(`plain:${headers[':path']}`);
  });
  await new Promise((resolve, reject) => {
    plainServer.once('error', reject);
    plainServer.listen(plainPath, resolve);
  });
  assert.equal(plainServer.address(), plainPath);
  try {
    const session = http2.connect('http://localhost', {
      createConnection: () => net.connect(plainPath),
    });
    session.once('error', () => {});
    await new Promise((resolve, reject) => {
      session.once('connect', resolve);
      session.once('error', reject);
    });
    assert.equal(await request(session, { ':path': '/unix' }), 'plain:/unix');
    const closed = new Promise((resolve) => session.once('close', resolve));
    session.close();
    await closed;
  } finally {
    await new Promise((resolve) => plainServer.close(resolve));
  }
  assert.equal(fs.existsSync(plainPath), false);

  const securePath = `/tmp/thinpack-h2s-${process.pid}-${Date.now()}.sock`;
  try { fs.unlinkSync(securePath); } catch {}
  const secureServer = http2.createSecureServer({ key, cert });
  secureServer.on('stream', (stream, headers) => {
    stream.respond({ ':status': 200 });
    stream.end(`secure:${headers[':path']}`);
  });
  await new Promise((resolve, reject) => {
    secureServer.once('error', reject);
    secureServer.listen(securePath, resolve);
  });
  assert.equal(secureServer.address(), securePath);
  try {
    const session = http2.connect('https://localhost', {
      createConnection: () => tls.connect({
        path: securePath,
        ca,
        servername: 'localhost',
        ALPNProtocols: ['h2'],
      }),
    });
    session.once('error', () => {});
    await new Promise((resolve, reject) => {
      session.once('connect', resolve);
      session.once('error', reject);
    });
    assert.equal(await request(session, { ':path': '/secure' }), 'secure:/secure');
    const closed = new Promise((resolve) => session.once('close', resolve));
    session.close();
    await closed;
  } finally {
    await new Promise((resolve) => secureServer.close(resolve));
  }
  assert.equal(fs.existsSync(securePath), false);

  console.log('http2 unix socket listeners and clients ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
