const { Buffer } = require("node:buffer");
const { now, report } = require("./report.cjs");

const source = Buffer.alloc(4096, "ABCD");
const start = now();
let result = 0;
for (let i = 0; i < 4096; i++) {
  const target = Buffer.allocUnsafe(source.length);
  source.copy(target);
  result += target.readUInt32LE((i % 1024) * 4);
}
report(start, result);
