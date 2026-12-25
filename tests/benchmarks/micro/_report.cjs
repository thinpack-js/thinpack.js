"use strict";

const { performance } = require("node:perf_hooks");

function now() {
  return performance.now();
}

function measure(sub, name, fn) {
  const t0 = now();
  const value = fn();
  sub[name] = now() - t0;
  return value;
}

async function measureAsync(sub, name, fn) {
  const t0 = now();
  const value = await fn();
  sub[name] = now() - t0;
  return value;
}

function report(start, result, sub) {
  console.log(JSON.stringify({ work_ms: now() - start, result, sub }));
}

module.exports = { now, measure, measureAsync, report };
