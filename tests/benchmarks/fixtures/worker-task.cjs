const { parentPort } = require("node:worker_threads");

parentPort.on("message", (value) => {
  if (value === null) {
    parentPort.close();
  } else {
    parentPort.postMessage(value * 3);
  }
});
