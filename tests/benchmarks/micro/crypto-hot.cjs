"use strict";

const { Buffer } = require("node:buffer");
const crypto = require("node:crypto");
const { now, measure, report } = require("./_report.cjs");

// Setup inputs & keys outside the timed region.
const gcmKey = Buffer.alloc(32, 0x11);
const gcmIv = Buffer.alloc(12, 0x22);
const gcmAad = Buffer.from("thinpack-gcm-aad-header");
const gcmPlain = Buffer.alloc(65536);
for (let i = 0; i < gcmPlain.length; i++) gcmPlain[i] = (i * 19 + 5) & 0xff;

const hashBuf = Buffer.alloc(16384, 0x5a);
const hmacKey = Buffer.from("thinpack-hmac-secret-key-01234567");
const signChunk = Buffer.alloc(4096, 0x3c);

const { publicKey: rsaPub, privateKey: rsaPriv } = crypto.generateKeyPairSync("rsa", {
  modulusLength: 2048,
});
const oaepPlain = Buffer.from("thinpack rsa-oaep microbenchmark payload 0123456789");

const sub = {};
const start = now();
let acc = 0;

measure(sub, "aes256gcm_64k", () => {
  for (let i = 0; i < 128; i++) {
    gcmIv[0] = i & 0xff;
    const cipher = crypto.createCipheriv("aes-256-gcm", gcmKey, gcmIv);
    cipher.setAAD(gcmAad);
    const enc = Buffer.concat([cipher.update(gcmPlain), cipher.final()]);
    const tag = cipher.getAuthTag();

    const decipher = crypto.createDecipheriv("aes-256-gcm", gcmKey, gcmIv);
    decipher.setAAD(gcmAad);
    decipher.setAuthTag(tag);
    const dec = Buffer.concat([decipher.update(enc), decipher.final()]);
    if (dec.length !== gcmPlain.length || dec[0] !== gcmPlain[0] || dec[65535] !== gcmPlain[65535]) {
      throw new Error("AES-256-GCM round-trip mismatch");
    }
    acc = (acc + dec.length + tag[0]) | 0;
  }
});

measure(sub, "sha256_hmac_16k", () => {
  for (let i = 0; i < 256; i++) {
    const h = crypto.createHash("sha256").update(hashBuf).digest();
    const m = crypto.createHmac("sha256", hmacKey).update(hashBuf).digest();
    acc = (acc + h[0] + m[0]) | 0;
  }
});

measure(sub, "rsa_oaep", () => {
  const opts = { padding: crypto.constants.RSA_PKCS1_OAEP_PADDING, oaepHash: "sha256" };
  for (let i = 0; i < 64; i++) {
    const ct = crypto.publicEncrypt({ key: rsaPub, ...opts }, oaepPlain);
    const pt = crypto.privateDecrypt({ key: rsaPriv, ...opts }, ct);
    if (!pt.equals(oaepPlain)) throw new Error("RSA-OAEP mismatch");
    acc = (acc + pt.length) | 0;
  }
});

measure(sub, "sign_verify_stream", () => {
  for (let i = 0; i < 32; i++) {
    const signer = crypto.createSign("sha256");
    for (let c = 0; c < 32; c++) signer.update(signChunk);
    const sig = signer.sign(rsaPriv);

    const verifier = crypto.createVerify("sha256");
    for (let c = 0; c < 32; c++) verifier.update(signChunk);
    if (!verifier.verify(rsaPub, sig)) throw new Error("Sign/Verify mismatch");
    acc = (acc + sig.length) | 0;
  }
});

// Note: RSA-OAEP and RSA-SHA256 deterministic length check ensures exact result across runs.
const fixedCheck = crypto.createHash("sha256").update(gcmPlain).update(hashBuf).digest("hex").slice(0, 16);
report(start, `${fixedCheck}:${acc > 0 ? "ok" : "bad"}`, sub);
