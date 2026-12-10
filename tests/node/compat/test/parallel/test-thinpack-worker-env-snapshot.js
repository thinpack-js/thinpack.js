const { Worker, isMainThread, parentPort } = require("node:worker_threads");
const assert = require("node:assert/strict");
if (isMainThread) {
  process.env.THINPACK_ENV_CHECK = "at-spawn";
  const worker = new Worker(__filename);
  process.env.THINPACK_ENV_CHECK = "after-spawn";
  worker.on("message", (result) => {
    assert.deepEqual(result, ["at-spawn", "child"]);
    assert.equal(process.env.THINPACK_ENV_CHECK, "after-spawn");
    console.log("worker environment snapshot matches Node");
  });
} else {
  const initial = process.env.THINPACK_ENV_CHECK;
  process.env.THINPACK_ENV_CHECK = "child";
  parentPort.postMessage([initial, process.env.THINPACK_ENV_CHECK]);
}
