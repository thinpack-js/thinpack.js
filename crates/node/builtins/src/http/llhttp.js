// Pure JavaScript HTTP/1.1 parser shared by `node:http` and undici's client side.
//
// The original implementation delegates to llhttp's WebAssembly module. Thinpack links no
// WebAssembly runtime by default, so this parser implements the same incremental state
// machine and callback contract in JavaScript. It handles request/response heads, fixed and
// chunked bodies, upgrades, keep-alive and EOF-delimited responses.
'use strict';

const REQUEST = 1;
const RESPONSE = 2;

const OK = 0;
const PAUSED = 21;
const PAUSED_UPGRADE = 22;

const ERROR_INTERNAL = 1;
const ERROR_INVALID_HEADER_TOKEN = 10;
const ERROR_INVALID_CONTENT_LENGTH = 11;
const ERROR_INVALID_CHUNK_SIZE = 12;
const ERROR_INVALID_STATUS = 13;
const ERROR_INVALID_EOF_STATE = 14;
const ERROR_INVALID_VERSION = 9;
const ERROR_INVALID_METHOD = 6;
const ERROR_USER = 24;

const PHASE_START = 0;
const PHASE_START_LINE = 1;
const PHASE_HEADERS = 2;
const PHASE_BODY = 3;
const PHASE_EOF_BODY = 4;
const PHASE_CHUNK_SIZE = 5;
const PHASE_CHUNK_DATA = 6;
const PHASE_CHUNK_CRLF = 7;
const PHASE_CHUNK_TRAILERS = 8;
const PHASE_UPGRADED = 9;
const PHASE_DONE = 10;

const BODY_NONE = 0;
const BODY_LENGTH = 1;
const BODY_CHUNKED = 2;
const BODY_EOF = 3;
const BODY_ERROR = -1;

class ParseError extends Error {}

const EMPTY = Buffer.alloc(0);
const TypedArraySubarray = Uint8Array.prototype.subarray;
const TypedArrayIndexOf = Uint8Array.prototype.indexOf;
const latin1Slice = Buffer.prototype.latin1Slice;
const opParseHead = globalThis.__thinpack?.core?.ops?.op_http_parse_head;
const HEAD_META_SLOTS = 9;
const HEAD_OFFSETS = new Uint32Array(HEAD_META_SLOTS + 64 * 4);
let headOffsetsInUse = false;
const FLAG_HAS_CONNECTION = 1 << 0;
const FLAG_CONN_CLOSE = 1 << 1;
const FLAG_CONN_KEEP_ALIVE = 1 << 2;
const FLAG_CONN_UPGRADE = 1 << 3;
const FLAG_HAS_UPGRADE = 1 << 4;
const FLAG_IS_CHUNKED = 1 << 5;
const FLAG_HAS_CONTENT_LENGTH = 1 << 6;

// Buffer.prototype.toString validates its arguments on every call, which dominates
// parsing of the short tokens and header fields in an HTTP head. Short latin1
// strings are built with String.fromCharCode directly (unrolled for common header
// and status sizes); longer runs use the buffer binding's latin1Slice.
const fromCharCode = String.fromCharCode;
const decodeLatin1 = (bytes, start, end) => {
  const length = end - start;
  switch (length) {
    case 0: return '';
    case 1: return fromCharCode(bytes[start]);
    case 2: return fromCharCode(
      bytes[start], bytes[start + 1],
    );
    case 3: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2],
    );
    case 4: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
    );
    case 5: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4],
    );
    case 6: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4], bytes[start + 5],
    );
    case 7: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4], bytes[start + 5], bytes[start + 6],
    );
    case 8: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4], bytes[start + 5], bytes[start + 6], bytes[start + 7],
    );
    case 9: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4], bytes[start + 5], bytes[start + 6], bytes[start + 7],
      bytes[start + 8],
    );
    case 10: return fromCharCode(
      bytes[start], bytes[start + 1], bytes[start + 2], bytes[start + 3],
      bytes[start + 4], bytes[start + 5], bytes[start + 6], bytes[start + 7],
      bytes[start + 8], bytes[start + 9],
    );
    default: return latin1Slice.call(bytes, start, end);
  }
};

const TOKEN_CHARS =
  "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const TOKEN = new Uint8Array(128);
for (let i = 0; i < TOKEN_CHARS.length; i += 1) TOKEN[TOKEN_CHARS.charCodeAt(i)] = 1;

// Header field scanning also stops at the separating colon.
const HEADER_NAME = new Uint8Array(128);
HEADER_NAME.set(TOKEN);
HEADER_NAME[58] = 2;

// A header value byte is printable US-ASCII or horizontal tab.
const VALUE_BYTE = new Uint8Array(256);
for (let i = 32; i < 256; i += 1) VALUE_BYTE[i] = i === 127 ? 0 : 1;
VALUE_BYTE[9] = 1;

