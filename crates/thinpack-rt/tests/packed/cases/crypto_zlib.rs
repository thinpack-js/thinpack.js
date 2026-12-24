use super::super::PackedTest;

pub(super) const TESTS: &[PackedTest] = &[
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
                include_str!("../../../../../tests/fixtures/crypto/rich.pem"),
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
];
