"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { spawn, spawnSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");

const launcherPath = path.resolve(__dirname, "..", "bin", "thinpack.js");
const launcher = require(launcherPath);

function makeTempDir(prefix = "thinpack-launcher-test-") {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function sha256Buffer(buf) {
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function createFakeInstalledDir(root, dirName, scriptBody = "#!/bin/sh\necho fake-thinpack\n") {
  const destDir = path.join(root, dirName);
  fs.mkdirSync(path.join(destDir, "link-kit"), { recursive: true });
  const binPath = path.join(destDir, "thinpack");
  fs.writeFileSync(binPath, scriptBody, { mode: 0o755 });
  fs.writeFileSync(path.join(destDir, "link-kit", "kit.json"), JSON.stringify({ format: 3 }) + "\n");
  return binPath;
}

function createFakeArchive(workDir, dirName, scriptBody = "#!/bin/sh\necho from-archive\n") {
  const stageRoot = path.join(workDir, `build-${dirName}`);
  createFakeInstalledDir(stageRoot, dirName, scriptBody);
  const archiveName = `${dirName}.tar.gz`;
  const archivePath = path.join(workDir, archiveName);
  const tar = spawnSync("tar", ["-czf", archivePath, "-C", stageRoot, dirName], {
    encoding: "utf8",
  });
  assert.equal(tar.status, 0, `tar failed: ${tar.stderr}`);
  const buffer = fs.readFileSync(archivePath);
  return {
    archiveName,
    archivePath,
    buffer,
    sha256: sha256Buffer(buffer),
  };
}

async function startServer(handler) {
  const server = http.createServer(handler);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  return {
    server,
    baseUrl: `http://127.0.0.1:${port}`,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(resolve);
      }),
  };
}

test("cacheRoot honors THINPACK_CACHE_DIR > THINPACK_CACHE > XDG / LOCALAPPDATA", () => {
  assert.equal(
    launcher.cacheRoot(
      {
        THINPACK_CACHE_DIR: "/explicit/dir",
        THINPACK_CACHE: "/unified/cache",
        XDG_CACHE_HOME: "/xdg/cache",
      },
      "linux",
      "/home/alice",
    ),
    "/explicit/dir",
  );

  assert.equal(
    launcher.cacheRoot(
      {
        THINPACK_CACHE_DIR: "   ",
        THINPACK_CACHE: "/unified/cache",
        XDG_CACHE_HOME: "/xdg/cache",
      },
      "linux",
      "/home/alice",
    ),
    path.join("/unified/cache", "launcher"),
  );

  assert.equal(
    launcher.cacheRoot(
      {
        THINPACK_CACHE: "",
        XDG_CACHE_HOME: "/xdg/cache",
      },
      "linux",
      "/home/alice",
    ),
    path.join("/xdg/cache", "thinpack", "launcher"),
  );

  assert.equal(
    launcher.cacheRoot({}, "linux", "/home/alice"),
    path.join("/home/alice", ".cache", "thinpack", "launcher"),
  );

  assert.equal(
    launcher.cacheRoot({ LOCALAPPDATA: "/Users/alice/AppData/Local" }, "win32", "/Users/alice"),
    path.join("/Users/alice/AppData/Local", "thinpack", "launcher"),
  );

  assert.equal(
    launcher.cacheRoot({}, "win32", "/Users/alice"),
    path.join("/Users/alice", "AppData", "Local", "thinpack", "launcher"),
  );
});

test("glibc parsing, version comparison, and expectedCachedDirNames", () => {
  assert.deepEqual(launcher.parseGlibcVersion("ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39\n"), [2, 39]);
  assert.deepEqual(launcher.parseGlibcVersion("ldd (Debian GLIBC 2.36-9+deb12u9) 2.36\n"), [2, 36]);
  assert.deepEqual(launcher.parseGlibcVersion("ldd (GNU libc) 2.40.1\n"), [2, 40, 1]);
  assert.equal(launcher.parseGlibcVersion("musl libc (x86_64)\nVersion 1.2.5\n"), null);
  assert.equal(launcher.parseGlibcVersion(""), null);

  assert.equal(launcher.atLeast([2, 36], "2.36"), true);
  assert.equal(launcher.atLeast([2, 39], "2.36"), true);
  assert.equal(launcher.atLeast([2, 35], "2.36"), false);
  assert.equal(launcher.atLeast([2, 36, 1], "2.36"), true);
  assert.equal(launcher.atLeast([2, 36], "2.36.1"), false);

  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-unknown-linux", [2, 39], false, "0.8.11"),
    ["thinpack-0.8.11-x86_64-unknown-linux-gnu"],
  );
  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-unknown-linux", [2, 36], false, "0.8.11"),
    ["thinpack-0.8.11-x86_64-unknown-linux-gnu"],
  );
  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-unknown-linux", [2, 35], false, "0.8.11"),
    ["thinpack-0.8.11-x86_64-unknown-linux-musl"],
  );
  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-unknown-linux", null, false, "0.8.11"),
    ["thinpack-0.8.11-x86_64-unknown-linux-musl"],
  );
  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-unknown-linux", [2, 39], true, "0.8.11"),
    ["thinpack-0.8.11-x86_64-unknown-linux-musl"],
  );
  assert.deepEqual(
    launcher.expectedCachedDirNames("x86_64-pc-windows", null, false, "0.8.11"),
    ["thinpack-0.8.11-x86_64-pc-windows-msvc"],
  );
});