// Header validation helpers exposed through Node's private `_http_common`
// builtin, which packages such as pixl-request require. Tokens share the
// parser's RFC 7230 lookup table.
const checkIsHttpToken = (value) => {
  if (value.length === 0) return false;
  for (let i = 0; i < value.length; i += 1) {
    if (!TOKEN[value.charCodeAt(i)]) return false;
  }
  return true;
};

// Strict field-value per RFC 7230 (default) and the Fetch rules Node.js uses
// when `lenient` is true.
const STRICT_HEADER_CHAR_REGEX = /[^\t\x20-\x7e\x80-\xff]/;
const LENIENT_HEADER_CHAR_REGEX = /[\x00\x0a\x0d]|[^\x00-\xff]/;
const checkInvalidHeaderChar = (value, lenient = false) =>
  (lenient ? LENIENT_HEADER_CHAR_REGEX : STRICT_HEADER_CHAR_REGEX).test(value);

const headerSizeError = (maxHeaderSize) =>
  new ParseError(`Parse Error: header size exceeds ${maxHeaderSize} bytes`);

const asciiBytes = (text) => {
  const bytes = new Uint8Array(text.length);
  for (let i = 0; i < text.length; i += 1) bytes[i] = text.charCodeAt(i);
  return bytes;
};

const CONNECTION = asciiBytes('connection');
const CONTENT_LENGTH = asciiBytes('content-length');
const TRANSFER_ENCODING = asciiBytes('transfer-encoding');
const UPGRADE = asciiBytes('upgrade');

const headerNameIs = (bytes, start, end, expected) => {
  const length = end - start;
  if (length !== expected.length) return false;
  const first = bytes[start] | 32;
  if (first !== expected[0]) return false;
  for (let i = 1; i < length; i += 1) {
    let code = bytes[start + i];
    if (code >= 65 && code <= 90) code += 32;
    if (code !== expected[i]) return false;
  }
  return true;
};

const isDigit = (code) => code >= 48 && code <= 57;

const isDigits = (text) => {
  if (text.length === 0) return false;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code < 48 || code > 57) return false;
  }
  return true;
};

const isTrimByte = (byte) => (byte >= 9 && byte <= 13) || byte === 32 || byte === 160;

const parseHttpVersion = (bytes, start, end) => {
  if (end - start !== 8 ||
      bytes[start] !== 72 || bytes[start + 1] !== 84 || bytes[start + 2] !== 84 ||
      bytes[start + 3] !== 80 || bytes[start + 4] !== 47 || bytes[start + 6] !== 46) {
    return -1;
  }
  const major = bytes[start + 5] - 48;
  const minor = bytes[start + 7] - 48;
  if (major < 0 || major > 9 || minor < 0 || minor > 9) return -1;
  return (major << 4) | minor;
};

const headerHasToken = (value, token) => {
  if (value === token) return true;
  if (value.length === 0) return false;
  const tokenLength = token.length;
  for (let start = 0; ;) {
    const comma = value.indexOf(',', start);
    const end = comma === -1 ? value.length : comma;
    let first = start;
    let last = end;
    while (first < last) {
      const code = value.charCodeAt(first);
      if (code !== 32 && code !== 9) break;
      first += 1;
    }
    while (last > first) {
      const code = value.charCodeAt(last - 1);
      if (code !== 32 && code !== 9) break;
      last -= 1;
    }
    if (last - first === tokenLength) {
      let match = true;
      for (let i = 0; i < tokenLength; i += 1) {
        let code = value.charCodeAt(first + i);
        if (code >= 65 && code <= 90) code += 32;
        if (code !== token.charCodeAt(i)) {
          match = false;
          break;
        }
      }
      if (match) return true;
    } else if (last - first > tokenLength &&
               first < last &&
               (value.charCodeAt(first) > 127 || value.charCodeAt(last - 1) > 127) &&
               value.slice(start, end).trim().toLowerCase() === token) {
      return true;
    }
    if (comma === -1) return false;
    start = comma + 1;
  }
};

const parseChunkSize = (line, start, end) => {
  let chunkEnd = start;
  while (chunkEnd < end && line[chunkEnd] !== 59) chunkEnd += 1;
  while (start < chunkEnd && isTrimByte(line[start])) start += 1;
  while (chunkEnd > start && isTrimByte(line[chunkEnd - 1])) chunkEnd -= 1;
  if (start === chunkEnd) return -1;
  let size = 0;
  for (let i = start; i < chunkEnd; i += 1) {
    const byte = line[i];
    let digit;
    if (byte >= 48 && byte <= 57) digit = byte - 48;
    else if (byte >= 65 && byte <= 70) digit = byte - 55;
    else if (byte >= 97 && byte <= 102) digit = byte - 87;
    else return -1;
    size = size * 16 + digit;
  }
  return Number.isSafeInteger(size) ? size : -1;
};

