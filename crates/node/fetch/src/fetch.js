"use strict";

// Thin WHATWG Fetch API (Headers, FormData, Request, Response, fetch) backed
// by thinpack-node-fetch's native Rust HTTP/1.1 + TLS client ops.

const ops = globalThis.__thinpack.core.ops;

let utf8Encoder;
const encodeUtf8 = (str) => (utf8Encoder ??= new TextEncoder()).encode(str);
const decodeUtf8 = (bytes) => new TextDecoder("utf-8").decode(bytes);

let lazyReadableStreamCtor;
const getReadableStream = () =>
  (lazyReadableStreamCtor ??= require("node:stream/web").ReadableStream);

let lazyBlobMod;
const getBlobMod = () => (lazyBlobMod ??= require("node:thinpack/internal/blob"));

let lazyFileMod;
const getFileMod = () => (lazyFileMod ??= require("node:thinpack/internal/file"));

let lazyInspectFn;
const inspectValue = (value, opts) =>
  (lazyInspectFn ??= require("node:thinpack/internal/util/inspect").inspect)(value, opts);

const kInspect = Symbol.for("nodejs.util.inspect.custom");
const kInternal = Symbol("thinpack.fetch.internal");

const hasBuiltin = (name) =>
  Array.isArray(globalThis.__thinpack_builtin_modules) &&
  globalThis.__thinpack_builtin_modules.includes(name);

const isBlobLike = (value) =>
  value !== null && typeof value === "object" && getBlobMod().isBlob(value);

const isReadableStreamLike = (value) =>
  value !== null &&
  typeof value === "object" &&
  typeof value.getReader === "function" &&
  typeof value.tee === "function";

const isURLSearchParamsLike = (value) =>
  value !== null &&
  typeof value === "object" &&
  typeof globalThis.URLSearchParams === "function" &&
  value instanceof globalThis.URLSearchParams;

// ---------------------------------------------------------------------------
// Validation & helpers
// ---------------------------------------------------------------------------

const TOKEN_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const FORBIDDEN_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);
const STANDARD_METHODS = new Set(["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"]);
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const NULL_BODY_STATUSES = new Set([101, 204, 205, 304]);

const VALID_REDIRECTS = new Set(["follow", "error", "manual"]);
const VALID_CREDENTIALS = new Set(["omit", "same-origin", "include"]);
const VALID_MODES = new Set(["navigate", "same-origin", "no-cors", "cors"]);
const VALID_CACHES = new Set([
  "default",
  "no-store",
  "reload",
  "no-cache",
  "force-cache",
  "only-if-cached",
]);

function normalizeHeaderName(raw) {
  const name = String(raw);
  if (!TOKEN_RE.test(name)) {
    throw new TypeError(`Headers: invalid header name "${name}"`);
  }
  return name.toLowerCase();
}

function normalizeHeaderValue(raw) {
  const value = String(raw);
  for (let i = 0; i < value.length; i++) {
    const ch = value.charCodeAt(i);
    if (ch > 0xff || ch === 0x00 || ch === 0x0a || ch === 0x0d) {
      throw new TypeError(`Headers: invalid header value`);
    }
  }
  // Strip leading/trailing HTTP tab or space (0x09, 0x20).
  let start = 0;
  let end = value.length;
  while (start < end && (value.charCodeAt(start) === 0x20 || value.charCodeAt(start) === 0x09)) {
    start++;
  }
  while (end > start && (value.charCodeAt(end - 1) === 0x20 || value.charCodeAt(end - 1) === 0x09)) {
    end--;
  }
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

function normalizeMethod(raw) {
  const method = String(raw);
  if (!TOKEN_RE.test(method)) {
    throw new TypeError(`Invalid HTTP method "${method}"`);
  }
  const upper = method.toUpperCase();
  if (FORBIDDEN_METHODS.has(upper)) {
    throw new TypeError(`Forbidden HTTP method "${method}"`);
  }
  return STANDARD_METHODS.has(upper) ? upper : method;
}

function validateStatusText(raw) {
  const text = String(raw);
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    if (ch > 0xff || ch === 0x00 || ch === 0x0a || ch === 0x0d) {
      throw new TypeError("Invalid statusText");
    }
  }
  return text;
}

function concatUint8Arrays(chunks) {
  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0];
  let total = 0;
  for (let i = 0; i < chunks.length; i++) total += chunks[i].byteLength;
  const out = new Uint8Array(total);
  let offset = 0;
  for (let i = 0; i < chunks.length; i++) {
    out.set(chunks[i], offset);
    offset += chunks[i].byteLength;
  }
  return out;
}

function copyBufferSource(source) {
  if (source instanceof ArrayBuffer) {
    return new Uint8Array(source.slice(0));
  }
  if (typeof SharedArrayBuffer !== "undefined" && source instanceof SharedArrayBuffer) {
    const out = new Uint8Array(source.byteLength);
    out.set(new Uint8Array(source));
    return out;
  }
  if (ArrayBuffer.isView(source)) {
    const out = new Uint8Array(source.byteLength);
    out.set(new Uint8Array(source.buffer, source.byteOffset, source.byteLength));
    return out;
  }
  return null;
}

function isAbortSignal(value) {
  return (
    value !== null &&
    typeof value === "object" &&
    typeof value.aborted === "boolean" &&
    typeof value.addEventListener === "function"
  );
}

function makeAbortError(signal) {
  if (signal && signal.aborted && signal.reason !== undefined) {
    return signal.reason;
  }
  return new DOMException("This operation was aborted", "AbortError");
}

function parseOpError(err) {
  const msg = String(err?.message ?? err);
  const nul = msg.indexOf("\0");
  if (nul === -1) return { code: err?.code ?? "ERR_FETCH", detail: msg };
  return { code: msg.slice(0, nul), detail: msg.slice(nul + 1) };
}

function makeFetchFailedError(err) {
  const { code, detail } = parseOpError(err);
  const cause = new Error(detail);
  cause.code = code;
  const wrapped = new TypeError("fetch failed");
  wrapped.cause = cause;
  return wrapped;
}

function isEnvProxyEnabled() {
  let enabled = false;
  let envVal;
  if (typeof ops.op_process_env_get === "function") {
    envVal = ops.op_process_env_get("NODE_USE_ENV_PROXY");
    if (envVal === "\0worker") envVal = globalThis.process?.env?.NODE_USE_ENV_PROXY;
  } else {
    envVal = globalThis.process?.env?.NODE_USE_ENV_PROXY;
  }
  if (envVal === "1") enabled = true;
  const apply = (args) => {
    for (const arg of args) {
      if (arg === "--") break;
      if (arg === "--use-env-proxy") enabled = true;
      else if (arg === "--no-use-env-proxy") enabled = false;
    }
  };
  let rawNodeOptions;
  if (typeof ops.op_process_env_get === "function") {
    rawNodeOptions = ops.op_process_env_get("NODE_OPTIONS");
    if (rawNodeOptions === "\0worker") rawNodeOptions = globalThis.process?.env?.NODE_OPTIONS;
  } else {
    rawNodeOptions = globalThis.process?.env?.NODE_OPTIONS;
  }
  const nodeOptions = String(rawNodeOptions ?? "").trim();
  if (nodeOptions !== "") apply(nodeOptions.split(/\s+/));
  if (Array.isArray(globalThis.process?.execArgv)) apply(globalThis.process.execArgv);
  return enabled;
}

// ---------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------

class Headers {
  // Insertion-ordered map: lowerName -> string (folded) OR string[] for set-cookie.
  #map = new Map();
  #guard = "none";

