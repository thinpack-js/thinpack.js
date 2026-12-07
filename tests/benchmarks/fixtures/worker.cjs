const path = require("node:path");
const workerThreads = require("node:worker_threads");
const { now, report } = require("./report.cjs");

const count = 128;
const start = now();
const worker = new workerThreads.Worker(path.resolve(__dirname, "worker-task.cjs"));
let received = 0;
let result = 0;

worker.on("message", (value) => {
  if (value !== received * 3) {
    throw new Error("Unexpected worker reply");
  }
  received++;
  result += value;
  if (received === count) {
    worker.postMessage(null);
  }
});
worker.once("exit", (code) => {
  if (code !== 0 || received !== count) {
    throw new Error(`Worker exited with code ${code} after ${received} replies`);
  }
  report(start, result);
});

for (let i = 0; i < count; i++) {
  worker.postMessage(i);
}