/**
 * Incremental HTTP/1.1 message parser. Callbacks receive Buffer slices and return
 * `0` to continue, `1` to skip a response body, `2` to pause after an upgrade, `21` to
 * pause the body, or `-1` on a handler error.
 */
class HttpParser {
  constructor(type, callbacks, maxHeaderSize) {
    this.type = type;
    this.onMessageBegin = callbacks.onMessageBegin;
    this.onUrl = callbacks.onUrl;
    this.onStatus = callbacks.onStatus;
    this.onHeaderField = callbacks.onHeaderField;
    this.onHeaderValue = callbacks.onHeaderValue;
    this.onHeaderPair = callbacks.onHeaderPair;
    this.onHeadersComplete = callbacks.onHeadersComplete;
    this.onBody = callbacks.onBody;
    this.onMessageComplete = callbacks.onMessageComplete;
    this.maxHeaderSize = maxHeaderSize;
    this.headerSize = 0;
    this.phase = PHASE_START;
    this.line = EMPTY;
    this.method = '';
    this.url = '';
    this.statusCode = 0;
    this.statusText = '';
    this.httpMajor = 1;
    this.httpMinor = 1;
    this.connection = undefined;
    this.transferEncoding = undefined;
    this.contentLength = undefined;
    this.hasUpgrade = false;
    this.keepAlive = false;
    this.consumed = 0;
    this.errorCode = 0;
    this.errorReason = '';
    this.remaining = 0;
    this.chunked = false;
    this.upgrade = false;
    this.lineNext = 0;
    this.lineStart = 0;
    this.lineEnd = 0;
  }

  get version() {
    return this.httpMajor === 1 && this.httpMinor === 1
      ? '1.1'
      : `${this.httpMajor}.${this.httpMinor}`;
  }

  takeLine(chunk, pos) {
    const newline = TypedArrayIndexOf.call(chunk, 10, pos);
    if (newline === -1) {
      const rest = pos === 0 && chunk.length === 0
        ? EMPTY
        : TypedArraySubarray.call(chunk, pos);
      this.line = this.line.length === 0
        ? Buffer.from(rest)
        : Buffer.concat([this.line, rest]);
      return null;
    }
    this.lineNext = newline + 1;
    if (this.line.length === 0) {
      this.lineStart = pos;
      this.lineEnd = newline > pos && chunk[newline - 1] === 13 ? newline - 1 : newline;
      return chunk;
    }
    const full = Buffer.concat([
      this.line,
      TypedArraySubarray.call(chunk, pos, newline),
    ]);
    this.line = EMPTY;
    this.lineStart = 0;
    let end = full.length;
    if (end > 0 && full[end - 1] === 13) end -= 1;
    this.lineEnd = end;
    return full;
  }

  beginMessage() {
    this.method = '';
    this.url = '';
    this.statusCode = 0;
    this.statusText = '';
    this.httpMajor = 1;
    this.httpMinor = 1;
    this.connection = undefined;
    this.transferEncoding = undefined;
    this.contentLength = undefined;
    this.hasUpgrade = false;
    this.keepAlive = false;
    this.upgrade = false;
    this.chunked = false;
    this.remaining = 0;
    this.headerSize = 0;
    const callback = this.onMessageBegin;
    if (callback === undefined) return 0;
    const result = callback();
    return typeof result === 'number' ? result : 0;
  }

  fail(code, reason, pos) {
    this.errorCode = code;
    this.errorReason = reason;
    this.consumed = pos;
    return code;
  }

