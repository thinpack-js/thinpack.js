import { Buffer } from "node:buffer";
import { createHash } from "node:crypto";
import { performance } from "node:perf_hooks";

const callbacks = [];
const iterations = 16;

export function bench(_name, callback) {
  callbacks.push(callback);
}

export async function run() {
  const outputs = [];
  const start = performance.now();
  for (const callback of callbacks) {
    let output;
    for (let i = 0; i < iterations; i++) {
      output = callback();
      if (output instanceof Promise) output = await output;
    }
    outputs.push(output);
  }
  const work_ms = performance.now() - start;
  const values = outputs.map((output) => typeof output === "number" ? output : Buffer.from(output).toString("hex"));
  const result = createHash("sha256").update(JSON.stringify(values)).digest("hex");
  console.log(JSON.stringify({ work_ms, result }));
}
