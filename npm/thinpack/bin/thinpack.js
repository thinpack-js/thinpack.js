#!/usr/bin/env node
"use strict";

const { spawn, spawnSync } = require("node:child_process");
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

function parseContentLength(headerText) {
  const matches = headerText.match(/^content-length:\s*(\d+)\s*$/gim);
  if (!matches || matches.length === 0) return 0;
  return Number(matches[matches.length - 1].split(":")[1].trim()) || 0;
}

function formatMiB(bytes) {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

function formatEta(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return "--";
  const rounded = Math.ceil(seconds);
  if (rounded < 60) return `${rounded}s`;
  return `${Math.floor(rounded / 60)}m${String(rounded % 60).padStart(2, "0")}s`;
}

function createProgressReporter(archiveName) {
  const isTTY = Boolean(process.stderr.isTTY);
  const useUnicode = process.platform !== "win32" || process.env.WT_SESSION || process.env.TERM_PROGRAM;
  const fullChar = useUnicode ? "█" : "=";
  const emptyChar = useUnicode ? "░" : "-";
  const startedAt = Date.now();
  let lastRender = 0;
  let lastMilestone = -1;

  if (isTTY) {
    process.stderr.write(`thinpack: downloading ${archiveName}\n`);
  } else {
    process.stderr.write(`thinpack: downloading ${archiveName}...\n`);
  }

  return function report(received, total, done = false) {
    const now = Date.now();
    const elapsedSec = Math.max(0.001, (now - startedAt) / 1000);
    const clamped = total > 0 ? Math.min(received, total) : received;
    const speed = clamped / elapsedSec;

    if (done) {
      const sizeText = formatMiB(total > 0 ? total : clamped);
      const summary = `thinpack: downloaded ${archiveName} (${sizeText} in ${elapsedSec.toFixed(1)}s)\n`;
      if (isTTY) {
        process.stderr.write(`\r\x1b[2K${summary}`);
      } else {
        process.stderr.write(summary);
      }
      return;
    }

    if (isTTY) {
      if (now - lastRender < 80) return;
      lastRender = now;
      if (total > 0) {
        const ratio = clamped / total;
        const pct = Math.round(ratio * 100);
        const cols = process.stderr.columns || 80;
        const barWidth = Math.max(10, Math.min(28, cols - 48));
        const filled = Math.round(ratio * barWidth);
        const bar = fullChar.repeat(filled) + emptyChar.repeat(barWidth - filled);
        const eta = speed > 0 ? formatEta((total - clamped) / speed) : "--";
        process.stderr.write(
          `\r\x1b[2K  [${bar}] ${String(pct).padStart(3)}%  ${(clamped / (1024 * 1024)).toFixed(1)}/${formatMiB(total)}  ${formatMiB(speed)}/s  ETA ${eta}`,
        );
      } else {
        process.stderr.write(`\r\x1b[2K  ${formatMiB(clamped)}  ${formatMiB(speed)}/s`);
      }
      return;
    }

    if (total > 0) {
      const pct = Math.floor((clamped / total) * 100);
      const milestone = Math.floor(pct / 25) * 25;
      if (milestone >= 25 && milestone < 100 && milestone > lastMilestone) {
        lastMilestone = milestone;
        process.stderr.write(
          `thinpack:   ${milestone}% (${formatMiB(clamped)} / ${formatMiB(total)}, ${formatMiB(speed)}/s)\n`,
        );
      }
    }
  };
}

function fetchWithCurl(url, onProgress = null) {
  return new Promise((resolve, reject) => {
    const tmpDir = onProgress ? fs.mkdtempSync(path.join(os.tmpdir(), "thinpack-hdr-")) : null;
    const headerPath = tmpDir ? path.join(tmpDir, "headers.txt") : null;
    const args = ["-fsSL"];
    if (headerPath) args.push("-D", headerPath);
    args.push("-w", "\n%{http_code}", "-A", `thinpack-npm/${pkg.version}`, url);

    const child = spawn("curl", args, { stdio: ["ignore", "pipe", "pipe"] });
    const chunks = [];
    const errChunks = [];
    let received = 0;
    let total = 0;
    let lastHeaderCheck = 0;
    let settled = false;

    const cleanup = () => {
      if (tmpDir) fs.rmSync(tmpDir, { recursive: true, force: true });
    };
    const maybeReadTotal = () => {
      if (!headerPath || total > 0) return;
      const now = Date.now();
      if (now - lastHeaderCheck < 150) return;
      lastHeaderCheck = now;
      try {
        total = parseContentLength(fs.readFileSync(headerPath, "utf8"));
      } catch {}
    };

    child.stdout.on("data", (chunk) => {
      chunks.push(chunk);
      received += chunk.length;
      if (onProgress) {
        maybeReadTotal();
        onProgress(received, total, false);
      }
    });
    child.stderr.on("data", (chunk) => errChunks.push(chunk));
    child.on("error", (err) => {
      if (settled) return;
      settled = true;
      cleanup();
      if (err.code === "ENOENT") resolve(null);
      else reject(err);
    });
    child.on("close", (status) => {
      if (settled) return;
      settled = true;
      if (headerPath && total === 0) {
        try {
          total = parseContentLength(fs.readFileSync(headerPath, "utf8"));
        } catch {}
      }
      cleanup();
      const stdout = Buffer.concat(chunks);
      const splitAt = stdout.lastIndexOf(0x0a);
      const body = splitAt >= 0 ? stdout.subarray(0, splitAt) : Buffer.alloc(0);
      const statusCode = splitAt >= 0 ? Number(stdout.subarray(splitAt + 1).toString("utf8").trim()) : 0;
      if (status !== 0) {
        const stderrText = Buffer.concat(errChunks).toString("utf8").trim();
        const err = new Error(
          statusCode >= 400
            ? `HTTP ${statusCode} for ${url}`
            : stderrText || `curl failed (${status}) for ${url}`,
        );
        if (statusCode >= 400) err.statusCode = statusCode;
        reject(err);
        return;
      }
      if (onProgress) onProgress(body.length, total || body.length, true);
      resolve(body);
    });
  });
}

function fetchBufferDirect(url, redirects = 0, onProgress = null) {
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
          resolve(fetchBuffer(nextUrl, redirects + 1, onProgress));
          return;
        }
        if (res.statusCode !== 200) {
          res.resume();
          const err = new Error(`HTTP ${res.statusCode} for ${url}`);
          err.statusCode = res.statusCode;
          reject(err);
          return;
        }
        const total = Number(res.headers["content-length"]) || 0;
        let received = 0;
        const chunks = [];
        res.on("data", (chunk) => {
          chunks.push(chunk);
          received += chunk.length;
          if (onProgress) onProgress(received, total, false);
        });
        res.on("end", () => {
          const body = Buffer.concat(chunks);
          if (onProgress) onProgress(body.length, total || body.length, true);
          resolve(body);
        });
        res.on("error", reject);
      })
      .on("error", reject);
  });
}

async function fetchBuffer(url, redirects = 0, onProgress = null) {
  if (shouldUseProxy(url)) {
    const buf = await fetchWithCurl(url, onProgress);
    if (buf !== null) return buf;
  }
  return fetchBufferDirect(url, redirects, onProgress);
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

  const onProgress = createProgressReporter(archiveName);
  const [sumsBuf, archiveBuf] = await Promise.all([
    fetchBuffer(`${BASE_URL}/SHA256SUMS`),
    fetchBuffer(`${BASE_URL}/${archiveName}`, 0, onProgress),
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