  startLine(line, start, end, pos) {
    const lineLength = end - start;
    if (lineLength === 0) {
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid empty request line', pos);
    }
    const maxHeaderSize = this.maxHeaderSize;
    if (this.type === REQUEST) {
      let first = start;
      let methodToken = true;
      while (first < end && line[first] !== 32) {
        if (!TOKEN[line[first]]) methodToken = false;
        first += 1;
      }
      if (!methodToken || first === start || first === end) {
        return this.fail(ERROR_INVALID_METHOD, 'invalid request line', pos);
      }
      let last = end - 1;
      while (last > first && line[last] !== 32) last -= 1;
      if (last <= first + 1 || last === end - 1) {
        return this.fail(ERROR_INVALID_METHOD, 'invalid request line', pos);
      }
      const version = parseHttpVersion(line, last + 1, end);
      if (version < 0) {
        return this.fail(ERROR_INVALID_VERSION, 'invalid HTTP version', pos);
      }
      this.method = decodeLatin1(line, start, first);
      this.url = decodeLatin1(line, first + 1, last);
      this.httpMajor = version >> 4;
      this.httpMinor = version & 15;
      const urlLength = last - first - 1;
      if (maxHeaderSize !== undefined) {
        this.headerSize += urlLength;
        if (this.headerSize > maxHeaderSize) {
          throw headerSizeError(maxHeaderSize);
        }
      }
      const callback = this.onUrl;
      if (callback !== undefined) {
        const result = callback(TypedArraySubarray.call(line, first + 1, last));
        if (typeof result === 'number' && result < 0) {
          return this.fail(ERROR_USER, 'url callback failed', pos);
        }
      }
      return OK;
    }
    let first = start;
    while (first < end && line[first] !== 32) first += 1;
    let second = -1;
    if (first === end) {
      first = -1;
    } else {
      second = first + 1;
      while (second < end && line[second] !== 32) second += 1;
      if (second === end) second = -1;
    }
    const versionEnd = first === -1 ? end : first;
    const version = parseHttpVersion(line, start, versionEnd);
    if (version < 0) {
      return this.fail(ERROR_INVALID_VERSION, 'invalid HTTP version', pos);
    }
    const statusStart = first + 1;
    const statusEnd = second === -1 ? end : second;
    if (first === -1 || statusEnd - statusStart !== 3 ||
        !isDigit(line[statusStart]) || !isDigit(line[statusStart + 1]) ||
        !isDigit(line[statusStart + 2])) {
      return this.fail(ERROR_INVALID_STATUS, 'invalid status code', pos);
    }
    this.httpMajor = version >> 4;
    this.httpMinor = version & 15;
    this.statusCode =
      (line[statusStart] - 48) * 100 +
      (line[statusStart + 1] - 48) * 10 +
      (line[statusStart + 2] - 48);
    const reasonStart = second === -1 ? end : second + 1;
    const reasonLength = end - reasonStart;
    if (reasonLength > 0) {
      this.statusText = decodeLatin1(line, reasonStart, end);
      if (maxHeaderSize !== undefined) {
        this.headerSize += reasonLength;
        if (this.headerSize > maxHeaderSize) {
          throw headerSizeError(maxHeaderSize);
        }
      }
      const callback = this.onStatus;
      if (callback !== undefined) {
        const result = callback(TypedArraySubarray.call(line, reasonStart, end));
        if (typeof result === 'number' && result < 0) {
          return this.fail(ERROR_USER, 'status callback failed', pos);
        }
      }
    } else {
      this.statusText = '';
    }
    return OK;
  }

  storeHeader(source, nameStart, nameEnd, valueStart, valueEnd, pos) {
    let start = valueStart;
    let end = valueEnd;
    if (end > start) {
      const first = source[start];
      if (first === 32 || first === 9) {
        start += 1;
        while (start < end && (source[start] === 32 || source[start] === 9)) start += 1;
      }
      if (end > start) {
        const last = source[end - 1];
        if (last === 32 || last === 9) {
          end -= 1;
          while (end > start && (source[end - 1] === 32 || source[end - 1] === 9)) end -= 1;
        }
      }
    }
    for (let i = start; i < end; i += 1) {
      if (!VALUE_BYTE[source[i]]) {
        return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header value', pos);
      }
    }
    const maxHeaderSize = this.maxHeaderSize;
    const nameLength = nameEnd - nameStart;
    if (maxHeaderSize !== undefined) {
      this.headerSize += nameLength;
      if (this.headerSize > maxHeaderSize) {
        throw headerSizeError(maxHeaderSize);
      }
    }
    let callback = this.onHeaderField;
    if (callback !== undefined) {
      const result = callback(TypedArraySubarray.call(source, nameStart, nameEnd));
      if (typeof result === 'number' && result < 0) {
        return this.fail(ERROR_USER, 'header field callback failed', pos);
      }
    }
    if (maxHeaderSize !== undefined) {
      this.headerSize += end - start;
      if (this.headerSize > maxHeaderSize) {
        throw headerSizeError(maxHeaderSize);
      }
    }
    callback = this.onHeaderValue;
    if (callback !== undefined) {
      const result = callback(TypedArraySubarray.call(source, start, end));
      if (typeof result === 'number' && result < 0) {
        return this.fail(ERROR_USER, 'header value callback failed', pos);
      }
    }
    if (nameLength === 10 && headerNameIs(source, nameStart, nameEnd, CONNECTION)) {
      const text = decodeLatin1(source, start, end);
      const existing = this.connection;
      this.connection = existing === undefined ? text : `${existing}, ${text}`;
    } else if (nameLength === 14 && headerNameIs(source, nameStart, nameEnd, CONTENT_LENGTH)) {
      const text = decodeLatin1(source, start, end);
      const existing = this.contentLength;
      this.contentLength = existing === undefined ? text : `${existing}, ${text}`;
    } else if (nameLength === 17 && headerNameIs(source, nameStart, nameEnd, TRANSFER_ENCODING)) {
      const text = decodeLatin1(source, start, end);
      const existing = this.transferEncoding;
      this.transferEncoding = existing === undefined ? text : `${existing}, ${text}`;
    } else if (nameLength === 7 && headerNameIs(source, nameStart, nameEnd, UPGRADE)) {
      this.hasUpgrade = true;
    }
    return OK;
  }