  constructor(init = undefined) {
    if (init === undefined || init === null) return;
    if (init instanceof Headers) {
      for (const [k, v] of init.#map) {
        this.#map.set(k, Array.isArray(v) ? v.slice() : v);
      }
      return;
    }
    if (typeof init !== "object") {
      throw new TypeError("Headers constructor: init must be an object");
    }
    if (typeof init[Symbol.iterator] === "function") {
      for (const pair of init) {
        if (pair === null || typeof pair !== "object" || typeof pair[Symbol.iterator] !== "function") {
          throw new TypeError("Headers constructor: header entry must be an iterable of length 2");
        }
        const items = Array.from(pair);
        if (items.length !== 2) {
          throw new TypeError("Headers constructor: header entry must have exactly 2 elements");
        }
        this.append(items[0], items[1]);
      }
      return;
    }
    for (const key of Object.keys(init)) {
      this.append(key, init[key]);
    }
  }

  static [kInternal](entries, guard = "none") {
    const h = new Headers();
    if (entries) {
      for (let i = 0; i < entries.length; i++) {
        const [rawName, rawValue] = entries[i];
        const name = String(rawName).toLowerCase();
        const value = String(rawValue);
        if (name === "set-cookie") {
          const existing = h.#map.get(name);
          if (existing) existing.push(value);
          else h.#map.set(name, [value]);
        } else {
          const existing = h.#map.get(name);
          h.#map.set(name, existing === undefined ? value : `${existing}, ${value}`);
        }
      }
    }
    h.#guard = guard;
    return h;
  }

  #assertBrand() {
    if (!(#map in this)) throw new TypeError("Illegal invocation");
  }

  #assertMutable() {
    if (this.#guard === "immutable") {
      throw new TypeError("Headers are immutable");
    }
  }

  append(name, value) {
    this.#assertBrand();
    if (arguments.length < 2) {
      throw new TypeError("Headers.append: 2 arguments required");
    }
    this.#assertMutable();
    const key = normalizeHeaderName(name);
    const val = normalizeHeaderValue(value);
    if (key === "set-cookie") {
      const existing = this.#map.get(key);
      if (existing) existing.push(val);
      else this.#map.set(key, [val]);
    } else {
      const existing = this.#map.get(key);
      this.#map.set(key, existing === undefined ? val : `${existing}, ${val}`);
    }
  }

  delete(name) {
    this.#assertBrand();
    if (arguments.length < 1) {
      throw new TypeError("Headers.delete: 1 argument required");
    }
    this.#assertMutable();
    const key = normalizeHeaderName(name);
    this.#map.delete(key);
  }

  get(name) {
    this.#assertBrand();
    if (arguments.length < 1) {
      throw new TypeError("Headers.get: 1 argument required");
    }
    const key = normalizeHeaderName(name);
    const value = this.#map.get(key);
    if (value === undefined) return null;
    return Array.isArray(value) ? value.join(", ") : value;
  }

  getSetCookie() {
    this.#assertBrand();
    const cookies = this.#map.get("set-cookie");
    return cookies ? cookies.slice() : [];
  }

  has(name) {
    this.#assertBrand();
    if (arguments.length < 1) {
      throw new TypeError("Headers.has: 1 argument required");
    }
    const key = normalizeHeaderName(name);
    return this.#map.has(key);
  }

  set(name, value) {
    this.#assertBrand();
    if (arguments.length < 2) {
      throw new TypeError("Headers.set: 2 arguments required");
    }
    this.#assertMutable();
    const key = normalizeHeaderName(name);
    const val = normalizeHeaderValue(value);
    if (key === "set-cookie") {
      this.#map.set(key, [val]);
    } else {
      this.#map.set(key, val);
    }
  }

  *entries() {
    this.#assertBrand();
    const keys = Array.from(this.#map.keys()).sort();
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      const value = this.#map.get(key);
      if (Array.isArray(value)) {
        for (let j = 0; j < value.length; j++) {
          yield [key, value[j]];
        }
      } else {
        yield [key, value];
      }
    }
  }

  *keys() {
    this.#assertBrand();
    for (const [key] of this.entries()) yield key;
  }

  *values() {
    this.#assertBrand();
    for (const [, value] of this.entries()) yield value;
  }

  forEach(callback, thisArg = undefined) {
    this.#assertBrand();
    if (typeof callback !== "function") {
      throw new TypeError("Headers.forEach: callback must be a function");
    }
    for (const [key, value] of this.entries()) {
      callback.call(thisArg, value, key, this);
    }
  }

  [Symbol.iterator]() {
    return this.entries();
  }

  [kInspect](depth, options) {
    if (depth < 0) return this;
    const obj = Object.create(null);
    for (const [k, v] of this.#map) {
      obj[k] = Array.isArray(v) ? (v.length === 1 ? v[0] : v.slice()) : v;
    }
    return `Headers ${inspectValue(obj, options)}`;
  }

  // Raw [name, value] pairs for Rust op serialization (preserving Set-Cookie).
  _toRawPairs() {
    const out = [];
    for (const [key, value] of this.#map) {
      if (Array.isArray(value)) {
        for (let i = 0; i < value.length; i++) out.push([key, value[i]]);
      } else {
        out.push([key, value]);
      }
    }
    return out;
  }

  _guard() {
    return this.#guard;
  }

  _clone(guard = "none") {
    const copy = new Headers();
    for (const [k, v] of this.#map) {
      copy.#map.set(k, Array.isArray(v) ? v.slice() : v);
    }
    copy.#guard = guard;
    return copy;
  }
}

Object.defineProperty(Headers.prototype, Symbol.toStringTag, {
  value: "Headers",
  writable: false,
  enumerable: false,
  configurable: true,
});

// ---------------------------------------------------------------------------
// FormData & multipart/form-data codec
// ---------------------------------------------------------------------------

let boundaryCounter = 0;
function makeBoundary() {
  boundaryCounter = (boundaryCounter + 1) >>> 0;
  const r1 = Math.floor(Math.random() * 0x100000000).toString(16).padStart(8, "0");
  const r2 = Math.floor(Math.random() * 0x100000000).toString(16).padStart(8, "0");
  return `----thinpack-formdata-${r1}${r2}${boundaryCounter.toString(16)}`;
}

function escapeMultipartParam(str) {
  return str.replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
}

function normalizeFormValue(str) {
  return str.replace(/\r\n|\r|\n/g, "\r\n");
}

function makeFormEntryValue(value, filename) {
  if (isBlobLike(value)) {
    const { File } = getFileMod();
    if (filename !== undefined) {
      return new File([value], String(filename), { type: value.type });
    }
    if (value instanceof File) return value;
    return new File([value], "blob", { type: value.type });
  }
  if (filename !== undefined) {
    throw new TypeError("FormData: filename can only be provided when value is a Blob");
  }
  return String(value);
}

class FormData {
  #entries = [];

