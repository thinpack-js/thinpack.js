"use strict";

const { Buffer } = require("node:buffer");
const http = require("node:http");
const { now, measureAsync, report } = require("./_report.cjs");

const host = "127.0.0.1";
const fixedBody = Buffer.alloc(65536);
for (let i = 0; i < fixedBody.length; i++) fixedBody[i] = (i * 13 + 7) & 0xff;
const streamChunk = Buffer.alloc(8192);
for (let i = 0; i < streamChunk.length; i++) streamChunk[i] = (i * 29 + 3) & 0xff;

function fetchBytes(port, agent, path) {
  return new Promise((resolve, reject) => {
    const req = http.get({ host, port, agent, path }, (res) => {
      let bytes = 0;
      let sum = 0;
      res.on("data", (chunk) => {
        bytes += chunk.length;
        sum = (sum + chunk[0] + chunk[chunk.length - 1]) | 0;
      });
      res.once("error", reject);
      res.once("end", () => {
        if (res.statusCode !== 200) {
          reject(new Error(`status ${res.statusCode}`));
        } else {
          resolve({ bytes, sum });
        }
      });
    });
    req.once("error", reject);
  });
}

async function main() {
  const server = http.createServer((req, res) => {
    if (req.url === "/fixed") {
      res.setHeader("content-length", fixedBody.length);
      res.end(fixedBody);
    } else if (req.url === "/chunked") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      for (let i = 0; i < 16; i++) res.write(streamChunk);
      res.end();
    } else {
      res.statusCode = 404;
      res.end();
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, host, resolve);
  });
  const { port } = server.address();
  const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
  const sub = {};
  const start = now();
  let totalBytes = 0;

  try {
    await measureAsync(sub, "large_body_64k", async () => {
      for (let i = 0; i < 64; i++) {
        const r = await fetchBytes(port, agent, "/fixed");
        if (r.bytes !== 65536) throw new Error(`bad fixed len ${r.bytes}`);
        totalBytes += r.bytes;
      }
    });

    await measureAsync(sub, "chunked_stream_128k", async () => {
      for (let i = 0; i < 32; i++) {
        const r = await fetchBytes(port, agent, "/chunked");
        if (r.bytes !== 131072) throw new Error(`bad chunked len ${r.bytes}`);
        totalBytes += r.bytes;
      }
    });

    report(start, totalBytes, sub);
  } finally {
    agent.destroy();
    await new Promise((resolve) => server.close(resolve));
  }
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