  parseContentLength() {
    const raw = this.contentLength;
    if (raw === undefined) return null;
    let first;
    if (isDigits(raw)) {
      first = raw;
    } else if (raw.indexOf(',') === -1) {
      first = raw.trim();
      if (!isDigits(first)) return undefined;
    } else {
      const values = raw.split(',');
      first = values[0].trim();
      if (!isDigits(first)) return undefined;
      for (let i = 1; i < values.length; i += 1) {
        const part = values[i].trim();
        if (!isDigits(part) || part !== first) return undefined;
      }
    }
    const length = Number(first);
    return Number.isSafeInteger(length) ? length : undefined;
  }

  bodyPlan(pos) {
    const connection = this.connection;
    const upgraded = this.hasUpgrade && connection !== undefined &&
      headerHasToken(connection, 'upgrade');
    if (this.type === RESPONSE) {
      this.upgrade = this.statusCode === 101 || upgraded;
    } else {
      this.upgrade = upgraded;
    }
    const transferEncoding = this.transferEncoding;
    this.chunked = transferEncoding !== undefined &&
      headerHasToken(transferEncoding, 'chunked');
    const http11 = this.httpMajor > 1 || (this.httpMajor === 1 && this.httpMinor >= 1);
    this.keepAlive = connection === undefined
      ? http11
      : http11
        ? !headerHasToken(connection, 'close')
        : headerHasToken(connection, 'keep-alive');
    if (this.chunked) {
      return BODY_CHUNKED;
    }
    const contentLength = this.parseContentLength();
    if (contentLength === undefined) {
      this.fail(ERROR_INVALID_CONTENT_LENGTH, 'invalid content-length', pos);
      return BODY_ERROR;
    }
    if (contentLength !== null) {
      if (contentLength === 0) return BODY_NONE;
      this.remaining = contentLength;
      return BODY_LENGTH;
    }
    if (this.type === REQUEST) {
      return BODY_NONE;
    }
    if (
      (this.statusCode >= 100 && this.statusCode < 200) ||
      this.statusCode === 204 ||
      this.statusCode === 304
    ) {
      return BODY_NONE;
    }
    return BODY_EOF;
  }

  completeMessage(pos) {
    const callback = this.onMessageComplete;
    if (callback !== undefined) {
      const result = callback();
      if (typeof result === 'number' && result < 0) {
        return this.fail(ERROR_USER, 'message complete callback failed', pos);
      }
    }
    this.phase = PHASE_START;
    return OK;
  }

