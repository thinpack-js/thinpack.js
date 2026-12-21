'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const fixture = (name) => fs.readFileSync(
  path.join(__dirname, '..', 'fixtures', name),
);
const richPem = fixture(path.join('crypto', 'rich.pem'));
const richDer = Buffer.from(
  richPem.toString('utf8').split('-----')[2].replace(/\s/g, ''),
  'base64',
);
const serverPem = fixture(path.join('tls', 'server.pem'));
const serverKeyPem = fixture(path.join('tls', 'server.key'));
const caPem = fixture(path.join('tls', 'ca.pem'));

const rich = new crypto.X509Certificate(richPem);
const richText = rich.toString();

assert.equal(rich.subject, [
  'C=US',
  'ST=California',
  'L=San Francisco',
  'O=Example Org',
  'OU=Test Unit',
  'CN=rich.example.com',
  'emailAddress=admin@example.com',
].join('\n'));
assert.equal(rich.issuer, rich.subject);
assert.equal(rich.validFrom, 'Dec 21 15:36:43 2026 GMT');
assert.equal(rich.validTo, 'Dec 21 15:36:43 2027 GMT');
assert.deepEqual(rich.validFromDate, new Date('2026-12-21T15:36:43.000Z'));
assert.deepEqual(rich.validToDate, new Date('2027-12-21T15:36:43.000Z'));
assert.equal(rich.serialNumber, '80A1B2');
assert.equal(
  rich.fingerprint,
  'D3:B2:B9:2C:83:72:7C:12:3A:5E:E3:41:A0:1B:52:F0:47:61:C0:65',
);
assert.equal(
  rich.fingerprint256,
  'AB:09:F7:96:56:8A:E5:B9:1E:47:EE:37:BE:78:F4:14:A9:59:33:48:F7:' +
  '81:E8:B9:A3:FC:92:DC:D5:26:C9:2A',
);
assert.equal(
  rich.fingerprint512,
  '21:15:FD:C0:4E:E5:51:7C:E8:B4:0E:5C:7D:8D:05:9F:00:A1:C9:1A:D3:' +
  'D6:8C:2B:78:E6:A8:51:13:47:3E:26:72:42:C2:20:25:ED:BF:AA:D9:9B:' +
  'A4:98:8A:8A:56:C6:E3:0A:56:E0:79:31:15:02:C1:94:F8:D0:E2:F7:4D:73',
);
assert.equal(
  rich.subjectAltName,
  'DNS:rich.example.com, DNS:*.rich.example.com, IP Address:127.0.0.1, ' +
  'IP Address:2001:DB8:0:0:0:0:0:1, email:admin@example.com, ' +
  'email:other@example.com, URI:https://rich.example.com/',
);
assert.deepEqual(rich.keyUsage, ['1.3.6.1.5.5.7.3.1', '1.3.6.1.5.5.7.3.2']);
assert.equal(
  rich.infoAccess,
  'OCSP - URI:http://ocsp.example.com/ocsp\n' +
  'CA Issuers - URI:http://example.com/ca.crt',
);
assert.equal(rich.ca, true);
assert.equal(rich.signatureAlgorithm, 'sha256WithRSAEncryption');
assert.equal(rich.signatureAlgorithmOid, '1.2.840.113549.1.1.11');
assert.equal(rich.issuerCertificate, undefined);
assert.deepEqual(rich.raw, richDer);
assert.equal(rich.raw, rich.raw);
assert.equal(rich.toString(), richText);
assert.equal(rich.toJSON(), richText);
assert.equal(richText.endsWith('\n'), true);

const publicKey = rich.publicKey;
assert.equal(publicKey.type, 'public');
assert.equal(publicKey.asymmetricKeyType, 'rsa');
assert.equal(publicKey, rich.publicKey);
assert.equal(rich.verify(publicKey), true);
assert.equal(rich.checkIssued(rich), true);

assert.equal(rich.checkHost('rich.example.com'), 'rich.example.com');
assert.equal(rich.checkHost('RICH.EXAMPLE.COM'), 'rich.example.com');
assert.equal(rich.checkHost('sub.rich.example.com'), '*.rich.example.com');
assert.equal(rich.checkHost('a.b.rich.example.com'), undefined);
assert.equal(
  rich.checkHost('a.b.rich.example.com', { multiLabelWildcards: true }),
  '*.rich.example.com',
);
assert.equal(rich.checkHost('.rich.example.com'), '*.rich.example.com');
assert.equal(
  rich.checkHost('rich.example.com', { wildcards: false }),
  'rich.example.com',
);
assert.equal(
  rich.checkHost('sub.rich.example.com', { wildcards: false }),
  undefined,
);
assert.equal(
  rich.checkHost('sub.rich.example.com', { partialWildcards: false }),
  '*.rich.example.com',
);

assert.equal(rich.checkEmail('admin@example.com'), 'admin@example.com');
assert.equal(rich.checkEmail('ADMIN@example.com'), undefined);
assert.equal(rich.checkEmail('admin@EXAMPLE.COM'), 'admin@EXAMPLE.COM');
assert.equal(rich.checkEmail('nobody@example.com'), undefined);

assert.equal(rich.checkIP('127.0.0.1'), '127.0.0.1');
assert.equal(rich.checkIP('2001:db8::1'), '2001:db8::1');
assert.equal(rich.checkIP('2001:0db8:0:0:0:0:0:1'), '2001:0db8:0:0:0:0:0:1');
assert.equal(rich.checkIP('::1'), undefined);
assert.throws(() => rich.checkIP('[::]'), { code: 'ERR_INVALID_ARG_VALUE' });
assert.throws(() => rich.checkIP('fe80::1%eth0'), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => rich.checkHost('rich\0.example.com'), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => rich.checkEmail('admin\0@example.com'), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => rich.checkHost('rich.example.com', 1), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => rich.checkHost('rich.example.com', { subject: 'bad' }), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => rich.checkHost('rich.example.com', { wildcards: 1 }), {
  code: 'ERR_INVALID_ARG_TYPE',
});

