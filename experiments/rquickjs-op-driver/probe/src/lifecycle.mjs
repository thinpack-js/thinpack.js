const mode = globalThis.mode ?? process.argv[3];
const report = globalThis.report ?? console.log;
let resume;
const pending = new Promise(resolve => { resume = resolve; });
let wakes = 0;

if (mode === "code") process.exitCode = 9;
process.on("beforeExit", code => {
  report("beforeExit:" + code);
  if (wakes++ !== 0) return;
  if (mode === "timer") setTimeout(() => { report("timer"); resume(); }, 5);
  if (mode === "tick") process.nextTick(resume);
  if (mode === "promise") Promise.resolve().then(resume);
  if (mode === "unref-tla") setTimeout(resume, 500).unref();
  if (mode === "unref") setTimeout(() => report("unexpected timer"), 500).unref();
});
process.on("exit", code => {
  report("exit:" + code);
  if (mode === "exit-code") process.exitCode = 7;
});
if (mode !== "unref" && mode !== "exit-code") {
  await pending;
  report("entry settled");
}
