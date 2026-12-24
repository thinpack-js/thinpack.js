#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");

const pkg = require("../package.json");
const REPOSITORY = "thinpack-js/thinpack.js";
const VERSION = process.env.THINPACK_VERSION || pkg.version;
const TAG = VERSION.startsWith("v") ? VERSION : `v${VERSION}`;
const BARE_VERSION = TAG.slice(1);
const BASE_URL =
  process.env.THINPACK_BASE_URL ||
  `https://github.com/${REPOSITORY}/releases/download/${TAG}`;

function fail(message) {
  process.stderr.write(`thinpack: ${message}\n`);
  process.exit(1);
}

function hostGlibc() {
  if (process.platform !== "linux") return null;
  const result = spawnSync("ldd", ["--version"], { encoding: "utf8" });
  const banner = `${result.stdout || ""}${result.stderr || ""}`.split("\n")[0] || "";
  if (!banner || banner.includes("musl")) return null;
  const match = banner.match(/(\d+)\.(\d+)\s*$/);
  return match ? [Number(match[1]), Number(match[2])] : null;
}

function atLeast(have, need) {
  const [needMajor, needMinor] = need.split(".").map(Number);
  return have[0] > needMajor || (have[0] === needMajor && have[1] >= needMinor);
}

function parseReleaseManifest(text, platformPrefix, glibc, forceStatic) {
  const fallback = [];
  const preferred = [];
  let entry = {};

  function flush() {
    if (!entry.archive) return;
    if (
      entry.backend === "quickjs" &&
      entry.target &&
      (entry.target === platformPrefix || entry.target.startsWith(`${platformPrefix}-`))
    ) {
      if (!entry.min_glibc) {
        fallback.push(entry.archive);
      } else if (!forceStatic && glibc && atLeast(glibc, entry.min_glibc)) {
        preferred.push(entry.archive);
      }
    }
    entry = {};
  }

  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (line.startsWith("[")) {
      flush();
      continue;
    }
    const match = line.match(/^([a-z_]+)\s*=\s*"([^"]*)"$/);
    if (match) entry[match[1]] = match[2];
  }
  flush();
  return [...preferred, ...fallback];
}

function platformPrefix() {
  const key = `${process.platform}:${process.arch}`;
  switch (key) {
    case "linux:x64":
      return "x86_64-unknown-linux";
    case "linux:arm64":
      return "aarch64-unknown-linux";
    case "darwin:arm64":
      return "aarch64-apple-darwin";
    case "darwin:x64":
      return "x86_64-apple-darwin";
    case "win32:x64":
      return "x86_64-pc-windows";
    default:
      fail(`unsupported platform ${key}; see https://github.com/${REPOSITORY}/releases`);
  }
}

function cacheRoot() {
  if (process.env.THINPACK_CACHE_DIR) return process.env.THINPACK_CACHE_DIR;
  if (process.platform === "win32") {
    return path.join(
      process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
      "thinpack",
      "launcher",
    );
  }
  return path.join(
    process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache"),
    "thinpack",
    "launcher",
  );
}

function hostMatchesNoProxy(host, port, noProxy) {
  if (!noProxy) return false;
  const normalizedHost = host.toLowerCase();
  for (const rawEntry of noProxy.split(",")) {
    const entry = rawEntry.trim().toLowerCase();
    if (!entry) continue;
    if (entry === "*") return true;
    const [entryHost, entryPort] = entry.includes(":") ? entry.split(/:(\d+)$/) : [entry, ""];
    if (entryPort && entryPort !== port) continue;
    const bare = entryHost.replace(/^\*?\./, "");
    if (normalizedHost === bare || normalizedHost.endsWith(`.${bare}`)) return true;
  }
  return false;
}

