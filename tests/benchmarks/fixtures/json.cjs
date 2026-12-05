const { now, report } = require("./report.cjs");

const input = JSON.stringify(Array.from({ length: 64 }, (_, index) => ({
  index,
  name: `row-${index}`,
  active: index % 2 === 0,
})));
const start = now();
let result = 0;
for (let i = 0; i < 512; i++) {
  const rows = JSON.parse(input);
  if (JSON.stringify(rows) !== input) {
    throw new Error("Unexpected JSON round trip");
  }
  result += rows[i % rows.length].index;
}
report(start, result);
