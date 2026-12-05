const { now, report } = require("./report.cjs");

require("./cache-value.cjs");
const start = now();
let result = 0;
for (let i = 0; i < 100_000; i++) {
  result += require("./cache-value.cjs");
}
report(start, result);