function shouldUseProxy(urlString) {
  const parsed = new URL(urlString);
  const proxy =
    parsed.protocol === "http:"
      ? process.env.HTTP_PROXY || process.env.http_proxy || process.env.ALL_PROXY || process.env.all_proxy
      : process.env.HTTPS_PROXY || process.env.https_proxy || process.env.ALL_PROXY || process.env.all_proxy;
  if (!proxy) return false;
  const defaultPort = parsed.protocol === "http:" ? "80" : "443";
  return !hostMatchesNoProxy(parsed.hostname, parsed.port || defaultPort, process.env.NO_PROXY || process.env.no_proxy);
}

function fetchWithCurl(url) {
  const result = spawnSync(
    "curl",
    ["-fsSL", "-w", "\n%{http_code}", "-A", `thinpack-npm/${pkg.version}`, url],
    { maxBuffer: 512 * 1024 * 1024 },
  );
  if (result.error) {
    if (result.error.code === "ENOENT") return null;
    throw result.error;
  }
  const stdout = result.stdout || Buffer.alloc(0);
  const splitAt = stdout.lastIndexOf(0x0a);
  const body = splitAt >= 0 ? stdout.subarray(0, splitAt) : Buffer.alloc(0);
  const statusCode = splitAt >= 0 ? Number(stdout.subarray(splitAt + 1).toString("utf8").trim()) : 0;
  if (result.status !== 0) {
    const err = new Error(
      statusCode >= 400
        ? `HTTP ${statusCode} for ${url}`
        : (result.stderr && result.stderr.toString("utf8").trim()) || `curl failed (${result.status}) for ${url}`,
    );
    if (statusCode >= 400) err.statusCode = statusCode;
    throw err;
  }
  return body;
}

function fetchBufferDirect(url, redirects = 0) {
  if (redirects > 5) return Promise.reject(new Error(`too many redirects for ${url}`));
  const parsed = new URL(url);
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return Promise.reject(new Error(`unsupported URL protocol ${parsed.protocol} for ${url}`));
  }
  const client = parsed.protocol === "http:" ? http : https;
  return new Promise((resolve, reject) => {
    client
      .get(parsed, { headers: { "User-Agent": `thinpack-npm/${pkg.version}` } }, (res) => {
        if (
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.resume();
          const nextUrl = new URL(res.headers.location, parsed).toString();
          resolve(fetchBuffer(nextUrl, redirects + 1));
          return;
        }
        if (res.statusCode !== 200) {
          res.resume();
          const err = new Error(`HTTP ${res.statusCode} for ${url}`);
          err.statusCode = res.statusCode;
          reject(err);
          return;
        }
        const chunks = [];
        res.on("data", (chunk) => chunks.push(chunk));
        res.on("end", () => resolve(Buffer.concat(chunks)));
        res.on("error", reject);
      })
      .on("error", reject);
  });
}

function fetchBuffer(url, redirects = 0) {
  if (shouldUseProxy(url)) {
    try {
      const buf = fetchWithCurl(url);
      if (buf !== null) return Promise.resolve(buf);
    } catch (err) {
      return Promise.reject(err);
    }
  }
  return fetchBufferDirect(url, redirects);
}

function sha256(buffer) {
  return crypto.createHash("sha256").update(buffer).digest("hex");
}

function findExpectedChecksum(sumsText, archiveName) {
  const suffix = `  ${archiveName}`;
  for (const line of sumsText.split(/\r?\n/)) {
    if (line.endsWith(suffix)) {
      return line.slice(0, line.length - suffix.length).trim();
    }
  }
  return null;
}

function defaultCandidates(prefix, glibc, forceStatic) {
  if (prefix === "x86_64-pc-windows") {
    return [`thinpack-${BARE_VERSION}-${prefix}-msvc.tar.gz`];
  }
  if (!prefix.endsWith("linux")) {
    return [`thinpack-${BARE_VERSION}-${prefix}.tar.gz`];
  }
  const musl = `thinpack-${BARE_VERSION}-${prefix}-musl.tar.gz`;
  const gnu = `thinpack-${BARE_VERSION}-${prefix}-gnu.tar.gz`;
  if (!forceStatic && glibc && atLeast(glibc, "2.39")) {
    return [gnu, musl];
  }
  return [musl];
}

