const { performance } = require("node:perf_hooks");

function now() {
  return performance.now();
}

function report(start, result) {
  console.log(JSON.stringify({ work_ms: now() - start, result }));
}

module.exports = { now, report };
