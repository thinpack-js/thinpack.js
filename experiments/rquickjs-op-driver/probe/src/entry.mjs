const readFile = typeof require === "function"
  ? path => new Promise((resolve, reject) => {
    const {ReadFileJob} = require("thinpack:fs-binding");
    const job = new ReadFileJob(path, 0);
    job.ondone = (error, bytes) => error ? reject(error) : resolve(bytes);
    job.run(path);
  })
  : (await import("node:fs/promises")).readFile;

const host = globalThis.host ?? process.argv[2];
const mode = globalThis.mode ?? process.argv[3];
const report = globalThis.report ?? console.log;
const bytes = await readFile(host);
report(Array.from(bytes).join(","));
if (mode === "pending") await new Promise(() => {});
if (mode === "background") globalThis.unrelated = new Promise(() => {});
if (mode === "rejected") throw new Error("entry rejected after read");
report("entry finished");
