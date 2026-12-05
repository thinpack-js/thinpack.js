import timing from "./report.cjs";

const start = timing.now();
const { default: result } = await import("./modules/1.mjs");
timing.report(start, result);
