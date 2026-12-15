const mode = globalThis.mode ?? process.argv[3];
const report = globalThis.report ?? console.log;
switch (mode) {
  case "unref":
    report(setTimeout(() => report("should not run"), 500).unref().hasRef().toString());
    break;
  case "reref": {
    const timer = setTimeout(() => report("ref fired"), 5);
    report([timer.unref().hasRef(), timer.ref().hasRef()].join(","));
    break;
  }
  case "mixed":
    setTimeout(() => report("unref fired"), 5).unref();
    setTimeout(() => report("ref fired"), 60);
    break;
  case "clear":
    clearTimeout(setTimeout(() => report("should not run"), 500));
    report("cleared");
    break;
  case "callback-ticks":
    setTimeout(() => {
      const events = [];
      Promise.resolve().then(() => events.push("promise"));
      queueMicrotask(() => { events.push("microtask"); report(events.join(",")); });
      process.nextTick(() => events.push("tick"));
    }, 5);
    break;
  case "tla-ref":
    await new Promise(resolve => setTimeout(resolve, 5));
    report("resolved");
    break;
  case "tla-unref":
    await new Promise(resolve => setTimeout(resolve, 500).unref());
    report("should not run");
    break;
  case "mixed-io": {
    const path = globalThis.host ?? process.argv[2];
    const read = typeof require === "function" ? path => new Promise((resolve, reject) => {
      const {ReadFileJob} = require("thinpack:fs-binding");
      const job = new ReadFileJob(path, 0);
      job.ondone = (error, bytes) => error ? reject(error) : resolve(bytes);
      job.run(path);
    }) : (await import("node:fs/promises")).readFile;
    const timer = new Promise(resolve => setTimeout(resolve, 5));
    const [bytes] = await Promise.all([read(path), timer]);
    report(Array.from(bytes).join(","));
    break;
  }
}
