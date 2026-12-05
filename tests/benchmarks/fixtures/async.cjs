const { setImmediate } = require("node:timers");
const { now, report } = require("./report.cjs");

async function main() {
  const start = now();
  let result = 0;
  for (let i = 0; i < 512; i++) {
    await new Promise((resolve) => setImmediate(resolve));
    result += await Promise.resolve(i);
  }
  report(start, result);
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
