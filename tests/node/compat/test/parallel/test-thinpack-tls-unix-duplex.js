'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const tls = require('node:tls');
const { duplexPair } = require('node:stream');

if (process.platform === 'win32') {
  console.log('tls unix sockets and duplex tests skipped on Windows');
  process.exit(0);
}

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', 'tls', name),
);
const key = fixture('server.key');
const cert = fixture('server.pem');
const ca = fixture('ca.pem');

const listen = (server, target) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(target, resolve);
});
const secure = (socket) => new Promise((resolve, reject) => {
  socket.once('secureConnect', resolve);
  socket.once('error', reject);
});
const closed = (socket) => new Promise((resolve) => {
  if (socket.destroyed || socket.closed) {
    resolve();
    return;
  }
  socket.once('close', resolve);
  socket.destroy();
});

(async () => {
  const socketPath = path.join(`/tmp`, `thinpack-tls-${process.pid}-${Date.now()}.sock`);
  try { fs.unlinkSync(socketPath); } catch {}
  const server = tls.createServer({ key, cert }, (socket) => {
    socket.on('error', () => {});
    socket.on('data', (chunk) => socket.write(chunk));
  });
  await listen(server, socketPath);
  assert.equal(server.address(), socketPath);
  try {
    const client = tls.connect({ path: socketPath, ca, servername: 'localhost' });
    await secure(client);
    assert.equal(client.authorized, true);
    assert.deepEqual({ ...client.getPeerCertificate().subject }, { CN: '127.0.0.1' });
    assert.ok(Buffer.isBuffer(client.getSession()));
    const echoed = new Promise((resolve) => client.once('data', resolve));
    client.write('unix-tls');
    assert.equal(String(await echoed), 'unix-tls');
    const done = closed(client);
    client.end();
    await done;
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
  assert.equal(fs.existsSync(socketPath), false);

  const [serverSide, clientSide] = duplexPair();
  const duplexServer = new tls.TLSSocket(serverSide, {
    isServer: true,
    secureContext: tls.createSecureContext({ key, cert, ALPNProtocols: ['h1'] }),
  });
  const serverErrors = [];
  duplexServer.on('error', (error) => serverErrors.push(error));
  const serverSecured = new Promise((resolve) => duplexServer.once('secure', resolve));
  duplexServer.on('data', (chunk) => duplexServer.write(chunk));
  duplexServer.on('end', () => duplexServer.end());
  let checkedIdentity = 0;
  const duplexClient = tls.connect({
    socket: clientSide,
    ca,
    servername: 'wrong.example',
    ALPNProtocols: ['h1'],
    checkServerIdentity(host, peer) {
      checkedIdentity += 1;
      assert.equal(host, 'wrong.example');
      assert.equal(peer.subject.CN, '127.0.0.1');
      return undefined;
    },
  });
  duplexServer._start();
  await secure(duplexClient);
  await serverSecured;
  assert.equal(checkedIdentity, 1);
  assert.equal(duplexClient.authorized, true);
  assert.equal(duplexClient.getPeerCertificate().subject.CN, '127.0.0.1');
  assert.equal(duplexClient.alpnProtocol, 'h1');
  assert.ok(Buffer.isBuffer(duplexClient.getSession()));
  assert.ok(Buffer.isBuffer(duplexServer.getSession()));
  const echoed = new Promise((resolve) => duplexClient.once('data', resolve));
  duplexClient.write('duplex-tls');
  assert.equal(String(await echoed), 'duplex-tls');
  const finish = new Promise((resolve) => duplexClient.once('close', resolve));
  duplexClient.end();
  await finish;
  const serverDone = closed(duplexServer);
  await serverDone;
  assert.deepEqual(serverErrors, []);

  console.log('tls unix socket and duplex server ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
