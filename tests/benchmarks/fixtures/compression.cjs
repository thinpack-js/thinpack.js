const { Buffer } = require("node:buffer");
const { gzipSync, gunzipSync } = require("node:zlib");
const { now, report } = require("./report.cjs");

const source = Buffer.alloc(4096, "thinpack benchmark input\n");
const start = now();
let result = 0;
for (let i = 0; i < 128; i++) {
  const restored = gunzipSync(gzipSync(source));
  if (!restored.equals(source)) {
    throw new Error("Unexpected gzip round trip");
  }
  result += restored.length;
}
report(start, result);