  append(name, value, filename = undefined) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 2) {
      throw new TypeError("FormData.append: 2 arguments required");
    }
    this.#entries.push([String(name), makeFormEntryValue(value, filename)]);
  }

  delete(name) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 1) {
      throw new TypeError("FormData.delete: 1 argument required");
    }
    const key = String(name);
    this.#entries = this.#entries.filter(([k]) => k !== key);
  }

  get(name) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 1) {
      throw new TypeError("FormData.get: 1 argument required");
    }
    const key = String(name);
    for (let i = 0; i < this.#entries.length; i++) {
      if (this.#entries[i][0] === key) return this.#entries[i][1];
    }
    return null;
  }

  getAll(name) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 1) {
      throw new TypeError("FormData.getAll: 1 argument required");
    }
    const key = String(name);
    const out = [];
    for (let i = 0; i < this.#entries.length; i++) {
      if (this.#entries[i][0] === key) out.push(this.#entries[i][1]);
    }
    return out;
  }

  has(name) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 1) {
      throw new TypeError("FormData.has: 1 argument required");
    }
    const key = String(name);
    for (let i = 0; i < this.#entries.length; i++) {
      if (this.#entries[i][0] === key) return true;
    }
    return false;
  }

  set(name, value, filename = undefined) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (arguments.length < 2) {
      throw new TypeError("FormData.set: 2 arguments required");
    }
    const key = String(name);
    const entryVal = makeFormEntryValue(value, filename);
    let replaced = false;
    const next = [];
    for (let i = 0; i < this.#entries.length; i++) {
      if (this.#entries[i][0] === key) {
        if (!replaced) {
          next.push([key, entryVal]);
          replaced = true;
        }
      } else {
        next.push(this.#entries[i]);
      }
    }
    if (!replaced) next.push([key, entryVal]);
    this.#entries = next;
  }

  *entries() {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    for (let i = 0; i < this.#entries.length; i++) {
      yield [this.#entries[i][0], this.#entries[i][1]];
    }
  }

  *keys() {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    for (let i = 0; i < this.#entries.length; i++) yield this.#entries[i][0];
  }

  *values() {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    for (let i = 0; i < this.#entries.length; i++) yield this.#entries[i][1];
  }

  forEach(callback, thisArg = undefined) {
    if (!(#entries in this)) throw new TypeError("Illegal invocation");
    if (typeof callback !== "function") {
      throw new TypeError("FormData.forEach: callback must be a function");
    }
    for (let i = 0; i < this.#entries.length; i++) {
      callback.call(thisArg, this.#entries[i][1], this.#entries[i][0], this);
    }
  }

  [Symbol.iterator]() {
    return this.entries();
  }

  [kInspect](depth, options) {
    if (depth < 0) return this;
    const obj = Object.create(null);
    for (const [k, v] of this.#entries) {
      if (Object.hasOwn(obj, k)) {
        if (Array.isArray(obj[k])) obj[k].push(v);
        else obj[k] = [obj[k], v];
      } else {
        obj[k] = v;
      }
    }
    return `FormData ${inspectValue(obj, options)}`;
  }

  _snapshot() {
    return this.#entries.slice();
  }
}

Object.defineProperty(FormData.prototype, Symbol.toStringTag, {
  value: "FormData",
  writable: false,
  enumerable: false,
  configurable: true,
});

async function serializeMultipartEntries(entries, boundary) {
  const chunks = [];
  for (let i = 0; i < entries.length; i++) {
    const [rawName, val] = entries[i];
    const name = escapeMultipartParam(normalizeFormValue(rawName));
    if (typeof val === "string") {
      chunks.push(
        encodeUtf8(
          `--${boundary}\r\nContent-Disposition: form-data; name="${name}"\r\n\r\n${normalizeFormValue(val)}\r\n`,
        ),
      );
    } else {
      const filename = escapeMultipartParam(val.name ?? "blob");
      const contentType = val.type || "application/octet-stream";
      chunks.push(
        encodeUtf8(
          `--${boundary}\r\nContent-Disposition: form-data; name="${name}"; filename="${filename}"\r\nContent-Type: ${contentType}\r\n\r\n`,
        ),
      );
      chunks.push(await val.bytes());
      chunks.push(encodeUtf8("\r\n"));
    }
  }
  chunks.push(encodeUtf8(`--${boundary}--\r\n`));
  return concatUint8Arrays(chunks);
}

function indexOfBytes(haystack, needle, from = 0) {
  const nLen = needle.length;
  const limit = haystack.length - nLen;
  outer: for (let i = from; i <= limit; i++) {
    for (let j = 0; j < nLen; j++) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return i;
  }
  return -1;
}

function parseMultipartFormData(bytes, boundary) {
  const form = new FormData();
  const dashBoundary = encodeUtf8(`--${boundary}`);
  const crlfDashBoundary = encodeUtf8(`\r\n--${boundary}`);
  const headerSep = new Uint8Array([13, 10, 13, 10]);

  let pos = indexOfBytes(bytes, dashBoundary, 0);
  if (pos === -1) throw new TypeError("Could not parse multipart/form-data body");
  pos += dashBoundary.length;

  while (pos < bytes.length) {
    // Closing `--`
    if (bytes[pos] === 0x2d && bytes[pos + 1] === 0x2d) {
      return form;
    }
    // Optional linear whitespace then CRLF
    while (pos < bytes.length && (bytes[pos] === 0x20 || bytes[pos] === 0x09)) pos++;
    if (bytes[pos] !== 0x0d || bytes[pos + 1] !== 0x0a) {
      throw new TypeError("Malformed multipart/form-data boundary");
    }
    pos += 2;

    const headEnd = indexOfBytes(bytes, headerSep, pos);
    if (headEnd === -1) {
      throw new TypeError("Malformed multipart/form-data part headers");
    }
    const headerText = decodeUtf8(bytes.subarray(pos, headEnd));
    const bodyStart = headEnd + 4;
    const nextBoundary = indexOfBytes(bytes, crlfDashBoundary, bodyStart);
    if (nextBoundary === -1) {
      throw new TypeError("Malformed multipart/form-data closing boundary");
    }
    const partBytes = bytes.subarray(bodyStart, nextBoundary);
    pos = nextBoundary + crlfDashBoundary.length;

    let disposition = null;
    let partContentType = null;
    for (const line of headerText.split("\r\n")) {
      const colon = line.indexOf(":");
      if (colon === -1) continue;
      const hName = line.slice(0, colon).trim().toLowerCase();
      const hVal = line.slice(colon + 1).trim();
      if (hName === "content-disposition") disposition = hVal;
      else if (hName === "content-type") partContentType = hVal;
    }
    if (!disposition) continue;

    const nameMatch = /(?:^|;)\s*name="([^"]*)"/i.exec(disposition);
    if (!nameMatch) continue;
    const fieldName = nameMatch[1].replace(/%0D/gi, "\r").replace(/%0A/gi, "\n").replace(/%22/g, '"');
    const fileMatch = /(?:^|;)\s*filename="([^"]*)"/i.exec(disposition);
    if (fileMatch) {
      const filename = fileMatch[1].replace(/%0D/gi, "\r").replace(/%0A/gi, "\n").replace(/%22/g, '"');
      const { File } = getFileMod();
      const copy = new Uint8Array(partBytes.byteLength);
      copy.set(partBytes);
      form.append(fieldName, new File([copy], filename, { type: partContentType || "text/plain" }));
    } else {
      form.append(fieldName, decodeUtf8(partBytes));
    }
  }
  throw new TypeError("Truncated multipart/form-data body");
}

function parseFormDataBody(bytes, contentTypeHeader) {
  if (!contentTypeHeader) {
    throw new TypeError("Body could not be parsed as FormData: missing Content-Type header");
  }
  const semi = contentTypeHeader.indexOf(";");
  const essence = (semi === -1 ? contentTypeHeader : contentTypeHeader.slice(0, semi))
    .trim()
    .toLowerCase();

  if (essence === "application/x-www-form-urlencoded") {
    const form = new FormData();
    const params = new URLSearchParams(decodeUtf8(bytes));
    for (const [k, v] of params) form.append(k, v);
    return form;
  }

  if (essence === "multipart/form-data") {
    const params = semi === -1 ? "" : contentTypeHeader.slice(semi + 1);
    const match = /(?:^|;)\s*boundary=(?:"([^"]+)"|([^\s;]+))/i.exec(params);
    const boundary = match?.[1] ?? match?.[2];
    if (!boundary) {
      throw new TypeError("multipart/form-data missing boundary");
    }
    return parseMultipartFormData(bytes, boundary);
  }

  throw new TypeError(`Unsupported Content-Type for FormData: ${contentTypeHeader}`);
}

// ---------------------------------------------------------------------------
// Body wrapper shared by Request and Response
// ---------------------------------------------------------------------------

function makeLockedClosedStream() {
  const ReadableStream = getReadableStream();
  const stream = new ReadableStream({
    start(controller) {
      controller.close();
    },
  });
  stream.getReader();
  return stream;
}

class FetchBody {
  // kind: "bytes" | "blob" | "formdata" | "stream" | "native"
  kind;
  bytes = null;
  blob = null;
  formEntries = null;
  formBoundary = null;
  stream = null;
  native = null; // { responseId, requestId, signal, abortReason, controller, cleanup }
  disturbed = false;