  finishHeadersWithPlan(pos, plan) {
    if (plan === BODY_ERROR) {
      this.phase = PHASE_DONE;
      return this.errorCode;
    }
    const callback = this.onHeadersComplete;
    let action = 0;
    if (callback !== undefined) {
      const result = callback(this.statusCode, this.upgrade, this.keepAlive);
      if (typeof result === 'number') action = result;
    }
    if (action < 0) {
      this.phase = PHASE_DONE;
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'headers callback failed', pos);
    }
    if (action === 2) {
      this.phase = PHASE_UPGRADED;
      this.consumed = pos;
      return PAUSED_UPGRADE;
    }
    if (action === 1) {
      const complete = this.completeMessage(pos);
      return complete === OK ? undefined : complete;
    }
    if (plan === BODY_NONE) {
      const complete = this.completeMessage(pos);
      return complete === OK ? undefined : complete;
    }
    if (plan === BODY_LENGTH) {
      this.phase = PHASE_BODY;
    } else if (plan === BODY_CHUNKED) {
      this.phase = PHASE_CHUNK_SIZE;
    } else {
      this.phase = PHASE_EOF_BODY;
    }
    if (action === PAUSED) {
      this.consumed = pos;
      return PAUSED;
    }
    return undefined;
  }

  finishHeaders(pos) {
    return this.finishHeadersWithPlan(pos, this.bodyPlan(pos));
  }

  tryFastHead(chunk, pos) {
    if (
      opParseHead === undefined ||
      this.line.length !== 0 ||
      headOffsetsInUse ||
      !(chunk instanceof Uint8Array) ||
      (typeof SharedArrayBuffer === 'function' && chunk.buffer instanceof SharedArrayBuffer)
    ) {
      return -1;
    }
    const isResponse = this.type === RESPONSE;
    headOffsetsInUse = true;
    let nextPos;
    let minor;
    let flags;
    let contentLength;
    try {
      if (opParseHead(chunk, pos, isResponse, HEAD_OFFSETS) !== 1) return -1;
      const consumed = HEAD_OFFSETS[0];
      if (this.maxHeaderSize !== undefined && consumed > this.maxHeaderSize) return -1;
      nextPos = pos + consumed;
      minor = HEAD_OFFSETS[1];
      const slot2 = HEAD_OFFSETS[2];
      const slot3 = HEAD_OFFSETS[3];
      const slot4 = HEAD_OFFSETS[4];
      const headerCount = HEAD_OFFSETS[5];
      flags = HEAD_OFFSETS[6];
      contentLength = HEAD_OFFSETS[7] + HEAD_OFFSETS[8] * 4294967296;
      this.httpMajor = 1;
      this.httpMinor = minor;
      if (isResponse) {
        this.statusCode = slot2;
        if (slot4 > slot3) {
          this.statusText = decodeLatin1(chunk, slot3, slot4);
          const onStatus = this.onStatus;
          if (onStatus !== undefined) {
            const result = onStatus(TypedArraySubarray.call(chunk, slot3, slot4));
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'status callback failed', nextPos);
            }
          }
        } else {
          this.statusText = '';
        }
      } else {
        this.method = decodeLatin1(chunk, pos, pos + slot2);
        this.url = decodeLatin1(chunk, slot3, slot4);
        const onUrl = this.onUrl;
        if (onUrl !== undefined) {
          const result = onUrl(TypedArraySubarray.call(chunk, slot3, slot4));
          if (typeof result === 'number' && result < 0) {
            return this.fail(ERROR_USER, 'url callback failed', nextPos);
          }
        }
      }
      const onHeaderPair = this.onHeaderPair;
      if (onHeaderPair !== undefined) {
        for (let i = 0; i < headerCount; i += 1) {
          const slot = HEAD_META_SLOTS + i * 4;
          onHeaderPair(
            chunk,
            HEAD_OFFSETS[slot],
            HEAD_OFFSETS[slot + 1],
            HEAD_OFFSETS[slot + 2],
            HEAD_OFFSETS[slot + 3],
          );
        }
      } else {
        const onHeaderField = this.onHeaderField;
        const onHeaderValue = this.onHeaderValue;
        for (let i = 0; i < headerCount; i += 1) {
          const slot = HEAD_META_SLOTS + i * 4;
          if (onHeaderField !== undefined) {
            const result = onHeaderField(
              TypedArraySubarray.call(chunk, HEAD_OFFSETS[slot], HEAD_OFFSETS[slot + 1]),
            );
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'header field callback failed', nextPos);
            }
          }
          if (onHeaderValue !== undefined) {
            const result = onHeaderValue(
              TypedArraySubarray.call(chunk, HEAD_OFFSETS[slot + 2], HEAD_OFFSETS[slot + 3]),
            );
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'header value callback failed', nextPos);
            }
          }
        }
      }
    } finally {
      headOffsetsInUse = false;
    }
    const hasConnection = (flags & FLAG_HAS_CONNECTION) !== 0;
    const upgraded = (flags & FLAG_HAS_UPGRADE) !== 0 && (flags & FLAG_CONN_UPGRADE) !== 0;
    this.hasUpgrade = (flags & FLAG_HAS_UPGRADE) !== 0;
    this.upgrade = isResponse ? (this.statusCode === 101 || upgraded) : upgraded;
    this.chunked = (flags & FLAG_IS_CHUNKED) !== 0;
    const http11 = minor >= 1;
    this.keepAlive = !hasConnection
      ? http11
      : http11
        ? (flags & FLAG_CONN_CLOSE) === 0
        : (flags & FLAG_CONN_KEEP_ALIVE) !== 0;
    let plan;
    if (this.chunked) {
      plan = BODY_CHUNKED;
    } else if ((flags & FLAG_HAS_CONTENT_LENGTH) !== 0) {
      if (contentLength === 0) {
        plan = BODY_NONE;
      } else {
        this.remaining = contentLength;
        plan = BODY_LENGTH;
      }
    } else if (!isResponse) {
      plan = BODY_NONE;
    } else if (
      (this.statusCode >= 100 && this.statusCode < 200) ||
      this.statusCode === 204 ||
      this.statusCode === 304
    ) {
      plan = BODY_NONE;
    } else {
      plan = BODY_EOF;
    }
    const outcome = this.finishHeadersWithPlan(nextPos, plan);
    if (outcome !== undefined) return outcome;
    this.lineNext = nextPos;
    return -2;
  }

  execute(chunk) {
    const len = chunk.length;
    let pos = 0;
    try {
      for (;;) {
        switch (this.phase) {
          case PHASE_START: {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            if (chunk[pos] === 13 || chunk[pos] === 10) {
              pos += 1;
              break;
            }
            const result = this.beginMessage();
            if (result < 0) return this.fail(ERROR_USER, 'message begin callback failed', pos);
            const fast = this.tryFastHead(chunk, pos);
            if (fast === -2) {
              pos = this.lineNext;
              break;
            }
            if (fast !== -1) return fast;
            this.phase = PHASE_START_LINE;
            break;
          }
          case PHASE_START_LINE: {
            const line = this.takeLine(chunk, pos);
            if (line === null) {
              pos = len;
              break;
            }
            pos = this.lineNext;
            const result = this.startLine(line, this.lineStart, this.lineEnd, pos);
            if (result !== OK) return result;
            this.phase = PHASE_HEADERS;
            break;
          }
          case PHASE_HEADERS: {
            const line = this.takeLine(chunk, pos);
            if (line === null) {
              pos = len;
              break;
            }
            pos = this.lineNext;
            const lineStart = this.lineStart;
            const lineEnd = this.lineEnd;
            if (lineStart === lineEnd) {
              const outcome = this.finishHeaders(pos);
              if (outcome !== undefined) return outcome;
              break;
            }
            let colon = -1;
            let nameToken = true;
            for (let i = lineStart; i < lineEnd; i += 1) {
              const kind = HEADER_NAME[line[i]];
              if (kind === 2) {
                colon = i;
                break;
              }
              if (kind !== 1) nameToken = false;
            }
            if (colon <= lineStart) {
              return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header line', pos);
            }
            if (!nameToken) {
              return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header token', pos);
            }
            const result = this.storeHeader(
              line,
              lineStart,
              colon,
              colon + 1,
              lineEnd,
              pos,
            );
            if (result !== OK) return result;
            break;
          }
          case PHASE_BODY:
          case PHASE_CHUNK_DATA: {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            const isBody = this.phase === PHASE_BODY;
            const take = Math.min(len - pos, this.remaining);
            const piece = TypedArraySubarray.call(chunk, pos, pos + take);
            const callback = this.onBody;
            const result = callback === undefined ? 0 : callback(piece);
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'body callback failed', pos + take);
            }
            pos += take;
            this.remaining -= take;
            if (result === PAUSED) {
              this.consumed = pos;
              return PAUSED;
            }
            if (this.remaining === 0) {
              if (isBody) {
                const complete = this.completeMessage(pos);
                if (complete !== OK) return complete;
              } else {
                this.phase = PHASE_CHUNK_CRLF;
              }
            }
            break;
          }
          case PHASE_EOF_BODY: {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            const piece = TypedArraySubarray.call(chunk, pos);
            const callback = this.onBody;
            const result = callback === undefined ? 0 : callback(piece);
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'body callback failed', len);
            }
            pos = len;
            if (result === PAUSED) {
              this.consumed = pos;
              return PAUSED;
            }
            break;
          }
          case PHASE_CHUNK_SIZE: {
            const line = this.takeLine(chunk, pos);
            if (line === null) {
              pos = len;
              break;
            }
            pos = this.lineNext;
            const size = parseChunkSize(line, this.lineStart, this.lineEnd);
            if (size < 0) {
              return this.fail(ERROR_INVALID_CHUNK_SIZE, 'invalid chunk size', pos);
            }
            if (size === 0) {
              this.phase = PHASE_CHUNK_TRAILERS;
              break;
            }
            this.remaining = size;
            this.phase = PHASE_CHUNK_DATA;
            break;
          }
          case PHASE_CHUNK_CRLF: {
            const line = this.takeLine(chunk, pos);
            if (line === null) {
              pos = len;
              break;
            }
            pos = this.lineNext;
            if (this.lineEnd !== this.lineStart) {
              return this.fail(ERROR_INVALID_CHUNK_SIZE, 'invalid chunk terminator', pos);
            }
            this.phase = PHASE_CHUNK_SIZE;
            break;
          }
          case PHASE_CHUNK_TRAILERS: {
            const line = this.takeLine(chunk, pos);
            if (line === null) {
              pos = len;
              break;
            }
            pos = this.lineNext;
            if (this.lineEnd === this.lineStart) {
              const complete = this.completeMessage(pos);
              if (complete !== OK) return complete;
            }
            break;
          }
          default: {
            this.consumed = pos;
            return OK;
          }
        }
        if (pos >= len) {
          this.consumed = len;
          return OK;
        }
      }
    } catch (error) {
      this.errorCode = ERROR_USER;
      this.errorReason = error instanceof Error ? error.message : String(error);
      this.consumed = pos;
      throw error;
    }
  }

  finish() {
    if (this.phase === PHASE_START || this.phase === PHASE_UPGRADED ||
        this.phase === PHASE_DONE) {
      return OK;
    }
    if (this.phase === PHASE_EOF_BODY) {
      const result = this.completeMessage(0);
      this.consumed = 0;
      return result;
    }
    return this.fail(ERROR_INVALID_EOF_STATE, 'invalid EOF state', 0);
  }
}

