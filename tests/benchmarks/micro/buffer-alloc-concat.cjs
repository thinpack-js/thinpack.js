"use strict";

const { Buffer } = require("node:buffer");
const { now, measure, report } = require("./_report.cjs");

const chunks = [
  Buffer.alloc(4096, 0x41),
  Buffer.alloc(4096, 0x42),
  Buffer.alloc(4096, 0x43),
  Buffer.alloc(4096, 0x44),
];
const utf8Sample = "thinpack-bench-αβγδε-日本語-🚀-0123456789abcdef\n".repeat(32);
const b64Input = Buffer.alloc(4096);
for (let i = 0; i < b64Input.length; i++) b64Input[i] = (i * 31 + 17) & 0xff;

const sub = {};
const start = now();
let acc = 0;

measure(sub, "alloc_subarray", () => {
  const seed = new Uint8Array(256);
  for (let i = 0; i < 256; i++) seed[i] = i;
  for (let i = 0; i < 20000; i++) {
    const a = Buffer.allocUnsafe(256);
    a[0] = i & 0xff;
    a[255] = (i >> 8) & 0xff;
    const b = new Uint8Array(256);
    b[0] = a[0];
    const c = Buffer.from(seed);
    const view = c.subarray(16, 144);
    acc = (acc + a[0] + b[0] + view[0] + view.byteLength) | 0;
  }
});

measure(sub, "concat", () => {
  for (let i = 0; i < 2000; i++) {
    const joined = Buffer.concat(chunks);
    acc = (acc + joined.length + joined[0] + joined[16383]) | 0;
  }
});

measure(sub, "utf8", () => {
  for (let i = 0; i < 4000; i++) {
    const buf = Buffer.from(utf8Sample, "utf8");
    const str = buf.toString("utf8");
    acc = (acc + buf.length + str.length + str.charCodeAt(15)) | 0;
  }
});

measure(sub, "base64", () => {
  for (let i = 0; i < 2000; i++) {
    const encoded = b64Input.toString("base64");
    const decoded = Buffer.from(encoded, "base64");
    acc = (acc + encoded.length + decoded.length + decoded[i & 4095]) | 0;
  }
});

report(start, acc, sub);
