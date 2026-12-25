"use strict";

const fsp = require("node:fs/promises");
const { setImmediate } = require("node:timers");
const { now, measureAsync, report } = require("./_report.cjs");

async function main() {
  const sub = {};
  const start = now();
  let total = 0;

  await measureAsync(sub, "nextTick_burst", () => new Promise((resolve) => {
    const N = 10000;
    let done = 0;
    function tick() {
      done++;
      if (done === N) {
        total += done;
        resolve();
      }
    }
    for (let i = 0; i < N; i++) process.nextTick(tick);
  }));

  await measureAsync(sub, "timers_immediate", async () => {
    for (let i = 0; i < 2000; i++) {
      await new Promise((resolve) => setImmediate(resolve));
      total++;
    }
    for (let wave = 0; wave < 10; wave++) {
      await Promise.all(
        Array.from({ length: 50 }, (_, idx) => new Promise((resolve) => {
          setTimeout(() => {
            total += (idx & 1) + 1;
            resolve();
          }, 0);
        })),
      );
    }
  });

  await measureAsync(sub, "concurrent_ops", async () => {
    for (let round = 0; round < 5; round++) {
      const jobs = [];
      for (let i = 0; i < 100; i++) {
        jobs.push(fsp.stat(__filename).then((st) => (st.size > 0 ? 1 : 0)));
        jobs.push(new Promise((resolve) => setTimeout(() => resolve(1), 0)));
      }
      const results = await Promise.all(jobs);
      for (let i = 0; i < results.length; i++) total += results[i];
    }
  });

  report(start, total, sub);
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
