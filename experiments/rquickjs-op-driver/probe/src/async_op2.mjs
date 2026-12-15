const probe = typeof require === "function";
const BufferCtor = probe ? require("node:buffer").Buffer : Buffer;
const report = globalThis.report ?? console.log;
const host = globalThis.host ?? process.argv[2];
const packed = probe ? "/app/packed.txt" : process.argv[4];
const readFile = probe ? path => new Promise((resolve, reject) => {
  const {ReadFileJob} = require("thinpack:fs-binding");
  const job = new ReadFileJob(path, 0);
  job.ondone = (error, bytes) => error ? reject(error) : resolve(bytes);
  job.run(path);
}) : (await import("node:fs/promises")).readFile;
const errorOf = async promise => {
  try { await promise; throw new Error("unexpected success"); }
  catch (error) { return error; }
};

const missing = host + ".missing";
let invalid;
if (probe) {
  const op = __thinpack.ops.op_fs_read_file_async;
  if (pendingOps() !== 0) throw new Error("dirty op driver");
  const result = op({}, 0);
  if (!(result instanceof Promise) || pendingOps() !== 0) {
    throw new Error("argument errors must reject without entering the driver");
  }
  invalid = (await errorOf(result)).name;
  const missingRead = readFile(missing);
  if (pendingOps() !== 1) throw new Error("valid path must enter the driver");
  const error = await errorOf(missingRead);
  if (error.code !== "ENOENT" || pendingOps() !== 0) throw new Error("bad driver completion");
} else {
  invalid = (await errorOf(readFile({}))).name;
}

const [a, b, empty, virtual, failure, ...many] = await Promise.all([
  readFile(host), readFile(host), readFile(host + ".empty"), readFile(packed),
  errorOf(readFile(missing)),
  ...Array.from({ length: 4100 }, () => readFile(packed)),
]);
const original = b[0];
a[0] ^= 255;
if (b[0] !== original || b[0] === a[0]) throw new Error("read buffers share bytes");
if (![a, b, empty, virtual, ...many].every(BufferCtor.isBuffer)) throw new Error("not Buffers");
if (!many.every(bytes => bytes.length === virtual.length && bytes.every((value, i) => value === virtual[i]))) throw new Error("read payload mismatch");
report(JSON.stringify({
  invalid, empty: empty.length, packed: [...virtual], disk: [...b],
  missing: { code: failure.code, path: failure.path }, parallel: many.length,
}));