const legacy = rich.toLegacyObject();
assert.equal(Object.getPrototypeOf(legacy.subject), null);
assert.equal(Object.getPrototypeOf(legacy.issuer), null);
assert.equal(Object.getPrototypeOf(legacy.infoAccess), null);
assert.equal(legacy.subject.CN, 'rich.example.com');
assert.equal(legacy.subject.emailAddress, 'admin@example.com');
assert.equal(legacy.subjectaltname, rich.subjectAltName);
assert.deepEqual(legacy.infoAccess['OCSP - URI'], [
  'http://ocsp.example.com/ocsp',
]);
assert.deepEqual(legacy.infoAccess['CA Issuers - URI'], [
  'http://example.com/ca.crt',
]);
assert.equal(legacy.ca, true);
assert.equal(legacy.bits, 2048);
assert.equal(legacy.exponent, '0x10001');
assert.equal(legacy.valid_from, rich.validFrom);
assert.equal(legacy.valid_to, rich.validTo);
assert.equal(legacy.fingerprint, rich.fingerprint);
assert.equal(legacy.fingerprint256, rich.fingerprint256);
assert.equal(legacy.fingerprint512, rich.fingerprint512);
assert.deepEqual(legacy.ext_key_usage, rich.keyUsage);
assert.equal(legacy.serialNumber, rich.serialNumber);
assert.deepEqual(legacy.raw, richDer);
assert.equal(legacy.asn1Curve, undefined);
assert.equal(legacy.nistCurve, undefined);
assert.equal(legacy.pubkey.length, 294);

// Constructing from a string, TypedArray, DataView or DER must produce the same
// certificate; non-BufferSource values are rejected.
const fromString = new crypto.X509Certificate(richPem.toString('utf8'));
assert.deepEqual(fromString.raw, richDer);
assert.equal(
  new crypto.X509Certificate(
    richPem.toString('utf8').replaceAll('\r\n', '\n').replaceAll('\n', '\r\n'),
  ).subject,
  rich.subject,
);
assert.equal(new crypto.X509Certificate(richDer).subject, rich.subject);
assert.equal(
  new crypto.X509Certificate(Buffer.concat([richDer, Buffer.from([0xde, 0xad])])).subject,
  rich.subject,
);
assert.equal(
  new crypto.X509Certificate(new Uint8Array(richDer)).subject,
  rich.subject,
);
assert.equal(
  new crypto.X509Certificate(
    new DataView(richDer.buffer, richDer.byteOffset, richDer.byteLength),
  ).subject,
  rich.subject,
);
for (const value of [undefined, null, 1, {}, new ArrayBuffer(1)]) {
  assert.throws(() => new crypto.X509Certificate(value), {
    code: 'ERR_INVALID_ARG_TYPE',
  });
}
assert.throws(() => new crypto.X509Certificate('not a certificate'));

// A DNS SAN is present, so the subject CN is only considered with
// subject: 'always'.
const server = new crypto.X509Certificate(serverPem);
const ca = new crypto.X509Certificate(caPem);
const serverKey = crypto.createPrivateKey(serverKeyPem);
assert.equal(server.checkHost('localhost'), 'localhost');
assert.equal(server.checkHost('127.0.0.1'), undefined);
assert.equal(
  server.checkHost('127.0.0.1', { subject: 'always' }),
  '127.0.0.1',
);
assert.equal(
  server.checkHost('localhost', { subject: 'never' }),
  'localhost',
);
assert.equal(server.checkIP('127.0.0.1'), '127.0.0.1');
assert.equal(server.checkEmail('nobody@example.com'), undefined);
assert.equal(server.checkIssued(ca), true);
assert.equal(server.checkIssued(server), false);
assert.equal(ca.checkIssued(ca), true);
assert.equal(server.checkPrivateKey(serverKey), true);
assert.equal(ca.checkPrivateKey(serverKey), false);
assert.equal(server.verify(ca.publicKey), true);
assert.equal(server.verify(server.publicKey), false);
assert.equal(ca.verify(ca.publicKey), true);
assert.throws(() => server.checkIssued({}), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => server.checkIssued(''), { code: 'ERR_INVALID_ARG_TYPE' });
assert.throws(() => server.verify(serverKey), { code: 'ERR_INVALID_ARG_VALUE' });
assert.throws(() => server.checkPrivateKey(server.publicKey), {
  code: 'ERR_INVALID_ARG_VALUE',
});
assert.throws(() => server.checkPrivateKey({}), {
  code: 'ERR_INVALID_ARG_TYPE',
});
assert.throws(() => server.verify({}), { code: 'ERR_INVALID_ARG_TYPE' });

// Public key objects and signature verification support the EC and Ed25519
// certificate algorithms supported by the crypto key layer.
for (const [name, type, curve] of [
  ['ec-p256.pem', 'ec', 'prime256v1'],
  ['ec-p521.pem', 'ec', 'secp521r1'],
  ['ed25519.pem', 'ed25519', undefined],
]) {
  const cert = new crypto.X509Certificate(fixture(path.join('crypto', name)));
  assert.equal(cert.publicKey.asymmetricKeyType, type);
  if (curve !== undefined) {
    assert.equal(cert.publicKey.asymmetricKeyDetails.namedCurve, curve);
  }
  assert.equal(cert.verify(cert.publicKey), true);
}

console.log('crypto X509Certificate ok');
