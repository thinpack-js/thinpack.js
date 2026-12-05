const { Buffer } = require("node:buffer");
const { createHash } = require("node:crypto");
const { now, report } = require("./report.cjs");

const source = Buffer.alloc(4096, "thinpack");
const start = now();
const hash = createHash("sha256");
for (let i = 0; i < 512; i++) {
  hash.update(source);
}
report(start, hash.digest("hex"));
