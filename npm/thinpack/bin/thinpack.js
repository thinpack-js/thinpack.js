#!/usr/bin/env node
"use strict";

const { spawn, spawnSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const { Transform } = require("node:stream");
const { pipeline } = require("node:stream/promises");

const pkg = require("../package.json");
const REPOSITORY = "thinpack-js/thinpack.js";
const DEFAULT_GNU_MIN_GLIBC = "2.36";
const DEFAULT_TIMEOUT_MS = 30_000;
const DEFAULT_MAX_RETRIES = 3;
const DEFAULT_RETRY_BASE_DELAY_MS = 500;
const DEFAULT_RENAME_RETRIES = 5;
const DEFAULT_RENAME_RETRY_DELAY_MS = 50;
const MAX_REDIRECTS = 5;
const MAX_TEXT_BYTES = 10 * 1024 * 1024;
const ELF_PT_INTERP = 3;
const MAX_ELF_PHNUM = 256;
const MAX_ELF_PH_BYTES = 65536;
const MAX_ELF_INTERP_BYTES = 4096;

const RETRYABLE_HTTP_STATUSES = new Set([408, 429]);
const RETRYABLE_ERROR_CODES = new Set([
  "ECONNRESET",
  "ECONNREFUSED",
  "ETIMEDOUT",
  "EPIPE",
  "EAI_AGAIN",
  "ENOTFOUND",
  "ENETUNREACH",
  "EHOSTUNREACH",
  "ECONNABORTED",
  "UND_ERR_SOCKET",
  "ERR_STREAM_PREMATURE_CLOSE",
]);
const RETRYABLE_CURL_EXIT_CODES = new Set([6, 7, 18, 28, 35, 52, 55, 56, 92]);
const CONCURRENT_RENAME_ERROR_CODES = new Set(["EEXIST", "ENOTEMPTY", "EACCES", "EPERM", "EBUSY"]);
const TRANSIENT_RENAME_ERROR_CODES = new Set(["EBUSY", "EPERM", "EACCES"]);

function fail(message) {
  process.stderr.write(`thinpack: ${message}\n`);
  process.exit(1);
}

function resolveConfig(env = process.env) {
  const version = env.THINPACK_VERSION || pkg.version;
  const tag = version.startsWith("v") ? version : `v${version}`;
  const bareVersion = tag.slice(1);
  const baseUrl =
    env.THINPACK_BASE_URL ||
    `https://github.com/${REPOSITORY}/releases/download/${tag}`;
  return { version, tag, bareVersion, baseUrl };
}

function parseGlibcVersion(output) {
  const banner = String(output || "").split(/\r?\n/)[0] || "";
  if (!banner || banner.includes("musl")) return null;
  const match = banner.match(/(\d+)\.(\d+)(?:\.(\d+))?\s*$/);
  if (!match) return null;
  return match[3] !== undefined
    ? [Number(match[1]), Number(match[2]), Number(match[3])]
    : [Number(match[1]), Number(match[2])];
}

function readElfInterpreter(execPath = process.execPath) {
  let fd;
  try {
    fd = fs.openSync(execPath, "r");
    const hdr = Buffer.allocUnsafe(64);
    const read = fs.readSync(fd, hdr, 0, 64, 0);
    if (read < 52 || hdr[0] !== 0x7f || hdr[1] !== 0x45 || hdr[2] !== 0x4c || hdr[3] !== 0x46) {
      return null;
    }
    const eiClass = hdr[4];
    const eiData = hdr[5];
    if ((eiClass !== 1 && eiClass !== 2) || (eiData !== 1 && eiData !== 2)) {
      return null;
    }
    const is64 = eiClass === 2;
    if (is64 && read < 64) return null;
    const le = eiData === 1;
    const readU16 = (buf, off) => (le ? buf.readUInt16LE(off) : buf.readUInt16BE(off));
    const readU32 = (buf, off) => (le ? buf.readUInt32LE(off) : buf.readUInt32BE(off));
    const readU64 = (buf, off) => Number(le ? buf.readBigUInt64LE(off) : buf.readBigUInt64BE(off));

    const phoff = is64 ? readU64(hdr, 32) : readU32(hdr, 28);
    const phentsize = readU16(hdr, is64 ? 54 : 42);
    const phnum = readU16(hdr, is64 ? 56 : 44);
    const minEntSize = is64 ? 56 : 32;
    if (
      !Number.isSafeInteger(phoff) ||
      phoff <= 0 ||
      phentsize < minEntSize ||
      phnum === 0 ||
      phnum > MAX_ELF_PHNUM ||
      phentsize * phnum > MAX_ELF_PH_BYTES
    ) {
      return null;
    }

    const pht = Buffer.allocUnsafe(phentsize * phnum);
    if (fs.readSync(fd, pht, 0, pht.length, phoff) < pht.length) return null;

    for (let i = 0; i < phnum; i++) {
      const off = i * phentsize;
      if (readU32(pht, off) !== ELF_PT_INTERP) continue;
      const fileOff = is64 ? readU64(pht, off + 8) : readU32(pht, off + 4);
      const fileSize = is64 ? readU64(pht, off + 32) : readU32(pht, off + 16);
      if (
        !Number.isSafeInteger(fileOff) ||
        fileOff < 0 ||
        fileSize <= 0 ||
        fileSize > MAX_ELF_INTERP_BYTES
      ) {
        return null;
      }
      const buf = Buffer.allocUnsafe(fileSize);
      const n = fs.readSync(fd, buf, 0, fileSize, fileOff);
      if (n <= 0) return null;
      const nul = buf.indexOf(0);
      const end = nul === -1 ? n : Math.min(nul, n);
      return buf.subarray(0, end).toString("utf8") || null;
    }
    return null;
  } catch {
    return null;
  } finally {
    if (fd !== undefined) {
      try {
        fs.closeSync(fd);
      } catch {}
    }
  }
}

function isMuslInterpreter(interp) {
  return typeof interp === "string" && /(?:^|\/)ld-musl/.test(interp);
}

function isGlibcInterpreter(interp) {
  return typeof interp === "string" && /(?:^|\/)ld-linux/.test(interp);
}

function parseGlibcRuntimeHeader(version) {
  if (typeof version !== "string") return null;
  const trimmed = version.trim();
  if (!/^\d+\.\d+(?:\.\d+)?$/.test(trimmed)) return null;
  return parseGlibcVersion(trimmed);
}

function hostGlibc(platform = process.platform, options = {}) {
  if (platform !== "linux") return null;

  const execPath = options.execPath ?? process.execPath;
  const interp = readElfInterpreter(execPath);
  if (isMuslInterpreter(interp)) return null;

  const getReport =
    options.getReport !== undefined
      ? options.getReport
      : typeof process.report?.getReport === "function"
        ? () => process.report.getReport()
        : null;
  if (typeof getReport === "function") {
    try {
      const header = getReport()?.header;
      if (header && typeof header === "object") {
        const runtimeVersion = parseGlibcRuntimeHeader(header.glibcVersionRuntime);
        if (runtimeVersion) return runtimeVersion;
        // Node's Linux report omits glibcVersionRuntime on non-glibc runtimes (e.g. static musl).
        if (header.glibcVersionRuntime === undefined && !isGlibcInterpreter(interp)) {
          return null;
        }
      }
    } catch {}
  }

  // Fallback only when both ELF inspection and process.report are inconclusive.
  const runLdd =
    options.spawnLdd ??
    (() => spawnSync("ldd", ["--version"], { encoding: "utf8" }));
  const result = runLdd();
  if (!result || result.error) return null;
  return parseGlibcVersion(`${result.stdout || ""}${result.stderr || ""}`);
}

function atLeast(have, need) {
  if (!Array.isArray(have) || have.length === 0 || !need) return false;
  const needParts = String(need).split(".").map(Number);
  if (needParts.some((n) => !Number.isFinite(n))) return false;
  const len = Math.max(have.length, needParts.length);
  for (let i = 0; i < len; i++) {
    const h = have[i] || 0;
    const n = needParts[i] || 0;
    if (h !== n) return h > n;
  }
  return true;
}

function parseReleaseManifest(text, prefix, glibc, forceStatic) {
  const fallback = [];
  const preferred = [];
  let entry = {};

  function flush() {
    if (!entry.archive) return;
    if (
      entry.backend === "quickjs" &&
      entry.target &&
      (entry.target === prefix || entry.target.startsWith(`${prefix}-`))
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

function platformPrefix(platform = process.platform, arch = process.arch) {
  const key = `${platform}:${arch}`;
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
      throw new Error(`unsupported platform ${key}; see https://github.com/${REPOSITORY}/releases`);
  }
}

function cacheRoot(env = process.env, platform = process.platform, homedir = os.homedir()) {
  if (env.THINPACK_CACHE_DIR && env.THINPACK_CACHE_DIR.trim() !== "") {
    return env.THINPACK_CACHE_DIR;
  }
  if (env.THINPACK_CACHE && env.THINPACK_CACHE.trim() !== "") {
    return path.join(env.THINPACK_CACHE, "launcher");
  }
  if (platform === "win32") {
    return path.join(
      env.LOCALAPPDATA || path.join(homedir, "AppData", "Local"),
      "thinpack",
      "launcher",
    );
  }
  return path.join(
    env.XDG_CACHE_HOME || path.join(homedir, ".cache"),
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

function validateHttpUrl(urlString) {
  const parsed = new URL(urlString);
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(`unsupported URL protocol ${parsed.protocol} for ${urlString}`);
  }
  return parsed;
}

function shouldUseProxy(urlString, env = process.env) {
  const parsed = validateHttpUrl(urlString);
  const proxy =
    parsed.protocol === "http:"
      ? env.HTTP_PROXY || env.http_proxy || env.ALL_PROXY || env.all_proxy
      : env.HTTPS_PROXY || env.https_proxy || env.ALL_PROXY || env.all_proxy;
  if (!proxy) return false;
  const defaultPort = parsed.protocol === "http:" ? "80" : "443";
  return !hostMatchesNoProxy(parsed.hostname, parsed.port || defaultPort, env.NO_PROXY || env.no_proxy);
}

function parseHttpHeaderBlocks(headerText) {
  const blocks = [];
  for (const rawBlock of String(headerText || "").split(/\r?\n\r?\n/)) {
    const lines = rawBlock
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    if (lines.length === 0) continue;
    const statusMatch = lines[0].match(/^HTTP\/\d+(?:\.\d+)?\s+(\d{3})(?:\s+(.*))?$/i);
    if (!statusMatch) continue;
    const statusCode = Number(statusMatch[1]);
    const reason = (statusMatch[2] || "").trim();
    const headers = Object.create(null);
    for (let i = 1; i < lines.length; i++) {
      const sep = lines[i].indexOf(":");
      if (sep <= 0) continue;
      const key = lines[i].slice(0, sep).trim().toLowerCase();
      const value = lines[i].slice(sep + 1).trim();
      headers[key] = value;
    }
    blocks.push({ statusCode, reason, headers });
  }
  return blocks;
}

function isProxyConnectBlock(block) {
  return block.statusCode === 200 && /^connection established$/i.test(block.reason);
}

function parseContentLength(headerText) {
  const blocks = parseHttpHeaderBlocks(headerText);
  for (let i = blocks.length - 1; i >= 0; i--) {
    const block = blocks[i];
    if (isProxyConnectBlock(block)) continue;
    if (block.statusCode >= 200 && block.statusCode < 300) {
      const len = Number(block.headers["content-length"]);
      return Number.isFinite(len) && len > 0 ? len : 0;
    }
    return 0;
  }
  return 0;
}

function parseFinalStatusCode(headerText) {
  const blocks = parseHttpHeaderBlocks(headerText);
  for (let i = blocks.length - 1; i >= 0; i--) {
    if (!isProxyConnectBlock(blocks[i])) {
      return blocks[i].statusCode;
    }
  }
  return 0;
}

function createTimeoutError(url, timeoutMs) {
  const err = new Error(`request timed out after ${timeoutMs}ms for ${url}`);
  err.code = "ETIMEDOUT";
  err.retryable = true;
  return err;
}

function createInactivityTimer(timeoutMs, onTimeout) {
  let handle = null;
  return {
    reset() {
      if (handle) clearTimeout(handle);
      handle = setTimeout(() => {
        handle = null;
        onTimeout();
      }, timeoutMs);
    },
    clear() {
      if (handle) {
        clearTimeout(handle);
        handle = null;
      }
    },
  };
}

function isRetryableError(err) {
  if (!err) return false;
  if (typeof err.statusCode === "number") {
    return (
      (err.statusCode >= 500 && err.statusCode < 600) ||
      RETRYABLE_HTTP_STATUSES.has(err.statusCode)
    );
  }
  if (err.retryable === true) return true;
  if (err.code && RETRYABLE_ERROR_CODES.has(err.code)) return true;
  if (typeof err.curlExitCode === "number" && RETRYABLE_CURL_EXIT_CODES.has(err.curlExitCode)) {
    return true;
  }
  return false;
}

function defaultSleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function withRetry(fn, options = {}) {
  const maxRetries = options.maxRetries ?? DEFAULT_MAX_RETRIES;
  const baseDelayMs = options.retryBaseDelayMs ?? DEFAULT_RETRY_BASE_DELAY_MS;
  const sleep = options.sleep ?? defaultSleep;
  const onRetry = options.onRetry ?? null;

  let attempt = 0;
  while (true) {
    try {
      return await fn(attempt);
    } catch (err) {
      if (attempt >= maxRetries || !isRetryableError(err)) {
        throw err;
      }
      attempt += 1;
      const delayMs = baseDelayMs * (2 ** (attempt - 1));
      if (onRetry) {
        onRetry(err, attempt, maxRetries, delayMs);
      }
      await sleep(delayMs);
    }
  }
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

function buildCurlArgs(url, headerPath, timeoutMs) {
  const timeoutSec = String(Math.max(1, Math.ceil(timeoutMs / 1000)));
  return [
    "-fsSL",
    "--proto",
    "=http,https",
    "--proto-redir",
    "=http,https",
    "--connect-timeout",
    timeoutSec,
    "--speed-time",
    timeoutSec,
    "--speed-limit",
    "1",
    "-D",
    headerPath,
    "-A",
    `thinpack-npm/${pkg.version}`,
    url,
  ];
}

function createCurlError(url, headerText, stderrText, exitCode, exitSignal) {
  const statusCode = parseFinalStatusCode(headerText);
  if (statusCode >= 400) {
    const err = new Error(`HTTP ${statusCode} for ${url}`);
    err.statusCode = statusCode;
    return err;
  }
  const err = new Error(
    stderrText || `curl failed (${exitCode ?? exitSignal}) for ${url}`,
  );
  if (typeof exitCode === "number") {
    err.curlExitCode = exitCode;
    if (RETRYABLE_CURL_EXIT_CODES.has(exitCode)) {
      err.retryable = true;
    }
  }
  return err;
}

async function runCurl(url, options, consumeStdout) {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const env = options.env ?? process.env;
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "thinpack-hdr-"));
  const headerPath = path.join(tmpDir, "headers.txt");

  try {
    const child = spawn("curl", buildCurlArgs(url, headerPath, timeoutMs), {
      stdio: ["ignore", "pipe", "pipe"],
      env,
    });
    const errChunks = [];
    let abortError = null;

    const abort = (err) => {
      if (!abortError) abortError = err;
      if (!child.killed) {
        try {
          child.kill("SIGKILL");
        } catch {}
      }
    };
    const timer = createInactivityTimer(timeoutMs, () => abort(createTimeoutError(url, timeoutMs)));

    child.stderr.on("data", (chunk) => errChunks.push(chunk));
    timer.reset();

    const exitPromise = new Promise((resolve) => {
      let done = false;
      const settle = (value) => {
        if (done) return;
        done = true;
        resolve(value);
      };
      child.on("error", (err) => settle({ spawnError: err, code: null, signal: null }));
      child.on("close", (code, signal) => settle({ spawnError: null, code, signal }));
    });

    let consumePromise;
    try {
      consumePromise = Promise.resolve(
        consumeStdout({
          stdout: child.stdout,
          headerPath,
          resetTimer: () => timer.reset(),
          abort,
        }),
      );
    } catch (consumeError) {
      consumePromise = Promise.reject(consumeError);
    }
    consumePromise = consumePromise.then(
      (value) => ({ value, consumeError: null }),
      (consumeError) => {
        abort(consumeError);
        return { value: null, consumeError };
      },
    );

    const [exitResult, consumeResult] = await Promise.all([exitPromise, consumePromise]);
    timer.clear();

    if (exitResult.spawnError) {
      if (exitResult.spawnError.code === "ENOENT") return null;
      throw exitResult.spawnError;
    }

    let headerText = "";
    try {
      headerText = fs.readFileSync(headerPath, "utf8");
    } catch {}

    if (abortError) throw abortError;

    if (exitResult.code !== 0) {
      const stderrText = Buffer.concat(errChunks).toString("utf8").trim();
      throw createCurlError(url, headerText, stderrText, exitResult.code, exitResult.signal);
    }

    if (consumeResult.consumeError) throw consumeResult.consumeError;

    return { value: consumeResult.value, headerText };
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

async function fetchTextWithCurl(url, options = {}) {
  const result = await runCurl(url, options, ({ stdout, resetTimer, abort }) =>
    new Promise((resolve, reject) => {
      const chunks = [];
      let received = 0;
      stdout.on("data", (chunk) => {
        resetTimer();
        received += chunk.length;
        if (received > MAX_TEXT_BYTES) {
          abort(new Error(`response exceeded ${MAX_TEXT_BYTES} bytes for ${url}`));
          return;
        }
        chunks.push(chunk);
      });
      stdout.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
      stdout.on("error", reject);
    }),
  );
  return result === null ? null : result.value;
}

async function downloadWithCurlToFile(url, destPath, options = {}) {
  const onProgress = options.onProgress ?? null;
  let total = 0;
  let lastHeaderCheck = 0;

  try {
    const result = await runCurl(url, options, async ({ stdout, headerPath, resetTimer }) => {
      const hash = crypto.createHash("sha256");
      const out = fs.createWriteStream(destPath);
      let received = 0;

      const maybeReadTotal = () => {
        if (total > 0) return;
        const now = Date.now();
        if (now - lastHeaderCheck < 150) return;
        lastHeaderCheck = now;
        try {
          total = parseContentLength(fs.readFileSync(headerPath, "utf8"));
        } catch {}
      };

      const meter = new Transform({
        transform(chunk, _encoding, callback) {
          resetTimer();
          hash.update(chunk);
          received += chunk.length;
          if (onProgress) {
            maybeReadTotal();
            onProgress(received, total, false);
          }
          callback(null, chunk);
        },
      });

      await pipeline(stdout, meter, out);
      return { bytes: received, sha256: hash.digest("hex") };
    });

    if (result === null) {
      fs.rmSync(destPath, { force: true });
      return null;
    }

    const finalTotal = parseContentLength(result.headerText) || total;
    if (finalTotal > 0 && result.value.bytes !== finalTotal) {
      fs.rmSync(destPath, { force: true });
      const err = new Error(
        `incomplete download for ${url}: expected ${finalTotal} bytes, got ${result.value.bytes}`,
      );
      err.retryable = true;
      throw err;
    }

    if (onProgress) onProgress(result.value.bytes, finalTotal || result.value.bytes, true);
    return result.value;
  } catch (err) {
    fs.rmSync(destPath, { force: true });
    throw err;
  }
}

function runDirectRequest(url, options, redirects, followRedirect, consumeResponse) {
  if (redirects > MAX_REDIRECTS) {
    return Promise.reject(new Error(`too many redirects for ${url}`));
  }
  let parsed;
  try {
    parsed = validateHttpUrl(url);
  } catch (err) {
    return Promise.reject(err);
  }
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const client = parsed.protocol === "http:" ? http : https;

  return new Promise((resolve, reject) => {
    let settled = false;
    let handedOff = false;
    let abortError = null;
    const finish = (err, value) => {
      if (settled) return;
      settled = true;
      timer.clear();
      if (err) reject(err);
      else resolve(value);
    };

    const req = client.get(
      parsed,
      { headers: { "User-Agent": `thinpack-npm/${pkg.version}` } },
      (res) => {
        if (
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.on("error", () => {});
          res.resume();
          let nextUrl;
          try {
            nextUrl = validateHttpUrl(new URL(res.headers.location, parsed).toString()).toString();
          } catch (err) {
            finish(err);
            return;
          }
          finish(null, followRedirect(nextUrl, redirects + 1));
          return;
        }
        if (res.statusCode !== 200) {
          res.on("error", () => {});
          res.resume();
          const err = new Error(`HTTP ${res.statusCode} for ${url}`);
          err.statusCode = res.statusCode;
          finish(err);
          return;
        }
        handedOff = true;
        timer.clear();
        // Attach consumer synchronously inside the response event before any chunk is lost.
        let resultPromise;
        try {
          resultPromise = Promise.resolve(consumeResponse(req, res));
        } catch (err) {
          finish(err);
          return;
        }
        resultPromise.then(
          (value) => finish(null, value),
          (err) => finish(err),
        );
      },
    );

    const timer = createInactivityTimer(timeoutMs, () => {
      abortError = createTimeoutError(url, timeoutMs);
      req.destroy(abortError);
      finish(abortError);
    });
    timer.reset();

    req.on("error", (err) => {
      if (!handedOff) finish(abortError || err);
    });
  });
}

function fetchTextDirect(url, options = {}, redirects = 0) {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  return runDirectRequest(
    url,
    options,
    redirects,
    (nextUrl, nextRedirects) => fetchTextAttempt(nextUrl, options, nextRedirects),
    (req, res) =>
      new Promise((resolve, reject) => {
        let settled = false;
        let abortError = null;
        const chunks = [];
        let received = 0;

        const finish = (err, value) => {
          if (settled) return;
          settled = true;
          timer.clear();
          if (err) reject(err);
          else resolve(value);
        };

        const timer = createInactivityTimer(timeoutMs, () => {
          abortError = createTimeoutError(url, timeoutMs);
          res.destroy(abortError);
          req.destroy(abortError);
          finish(abortError);
        });
        timer.reset();

        res.on("data", (chunk) => {
          timer.reset();
          received += chunk.length;
          if (received > MAX_TEXT_BYTES) {
            abortError = new Error(`response exceeded ${MAX_TEXT_BYTES} bytes for ${url}`);
            res.destroy(abortError);
            return;
          }
          chunks.push(chunk);
        });
        res.on("end", () => {
          if (abortError) {
            finish(abortError);
            return;
          }
          if (!res.complete) {
            const err = new Error(`incomplete response for ${url}`);
            err.retryable = true;
            finish(err);
            return;
          }
          finish(null, Buffer.concat(chunks).toString("utf8"));
        });
        res.on("error", (err) => finish(abortError || err));
      }),
  );
}

function downloadDirectToFile(url, destPath, options = {}, redirects = 0) {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const onProgress = options.onProgress ?? null;
  return runDirectRequest(
    url,
    options,
    redirects,
    (nextUrl, nextRedirects) => downloadToFileAttempt(nextUrl, destPath, options, nextRedirects),
    async (req, res) => {
      const total = Number(res.headers["content-length"]) || 0;
      const hash = crypto.createHash("sha256");
      const out = fs.createWriteStream(destPath);
      let received = 0;
      let abortError = null;

      const timer = createInactivityTimer(timeoutMs, () => {
        abortError = createTimeoutError(url, timeoutMs);
        res.destroy(abortError);
        req.destroy(abortError);
      });
      timer.reset();

      const meter = new Transform({
        transform(chunk, _encoding, callback) {
          timer.reset();
          hash.update(chunk);
          received += chunk.length;
          if (onProgress) onProgress(received, total, false);
          callback(null, chunk);
        },
      });

      try {
        await pipeline(res, meter, out);
        timer.clear();
        if (abortError) throw abortError;
        if (!res.complete) {
          const err = new Error(`incomplete download for ${url}`);
          err.retryable = true;
          throw err;
        }
        if (total > 0 && received !== total) {
          const err = new Error(`incomplete download for ${url}: expected ${total} bytes, got ${received}`);
          err.retryable = true;
          throw err;
        }
        if (onProgress) onProgress(received, total || received, true);
        return { bytes: received, sha256: hash.digest("hex") };
      } catch (err) {
        timer.clear();
        fs.rmSync(destPath, { force: true });
        throw abortError || err;
      }
    },
  );
}

async function fetchTextAttempt(url, options = {}, redirects = 0) {
  validateHttpUrl(url);
  const env = options.env ?? process.env;
  if (shouldUseProxy(url, env)) {
    const text = await fetchTextWithCurl(url, options);
    if (text !== null) return text;
  }
  return fetchTextDirect(url, options, redirects);
}

async function downloadToFileAttempt(url, destPath, options = {}, redirects = 0) {
  validateHttpUrl(url);
  const env = options.env ?? process.env;
  if (shouldUseProxy(url, env)) {
    const result = await downloadWithCurlToFile(url, destPath, options);
    if (result !== null) return result;
  }
  return downloadDirectToFile(url, destPath, options, redirects);
}

async function fetchText(url, options = {}) {
  return withRetry(() => fetchTextAttempt(url, options, 0), options);
}

async function downloadToFile(url, destPath, options = {}) {
  return withRetry(
    (attempt) => {
      const attemptOptions =
        attempt > 0 && typeof options.createProgress === "function"
          ? { ...options, onProgress: options.createProgress() }
          : options;
      return downloadToFileAttempt(url, destPath, attemptOptions, 0);
    },
    options,
  );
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

function defaultCandidates(prefix, glibc, forceStatic, bareVersion) {
  if (prefix === "x86_64-pc-windows") {
    return [`thinpack-${bareVersion}-${prefix}-msvc.tar.gz`];
  }
  if (!prefix.endsWith("linux")) {
    return [`thinpack-${bareVersion}-${prefix}.tar.gz`];
  }
  const musl = `thinpack-${bareVersion}-${prefix}-musl.tar.gz`;
  const gnu = `thinpack-${bareVersion}-${prefix}-gnu.tar.gz`;
  if (!forceStatic && glibc && atLeast(glibc, DEFAULT_GNU_MIN_GLIBC)) {
    return [gnu, musl];
  }
  return [musl];
}

function expectedCachedDirNames(prefix, glibc, forceStatic, bareVersion) {
  const candidates = defaultCandidates(prefix, glibc, forceStatic, bareVersion);
  return [candidates[0].replace(/\.tar\.gz$/, "")];
}

function isFile(filePath) {
  try {
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function isCompleteInstall(destDir, exeName) {
  return isFile(path.join(destDir, exeName)) && isFile(path.join(destDir, "link-kit", "kit.json"));
}

async function placeExtractedDir(unpacked, destDir, exeName, options = {}) {
  const maxRetries = options.maxRenameRetries ?? DEFAULT_RENAME_RETRIES;
  const baseDelayMs = options.renameRetryDelayMs ?? DEFAULT_RENAME_RETRY_DELAY_MS;
  const sleep = options.sleep ?? defaultSleep;
  const renameSync = options.renameSync ?? fs.renameSync;

  for (let attempt = 0; ; attempt++) {
    if (isCompleteInstall(destDir, exeName)) {
      return;
    }
    try {
      renameSync(unpacked, destDir);
      return;
    } catch (err) {
      if (err && CONCURRENT_RENAME_ERROR_CODES.has(err.code) && isCompleteInstall(destDir, exeName)) {
        return;
      }
      if (err && TRANSIENT_RENAME_ERROR_CODES.has(err.code) && attempt < maxRetries) {
        await sleep(baseDelayMs * (attempt + 1));
        continue;
      }
      throw err;
    }
  }
}

async function ensureBinary(options = {}) {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const arch = options.arch ?? process.arch;
  const homedir = options.homedir ?? os.homedir();
  const { bareVersion, baseUrl } = resolveConfig(env);
  const prefix = platformPrefix(platform, arch);
  const exeName = platform === "win32" ? "thinpack.exe" : "thinpack";
  const root = cacheRoot(env, platform, homedir);
  const forceStatic = env.THINPACK_STATIC === "1";
  const glibc = forceStatic
    ? null
    : options.glibc !== undefined
      ? options.glibc
      : hostGlibc(platform);
  const netOptions = {
    env,
    timeoutMs: options.timeoutMs ?? DEFAULT_TIMEOUT_MS,
    maxRetries: options.maxRetries ?? DEFAULT_MAX_RETRIES,
    retryBaseDelayMs: options.retryBaseDelayMs ?? DEFAULT_RETRY_BASE_DELAY_MS,
    sleep: options.sleep,
  };

  // Reuse an already extracted release only when it matches the desired candidate for this host.
  for (const dir of expectedCachedDirNames(prefix, glibc, forceStatic, bareVersion)) {
    const destDir = path.join(root, dir);
    if (isCompleteInstall(destDir, exeName)) {
      return path.join(destDir, exeName);
    }
  }

  let candidates;
  let fromManifest = false;
  try {
    const manifest = await fetchText(`${baseUrl}/thinpack-release.toml`, netOptions);
    candidates = parseReleaseManifest(manifest, prefix, glibc, forceStatic);
    fromManifest = true;
  } catch (err) {
    if (err && err.statusCode === 404) {
      candidates = defaultCandidates(prefix, glibc, forceStatic, bareVersion);
    } else {
      throw err;
    }
  }
  if (candidates.length === 0) {
    throw new Error(`no compatible release archive found for ${prefix} in ${baseUrl}`);
  }

  if (fromManifest) {
    const manifestDir = path.join(root, candidates[0].replace(/\.tar\.gz$/, ""));
    if (isCompleteInstall(manifestDir, exeName)) {
      return path.join(manifestDir, exeName);
    }
  }

  const sumsText = await fetchText(`${baseUrl}/SHA256SUMS`, netOptions);
  let archiveName = candidates[0];
  let expected = findExpectedChecksum(sumsText, archiveName);
  if (!expected && !fromManifest) {
    for (let i = 1; i < candidates.length; i++) {
      const altExpected = findExpectedChecksum(sumsText, candidates[i]);
      if (altExpected) {
        archiveName = candidates[i];
        expected = altExpected;
        break;
      }
    }
  }
  if (!expected) {
    throw new Error(`SHA256SUMS has no entry for ${archiveName}`);
  }

  const dirName = archiveName.replace(/\.tar\.gz$/, "");
  const destDir = path.join(root, dirName);
  const binPath = path.join(destDir, exeName);
  if (isCompleteInstall(destDir, exeName)) {
    return binPath;
  }

  fs.mkdirSync(root, { recursive: true });
  const stageDir = fs.mkdtempSync(
    path.join(root, `.stage-${process.pid}-${crypto.randomBytes(4).toString("hex")}-`),
  );
  const archivePath = path.join(stageDir, archiveName);
  try {
    const progressFactory = options.quiet
      ? () => null
      : () => createProgressReporter(archiveName);
    const { sha256: actual } = await downloadToFile(`${baseUrl}/${archiveName}`, archivePath, {
      ...netOptions,
      onProgress: progressFactory(),
      createProgress: progressFactory,
      onRetry: (err, attempt, maxRetries) => {
        if (!options.quiet) {
          process.stderr.write(
            `thinpack: download failed (${err.message}); retrying (${attempt}/${maxRetries})...\n`,
          );
        }
      },
    });
    if (actual !== expected) {
      throw new Error(`checksum mismatch for ${archiveName}: expected ${expected}, got ${actual}`);
    }

    const extract = spawnSync("tar", ["-xzf", archivePath, "-C", stageDir], { stdio: "inherit" });
    if (extract.error || extract.status !== 0) {
      throw new Error(`failed to extract ${archiveName} (requires tar in PATH)`);
    }
    const unpacked = path.join(stageDir, dirName);
    if (!isFile(path.join(unpacked, exeName))) {
      throw new Error(`missing ${exeName} inside ${archiveName}`);
    }
    if (!isFile(path.join(unpacked, "link-kit", "kit.json"))) {
      throw new Error(`incomplete link-kit inside ${archiveName}`);
    }
    await placeExtractedDir(unpacked, destDir, exeName, {
      sleep: options.sleep,
      maxRenameRetries: options.maxRenameRetries,
      renameRetryDelayMs: options.renameRetryDelayMs,
    });
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
  return binPath;
}

function exitForChildResult(
  result,
  runtime = {
    kill: process.kill.bind(process),
    exit: process.exit.bind(process),
    pid: process.pid,
    platform: process.platform,
  },
) {
  if (result.error) {
    fail(result.error.message);
    return;
  }
  if (result.signal) {
    const platform = runtime.platform ?? process.platform;
    if (platform !== "win32") {
      try {
        runtime.kill(runtime.pid, result.signal);
      } catch {}
    }
    const signum = os.constants.signals[result.signal] || 0;
    runtime.exit(signum > 0 ? 128 + signum : 1);
    return;
  }
  runtime.exit(result.status === null ? 1 : result.status);
}

function main() {
  ensureBinary()
    .then((binPath) => {
      const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
      exitForChildResult(result);
    })
    .catch((error) => {
      fail(error instanceof Error ? error.message : String(error));
    });
}

if (require.main === module) {
  main();
}

module.exports = {
  DEFAULT_GNU_MIN_GLIBC,
  DEFAULT_MAX_RETRIES,
  DEFAULT_RETRY_BASE_DELAY_MS,
  DEFAULT_TIMEOUT_MS,
  atLeast,
  buildCurlArgs,
  cacheRoot,
  defaultCandidates,
  downloadDirectToFile,
  downloadToFile,
  downloadWithCurlToFile,
  ensureBinary,
  exitForChildResult,
  expectedCachedDirNames,
  fetchText,
  fetchTextDirect,
  fetchTextWithCurl,
  findExpectedChecksum,
  hostGlibc,
  hostMatchesNoProxy,
  isCompleteInstall,
  isRetryableError,
  parseContentLength,
  parseFinalStatusCode,
  parseGlibcVersion,
  parseHttpHeaderBlocks,
  parseReleaseManifest,
  placeExtractedDir,
  platformPrefix,
  readElfInterpreter,
  resolveConfig,
  shouldUseProxy,
  validateHttpUrl,
  withRetry,
};