  constructor(kind) {
    this.kind = kind;
  }

  static fromBytes(bytes) {
    const b = new FetchBody("bytes");
    b.bytes = bytes;
    return b;
  }

  static fromBlob(blob) {
    const b = new FetchBody("blob");
    b.blob = blob;
    return b;
  }

  static fromFormData(entries, boundary) {
    const b = new FetchBody("formdata");
    b.formEntries = entries;
    b.formBoundary = boundary;
    return b;
  }

  static fromStream(stream) {
    const b = new FetchBody("stream");
    b.stream = stream;
    return b;
  }

  static fromNative(responseId, requestId, signal) {
    const b = new FetchBody("native");
    const state = {
      responseId,
      requestId,
      signal: signal ?? null,
      abortReason: undefined,
      hasAbort: false,
      controller: null,
      closed: false,
      onAbort: null,
    };
    const cleanup = () => {
      if (state.signal && state.onAbort) {
        state.signal.removeEventListener("abort", state.onAbort);
        state.onAbort = null;
      }
    };
    state.cleanup = cleanup;

    if (signal) {
      if (signal.aborted) {
        state.hasAbort = true;
        state.abortReason = makeAbortError(signal);
        state.closed = true;
        ops.op_fetch_close(responseId, requestId);
      } else {
        state.onAbort = () => {
          state.hasAbort = true;
          state.abortReason = makeAbortError(signal);
          cleanup();
          if (!state.closed) {
            state.closed = true;
            ops.op_fetch_abort(requestId);
            ops.op_fetch_close(responseId, requestId);
          }
          if (state.controller) {
            try {
              state.controller.error(state.abortReason);
            } catch {}
            state.controller = null;
          }
        };
        signal.addEventListener("abort", state.onAbort, { once: true });
      }
    }

    b.native = state;
    return b;
  }

  get bodyUsed() {
    return this.disturbed;
  }

  get isLocked() {
    return this.stream !== null && this.stream.locked;
  }

  getStream() {
    if (this.stream !== null) return this.stream;
    if (this.disturbed) {
      this.stream = makeLockedClosedStream();
      return this.stream;
    }

    const ReadableStream = getReadableStream();
    if (this.kind === "bytes") {
      const data = this.bytes;
      this.stream = new ReadableStream({
        pull: (controller) => {
          this.disturbed = true;
          if (data.byteLength > 0) controller.enqueue(data);
          controller.close();
        },
        cancel: () => {
          this.disturbed = true;
        },
      });
      return this.stream;
    }

    if (this.kind === "blob") {
      this.stream = this.blob.stream();
      return this.stream;
    }

    if (this.kind === "formdata") {
      const entries = this.formEntries;
      const boundary = this.formBoundary;
      this.stream = new ReadableStream({
        pull: async (controller) => {
          this.disturbed = true;
          const data = await serializeMultipartEntries(entries, boundary);
          if (data.byteLength > 0) controller.enqueue(data);
          controller.close();
        },
        cancel: () => {
          this.disturbed = true;
        },
      });
      return this.stream;
    }

    if (this.kind === "native") {
      const st = this.native;
      this.stream = new ReadableStream({
        start: (controller) => {
          st.controller = controller;
          if (st.hasAbort) {
            st.controller = null;
            controller.error(st.abortReason);
          }
        },
        pull: async (controller) => {
          this.disturbed = true;
          if (st.hasAbort) {
            st.controller = null;
            controller.error(st.abortReason);
            return;
          }
          if (st.closed) {
            st.controller = null;
            controller.close();
            return;
          }
          let chunk;
          try {
            chunk = await ops.op_fetch_body_read(st.responseId, st.requestId);
          } catch (err) {
            st.closed = true;
            st.cleanup();
            st.controller = null;
            if (st.hasAbort) {
              controller.error(st.abortReason);
              return;
            }
            const parsed = parseOpError(err);
            controller.error(
              parsed.code === "ABORT_ERR" ? makeAbortError(st.signal) : makeFetchFailedError(err),
            );
            return;
          }
          if (st.hasAbort) {
            st.controller = null;
            return;
          }
          if (chunk === null) {
            st.closed = true;
            st.cleanup();
            st.controller = null;
            controller.close();
          } else if (chunk.byteLength > 0) {
            controller.enqueue(chunk);
          }
        },
        cancel: () => {
          this.disturbed = true;
          st.controller = null;
          st.cleanup();
          if (!st.closed) {
            st.closed = true;
            ops.op_fetch_close(st.responseId, st.requestId);
          }
        },
      });
      return this.stream;
    }

    return null;
  }

  async consumeBytes() {
    if (this.disturbed) {
      throw new TypeError("Body is unusable: Body has already been read");
    }
    if (this.stream !== null && this.stream.locked) {
      throw new TypeError("Body is unusable: Body is locked");
    }
    this.disturbed = true;

    if (this.stream !== null) {
      return readAllStream(this.stream);
    }

    if (this.kind === "bytes") {
      return this.bytes;
    }

    if (this.kind === "blob") {
      return this.blob.bytes();
    }

    if (this.kind === "formdata") {
      return serializeMultipartEntries(this.formEntries, this.formBoundary);
    }

    if (this.kind === "native") {
      const st = this.native;
      if (st.hasAbort) {
        throw st.abortReason;
      }
      const chunks = [];
      try {
        while (!st.closed) {
          if (st.hasAbort) throw st.abortReason;
          const chunk = await ops.op_fetch_body_read(st.responseId, st.requestId);
          if (st.hasAbort) throw st.abortReason;
          if (chunk === null) {
            st.closed = true;
            break;
          }
          if (chunk.byteLength > 0) chunks.push(chunk);
        }
      } catch (err) {
        st.closed = true;
        ops.op_fetch_close(st.responseId, st.requestId);
        if (st.hasAbort) throw st.abortReason;
        const parsed = parseOpError(err);
        if (parsed.code === "ABORT_ERR") throw makeAbortError(st.signal);
        throw makeFetchFailedError(err);
      } finally {
        st.cleanup();
      }
      return concatUint8Arrays(chunks);
    }

    return new Uint8Array(0);
  }

  transfer() {
    const moved = new FetchBody(this.kind);
    moved.bytes = this.bytes;
    moved.blob = this.blob;
    moved.formEntries = this.formEntries;
    moved.formBoundary = this.formBoundary;
    moved.stream = this.stream;
    moved.native = this.native;
    this.bytes = null;
    this.blob = null;
    this.formEntries = null;
    this.formBoundary = null;
    this.stream = null;
    this.native = null;
    this.disturbed = true;
    return moved;
  }

  clone(className) {
    if (this.disturbed || this.isLocked) {
      throw new TypeError(`${className}.clone: Body has already been consumed.`);
    }
    if (this.stream === null) {
      if (this.kind === "bytes") return FetchBody.fromBytes(this.bytes.slice());
      if (this.kind === "blob") return FetchBody.fromBlob(this.blob);
      if (this.kind === "formdata") {
        return FetchBody.fromFormData(this.formEntries.slice(), this.formBoundary);
      }
    }
    const [s1, s2] = this.getStream().tee();
    this.kind = "stream";
    this.stream = s1;
    this.native = null;
    return FetchBody.fromStream(s2);
  }
}

async function readAllStream(stream) {
  const reader = stream.getReader();
  const chunks = [];
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (value === undefined || value === null) continue;
    if (value instanceof Uint8Array) {
      chunks.push(value);
    } else if (ArrayBuffer.isView(value)) {
      chunks.push(new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
    } else if (value instanceof ArrayBuffer) {
      chunks.push(new Uint8Array(value));
    } else {
      throw new TypeError("Stream chunk must be a Uint8Array");
    }
  }
  return concatUint8Arrays(chunks);
}