async function ensureBinary() {
  const prefix = platformPrefix();
  const exeName = process.platform === "win32" ? "thinpack.exe" : "thinpack";
  const root = cacheRoot();
  const forceStatic = process.env.THINPACK_STATIC === "1";
  const glibc = hostGlibc();

  // Reuse an already extracted matching release without hitting the network.
  const preferredDirs = fs.existsSync(root)
    ? fs
        .readdirSync(root)
        .filter((name) => {
          if (
            name !== `thinpack-${BARE_VERSION}-${prefix}` &&
            !name.startsWith(`thinpack-${BARE_VERSION}-${prefix}-`)
          ) {
            return false;
          }
          if (forceStatic && prefix.endsWith("linux")) {
            return name.endsWith("-musl");
          }
          return true;
        })
        .sort((a, b) => (forceStatic ? Number(b.endsWith("-musl")) - Number(a.endsWith("-musl")) : Number(b.endsWith("-gnu")) - Number(a.endsWith("-gnu"))))
    : [];
  for (const dir of preferredDirs) {
    const candidate = path.join(root, dir, exeName);
    if (fs.existsSync(candidate) && fs.existsSync(path.join(root, dir, "link-kit", "kit.json"))) {
      return candidate;
    }
  }

  let candidates;
  try {
    const manifest = (await fetchBuffer(`${BASE_URL}/thinpack-release.toml`)).toString("utf8");
    candidates = parseReleaseManifest(manifest, prefix, glibc, forceStatic);
  } catch (err) {
    if (err && err.statusCode === 404) {
      candidates = defaultCandidates(prefix, glibc, forceStatic);
    } else {
      throw err;
    }
  }
  if (candidates.length === 0) {
    fail(`no compatible release archive found for ${prefix} in ${BASE_URL}`);
  }

  const archiveName = candidates[0];
  const dirName = archiveName.replace(/\.tar\.gz$/, "");
  const destDir = path.join(root, dirName);
  const binPath = path.join(destDir, exeName);
  if (fs.existsSync(binPath) && fs.existsSync(path.join(destDir, "link-kit", "kit.json"))) {
    return binPath;
  }

  process.stderr.write(`thinpack: downloading ${archiveName}...\n`);
  const [sumsBuf, archiveBuf] = await Promise.all([
    fetchBuffer(`${BASE_URL}/SHA256SUMS`),
    fetchBuffer(`${BASE_URL}/${archiveName}`),
  ]);
  const expected = findExpectedChecksum(sumsBuf.toString("utf8"), archiveName);
  if (!expected) fail(`SHA256SUMS has no entry for ${archiveName}`);
  const actual = sha256(archiveBuf);
  if (actual !== expected) {
    fail(`checksum mismatch for ${archiveName}: expected ${expected}, got ${actual}`);
  }

  fs.mkdirSync(root, { recursive: true });
  const stageDir = fs.mkdtempSync(path.join(root, ".stage-"));
  const archivePath = path.join(stageDir, archiveName);
  try {
    fs.writeFileSync(archivePath, archiveBuf);
    const extract = spawnSync("tar", ["-xzf", archivePath, "-C", stageDir], { stdio: "inherit" });
    if (extract.status !== 0) {
      fail(`failed to extract ${archiveName} (requires tar in PATH)`);
    }
    const unpacked = path.join(stageDir, dirName);
    if (!fs.existsSync(path.join(unpacked, exeName))) {
      fail(`missing ${exeName} inside ${archiveName}`);
    }
    if (!fs.existsSync(path.join(unpacked, "link-kit", "kit.json"))) {
      fail(`incomplete link-kit inside ${archiveName}`);
    }
    if (!fs.existsSync(destDir)) {
      fs.renameSync(unpacked, destDir);
    }
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
  return binPath;
}

ensureBinary()
  .then((binPath) => {
    const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
    if (result.error) fail(result.error.message);
    process.exit(result.status === null ? 1 : result.status);
  })
  .catch((error) => {
    fail(error instanceof Error ? error.message : String(error));
  });
