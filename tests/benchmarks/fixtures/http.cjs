const http = require("node:http");
const { now, report } = require("./report.cjs");

const host = "127.0.0.1";
const body = "thinpack loopback";

function get(port, agent) {
  return new Promise((resolve, reject) => {
    const request = http.get({ host, port, agent }, (response) => {
      let content = "";
      response.setEncoding("utf8");
      response.on("data", (chunk) => { content += chunk; });
      response.once("error", reject);
      response.once("end", () => {
        if (response.statusCode !== 200 || content !== body) {
          reject(new Error("Unexpected HTTP response"));
        } else {
          resolve();
        }
      });
    });
    request.once("error", reject);
  });
}

async function main() {
  let connections = 0;
  const server = http.createServer((_, response) => {
    response.setHeader("content-length", body.length);
    response.end(body);
  });
  server.on("connection", () => { connections++; });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, host, resolve);
  });
  const { port } = server.address();
  const agent = new http.Agent({ keepAlive: true, maxSockets: 1 });
  try {
    const start = now();
    let result = 0;
    for (let i = 0; i < 32; i++) {
      await get(port, agent);
      result++;
    }
    if (connections !== 1) {
      throw new Error(`Expected one HTTP connection, received ${connections}`);
    }
    report(start, result);
  } finally {
    agent.destroy();
    await new Promise((resolve) => server.close(resolve));
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