function extractBody(input) {
  if (input === null || input === undefined) {
    return { body: null, contentType: null };
  }
  if (typeof input === "string") {
    return {
      body: FetchBody.fromBytes(encodeUtf8(input)),
      contentType: "text/plain;charset=UTF-8",
    };
  }
  if (input instanceof FormData) {
    const boundary = makeBoundary();
    return {
      body: FetchBody.fromFormData(input._snapshot(), boundary),
      contentType: `multipart/form-data; boundary=${boundary}`,
    };
  }
  if (isURLSearchParamsLike(input)) {
    return {
      body: FetchBody.fromBytes(encodeUtf8(input.toString())),
      contentType: "application/x-www-form-urlencoded;charset=UTF-8",
    };
  }
  const copied = copyBufferSource(input);
  if (copied !== null) {
    return { body: FetchBody.fromBytes(copied), contentType: null };
  }
  if (isBlobLike(input)) {
    return {
      body: FetchBody.fromBlob(input),
      contentType: input.type || null,
    };
  }
  if (isReadableStreamLike(input)) {
    return { body: FetchBody.fromStream(input), contentType: null };
  }
  if (typeof input === "object" && typeof input[Symbol.asyncIterator] === "function") {
    const ReadableStream = getReadableStream();
    const iterator = input[Symbol.asyncIterator]();
    const stream = new ReadableStream({
      async pull(controller) {
        const { done, value } = await iterator.next();
        if (done) {
          controller.close();
          return;
        }
        const bytes = typeof value === "string" ? encodeUtf8(value) : copyBufferSource(value);
        if (!bytes) throw new TypeError("AsyncIterable body chunk must be string or BufferSource");
        controller.enqueue(bytes);
      },
      async cancel() {
        await iterator.return?.();
      },
    });
    return { body: FetchBody.fromStream(stream), contentType: null };
  }
  return {
    body: FetchBody.fromBytes(encodeUtf8(String(input))),
    contentType: "text/plain;charset=UTF-8",
  };
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

class Request {
  #method = "GET";
  #url = "";
  #headers;
  #body = null;
  #destination = "";
  #referrer = "about:client";
  #referrerPolicy = "";
  #mode = "cors";
  #credentials = "same-origin";
  #cache = "default";
  #redirect = "follow";
  #integrity = "";
  #keepalive = false;
  #signal;
  #duplex = "half";

  constructor(input, init = undefined) {
    if (arguments.length < 1) {
      throw new TypeError("Request constructor: 1 argument required");
    }

    let baseReq = null;
    if (input instanceof Request) {
      baseReq = input;
      this.#url = baseReq.#url;
      this.#method = baseReq.#method;
      this.#headers = baseReq.#headers._clone();
      this.#destination = baseReq.#destination;
      this.#referrer = baseReq.#referrer;
      this.#referrerPolicy = baseReq.#referrerPolicy;
      this.#mode = baseReq.#mode;
      this.#credentials = baseReq.#credentials;
      this.#cache = baseReq.#cache;
      this.#redirect = baseReq.#redirect;
      this.#integrity = baseReq.#integrity;
      this.#keepalive = baseReq.#keepalive;
      this.#signal = baseReq.#signal;
      this.#duplex = baseReq.#duplex;
    } else {
      const rawUrl = String(input);
      let parsed;
      try {
        parsed = new URL(rawUrl);
      } catch {
        throw new TypeError(`Failed to parse URL from ${rawUrl}`);
      }
      if (parsed.username !== "" || parsed.password !== "") {
        throw new TypeError("Request cannot be constructed from a URL that includes credentials");
      }
      this.#url = parsed.href;
      this.#headers = new Headers();
      this.#signal = new AbortController().signal;
    }

    const opts = init ?? {};
    if (typeof opts !== "object") {
      throw new TypeError("Request constructor: init must be an object");
    }

    if (opts.method !== undefined) {
      this.#method = normalizeMethod(opts.method);
    }
    if (opts.headers !== undefined) {
      this.#headers = new Headers(opts.headers);
    }
    if (opts.redirect !== undefined) {
      const r = String(opts.redirect);
      if (!VALID_REDIRECTS.has(r)) throw new TypeError(`Invalid redirect mode "${r}"`);
      this.#redirect = r;
    }
    if (opts.credentials !== undefined) {
      const c = String(opts.credentials);
      if (!VALID_CREDENTIALS.has(c)) throw new TypeError(`Invalid credentials mode "${c}"`);
      this.#credentials = c;
    }
    if (opts.mode !== undefined) {
      const m = String(opts.mode);
      if (!VALID_MODES.has(m)) throw new TypeError(`Invalid request mode "${m}"`);
      this.#mode = m;
    }
    if (opts.cache !== undefined) {
      const c = String(opts.cache);
      if (!VALID_CACHES.has(c)) throw new TypeError(`Invalid cache mode "${c}"`);
      this.#cache = c;
    }
    if (opts.referrer !== undefined) this.#referrer = String(opts.referrer);
    if (opts.referrerPolicy !== undefined) this.#referrerPolicy = String(opts.referrerPolicy);
    if (opts.integrity !== undefined) this.#integrity = String(opts.integrity);
    if (opts.keepalive !== undefined) this.#keepalive = Boolean(opts.keepalive);
    if (opts.duplex !== undefined) {
      const d = String(opts.duplex);
      if (d !== "half") throw new TypeError(`Invalid duplex value "${d}"`);
      this.#duplex = d;
    }
    if (opts.signal !== undefined) {
      if (opts.signal === null) {
        this.#signal = new AbortController().signal;
      } else if (isAbortSignal(opts.signal)) {
        this.#signal = opts.signal;
      } else {
        throw new TypeError("RequestInit.signal must be an AbortSignal");
      }
    }

    const hasInitBody = opts.body !== undefined && opts.body !== null;
    if (hasInitBody) {
      if (this.#method === "GET" || this.#method === "HEAD") {
        throw new TypeError("Request with GET/HEAD method cannot have body.");
      }
      const isStreamBody =
        isReadableStreamLike(opts.body) ||
        (typeof opts.body === "object" &&
          opts.body !== null &&
          typeof opts.body[Symbol.asyncIterator] === "function");
      if (isStreamBody && opts.duplex === undefined) {
        throw new TypeError("RequestInit: duplex option is required when sending a body.");
      }
      const { body, contentType } = extractBody(opts.body);
      this.#body = body;
      if (contentType !== null && !this.#headers.has("content-type")) {
        this.#headers.set("content-type", contentType);
      }
    } else if (baseReq !== null && baseReq.#body !== null) {
      if (this.#method === "GET" || this.#method === "HEAD") {
        throw new TypeError("Request with GET/HEAD method cannot have body.");
      }
      if (baseReq.#body.disturbed || baseReq.#body.isLocked) {
        throw new TypeError("Body is unusable: Body has already been read");
      }
      this.#body = baseReq.#body.transfer();
    }
  }

  #assertBrand() {
    if (!(#headers in this)) throw new TypeError("Illegal invocation");
  }

  get method() { this.#assertBrand(); return this.#method; }
  get url() { this.#assertBrand(); return this.#url; }
  get headers() { this.#assertBrand(); return this.#headers; }
  get destination() { this.#assertBrand(); return this.#destination; }
  get referrer() { this.#assertBrand(); return this.#referrer; }
  get referrerPolicy() { this.#assertBrand(); return this.#referrerPolicy; }
  get mode() { this.#assertBrand(); return this.#mode; }
  get credentials() { this.#assertBrand(); return this.#credentials; }
  get cache() { this.#assertBrand(); return this.#cache; }
  get redirect() { this.#assertBrand(); return this.#redirect; }
  get integrity() { this.#assertBrand(); return this.#integrity; }
  get keepalive() { this.#assertBrand(); return this.#keepalive; }
  get isReloadNavigation() { this.#assertBrand(); return false; }
  get isHistoryNavigation() { this.#assertBrand(); return false; }
  get signal() { this.#assertBrand(); return this.#signal; }
  get duplex() { this.#assertBrand(); return this.#duplex; }
  get body() { this.#assertBrand(); return this.#body ? this.#body.getStream() : null; }
  get bodyUsed() { this.#assertBrand(); return this.#body ? this.#body.bodyUsed : false; }

  clone() {
    this.#assertBrand();
    const clonedBody = this.#body ? this.#body.clone("Request") : null;
    const copy = new Request(this.#url, {
      method: this.#method,
      headers: this.#headers._clone(),
      redirect: this.#redirect,
      credentials: this.#credentials,
      mode: this.#mode,
      cache: this.#cache,
      referrer: this.#referrer,
      referrerPolicy: this.#referrerPolicy,
      integrity: this.#integrity,
      keepalive: this.#keepalive,
      duplex: this.#duplex,
      signal: this.#signal,
    });
    copy.#body = clonedBody;
    return copy;
  }

  async bytes() {
    this.#assertBrand();
    if (!this.#body) return new Uint8Array(0);
    return this.#body.consumeBytes();
  }

  async arrayBuffer() {
    const bytes = await this.bytes();
    return bytes.slice().buffer;
  }

  async text() {
    return decodeUtf8(await this.bytes());
  }

  async json() {
    return JSON.parse(await this.text());
  }

  async blob() {
    const bytes = await this.bytes();
    const { Blob } = getBlobMod();
    return new Blob([bytes], { type: this.#headers.get("content-type") ?? "" });
  }

  async formData() {
    const bytes = await this.bytes();
    return parseFormDataBody(bytes, this.#headers.get("content-type"));
  }

  _internalBody() {
    return this.#body;
  }
}

Object.defineProperty(Request.prototype, Symbol.toStringTag, {
  value: "Request",
  writable: false,
  enumerable: false,
  configurable: true,
});

// ---------------------------------------------------------------------------
// Response
// ---------------------------------------------------------------------------

class Response {
  #type = "default";
  #url = "";
  #redirected = false;
  #status = 200;
  #statusText = "";
  #headers;
  #body = null;

  constructor(body = null, init = undefined) {
    if (body === kInternal) {
      const state = init;
      this.#type = state.type;
      this.#url = state.url;
      this.#redirected = state.redirected;
      this.#status = state.status;
      this.#statusText = state.statusText;
      this.#headers = state.headers;
      this.#body = state.body;
      return;
    }

    const opts = init ?? {};
    if (typeof opts !== "object") {
      throw new TypeError("Response constructor: init must be an object");
    }

    const status = opts.status === undefined ? 200 : Number(opts.status);
    if (!Number.isInteger(status) || status < 200 || status > 599) {
      throw new RangeError(`Response constructor: status (${status}) must be in the range 200-599`);
    }
    this.#status = status;
    this.#statusText = opts.statusText === undefined ? "" : validateStatusText(opts.statusText);
    this.#headers = new Headers(opts.headers);

    if (body !== null && body !== undefined) {
      if (NULL_BODY_STATUSES.has(status)) {
        throw new TypeError(`Response constructor: Invalid response status code ${status} with non-null body`);
      }
      const { body: extracted, contentType } = extractBody(body);
      this.#body = extracted;
      if (contentType !== null && !this.#headers.has("content-type")) {
        this.#headers.set("content-type", contentType);
      }
    }
  }

  static error() {
    return new Response(kInternal, {
      type: "error",
      url: "",
      redirected: false,
      status: 0,
      statusText: "",
      headers: Headers[kInternal](null, "immutable"),
      body: null,
    });
  }

  static redirect(url, status = 302) {
    if (arguments.length < 1) {
      throw new TypeError("Response.redirect: 1 argument required");
    }
    let parsed;
    try {
      parsed = new URL(String(url));
    } catch {
      throw new TypeError(`Response.redirect: invalid URL "${url}"`);
    }
    const code = Number(status);
    if (!REDIRECT_STATUSES.has(code)) {
      throw new RangeError(`Response.redirect: invalid redirect status ${code}`);
    }
    return new Response(kInternal, {
      type: "default",
      url: "",
      redirected: false,
      status: code,
      statusText: "",
      headers: Headers[kInternal]([["location", parsed.href]], "immutable"),
      body: null,
    });
  }

  static json(data, init = undefined) {
    const serialized = JSON.stringify(data);
    if (serialized === undefined) {
      throw new TypeError("Response.json: data is not JSON serializable");
    }
    const opts = init ?? {};
    const headers = new Headers(opts.headers);
    if (!headers.has("content-type")) {
      headers.set("content-type", "application/json");
    }
    return new Response(encodeUtf8(serialized), {
      status: opts.status,
      statusText: opts.statusText,
      headers,
    });
  }

  #assertBrand() {
    if (!(#headers in this)) throw new TypeError("Illegal invocation");
  }

  get type() { this.#assertBrand(); return this.#type; }
  get url() { this.#assertBrand(); return this.#url; }
  get redirected() { this.#assertBrand(); return this.#redirected; }
  get status() { this.#assertBrand(); return this.#status; }
  get ok() { this.#assertBrand(); return this.#status >= 200 && this.#status <= 299; }
  get statusText() { this.#assertBrand(); return this.#statusText; }
  get headers() { this.#assertBrand(); return this.#headers; }
  get body() { this.#assertBrand(); return this.#body ? this.#body.getStream() : null; }
  get bodyUsed() { this.#assertBrand(); return this.#body ? this.#body.bodyUsed : false; }

  clone() {
    this.#assertBrand();
    const clonedBody = this.#body ? this.#body.clone("Response") : null;
    return new Response(kInternal, {
      type: this.#type,
      url: this.#url,
      redirected: this.#redirected,
      status: this.#status,
      statusText: this.#statusText,
      headers: this.#headers._clone(this.#headers._guard()),
      body: clonedBody,
    });
  }

  async bytes() {
    this.#assertBrand();
    if (!this.#body) return new Uint8Array(0);
    return this.#body.consumeBytes();
  }

  async arrayBuffer() {
    const bytes = await this.bytes();
    return bytes.slice().buffer;
  }

  async text() {
    return decodeUtf8(await this.bytes());
  }

  async json() {
    return JSON.parse(await this.text());
  }

  async blob() {
    const bytes = await this.bytes();
    const { Blob } = getBlobMod();
    return new Blob([bytes], { type: this.#headers.get("content-type") ?? "" });
  }

  async formData() {
    const bytes = await this.bytes();
    return parseFormDataBody(bytes, this.#headers.get("content-type"));
  }

  _internalBody() {
    return this.#body;
  }
}

Object.defineProperty(Response.prototype, Symbol.toStringTag, {
  value: "Response",
  writable: false,
  enumerable: false,
  configurable: true,
});

// ---------------------------------------------------------------------------
// data: & blob: URLs + SRI integrity
// ---------------------------------------------------------------------------

function fetchDataUrl(href) {
  const comma = href.indexOf(",");
  if (comma === -1) throw makeFetchFailedError(new Error("Invalid data: URL"));
  const meta = href.slice(5, comma);
  const rawBody = href.slice(comma + 1);
  const isBase64 = /;base64$/i.test(meta);
  let mime = isBase64 ? meta.slice(0, -7) : meta;
  if (mime === "") mime = "text/plain;charset=US-ASCII";
  else if (mime.startsWith(";")) mime = `text/plain${mime}`;

  let bytes;
  if (isBase64) {
    const { Buffer } = require("node:buffer");
    const cleaned = decodeURIComponent(rawBody).replace(/[\t\n\f\r ]+/g, "");
    bytes = new Uint8Array(Buffer.from(cleaned, "base64"));
  } else {
    const decoded = decodeURIComponent(rawBody);
    bytes = encodeUtf8(decoded);
  }
  return new Response(kInternal, {
    type: "basic",
    url: href,
    redirected: false,
    status: 200,
    statusText: "OK",
    headers: Headers[kInternal]([["content-type", mime]], "immutable"),
    body: FetchBody.fromBytes(bytes),
  });
}

function verifyIntegrity(integrity, bytes) {
  if (!integrity || !hasBuiltin("node:crypto")) return;
  const crypto = require("node:crypto");
  const rank = { sha256: 1, sha384: 2, sha512: 3 };
  let bestRank = 0;
  const parsed = [];
  for (const token of integrity.trim().split(/\s+/)) {
    const dash = token.indexOf("-");
    if (dash === -1) continue;
    const alg = token.slice(0, dash).toLowerCase();
    const r = rank[alg];
    if (!r) continue;
    const expected = token.slice(dash + 1).split("?")[0];
    if (r > bestRank) bestRank = r;
    parsed.push([alg, r, expected]);
  }
  if (bestRank === 0) return;
  for (const [alg, r, expected] of parsed) {
    if (r !== bestRank) continue;
    const digest = crypto.createHash(alg).update(bytes).digest("base64");
    if (digest === expected) return;
  }
  throw makeFetchFailedError(new Error("integrity mismatch"));
}

// ---------------------------------------------------------------------------
// Optional HTTP/2 fallback when node:http2 + node:tls are linked
// ---------------------------------------------------------------------------

const h2Origins = new Set();
const H2_FALLBACK_CODES = new Set([
  "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
  "ERR_TLS_HANDSHAKE_FAILURE",
  "ERR_HTTP_PARSE",
  "ERR_HTTP_EMPTY_RESPONSE",
  "ECONNRESET",
]);
const H2_FORBIDDEN_REQ_HEADERS = new Set([
  "connection",
  "keep-alive",
  "proxy-connection",
  "transfer-encoding",
  "upgrade",
  "host",
]);

function isIpLiteral(host) {
  return host.startsWith("[") || /^\d{1,3}(\.\d{1,3}){3}$/.test(host);
}

async function fetchViaHttp2(
  urlObj,
  method,
  rawHeaders,
  bodyBytes,
  signal,
  redirectMode,
  redirectCount = 0,
) {
  const tls = require("node:tls");
  const http2 = require("node:http2");
  const bareHost = urlObj.hostname.replace(/^\[|\]$/g, "");
  const port = urlObj.port ? Number(urlObj.port) : 443;

  const socket = await new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(makeAbortError(signal));
      return;
    }
    const tlsOpts = {
      host: bareHost,
      port,
      ALPNProtocols: ["h2"],
    };
    if (!isIpLiteral(urlObj.hostname)) {
      tlsOpts.servername = bareHost;
    }
    const sock = tls.connect(tlsOpts);
    const cleanup = () => {
      sock.off("secureConnect", onConnect);
      sock.off("error", onError);
      signal?.removeEventListener("abort", onAbort);
    };
    const onConnect = () => {
      cleanup();
      if (sock.alpnProtocol !== "h2") {
        sock.destroy();
        reject(new Error("server did not negotiate h2"));
        return;
      }
      resolve(sock);
    };
    const onError = (err) => {
      cleanup();
      sock.destroy();
      reject(err);
    };
    const onAbort = () => {
      cleanup();
      sock.destroy();
      reject(makeAbortError(signal));
    };
    sock.once("secureConnect", onConnect);
    sock.once("error", onError);
    signal?.addEventListener("abort", onAbort, { once: true });
  });

  h2Origins.add(urlObj.origin);

  const session = http2.connect(urlObj.origin, { createConnection: () => socket });
  const callerSetAcceptEncoding = rawHeaders.some(([k]) => k === "accept-encoding");
  const h2Headers = {
    __proto__: null,
    ":method": method,
    ":path": (urlObj.pathname || "/") + urlObj.search,
    ":scheme": "https",
    ":authority": urlObj.host,
  };
  if (!rawHeaders.some(([k]) => k === "accept")) h2Headers.accept = "*/*";
  if (!rawHeaders.some(([k]) => k === "user-agent")) h2Headers["user-agent"] = "node";
  if (!callerSetAcceptEncoding) h2Headers["accept-encoding"] = "gzip, deflate, br";
  for (const [k, v] of rawHeaders) {
    if (H2_FORBIDDEN_REQ_HEADERS.has(k)) continue;
    h2Headers[k] = v;
  }

  return new Promise((resolve, reject) => {
    let settled = false;
    const reqStream = session.request(h2Headers, {
      endStream: !bodyBytes || bodyBytes.byteLength === 0,
    });
    if (bodyBytes && bodyBytes.byteLength > 0) {
      reqStream.end(bodyBytes);
    }

    const onAbort = () => {
      reqStream.close();
      session.close();
      if (!settled) {
        settled = true;
        reject(makeAbortError(signal));
      }
    };
    signal?.addEventListener("abort", onAbort, { once: true });

    session.once("error", (err) => {
      signal?.removeEventListener("abort", onAbort);
      if (!settled) {
        settled = true;
        reject(makeFetchFailedError(err));
      }
    });

    reqStream.once("error", (err) => {
      signal?.removeEventListener("abort", onAbort);
      session.close();
      if (!settled) {
        settled = true;
        reject(makeFetchFailedError(err));
      }
    });

    reqStream.once("response", (respHeaders) => {
      if (settled) return;
      settled = true;
      const status = Number(respHeaders[":status"] ?? 200);
      const pairs = [];
      for (const [k, v] of Object.entries(respHeaders)) {
        if (k.startsWith(":")) continue;
        if (Array.isArray(v)) {
          for (const item of v) pairs.push([k, String(item)]);
        } else {
          pairs.push([k, String(v)]);
        }
      }
      const headers = Headers[kInternal](pairs, "response");

      if (REDIRECT_STATUSES.has(status)) {
        if (redirectMode === "error") {
          signal?.removeEventListener("abort", onAbort);
          reqStream.close();
          session.close();
          reject(makeFetchFailedError(new Error("unexpected redirect")));
          return;
        }
        const location = headers.get("location");
        if (redirectMode === "follow" && location !== null) {
          signal?.removeEventListener("abort", onAbort);
          reqStream.close();
          session.close();
          if (redirectCount >= 20) {
            reject(makeFetchFailedError(new Error("redirect count exceeded")));
            return;
          }
          let nextUrl;
          try {
            nextUrl = new URL(location, urlObj);
          } catch (err) {
            reject(makeFetchFailedError(err));
            return;
          }
          if (nextUrl.protocol !== "http:" && nextUrl.protocol !== "https:") {
            reject(makeFetchFailedError(new Error(`Unsupported redirect protocol ${nextUrl.protocol}`)));
            return;
          }
          const rewriteGet = status === 303 || ((status === 301 || status === 302) && method === "POST");
          const nextMethod = rewriteGet && method !== "HEAD" ? "GET" : method;
          const nextHeaders = new Headers();
          const sameOrigin = nextUrl.origin === urlObj.origin;
          for (const [k, v] of rawHeaders) {
            if (
              rewriteGet &&
              (k === "content-length" ||
                k === "content-type" ||
                k === "content-encoding" ||
                k === "content-language" ||
                k === "content-location" ||
                k === "transfer-encoding")
            ) {
              continue;
            }
            if (!sameOrigin && (k === "authorization" || k === "proxy-authorization" || k === "cookie" || k === "host")) {
              continue;
            }
            nextHeaders.append(k, v);
          }
          const followPromise =
            nextUrl.protocol === "https:" && h2Origins.has(nextUrl.origin)
              ? fetchViaHttp2(
                  nextUrl,
                  nextMethod,
                  nextHeaders._toRawPairs(),
                  rewriteGet ? null : bodyBytes,
                  signal,
                  "follow",
                  redirectCount + 1,
                )
              : fetch(nextUrl.href, {
                  method: nextMethod,
                  headers: nextHeaders,
                  body: rewriteGet ? undefined : bodyBytes,
                  redirect: "follow",
                  signal,
                });
          followPromise.then(
            (followed) => {
              resolve(
                new Response(kInternal, {
                  type: followed.type,
                  url: followed.url,
                  redirected: true,
                  status: followed.status,
                  statusText: followed.statusText,
                  headers: followed.headers,
                  body: followed._internalBody(),
                }),
              );
            },
            reject,
          );
          return;
        }
      }

      const chunks = [];
      let streamError = null;
      const bodyPromise = new Promise((resBody, rejBody) => {
        reqStream.on("data", (chunk) => {
          chunks.push(new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength));
        });
        reqStream.once("end", () => {
          signal?.removeEventListener("abort", onAbort);
          session.close();
          if (streamError) {
            rejBody(streamError);
            return;
          }
          let data = concatUint8Arrays(chunks);
          const ce = headers.get("content-encoding");
          if (ce && !callerSetAcceptEncoding && !NULL_BODY_STATUSES.has(status) && method !== "HEAD") {
            try {
              data = ops.op_fetch_decompress(ce, data);
            } catch (err) {
              rejBody(makeFetchFailedError(err));
              return;
            }
          }
          resBody(data);
        });
        reqStream.once("error", (err) => {
          streamError = makeFetchFailedError(err);
          signal?.removeEventListener("abort", onAbort);
          session.close();
          rejBody(streamError);
        });
      });
      bodyPromise.catch(() => {});

      const ReadableStream = getReadableStream();
      const bodyStream =
        NULL_BODY_STATUSES.has(status) || method === "HEAD"
          ? null
          : FetchBody.fromStream(
              new ReadableStream({
                async pull(controller) {
                  const data = await bodyPromise;
                  if (data.byteLength > 0) controller.enqueue(data);
                  controller.close();
                },
                cancel() {
                  reqStream.close();
                  session.close();
                },
              }),
            );

      resolve(
        new Response(kInternal, {
          type: "basic",
          url: urlObj.href,
          redirected: false,
          status,
          statusText: "",
          headers,
          body: bodyStream,
        }),
      );
    });
  });
}

// ---------------------------------------------------------------------------
// fetch()
// ---------------------------------------------------------------------------

let nextRequestId = 0;
function allocRequestId() {
  nextRequestId = (nextRequestId + 1) >>> 0;
  if (nextRequestId === 0) nextRequestId = 1;
  return nextRequestId;
}

async function pumpStreamingRequestBody(bodyId, stream, signal) {
  const reader = stream.getReader();
  try {
    while (true) {
      if (signal?.aborted) {
        ops.op_fetch_body_finish(bodyId, true);
        reader.cancel(signal.reason).catch(() => {});
        return;
      }
      const { done, value } = await reader.read();
      if (done) {
        ops.op_fetch_body_finish(bodyId, false);
        return;
      }
      if (value === undefined || value === null) continue;
      let bytes;
      if (value instanceof Uint8Array) {
        bytes = value;
      } else if (ArrayBuffer.isView(value)) {
        bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
      } else if (value instanceof ArrayBuffer) {
        bytes = new Uint8Array(value);
      } else {
        throw new TypeError("Request body stream chunk must be a Uint8Array");
      }
      if (bytes.byteLength > 0) {
        await ops.op_fetch_body_write(bodyId, bytes);
      }
    }
  } catch {
    ops.op_fetch_body_finish(bodyId, true);
    reader.cancel().catch(() => {});
  }
}

async function fetch(input, init = undefined) {
  const request = new Request(input, init);
  const signal = request.signal;
  if (signal?.aborted) {
    throw makeAbortError(signal);
  }

  const urlObj = new URL(request.url);
  if (urlObj.protocol === "data:") {
    return fetchDataUrl(urlObj.href);
  }
  if (urlObj.protocol === "blob:") {
    if (request.method !== "GET") {
      throw makeFetchFailedError(new Error("blob: URLs only support GET"));
    }
    const blob = getBlobMod().resolveObjectURL(urlObj.href);
    if (!blob) throw makeFetchFailedError(new Error("Unknown blob URL"));
    const bytes = await blob.bytes();
    const headers = Headers[kInternal](
      [
        ["content-length", String(bytes.byteLength)],
        ["content-type", blob.type || "application/octet-stream"],
      ],
      "immutable",
    );
    return new Response(kInternal, {
      type: "basic",
      url: urlObj.href,
      redirected: false,
      status: 200,
      statusText: "OK",
      headers,
      body: FetchBody.fromBytes(bytes),
    });
  }
  if (urlObj.protocol !== "http:" && urlObj.protocol !== "https:") {
    throw makeFetchFailedError(new Error(`Unsupported protocol ${urlObj.protocol}`));
  }

  const reqBody = request._internalBody();
  let bufferedBody = null;
  let bodyStreamId = null;

  if (reqBody !== null) {
    if (reqBody.disturbed || reqBody.isLocked) {
      throw new TypeError("Body is unusable: Body has already been read");
    }
    if (reqBody.kind === "stream" || reqBody.stream !== null) {
      reqBody.disturbed = true;
      bodyStreamId = ops.op_fetch_body_create();
      pumpStreamingRequestBody(bodyStreamId, reqBody.getStream(), signal);
    } else {
      bufferedBody = await reqBody.consumeBytes();
    }
  }

  if (signal?.aborted) {
    if (bodyStreamId !== null) ops.op_fetch_body_finish(bodyStreamId, true);
    throw makeAbortError(signal);
  }

  const rawHeaders = request.headers._toRawPairs();
  const canTryH2 =
    urlObj.protocol === "https:" &&
    bodyStreamId === null &&
    hasBuiltin("node:http2") &&
    hasBuiltin("node:tls");

  if (canTryH2 && h2Origins.has(urlObj.origin)) {
    return fetchViaHttp2(
      urlObj,
      request.method,
      rawHeaders,
      bufferedBody,
      signal,
      request.redirect,
    );
  }

  const requestId = allocRequestId();
  let abortedDuringHead = false;
  const onAbortHead = () => {
    abortedDuringHead = true;
    ops.op_fetch_abort(requestId);
    if (bodyStreamId !== null) ops.op_fetch_body_finish(bodyStreamId, true);
  };
  signal?.addEventListener("abort", onAbortHead, { once: true });

  let head;
  try {
    head = await ops.op_fetch_send(
      {
        requestId,
        url: request.url,
        method: request.method,
        headers: rawHeaders,
        redirect: request.redirect,
        useEnvProxy: isEnvProxyEnabled(),
        bodyStreamId,
      },
      bufferedBody,
    );
  } catch (err) {
    signal?.removeEventListener("abort", onAbortHead);
    if (abortedDuringHead || signal?.aborted) {
      throw makeAbortError(signal);
    }
    const { code } = parseOpError(err);
    if (code === "ABORT_ERR") {
      throw makeAbortError(signal);
    }
    if (canTryH2 && H2_FALLBACK_CODES.has(code)) {
      try {
        return await fetchViaHttp2(
          urlObj,
          request.method,
          rawHeaders,
          bufferedBody,
          signal,
          request.redirect,
        );
      } catch {
        // Fall through to report the original network/TLS error.
      }
    }
    throw makeFetchFailedError(err);
  }

  signal?.removeEventListener("abort", onAbortHead);
  if (abortedDuringHead || signal?.aborted) {
    if (head.responseId !== 0) ops.op_fetch_close(head.responseId, requestId);
    throw makeAbortError(signal);
  }

  const headers = Headers[kInternal](head.headers, "response");
  let body =
    head.responseId === 0
      ? null
      : FetchBody.fromNative(head.responseId, requestId, signal);

  if (request.integrity) {
    const bytes = body ? await body.consumeBytes() : new Uint8Array(0);
    verifyIntegrity(request.integrity, bytes);
    body = FetchBody.fromBytes(bytes);
  }

  return new Response(kInternal, {
    type: "basic",
    url: head.url,
    redirected: head.redirected,
    status: head.status,
    statusText: head.statusText,
    headers,
    body,
  });
}

module.exports = {
  fetch,
  Headers,
  Request,
  Response,
  FormData,
};
