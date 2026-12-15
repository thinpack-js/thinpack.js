const mode = globalThis.mode ?? process.argv[3];
const report = globalThis.report ?? console.log;
switch (mode) {
  case "nested-unref":
    setImmediate(() => {
      report("outer");
      setImmediate(() => report("unexpected inner")).unref();
    });
    break;
  case "single-unref":
    setImmediate(() => report("unexpected immediate")).unref();
    report("entry");
    break;
  case "nest-order":
    setImmediate(() => {
      report("first");
      process.nextTick(() => report("tick"));
      Promise.resolve().then(() => report("promise"));
      setImmediate(() => report("next turn"));
    });
    setImmediate(() => report("same batch"));
    break;
  case "throw":
    process.once("uncaughtException", (error, origin) => {
      report("caught " + error.message + " " + origin);
      setImmediate(() => report("inserted while handling"));
    });
    setImmediate(() => {
      report("first");
      process.nextTick(() => report("tick"));
      throw new Error("callback failed");
    });
    setImmediate(() => report("remainder"));
    break;
  case "throw-last":
    process.once("uncaughtException", () => {
      report("caught");
      setImmediate(() => report("inserted"));
    });
    setImmediate(() => {
      report("last");
      process.nextTick(() => report("tick"));
      throw new Error("callback failed");
    });
    break;
  case "timer-keeps-alive":
    setImmediate(() => report("unref immediate")).unref();
    setTimeout(() => report("timer"), 100);
    break;
  case "ref-again": {
    const task = setImmediate(() => report("ran"));
    report([task.unref().hasRef(), task.ref().hasRef()].join(","));
    break;
  }
  case "clear-current-batch": {
    setImmediate(() => { report("first"); clearImmediate(cancelled); });
    const cancelled = setImmediate(() => report("unexpected"));
    setImmediate(() => report("last"));
    break;
  }
  case "tla":
    await new Promise(resolve => setImmediate(resolve));
    report("settled");
    break;
}