class Parser {
  #parser;

  constructor(type, handlers, maxHeaderSize) {
    this.#parser = new HttpParser(type, handlers, maxHeaderSize);
  }

  get method() {
    return this.#parser.method;
  }

  get url() {
    return this.#parser.url;
  }

  get statusText() {
    return this.#parser.statusText;
  }

  get version() {
    return this.#parser.version;
  }

  get keepAlive() {
    return this.#parser.keepAlive;
  }

  execute(data) {
    const parser = this.#parser;
    const result = parser.execute(data);
    if (result === OK) return null;
    if (result === PAUSED_UPGRADE) {
      return TypedArraySubarray.call(data, parser.consumed);
    }
    if (result === PAUSED) return null;
    throw new ParseError(`Parse Error: ${parser.errorReason}`);
  }

  finish() {
    const parser = this.#parser;
    const result = parser.finish();
    if (result === OK || result === PAUSED || result === PAUSED_UPGRADE) return null;
    throw new ParseError(`Parse Error: ${parser.errorReason}`);
  }

  destroy() {}
}

// WP: llhttp C-ABI compatible facade for undici's client parser. Undici imports the
// callbacks through `env` and expects the llhttp export names; the parser implementation
// stays in JavaScript and hands pieces to those callbacks via `env.extraPiece`.
function createLlhttp(env) {
  const memory = { buffer: new ArrayBuffer(65536) };
  let heap = 0;
  let nextPointer = 1;
  const states = new Map();

  const grow = (needed) => {
    let size = memory.buffer.byteLength;
    while (size < needed) size *= 2;
    const next = new ArrayBuffer(size);
    new Uint8Array(next).set(new Uint8Array(memory.buffer));
    memory.buffer = next;
  };

  const malloc = (size) => {
    const aligned = (heap + 7) & ~7;
    if (aligned + size > memory.buffer.byteLength) grow(aligned + size);
    heap = aligned + size;
    return aligned;
  };

  const writeCString = (text) => {
    const bytes = Buffer.from(text + '\0', 'latin1');
    const pointer = malloc(bytes.length);
    new Uint8Array(memory.buffer, pointer, bytes.length).set(bytes);
    return pointer;
  };

  const call = (fn, pointer, piece) => {
    env.extraPiece = piece;
    return fn(pointer, -1, piece.length);
  };

  const allocate = (type) => {
    const pointer = nextPointer;
    nextPointer += 1;
    const state = {
      pointer,
      dataPtr: 0,
      consumed: 0,
      reasonPtr: 0,
      core: null,
    };
    state.core = new HttpParser(type, {
      onMessageBegin: () => env.wasm_on_message_begin(pointer),
      onUrl: (piece) => call(env.wasm_on_url, pointer, piece),
      onStatus: (piece) => call(env.wasm_on_status, pointer, piece),
      onHeaderField: (piece) => call(env.wasm_on_header_field, pointer, piece),
      onHeaderValue: (piece) => call(env.wasm_on_header_value, pointer, piece),
      onHeadersComplete: (status, upgrade, keepAlive) =>
        env.wasm_on_headers_complete(pointer, status, upgrade ? 1 : 0, keepAlive ? 1 : 0),
      onBody: (piece) => call(env.wasm_on_body, pointer, piece),
      onMessageComplete: () => env.wasm_on_message_complete(pointer),
    });
    states.set(pointer, state);
    return pointer;
  };

  const recordError = (state, code) => {
    state.consumed = state.core.consumed;
    if (code !== OK && code !== PAUSED && code !== PAUSED_UPGRADE) {
      state.reasonPtr = writeCString(state.core.errorReason || 'parse error');
    } else {
      state.reasonPtr = 0;
    }
    return code;
  };

  return {
    memory,
    malloc,
    free(_pointer) {},
    llhttp_alloc(type) {
      return allocate(type);
    },
    llhttp_free(pointer) {
      states.delete(pointer);
    },
    llhttp_resume(_pointer) {
      return OK;
    },
    llhttp_execute(pointer, dataPtr, length) {
      const state = states.get(pointer);
      if (state === undefined) return ERROR_INTERNAL;
      state.dataPtr = dataPtr;
      const chunk = Buffer.from(memory.buffer, dataPtr, length);
      const code = state.core.execute(chunk);
      return recordError(state, code);
    },
    llhttp_finish(pointer) {
      const state = states.get(pointer);
      if (state === undefined) return ERROR_INTERNAL;
      const code = state.core.finish();
      return recordError(state, code);
    },
    llhttp_get_error_pos(pointer) {
      const state = states.get(pointer);
      return state === undefined ? 0 : state.dataPtr + state.consumed;
    },
    llhttp_get_error_reason(pointer) {
      const state = states.get(pointer);
      return state === undefined ? 0 : state.reasonPtr;
    },
  };
}

module.exports = {
  Parser,
  ParseError,
  REQUEST,
  RESPONSE,
  createLlhttp,
  decodeLatin1,
  checkIsHttpToken,
  checkInvalidHeaderChar,
};
