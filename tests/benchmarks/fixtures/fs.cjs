const { readFileSync } = require("node:fs");
const { now, report } = require("./report.cjs");

const path = process.argv[2];
const start = now();
let result = 0;
for (let i = 0; i < 128; i++) {
  const data = readFileSync(path, "utf8");
  if (!data.startsWith("thinpack benchmark input\n") || !data.endsWith("input\n")) {
    throw new Error("Unexpected filesystem input");
  }
  result += data.length;
}
report(start, result);