test("ensureBinary on glibc host ignores pre-populated -musl cache when -gnu is expected", async () => {
  const workDir = makeTempDir();
  const unifiedCache = path.join(workDir, "unified-cache");
  const launcherCache = path.join(unifiedCache, "launcher");
  const version = "0.8.11";
  const prefix = "x86_64-unknown-linux";
  const muslDir = `thinpack-${version}-${prefix}-musl`;
  const gnuDir = `thinpack-${version}-${prefix}-gnu`;

  try {
    // Pre-populate cache with -musl (simulating an earlier THINPACK_STATIC=1 run).
    const cachedMuslBin = createFakeInstalledDir(launcherCache, muslDir, "#!/bin/sh\necho musl\n");
    const gnuArchive = createFakeArchive(workDir, gnuDir, "#!/bin/sh\necho gnu\n");

    const manifest = [
      "[[asset]]",
      `archive = "${gnuArchive.archiveName}"`,
      'backend = "quickjs"',
      `target = "${prefix}-gnu"`,
      'min_glibc = "2.36"',
      "[[asset]]",
      `archive = "${muslDir}.tar.gz"`,
      'backend = "quickjs"',
      `target = "${prefix}-musl"`,
      "",
    ].join("\n");
    const sums = `${gnuArchive.sha256}  ${gnuArchive.archiveName}\n`;

    const requests = [];
    const srv = await startServer((req, res) => {
      requests.push(req.url);
      if (req.url === "/thinpack-release.toml") {
        res.writeHead(200, { "Content-Type": "text/plain" });
        res.end(manifest);
        return;
      }
      if (req.url === "/SHA256SUMS") {
        res.writeHead(200, { "Content-Type": "text/plain" });
        res.end(sums);
        return;
      }
      if (req.url === `/${gnuArchive.archiveName}`) {
        res.writeHead(200, { "Content-Length": String(gnuArchive.buffer.length) });
        res.end(gnuArchive.buffer);
        return;
      }
      res.writeHead(404);
      res.end("not found");
    });

    try {
      const env = {
        THINPACK_VERSION: version,
        THINPACK_BASE_URL: srv.baseUrl,
        THINPACK_CACHE: unifiedCache,
      };

      // Must NOT reuse cached -musl; must fetch and install -gnu under <THINPACK_CACHE>/launcher.
      const binPath = await launcher.ensureBinary({
        env,
        platform: "linux",
        arch: "x64",
        glibc: [2, 39],
        quiet: true,
      });
      assert.equal(binPath, path.join(launcherCache, gnuDir, "thinpack"));
      assert.notEqual(binPath, cachedMuslBin);
      assert.deepEqual(requests, [
        "/thinpack-release.toml",
        "/SHA256SUMS",
        `/${gnuArchive.archiveName}`,
      ]);

      // Subsequent invocation with THINPACK_STATIC=0 hits cached -gnu with zero network requests.
      requests.length = 0;
      const cachedGnu = await launcher.ensureBinary({
        env: { ...env, THINPACK_STATIC: "0" },
        platform: "linux",
        arch: "x64",
        glibc: [2, 39],
        quiet: true,
      });
      assert.equal(cachedGnu, binPath);
      assert.equal(requests.length, 0);

      // Explicit THINPACK_STATIC=1 hits cached -musl with zero network requests.
      const staticBin = await launcher.ensureBinary({
        env: { ...env, THINPACK_STATIC: "1" },
        platform: "linux",
        arch: "x64",
        glibc: [2, 39],
        quiet: true,
      });
      assert.equal(staticBin, cachedMuslBin);
      assert.equal(requests.length, 0);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("ensureBinary reuses cached -musl without re-downloading when manifest min_glibc exceeds host", async () => {
  const workDir = makeTempDir();
  const cacheDir = path.join(workDir, "cache");
  const version = "0.8.11";
  const prefix = "x86_64-unknown-linux";
  const muslDir = `thinpack-${version}-${prefix}-musl`;

  try {
    const cachedMuslBin = createFakeInstalledDir(cacheDir, muslDir);
    const manifest = [
      "[[asset]]",
      `archive = "thinpack-${version}-${prefix}-gnu.tar.gz"`,
      'backend = "quickjs"',
      `target = "${prefix}-gnu"`,
      'min_glibc = "2.39"',
      "[[asset]]",
      `archive = "${muslDir}.tar.gz"`,
      'backend = "quickjs"',
      `target = "${prefix}-musl"`,
      "",
    ].join("\n");

    const requests = [];
    const srv = await startServer((req, res) => {
      requests.push(req.url);
      if (req.url === "/thinpack-release.toml") {
        res.writeHead(200, { "Content-Type": "text/plain" });
        res.end(manifest);
        return;
      }
      res.writeHead(500);
      res.end("should not download");
    });

    try {
      const binPath = await launcher.ensureBinary({
        env: {
          THINPACK_VERSION: version,
          THINPACK_BASE_URL: srv.baseUrl,
          THINPACK_CACHE_DIR: cacheDir,
        },
        platform: "linux",
        arch: "x64",
        glibc: [2, 36],
        quiet: true,
      });
      assert.equal(binPath, cachedMuslBin);
      assert.deepEqual(requests, ["/thinpack-release.toml"]);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("downloadToFile streams multi-chunk payload with incremental SHA-256 and follows redirects", async () => {
  const workDir = makeTempDir();
  const destPath = path.join(workDir, "payload.bin");
  const payload = crypto.randomBytes(1024 * 1024 + 137);
  const expectedSha = sha256Buffer(payload);

  try {
    const srv = await startServer((req, res) => {
      if (req.url === "/start") {
        const redirectBody = "Redirecting to final payload...";
        res.writeHead(302, {
          Location: "/final",
          "Content-Length": String(Buffer.byteLength(redirectBody)),
        });
        res.end(redirectBody);
        return;
      }
      if (req.url === "/final") {
        res.writeHead(200, { "Content-Length": String(payload.length) });
        const chunkSize = 32 * 1024;
        let offset = 0;
        const pump = () => {
          while (offset < payload.length) {
            const slice = payload.subarray(offset, offset + chunkSize);
            offset += slice.length;
            if (!res.write(slice)) {
              res.once("drain", pump);
              return;
            }
          }
          res.end();
        };
        pump();
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      const progressEvents = [];
      const result = await launcher.downloadToFile(`${srv.baseUrl}/start`, destPath, {
        env: {},
        onProgress: (received, total, done) => progressEvents.push({ received, total, done }),
      });
      assert.equal(result.bytes, payload.length);
      assert.equal(result.sha256, expectedSha);
      assert.deepEqual(fs.readFileSync(destPath), payload);
      assert.ok(progressEvents.length >= 2);
      assert.deepEqual(progressEvents[progressEvents.length - 1], {
        received: payload.length,
        total: payload.length,
        done: true,
      });
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("ensureBinary rejects checksum mismatch and cleans up staging directory", async () => {
  const workDir = makeTempDir();
  const cacheDir = path.join(workDir, "cache");
  const version = "0.8.11";
  const prefix = "x86_64-unknown-linux";
  const gnuDir = `thinpack-${version}-${prefix}-gnu`;

  try {
    const archive = createFakeArchive(workDir, gnuDir);
    const srv = await startServer((req, res) => {
      if (req.url === "/thinpack-release.toml") {
        res.writeHead(404);
        res.end();
        return;
      }
      if (req.url === "/SHA256SUMS") {
        res.writeHead(200);
        res.end(`${"0".repeat(64)}  ${archive.archiveName}\n`);
        return;
      }
      if (req.url === `/${archive.archiveName}`) {
        res.writeHead(200, { "Content-Length": String(archive.buffer.length) });
        res.end(archive.buffer);
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      await assert.rejects(
        () =>
          launcher.ensureBinary({
            env: {
              THINPACK_VERSION: version,
              THINPACK_BASE_URL: srv.baseUrl,
              THINPACK_CACHE_DIR: cacheDir,
            },
            platform: "linux",
            arch: "x64",
            glibc: [2, 39],
            quiet: true,
          }),
        /checksum mismatch/,
      );
      const entries = fs.readdirSync(cacheDir);
      assert.deepEqual(entries, []);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("retries transient 503 with exponential backoff and does not retry 404", async () => {
  const workDir = makeTempDir();
  const destPath = path.join(workDir, "retry.bin");
  const payload = Buffer.from("recovered payload after 503\n");

  try {
    let retryHits = 0;
    let notFoundHits = 0;
    const srv = await startServer((req, res) => {
      if (req.url === "/flaky") {
        retryHits += 1;
        if (retryHits <= 2) {
          res.writeHead(503, { "Content-Type": "text/plain" });
          res.end("service unavailable");
          return;
        }
        res.writeHead(200, { "Content-Length": String(payload.length) });
        res.end(payload);
        return;
      }
      if (req.url === "/missing") {
        notFoundHits += 1;
        res.writeHead(404);
        res.end("not found");
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      const delays = [];
      const result = await launcher.downloadToFile(`${srv.baseUrl}/flaky`, destPath, {
        env: {},
        maxRetries: 3,
        retryBaseDelayMs: 25,
        sleep: async (ms) => {
          delays.push(ms);
        },
      });
      assert.equal(retryHits, 3);
      assert.deepEqual(delays, [25, 50]);
      assert.equal(result.sha256, sha256Buffer(payload));
      assert.deepEqual(fs.readFileSync(destPath), payload);

      await assert.rejects(
        () =>
          launcher.fetchText(`${srv.baseUrl}/missing`, {
            env: {},
            maxRetries: 3,
            retryBaseDelayMs: 10,
            sleep: async () => {},
          }),
        (err) => err && err.statusCode === 404,
      );
      assert.equal(notFoundHits, 1);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("request and mid-stream inactivity timeouts trigger ETIMEDOUT and recover on retry", async () => {
  const workDir = makeTempDir();
  const destPath = path.join(workDir, "timeout.bin");
  const payload = Buffer.from("stream succeeded on second attempt");

  try {
    let stallHits = 0;
    let bodyStallHits = 0;
    let truncateHits = 0;
    const srv = await startServer((req, res) => {
      if (req.url === "/hang-forever") {
        stallHits += 1;
        // Never send headers or end the response.
        return;
      }
      if (req.url === "/stall-once") {
        bodyStallHits += 1;
        if (bodyStallHits === 1) {
          res.writeHead(200, { "Content-Length": String(payload.length) });
          res.write(payload.subarray(0, 8));
          // Stall mid-body.
          return;
        }
        res.writeHead(200, { "Content-Length": String(payload.length) });
        res.end(payload);
        return;
      }
      if (req.url === "/truncate-once") {
        truncateHits += 1;
        if (truncateHits === 1) {
          res.writeHead(200, { "Content-Length": String(payload.length) });
          res.write(payload.subarray(0, 6));
          req.socket.destroy();
          return;
        }
        res.writeHead(200, { "Content-Length": String(payload.length) });
        res.end(payload);
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      await assert.rejects(
        () =>
          launcher.fetchText(`${srv.baseUrl}/hang-forever`, {
            env: {},
            timeoutMs: 80,
            maxRetries: 1,
            retryBaseDelayMs: 5,
            sleep: async () => {},
          }),
        (err) => err && err.code === "ETIMEDOUT",
      );
      assert.equal(stallHits, 2);

      const res = await launcher.downloadToFile(`${srv.baseUrl}/stall-once`, destPath, {
        env: {},
        timeoutMs: 100,
        maxRetries: 2,
        retryBaseDelayMs: 5,
        sleep: async () => {},
      });
      assert.equal(bodyStallHits, 2);
      assert.equal(res.sha256, sha256Buffer(payload));
      assert.deepEqual(fs.readFileSync(destPath), payload);

      const truncatedRes = await launcher.downloadToFile(`${srv.baseUrl}/truncate-once`, destPath, {
        env: {},
        timeoutMs: 500,
        maxRetries: 2,
        retryBaseDelayMs: 5,
        sleep: async () => {},
      });
      assert.equal(truncateHits, 2);
      assert.equal(truncatedRes.sha256, sha256Buffer(payload));
      assert.deepEqual(fs.readFileSync(destPath), payload);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("parseContentLength and parseFinalStatusCode ignore 302 redirect and proxy CONNECT blocks", () => {
  const redirectOnly = [
    "HTTP/1.1 302 Found",
    "Location: https://cdn.example.com/archive.tar.gz",
    "Content-Length: 142",
    "",
    "",
  ].join("\r\n");
  assert.equal(launcher.parseContentLength(redirectOnly), 0);
  assert.equal(launcher.parseFinalStatusCode(redirectOnly), 302);

  const redirectThen200 = [
    "HTTP/1.1 302 Found",
    "Location: https://cdn.example.com/archive.tar.gz",
    "Content-Length: 142",
    "",
    "HTTP/2 200 ",
    "content-type: application/octet-stream",
    "content-length: 110100480",
    "",
    "",
  ].join("\r\n");
  assert.equal(launcher.parseContentLength(redirectThen200), 110100480);
  assert.equal(launcher.parseFinalStatusCode(redirectThen200), 200);

  const redirectThenChunked200 = [
    "HTTP/1.1 302 Found",
    "Location: /real",
    "Content-Length: 142",
    "",
    "HTTP/1.1 200 OK",
    "Transfer-Encoding: chunked",
    "",
    "",
  ].join("\r\n");
  assert.equal(launcher.parseContentLength(redirectThenChunked200), 0);
  assert.equal(launcher.parseFinalStatusCode(redirectThenChunked200), 200);

  const proxyConnectThenRedirectThen200 = [
    "HTTP/1.1 200 Connection established",
    "",
    "HTTP/2 302 ",
    "location: https://objects.githubusercontent.com/file",
    "content-length: 88",
    "",
    "HTTP/1.1 200 Connection established",
    "",
    "HTTP/2 200 ",
    "content-length: 52428800",
    "",
    "",
  ].join("\r\n");
  assert.equal(launcher.parseContentLength(proxyConnectThenRedirectThen200), 52428800);
  assert.equal(launcher.parseFinalStatusCode(proxyConnectThenRedirectThen200), 200);

  const redirectThen503 = [
    "HTTP/1.1 302 Found",
    "Location: /down",
    "Content-Length: 99",
    "",
    "HTTP/1.1 503 Service Unavailable",
    "Content-Length: 20",
    "",
    "",
  ].join("\r\n");
  assert.equal(launcher.parseContentLength(redirectThen503), 0);
  assert.equal(launcher.parseFinalStatusCode(redirectThen503), 503);
});

test("downloadWithCurlToFile streams to disk and parses 200 Content-Length after 302 with body", async (t) => {
  const probe = spawnSync("curl", ["--version"], { stdio: "ignore" });
  if (probe.error || probe.status !== 0) {
    t.skip("curl is not installed in PATH");
    return;
  }

  const workDir = makeTempDir();
  const destPath = path.join(workDir, "curl-payload.bin");
  const payload = crypto.randomBytes(256 * 1024 + 73);
  const expectedSha = sha256Buffer(payload);
  const redirectBody = "<html><body>Redirecting (142 bytes body)</body></html>".padEnd(142, ".");

  try {
    const srv = await startServer((req, res) => {
      if (req.url === "/redirect") {
        res.writeHead(302, {
          Location: "/payload",
          "Content-Length": String(Buffer.byteLength(redirectBody)),
        });
        res.end(redirectBody);
        return;
      }
      if (req.url === "/payload") {
        res.writeHead(200, { "Content-Length": String(payload.length) });
        res.end(payload);
        return;
      }
      if (req.url === "/err503") {
        res.writeHead(503, { "Content-Type": "text/plain" });
        res.end("temporarily unavailable");
        return;
      }
      if (req.url === "/hang") {
        // Accept connection and stall indefinitely to trigger inactivity timeout.
        return;
      }
      res.writeHead(404);
      res.end("missing");
    });

    try {
      const seenTotals = [];
      const result = await launcher.downloadWithCurlToFile(`${srv.baseUrl}/redirect`, destPath, {
        env: { PATH: process.env.PATH },
        onProgress: (_received, total) => seenTotals.push(total),
      });
      assert.ok(result !== null);
      assert.equal(result.bytes, payload.length);
      assert.equal(result.sha256, expectedSha);
      assert.deepEqual(fs.readFileSync(destPath), payload);
      assert.equal(seenTotals.includes(142), false, `must not lock onto 302 Content-Length 142: ${seenTotals}`);
      assert.equal(seenTotals[seenTotals.length - 1], payload.length);

      await assert.rejects(
        () =>
          launcher.downloadWithCurlToFile(`${srv.baseUrl}/err503`, path.join(workDir, "e503.bin"), {
            env: { PATH: process.env.PATH },
          }),
        (err) => err && err.statusCode === 503 && launcher.isRetryableError(err),
      );
      assert.equal(fs.existsSync(path.join(workDir, "e503.bin")), false);

      await assert.rejects(
        () =>
          launcher.downloadWithCurlToFile(`${srv.baseUrl}/hang`, path.join(workDir, "hang.bin"), {
            env: { PATH: process.env.PATH },
            timeoutMs: 120,
          }),
        (err) => err && err.code === "ETIMEDOUT" && launcher.isRetryableError(err),
      );
      assert.equal(fs.existsSync(path.join(workDir, "hang.bin")), false);

      // Local write failure (e.g. ENOENT parent dir) must abort curl immediately instead of waiting for timeoutMs.
      const started = Date.now();
      await assert.rejects(
        () =>
          launcher.downloadWithCurlToFile(
            `${srv.baseUrl}/hang`,
            path.join(workDir, "nonexistent-subdir", "out.bin"),
            {
              env: { PATH: process.env.PATH },
              timeoutMs: 5000,
            },
          ),
        (err) => err && err.code === "ENOENT" && !launcher.isRetryableError(err),
      );
      assert.ok(Date.now() - started < 2000, "consumer error must abort curl immediately, not stall for timeoutMs");
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("rejects malformed Location headers and non-HTTP protocols even with proxy env set", async () => {
  const curlArgs = launcher.buildCurlArgs("https://example.com/file.tar.gz", "/tmp/hdr.txt", 5000);
  const protoIdx = curlArgs.indexOf("--proto");
  const protoRedirIdx = curlArgs.indexOf("--proto-redir");
  assert.ok(protoIdx >= 0 && curlArgs[protoIdx + 1] === "=http,https");
  assert.ok(protoRedirIdx >= 0 && curlArgs[protoRedirIdx + 1] === "=http,https");

  const proxyEnv = {
    HTTP_PROXY: "http://127.0.0.1:9",
    HTTPS_PROXY: "http://127.0.0.1:9",
    ALL_PROXY: "http://127.0.0.1:9",
  };
  await assert.rejects(
    () => launcher.fetchText("file:///etc/passwd", { env: proxyEnv, maxRetries: 0 }),
    /unsupported URL protocol/,
  );

  const workDir = makeTempDir();
  try {
    const srv = await startServer((req, res) => {
      if (req.url === "/bad-location") {
        res.writeHead(302, { Location: "http://[::1" });
        res.end();
        return;
      }
      if (req.url === "/file-redirect") {
        res.writeHead(302, { Location: "file:///etc/passwd" });
        res.end();
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      await assert.rejects(
        () => launcher.fetchText(`${srv.baseUrl}/bad-location`, { env: {}, maxRetries: 0 }),
        (err) => err && err.code === "ERR_INVALID_URL",
      );
      await assert.rejects(
        () =>
          launcher.downloadToFile(`${srv.baseUrl}/bad-location`, path.join(workDir, "bad.bin"), {
            env: {},
            maxRetries: 0,
          }),
        (err) => err && err.code === "ERR_INVALID_URL",
      );
      await assert.rejects(
        () =>
          launcher.downloadToFile(`${srv.baseUrl}/file-redirect`, path.join(workDir, "file.bin"), {
            env: { HTTPS_PROXY: "http://127.0.0.1:9" },
            maxRetries: 0,
          }),
        /unsupported URL protocol/,
      );
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("placeExtractedDir and concurrent parallel installs handle rename collisions cleanly", async () => {
  const workDir = makeTempDir();
  try {
    // Direct unit check for EEXIST / ENOTEMPTY when sibling already placed a complete install.
    const unitRoot = path.join(workDir, "unit");
    const destDir = path.join(unitRoot, "thinpack-0.8.11-x86_64-unknown-linux-gnu");
    const unpacked = path.join(unitRoot, ".stage-b", "thinpack-0.8.11-x86_64-unknown-linux-gnu");
    createFakeInstalledDir(unitRoot, "thinpack-0.8.11-x86_64-unknown-linux-gnu");
    createFakeInstalledDir(path.join(unitRoot, ".stage-b"), "thinpack-0.8.11-x86_64-unknown-linux-gnu");

    // Simulate race where renameSync actually executes and fails with ENOTEMPTY/EEXIST.
    const realExistsCheck = fs.renameSync;
    assert.throws(() => realExistsCheck(unpacked, destDir), (err) =>
      err && (err.code === "ENOTEMPTY" || err.code === "EEXIST" || err.code === "EPERM" || err.code === "EACCES"),
    );
    await assert.doesNotReject(() => launcher.placeExtractedDir(unpacked, destDir, "thinpack"));

    // Incomplete destination with ENOTEMPTY/EEXIST must fail immediately without retries.
    const brokenRoot = path.join(workDir, "broken");
    const brokenDest = path.join(brokenRoot, "dest");
    const brokenSrc = path.join(brokenRoot, "src");
    fs.mkdirSync(brokenDest, { recursive: true });
    fs.writeFileSync(path.join(brokenDest, "stale-file"), "partial");
    createFakeInstalledDir(brokenRoot, "src");
    const brokenSleeps = [];
    await assert.rejects(() =>
      launcher.placeExtractedDir(brokenSrc, brokenDest, "thinpack", {
        sleep: async (ms) => brokenSleeps.push(ms),
      }),
    );
    assert.deepEqual(brokenSleeps, []);

    // Transient Windows-style EBUSY retries succeed once lock clears.
    const busyRoot = path.join(workDir, "busy");
    const busyDest = path.join(busyRoot, "dest");
    const busySrc = path.join(busyRoot, "src");
    createFakeInstalledDir(busyRoot, "src");
    let busyCalls = 0;
    const busySleeps = [];
    await launcher.placeExtractedDir(busySrc, busyDest, "thinpack", {
      maxRenameRetries: 3,
      renameRetryDelayMs: 10,
      sleep: async (ms) => busySleeps.push(ms),
      renameSync: (src, dst) => {
        busyCalls += 1;
        if (busyCalls <= 2) {
          const err = new Error("resource busy");
          err.code = "EBUSY";
          throw err;
        }
        fs.renameSync(src, dst);
      },
    });
    assert.equal(busyCalls, 3);
    assert.deepEqual(busySleeps, [10, 20]);
    assert.equal(launcher.isCompleteInstall(busyDest, "thinpack"), true);

    // Transient EPERM succeeds when sibling completes destDir during backoff.
    const siblingRoot = path.join(workDir, "sibling");
    const siblingDest = path.join(siblingRoot, "dest");
    const siblingSrc = path.join(siblingRoot, "src");
    createFakeInstalledDir(siblingRoot, "src");
    const siblingSleeps = [];
    await launcher.placeExtractedDir(siblingSrc, siblingDest, "thinpack", {
      maxRenameRetries: 3,
      renameRetryDelayMs: 10,
      sleep: async (ms) => {
        siblingSleeps.push(ms);
        createFakeInstalledDir(siblingRoot, "dest");
      },
      renameSync: () => {
        const err = new Error("operation not permitted");
        err.code = "EPERM";
        throw err;
      },
    });
    assert.deepEqual(siblingSleeps, [10]);
    assert.equal(launcher.isCompleteInstall(siblingDest, "thinpack"), true);

    // Persistent EACCES exhausts retries and rethrows.
    const deniedSleeps = [];
    await assert.rejects(
      () =>
        launcher.placeExtractedDir(
          path.join(workDir, "missing-src"),
          path.join(workDir, "missing-dest"),
          "thinpack",
          {
            maxRenameRetries: 2,
            renameRetryDelayMs: 5,
            sleep: async (ms) => deniedSleeps.push(ms),
            renameSync: () => {
              const err = new Error("permission denied");
              err.code = "EACCES";
              throw err;
            },
          },
        ),
      (err) => err && err.code === "EACCES",
    );
    assert.deepEqual(deniedSleeps, [5, 10]);

    // Parallel multi-process race against empty cache root.
    const raceCache = path.join(workDir, "race-cache");
    const version = "0.8.11";
    const prefix = launcher.platformPrefix(process.platform, process.arch);
    const suffix = prefix.endsWith("linux")
      ? (launcher.hostGlibc(process.platform) && launcher.atLeast(launcher.hostGlibc(process.platform), "2.36") ? "-gnu" : "-musl")
      : prefix === "x86_64-pc-windows"
        ? "-msvc"
        : "";
    const dirName = `thinpack-${version}-${prefix}${suffix}`;
    const archive = createFakeArchive(workDir, dirName, "#!/bin/sh\necho race-ok\n");

    const srv = await startServer((req, res) => {
      if (req.url === "/thinpack-release.toml") {
        res.writeHead(404);
        res.end();
        return;
      }
      if (req.url === "/SHA256SUMS") {
        res.writeHead(200);
        res.end(`${archive.sha256}  ${archive.archiveName}\n`);
        return;
      }
      if (req.url === `/${archive.archiveName}`) {
        res.writeHead(200, { "Content-Length": String(archive.buffer.length) });
        res.end(archive.buffer);
        return;
      }
      res.writeHead(404);
      res.end();
    });

    try {
      const workers = Array.from({ length: 4 }, () =>
        new Promise((resolve, reject) => {
          const child = spawn(process.execPath, [launcherPath, "--version"], {
            env: {
              PATH: process.env.PATH,
              THINPACK_VERSION: version,
              THINPACK_BASE_URL: srv.baseUrl,
              THINPACK_CACHE_DIR: raceCache,
            },
            stdio: ["ignore", "pipe", "pipe"],
          });
          let stdout = "";
          let stderr = "";
          child.stdout.on("data", (d) => (stdout += d));
          child.stderr.on("data", (d) => (stderr += d));
          child.on("error", reject);
          child.on("close", (code, signal) => resolve({ code, signal, stdout, stderr }));
        }),
      );

      const results = await Promise.all(workers);
      for (const r of results) {
        assert.equal(r.signal, null, `unexpected signal: ${r.stderr}`);
        assert.equal(r.code, 0, `worker failed (${r.code}): ${r.stderr}`);
        assert.equal(r.stdout.trim(), "race-ok");
      }

      // No leftover .stage-* directories should remain in the cache root.
      const remaining = fs.readdirSync(raceCache);
      assert.deepEqual(remaining, [dirName]);
    } finally {
      await srv.close();
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("exitForChildResult propagates signals and falls back to 128 + signum", () => {
  const calls = [];
  launcher.exitForChildResult(
    { status: null, signal: "SIGTERM", error: null },
    {
      pid: 12345,
      platform: "linux",
      kill: (pid, sig) => calls.push(["kill", pid, sig]),
      exit: (code) => calls.push(["exit", code]),
    },
  );
  assert.deepEqual(calls, [
    ["kill", 12345, "SIGTERM"],
    ["exit", 128 + os.constants.signals.SIGTERM],
  ]);

  const winCalls = [];
  launcher.exitForChildResult(
    { status: null, signal: "SIGTERM", error: null },
    {
      pid: 12345,
      platform: "win32",
      kill: () => {
        throw new Error("must not call process.kill on win32");
      },
      exit: (code) => winCalls.push(code),
    },
  );
  launcher.exitForChildResult(
    { status: null, signal: "SIGINT", error: null },
    {
      pid: 12345,
      platform: "win32",
      kill: () => {
        throw new Error("must not call process.kill on win32");
      },
      exit: (code) => winCalls.push(code),
    },
  );
  assert.deepEqual(winCalls, [
    128 + os.constants.signals.SIGTERM,
    128 + os.constants.signals.SIGINT,
  ]);

  const fallbackCalls = [];
  launcher.exitForChildResult(
    { status: null, signal: "SIGINT", error: null },
    {
      pid: 12345,
      platform: "linux",
      kill: () => {
        throw new Error("cannot signal");
      },
      exit: (code) => fallbackCalls.push(code),
    },
  );
  assert.deepEqual(fallbackCalls, [128 + os.constants.signals.SIGINT]);

  const statusCalls = [];
  launcher.exitForChildResult(
    { status: 42, signal: null, error: null },
    {
      pid: 12345,
      kill: () => {
        throw new Error("should not kill");
      },
      exit: (code) => statusCalls.push(code),
    },
  );
  assert.deepEqual(statusCalls, [42]);
});

test("launcher subprocess propagates child SIGTERM and SIGINT signals", (t) => {
  if (process.platform === "win32") {
    t.skip("POSIX signal propagation test requires Unix");
    return;
  }

  const workDir = makeTempDir();
  const version = "0.8.11";
  const prefix = launcher.platformPrefix(process.platform, process.arch);
  const suffix = prefix.endsWith("linux") ? "-musl" : "";
  const dirName = `thinpack-${version}-${prefix}${suffix}`;

  try {
    for (const sig of ["SIGTERM", "SIGINT"]) {
      const cacheDir = path.join(workDir, `cache-${sig}`);
      const shortSig = sig.replace(/^SIG/, "");
      createFakeInstalledDir(cacheDir, dirName, `#!/bin/sh\nkill -${shortSig} $$\n`);

      const res = spawnSync(process.execPath, [launcherPath], {
        env: {
          PATH: process.env.PATH,
          THINPACK_VERSION: version,
          THINPACK_CACHE_DIR: cacheDir,
          THINPACK_STATIC: "1",
        },
        encoding: "utf8",
      });
      assert.equal(res.status, null, `expected signal exit for ${sig}, got status ${res.status}: ${res.stderr}`);
      assert.equal(res.signal, sig, `expected signal ${sig}, got ${res.signal}`);
    }
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

function buildSyntheticElf({ is64 = true, le = true, interp = null } = {}) {
  const ehSize = is64 ? 64 : 52;
  const phEntSize = is64 ? 56 : 32;
  const interpBytes = interp !== null ? Buffer.from(`${interp}\0`, "utf8") : null;
  const phNum = interpBytes ? 2 : 1;
  const phOff = ehSize;
  const interpOff = phOff + phNum * phEntSize;
  const totalSize = interpOff + (interpBytes ? interpBytes.length : 0);
  const buf = Buffer.alloc(totalSize);

  const writeU16 = (off, val) => (le ? buf.writeUInt16LE(val, off) : buf.writeUInt16BE(val, off));
  const writeU32 = (off, val) => (le ? buf.writeUInt32LE(val, off) : buf.writeUInt32BE(val, off));
  const writeU64 = (off, val) =>
    le ? buf.writeBigUInt64LE(BigInt(val), off) : buf.writeBigUInt64BE(BigInt(val), off);

  buf[0] = 0x7f;
  buf[1] = 0x45;
  buf[2] = 0x4c;
  buf[3] = 0x46;
  buf[4] = is64 ? 2 : 1;
  buf[5] = le ? 1 : 2;
  buf[6] = 1; // EV_CURRENT
  if (is64) {
    writeU64(32, phOff);
    writeU16(54, phEntSize);
    writeU16(56, phNum);
  } else {
    writeU32(28, phOff);
    writeU16(42, phEntSize);
    writeU16(44, phNum);
  }

  // First program header: PT_LOAD (type 1)
  writeU32(phOff, 1);
  if (interpBytes) {
    // Second program header: PT_INTERP (type 3)
    const entry = phOff + phEntSize;
    writeU32(entry, 3);
    if (is64) {
      writeU64(entry + 8, interpOff);
      writeU64(entry + 32, interpBytes.length);
    } else {
      writeU32(entry + 4, interpOff);
      writeU32(entry + 16, interpBytes.length);
    }
    interpBytes.copy(buf, interpOff);
  }
  return buf;
}

test("readElfInterpreter and hostGlibc detect Linux libc without spawning ldd", () => {
  const workDir = makeTempDir("thinpack-elf-test-");
  const muslElf64 = path.join(workDir, "node-musl-64");
  const glibcElf64 = path.join(workDir, "node-glibc-64");
  const muslElf32Be = path.join(workDir, "node-musl-32be");
  const staticElf = path.join(workDir, "node-static");
  const nonElf = path.join(workDir, "not-elf");

  try {
    fs.writeFileSync(muslElf64, buildSyntheticElf({ is64: true, le: true, interp: "/lib/ld-musl-x86_64.so.1" }));
    fs.writeFileSync(glibcElf64, buildSyntheticElf({ is64: true, le: true, interp: "/lib64/ld-linux-x86-64.so.2" }));
    fs.writeFileSync(muslElf32Be, buildSyntheticElf({ is64: false, le: false, interp: "/lib/ld-musl-arm.so.1" }));
    fs.writeFileSync(staticElf, buildSyntheticElf({ is64: true, le: true, interp: null }));
    fs.writeFileSync(nonElf, "#!/bin/sh\necho hi\n");

    assert.equal(launcher.readElfInterpreter(muslElf64), "/lib/ld-musl-x86_64.so.1");
    assert.equal(launcher.readElfInterpreter(glibcElf64), "/lib64/ld-linux-x86-64.so.2");
    assert.equal(launcher.readElfInterpreter(muslElf32Be), "/lib/ld-musl-arm.so.1");
    assert.equal(launcher.readElfInterpreter(staticElf), null);
    assert.equal(launcher.readElfInterpreter(nonElf), null);
    assert.equal(launcher.readElfInterpreter(path.join(workDir, "missing")), null);

    const failCall = (name) => () => {
      throw new Error(`${name} must not be called`);
    };

    // 1. Non-Linux skips all detection.
    assert.equal(
      launcher.hostGlibc("darwin", {
        execPath: glibcElf64,
        getReport: failCall("getReport"),
        spawnLdd: failCall("ldd"),
      }),
      null,
    );

    // 2. Dynamic musl ELF returns null directly from PT_INTERP without getReport or ldd.
    assert.equal(
      launcher.hostGlibc("linux", {
        execPath: muslElf64,
        getReport: failCall("getReport"),
        spawnLdd: failCall("ldd"),
      }),
      null,
    );

    // 3. Dynamic glibc ELF reads glibcVersionRuntime from process.report without spawning ldd.
    assert.deepEqual(
      launcher.hostGlibc("linux", {
        execPath: glibcElf64,
        getReport: () => ({ header: { glibcVersionRuntime: "2.39" } }),
        spawnLdd: failCall("ldd"),
      }),
      [2, 39],
    );

    // 4. Static non-glibc binary with Linux report omitting glibcVersionRuntime returns null without ldd.
    assert.equal(
      launcher.hostGlibc("linux", {
        execPath: staticElf,
        getReport: () => ({ header: { osName: "Linux" } }),
        spawnLdd: failCall("ldd"),
      }),
      null,
    );

    // 5. Fallback to ldd only when both ELF inspection and process.report are inconclusive.
    let lddCalls = 0;
    assert.deepEqual(
      launcher.hostGlibc("linux", {
        execPath: glibcElf64,
        getReport: () => ({ header: { osName: "Linux" } }),
        spawnLdd: () => {
          lddCalls += 1;
          return { stdout: "ldd (Debian GLIBC 2.36-9+deb12u9) 2.36\n", stderr: "", error: null };
        },
      }),
      [2, 36],
    );
    assert.equal(lddCalls, 1);

    assert.deepEqual(
      launcher.hostGlibc("linux", {
        execPath: glibcElf64,
        getReport: null,
        spawnLdd: () => {
          lddCalls += 1;
          return { stdout: "ldd (GNU libc) 2.40.1\n", stderr: "", error: null };
        },
      }),
      [2, 40, 1],
    );
    assert.equal(lddCalls, 2);
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("cached Linux launcher invocation never spawns ldd", (t) => {
  if (process.platform !== "linux") {
    t.skip("Linux-only zero-spawn launcher check");
    return;
  }

  const workDir = makeTempDir("thinpack-no-ldd-");
  const cacheDir = path.join(workDir, "cache");
  const fakeBinDir = path.join(workDir, "bin");
  const lddMarker = path.join(workDir, "ldd-was-spawned");
  const version = "0.8.12";
  const prefix = launcher.platformPrefix(process.platform, process.arch);
  const glibc = launcher.hostGlibc("linux");
  const suffix = glibc && launcher.atLeast(glibc, launcher.DEFAULT_GNU_MIN_GLIBC) ? "-gnu" : "-musl";
  const dirName = `thinpack-${version}-${prefix}${suffix}`;

  try {
    fs.mkdirSync(fakeBinDir, { recursive: true });
    // Poison ldd at the front of PATH to prove it is never spawned on cached runs.
    const poisonLdd = path.join(fakeBinDir, "ldd");
    fs.writeFileSync(
      poisonLdd,
      `#!/bin/sh\necho invoked > "${lddMarker}"\nexit 99\n`,
      { mode: 0o755 },
    );
    createFakeInstalledDir(cacheDir, dirName, "#!/bin/sh\necho zero-ldd-ok\n");

    const res = spawnSync(process.execPath, [launcherPath, "--version"], {
      env: {
        PATH: `${fakeBinDir}:${process.env.PATH || ""}`,
        THINPACK_VERSION: version,
        THINPACK_CACHE_DIR: cacheDir,
      },
      encoding: "utf8",
    });
    assert.equal(res.status, 0, `launcher failed: ${res.stderr}`);
    assert.equal(res.stdout.trim(), "zero-ldd-ok");
    assert.equal(fs.existsSync(lddMarker), false, "cached Linux run must not spawn ldd");
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});
