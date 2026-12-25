"use strict";

const { Buffer } = require("node:buffer");
const fs = require("node:fs");
const fsp = require("node:fs/promises");
const path = require("node:path");
const { now, measure, measureAsync, report } = require("./_report.cjs");

async function main() {
  const dir = process.argv[2];
  if (!dir) throw new Error("usage: fs-io.cjs <scratch-dir>");

  const syncFile = path.join(dir, "sync.bin");
  const asyncFile = path.join(dir, "async.bin");
  const vecFile = path.join(dir, "vec.bin");
  const copySrc = path.join(dir, "copy-src.bin");
  const copyDst = path.join(dir, "copy-dst.bin");

  const chunk16k = Buffer.alloc(16384, 0x61);
  const readBuf = Buffer.allocUnsafe(16384);
  const vecWrite = Array.from({ length: 8 }, (_, i) => Buffer.alloc(2048, 0x30 + i));
  const vecRead = Array.from({ length: 8 }, () => Buffer.allocUnsafe(2048));
  fs.writeFileSync(copySrc, Buffer.alloc(262144, 0x7a));

  const sub = {};
  const start = now();
  let total = 0;

  measure(sub, "sync_rw", () => {
    const fd = fs.openSync(syncFile, "w+");
    try {
      for (let i = 0; i < 256; i++) {
        const w = fs.writeSync(fd, chunk16k, 0, chunk16k.length, 0);
        const r = fs.readSync(fd, readBuf, 0, readBuf.length, 0);
        total += w + r;
      }
    } finally {
      fs.closeSync(fd);
    }
  });

  await measureAsync(sub, "async_rw", async () => {
    const fh = await fsp.open(asyncFile, "w+");
    try {
      for (let i = 0; i < 256; i++) {
        const { bytesWritten } = await fh.write(chunk16k, 0, chunk16k.length, 0);
        const { bytesRead } = await fh.read(readBuf, 0, readBuf.length, 0);
        total += bytesWritten + bytesRead;
      }
    } finally {
      await fh.close();
    }
  });

  measure(sub, "readv_writev", () => {
    const fd = fs.openSync(vecFile, "w+");
    try {
      for (let i = 0; i < 128; i++) {
        const w = fs.writevSync(fd, vecWrite, 0);
        const r = fs.readvSync(fd, vecRead, 0);
        total += w + r;
      }
    } finally {
      fs.closeSync(fd);
    }
  });

  await measureAsync(sub, "stat_burst", async () => {
    for (let i = 0; i < 1000; i++) {
      const st = fs.statSync(copySrc);
      if (st.size !== 262144) throw new Error("bad statSync");
      total += 1;
    }
    for (let i = 0; i < 500; i++) {
      const st = await fsp.stat(copySrc);
      if (st.size !== 262144) throw new Error("bad fsp.stat");
      total += 1;
    }
  });

  measure(sub, "copy_file", () => {
    for (let i = 0; i < 32; i++) {
      fs.copyFileSync(copySrc, copyDst);
      total += 262144;
    }
  });

  report(start, total, sub);
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
