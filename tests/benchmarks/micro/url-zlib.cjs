"use strict";

const { Buffer } = require("node:buffer");
const { URL } = require("node:url");
const zlib = require("node:zlib");
const { now, measure, measureAsync, report } = require("./_report.cjs");

const urls = [
  "https://user:pass@api.example.com:8443/v2/packages/thinpack/release?arch=x64&os=linux#sha256",
  "https://example.org/docs/日本語/路径/über?q=café+🚀&lang=zh-CN#section-1",
  "http://127.0.0.1:8080/a/b/c/d/e/f?k1=v1&k2=v2&k3=v3",
  "https://sub.domain.co.uk/items/🚀/αβγ?filter=a%20b&page=42",
];

const streamChunk = Buffer.alloc(4096);
for (let i = 0; i < streamChunk.length; i++) {
  streamChunk[i] = 32 + ((i * 7 + (i >> 4)) % 90);
}

function roundTripStream(compressFactory, decompressFactory, chunks) {
  return new Promise((resolve, reject) => {
    const comp = compressFactory();
    const decomp = decompressFactory();
    let bytes = 0;
    let sum = 0;
    comp.on("error", reject);
    decomp.on("error", reject);
    decomp.on("data", (buf) => {
      bytes += buf.length;
      sum = (sum + buf[0] + buf[buf.length - 1]) | 0;
    });
    decomp.on("end", () => resolve({ bytes, sum }));
    comp.pipe(decomp);
    for (let i = 0; i < chunks; i++) comp.write(streamChunk);
    comp.end();
  });
}

async function main() {
  const sub = {};
  const start = now();
  let acc = 0;

  measure(sub, "url_parse_10k", () => {
    for (let i = 0; i < 10000; i++) {
      const u = new URL(urls[i & 3]);
      acc = (acc + u.hostname.length + u.pathname.length + u.search.length) | 0;
    }
  });

  await measureAsync(sub, "zlib_gzip_stream", async () => {
    for (let i = 0; i < 32; i++) {
      const r = await roundTripStream(zlib.createGzip, zlib.createGunzip, 16);
      if (r.bytes !== 65536) throw new Error(`bad gzip stream len ${r.bytes}`);
      acc = (acc + r.bytes) | 0;
    }
  });

  await measureAsync(sub, "zlib_brotli_stream", async () => {
    for (let i = 0; i < 16; i++) {
      const r = await roundTripStream(
        () => zlib.createBrotliCompress({ params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 4 } }),
        zlib.createBrotliDecompress,
        16,
      );
      if (r.bytes !== 65536) throw new Error(`bad brotli stream len ${r.bytes}`);
      acc = (acc + r.bytes) | 0;
    }
  });

  report(start, acc, sub);
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
