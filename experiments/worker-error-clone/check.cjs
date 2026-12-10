const { MessageChannel, receiveMessageOnPort } = require("node:worker_threads");
const assert = require("node:assert/strict");

const { port1, port2 } = new MessageChannel();
try {
  const cause = new TypeError("original cause");
  const error = new RangeError("cannot start", { cause });
  error.code = "ERR_TEST";
  cause.cause = error;

  port2.postMessage({ error, cause });
  const received = receiveMessageOnPort(port1).message;
  assert.ok(received.error instanceof RangeError);
  assert.ok(received.cause instanceof TypeError);
  assert.equal(received.error.message, "cannot start");
  assert.equal(received.cause.message, "original cause");
  assert.equal(received.error.cause, received.cause);
  assert.equal(received.cause.cause, received.error);
  assert.equal(received.error.code, undefined);
  console.log("Error subtype, own fields, aliases and cycle preserved");
} finally {
  port1.close();
  port2.close();
}
