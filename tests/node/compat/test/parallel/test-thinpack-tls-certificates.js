'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const tls = require('node:tls');

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', 'tls', name),
);
const key = fixture('server.key');
const cert = fixture('server.pem');
const certDer = Buffer.from(
  cert.toString().split('-----')[2].replace(/\s/g, ''),
  'base64',
);
const ca = fixture('ca.pem');

const fingerprint = (algorithm, data) => {
  const hex = createHash(algorithm).update(data).digest('hex').toUpperCase();
  return hex.match(/../g).join(':');
};

const listen = (server) => new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(0, '127.0.0.1', resolve);
});
const secure = (socket) => new Promise((resolve, reject) => {
  socket.once('secureConnect', resolve);
  socket.once('error', reject);
});
const close = (socket) => new Promise((resolve) => {
  if (socket.destroyed || socket.closed) {
    resolve();
    return;
  }
  socket.once('close', resolve);
  socket.destroy();
});

(async () => {
  const defaultCAs = tls.getCACertificates('default');
  assert.ok(Array.isArray(defaultCAs));
  assert.ok(defaultCAs.length > 0);
  assert.ok(defaultCAs.every((pem) => pem.startsWith('-----BEGIN CERTIFICATE-----\n')));
  assert.ok(Array.isArray(tls.getCACertificates('system')));
  assert.ok(Array.isArray(tls.getCACertificates('bundled')));
  assert.throws(() => tls.getCACertificates('bogus'), { code: 'ERR_INVALID_ARG_VALUE' });
  assert.throws(() => tls.getCACertificates(5), { code: 'ERR_INVALID_ARG_TYPE' });
  assert.ok(Array.isArray(tls.rootCertificates));
  assert.equal(tls.getCACertificates('default'), tls.getCACertificates('default'));
  assert.ok(Object.isFrozen(tls.getCACertificates('default')));

  const wildcardCert = {
    subject: { CN: 'fallback.example' },
    subjectaltname: 'DNS:*.example.com, IP Address:127.0.0.1',
  };
  assert.equal(tls.checkServerIdentity('api.example.com', wildcardCert), undefined);
  assert.equal(tls.checkServerIdentity('127.0.0.1', wildcardCert), undefined);
  assert.equal(
    tls.checkServerIdentity('a.b.example.com', wildcardCert).code,
    'ERR_TLS_CERT_ALTNAME_INVALID',
  );
  assert.equal(
    tls.checkServerIdentity('127.0.0.2', wildcardCert).code,
    'ERR_TLS_CERT_ALTNAME_INVALID',
  );

  let serverSocket;
  const accepted = new Promise((resolve) => {
    serverSocket = resolve;
  });
  const server = tls.createServer({ key, cert }, (socket) => {
    socket.on('error', () => {});
    socket.on('data', (chunk) => socket.write(chunk));
    serverSocket(socket);
  });
  await listen(server);
  const port = server.address().port;
  try {
    const client = tls.connect({ port, host: '127.0.0.1', servername: 'localhost', ca });
    assert.equal(client.getPeerCertificate().subject, undefined);
    assert.equal(client.getPeerCertificate().raw, undefined);
    assert.equal(client.getSession(), undefined);
    await secure(client);
    assert.equal(client.authorized, true);

    const peer = client.getPeerCertificate();
    assert.deepEqual({ ...peer.subject }, { CN: '127.0.0.1' });
    assert.deepEqual({ ...peer.issuer }, { CN: 'thinpack-test-ca' });
    assert.equal(
      peer.subjectaltname,
      'DNS:localhost, IP Address:127.0.0.1',
    );
    assert.equal(peer.ca, false);
    assert.equal(peer.bits, 2048);
    assert.equal(peer.exponent, '0x10001');
    assert.equal(peer.modulus.length, 512);
    assert.equal(peer.pubkey.length, 294);
    assert.equal(peer.valid_from, 'Nov 16 18:04:29 2026 GMT');
    assert.equal(peer.valid_to, 'Nov 13 18:04:29 2036 GMT');
    assert.equal(peer.fingerprint, fingerprint('sha1', peer.raw));
    assert.equal(peer.fingerprint256, fingerprint('sha256', peer.raw));
    assert.equal(peer.fingerprint512, fingerprint('sha512', peer.raw));
    assert.equal(peer.serialNumber, '5F2D1FA907589EFAC296D4520AC006FEED1A569D');
    assert.deepEqual(peer.ext_key_usage, ['1.3.6.1.5.5.7.3.1']);
    assert.ok(Buffer.isBuffer(peer.raw));
    assert.ok(peer.raw.equals(certDer));
    assert.equal(peer.infoAccess, undefined);
    assert.equal(peer.asn1Curve, undefined);
    assert.equal(peer.nistCurve, undefined);

    const detailed = client.getPeerCertificate(true);
    assert.deepEqual({ ...detailed.subject }, { CN: '127.0.0.1' });
    assert.deepEqual({ ...detailed.issuerCertificate.subject }, { CN: 'thinpack-test-ca' });
    assert.equal(detailed.issuerCertificate.ca, true);
    assert.equal(detailed.issuerCertificate.issuerCertificate,
                 detailed.issuerCertificate);

    assert.equal(client.getProtocol(), 'TLSv1.3');
    const cipher = client.getCipher();
    assert.equal(cipher.version, 'TLSv1.3');
    assert.equal(cipher.standardName.startsWith('TLS_'), true);
    assert.equal(cipher.name.length > 0, true);
    const session = client.getSession();
    assert.ok(Buffer.isBuffer(session));
    assert.ok(session.length > 0);
    assert.equal(client.isSessionReused(), false);
    const peerServer = await accepted;
    assert.ok(Buffer.isBuffer(peerServer.getSession()));
    assert.ok(peerServer.getSession().length > 0);
    assert.deepEqual(peerServer.getPeerCertificate(), {});
    assert.equal(peerServer.isSessionReused(), false);

    const echoed = new Promise((resolve) => client.once('data', resolve));
    client.write('certificate-roundtrip');
    assert.equal(String(await echoed), 'certificate-roundtrip');
    const closed = close(client);
    client.end();
    await closed;

    // A replaced hook decides the identity after rustls verifies the chain;
    // returning nothing allows a name rustls itself would reject.
    let checked = 0;
    let checkedHost;
    let checkedPeer;
    const custom = tls.connect({
      port,
      host: '127.0.0.1',
      servername: 'wrong.example',
      ca,
      checkServerIdentity(host, certificate) {
        checked += 1;
        checkedHost = host;
        checkedPeer = certificate;
        return undefined;
      },
    });
    await secure(custom);
    assert.equal(checked, 1);
    assert.equal(checkedHost, 'wrong.example');
    assert.equal(checkedPeer.subject.CN, '127.0.0.1');
    assert.ok(checkedPeer.raw.equals(certDer));
    assert.equal(custom.authorized, true);
    await close(custom);

    // Returning an Error fails the connect with that error intact.
    let failedChecks = 0;
    const rejected = tls.connect({
      port,
      host: '127.0.0.1',
      servername: 'localhost',
      ca,
      checkServerIdentity() {
        failedChecks += 1;
        const error = new Error('pinned certificate mismatch');
        error.code = 'ERR_TLS_PIN_MISMATCH';
        return error;
      },
    });
    const failure = await new Promise((resolve) => {
      rejected.once('secureConnect', () => resolve(null));
      rejected.once('error', resolve);
    });
    assert.equal(failedChecks, 1);
    assert.equal(failure.code, 'ERR_TLS_PIN_MISMATCH');
    assert.equal(failure.message, 'pinned certificate mismatch');
    await close(rejected);

    // The default hook keeps the hostname mismatch rejected by rustls.
    const mismatch = tls.connect({
      port,
      host: '127.0.0.1',
      servername: 'wrong.example',
      ca,
    });
    const mismatchError = await new Promise((resolve) => {
      mismatch.once('secureConnect', () => resolve(null));
      mismatch.once('error', resolve);
    });
    assert.equal(mismatchError.code, 'ERR_TLS_CERT_ALTNAME_INVALID');
    await close(mismatch);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
  console.log('tls certificate, session, and checkServerIdentity ok');
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
