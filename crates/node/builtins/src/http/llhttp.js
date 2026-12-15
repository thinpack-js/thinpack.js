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

class ParseError extends Error {}

const EMPTY = Buffer.alloc(0);

const trimOws = (bytes) => {
  let start = 0;
  let end = bytes.length;
  while (start < end && (bytes[start] === 32 || bytes[start] === 9)) start += 1;
  while (end > start && (bytes[end - 1] === 32 || bytes[end - 1] === 9)) end -= 1;
  return bytes.subarray(start, end);
};

const isTokenByte = (byte) => {
  if (byte <= 32 || byte >= 127) return false;
  return byte !== 40 && byte !== 41 && byte !== 60 && byte !== 62 && byte !== 64 &&
    byte !== 44 && byte !== 59 && byte !== 58 && byte !== 92 && byte !== 34 &&
    byte !== 47 && byte !== 91 && byte !== 93 && byte !== 63 && byte !== 61 &&
    byte !== 123 && byte !== 125;
};

const isToken = (bytes) => {
  if (bytes.length === 0) return false;
  for (let i = 0; i < bytes.length; i += 1) {
    if (!isTokenByte(bytes[i])) return false;
  }
  return true;
};

const isValidHeaderValue = (bytes) => {
  for (let i = 0; i < bytes.length; i += 1) {
    const byte = bytes[i];
    if (byte === 9) continue;
    if (byte < 32 || byte === 127) return false;
  }
  return true;
};

/**
 * Incremental HTTP/1.1 message parser. Callbacks receive Buffer slices and return
 * `0` to continue, `1` to skip a response body, `2` to pause after an upgrade, `21` to
 * pause the body, or `-1` on a handler error.
 */
class HttpParser {
  constructor(type, callbacks) {
    this.type = type;
    this.callbacks = callbacks;
    this.phase = 'start';
    this.line = EMPTY;
    this.method = '';
    this.url = '';
    this.statusCode = 0;
    this.statusText = '';
    this.httpMajor = 1;
    this.httpMinor = 1;
    this.headers = Object.create(null);
    this.keepAlive = false;
    this.consumed = 0;
    this.errorCode = 0;
    this.errorReason = '';
    this.remaining = 0;
    this.chunked = false;
    this.upgrade = false;
  }

  get version() {
    return `${this.httpMajor}.${this.httpMinor}`;
  }

  takeLine(chunk, pos) {
    const newline = chunk.indexOf(10, pos);
    if (newline === -1) {
      const rest = chunk.subarray(pos);
      this.line = this.line.length === 0
        ? Buffer.from(rest)
        : Buffer.concat([this.line, rest]);
      return null;
    }
    const piece = chunk.subarray(pos, newline);
    const full = this.line.length === 0
      ? piece
      : Buffer.concat([this.line, piece]);
    this.line = EMPTY;
    const end = full.length > 0 && full[full.length - 1] === 13
      ? full.length - 1
      : full.length;
    return { line: full.subarray(0, end), next: newline + 1 };
  }

  beginMessage() {
    this.method = '';
    this.url = '';
    this.statusCode = 0;
    this.statusText = '';
    this.httpMajor = 1;
    this.httpMinor = 1;
    this.headers = Object.create(null);
    this.keepAlive = false;
    this.upgrade = false;
    this.chunked = false;
    this.remaining = 0;
    const result = this.callbacks.onMessageBegin?.();
    return typeof result === 'number' ? result : 0;
  }

  fail(code, reason, pos) {
    this.errorCode = code;
    this.errorReason = reason;
    this.consumed = pos;
    return code;
  }

  startLine(line, pos) {
    if (line.length === 0) {
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid empty request line', pos);
    }
    if (this.type === REQUEST) {
      const first = line.indexOf(32);
      const last = line.lastIndexOf(32);
      if (first <= 0 || last <= first + 1 || last === line.length - 1) {
        return this.fail(ERROR_INVALID_METHOD, 'invalid request line', pos);
      }
      const method = line.subarray(0, first);
      const url = line.subarray(first + 1, last);
      const version = line.subarray(last + 1);
      if (!isToken(method) || url.length === 0) {
        return this.fail(ERROR_INVALID_METHOD, 'invalid request line', pos);
      }
      const versionText = version.toString('latin1');
      const match = /^HTTP\/(\d)\.(\d)$/.exec(versionText);
      if (!match) {
        return this.fail(ERROR_INVALID_VERSION, 'invalid HTTP version', pos);
      }
      this.method = method.toString('latin1');
      this.url = url.toString('latin1');
      this.httpMajor = Number(match[1]);
      this.httpMinor = Number(match[2]);
      const result = this.callbacks.onUrl?.(url);
      if (typeof result === 'number' && result < 0) {
        return this.fail(ERROR_USER, 'url callback failed', pos);
      }
      return OK;
    }
    const first = line.indexOf(32);
    const second = first === -1 ? -1 : line.indexOf(32, first + 1);
    const version = first === -1 ? line : line.subarray(0, first);
    const statusEnd = second === -1 ? line.length : second;
    const status = first === -1 ? EMPTY : line.subarray(first + 1, statusEnd);
    const reason = second === -1 ? EMPTY : line.subarray(second + 1);
    const versionText = version.toString('latin1');
    const match = /^HTTP\/(\d)\.(\d)$/.exec(versionText);
    if (!match) {
      return this.fail(ERROR_INVALID_VERSION, 'invalid HTTP version', pos);
    }
    if (status.length !== 3 || !/^\d{3}$/.test(status.toString('latin1'))) {
      return this.fail(ERROR_INVALID_STATUS, 'invalid status code', pos);
    }
    this.httpMajor = Number(match[1]);
    this.httpMinor = Number(match[2]);
    this.statusCode = Number(status.toString('latin1'));
    this.statusText = reason.toString('latin1');
    if (reason.length > 0) {
      const result = this.callbacks.onStatus?.(reason);
      if (typeof result === 'number' && result < 0) {
        return this.fail(ERROR_USER, 'status callback failed', pos);
      }
    }
    return OK;
  }

  storeHeader(nameBytes, valueBytes, pos) {
    if (!isToken(nameBytes)) {
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header token', pos);
    }
    const value = trimOws(valueBytes);
    if (!isValidHeaderValue(value)) {
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header value', pos);
    }
    const fieldResult = this.callbacks.onHeaderField?.(nameBytes);
    if (typeof fieldResult === 'number' && fieldResult < 0) {
      return this.fail(ERROR_USER, 'header field callback failed', pos);
    }
    const valueResult = this.callbacks.onHeaderValue?.(value);
    if (typeof valueResult === 'number' && valueResult < 0) {
      return this.fail(ERROR_USER, 'header value callback failed', pos);
    }
    const name = nameBytes.toString('latin1').toLowerCase();
    const valueText = value.toString('latin1');
    const existing = this.headers[name];
    this.headers[name] = existing === undefined ? valueText : `${existing}, ${valueText}`;
    return OK;
  }

  parseContentLength() {
    const raw = this.headers['content-length'];
    if (raw === undefined) return null;
    const values = raw.split(',').map((part) => part.trim());
    if (values.length === 0 || values.some((part) => !/^\d+$/.test(part))) {
      return undefined;
    }
    const first = values[0];
    if (values.some((part) => part !== first)) return undefined;
    const length = Number(first);
    if (!Number.isSafeInteger(length) || length < 0) return undefined;
    return length;
  }

  bodyPlan(pos) {
    const connection = (this.headers.connection ?? '').toLowerCase();
    const upgradeHeader = this.headers.upgrade !== undefined;
    const upgraded = upgradeHeader &&
      connection.split(',').some((token) => token.trim() === 'upgrade');
    if (this.type === RESPONSE) {
      this.upgrade = this.statusCode === 101 || upgraded;
    } else {
      this.upgrade = upgraded;
    }
    const encodings = (this.headers['transfer-encoding'] ?? '')
      .split(',')
      .map((part) => part.trim().toLowerCase())
      .filter(Boolean);
    this.chunked = encodings.includes('chunked');
    const connectionTokens = connection.split(',').map((part) => part.trim());
    if (this.httpMajor > 1 || (this.httpMajor === 1 && this.httpMinor >= 1)) {
      this.keepAlive = !connectionTokens.includes('close');
    } else {
      this.keepAlive = connectionTokens.includes('keep-alive');
    }
    if (this.chunked) {
      return { kind: 'chunked', ret: 0 };
    }
    const contentLength = this.parseContentLength();
    if (contentLength === undefined) {
      const code = this.fail(ERROR_INVALID_CONTENT_LENGTH, 'invalid content-length', pos);
      return { ret: code };
    }
    if (contentLength !== null) {
      return { kind: contentLength === 0 ? 'none' : 'length', length: contentLength, ret: 0 };
    }
    if (this.type === REQUEST) {
      return { kind: 'none', ret: 0 };
    }
    if (
      (this.statusCode >= 100 && this.statusCode < 200) ||
      this.statusCode === 204 ||
      this.statusCode === 304
    ) {
      return { kind: 'none', ret: 0 };
    }
    return { kind: 'eof', ret: 0 };
  }

  completeMessage(pos) {
    const result = this.callbacks.onMessageComplete?.();
    if (typeof result === 'number' && result < 0) {
      return this.fail(ERROR_USER, 'message complete callback failed', pos);
    }
    this.phase = 'start';
    return OK;
  }

  finishHeaders(pos) {
    const plan = this.bodyPlan(pos);
    if (plan.ret !== 0) {
      this.phase = 'done';
      return plan.ret;
    }
    const result = this.callbacks.onHeadersComplete?.(
      this.statusCode,
      this.upgrade,
      this.keepAlive,
    );
    const action = typeof result === 'number' ? result : 0;
    if (action < 0) {
      this.phase = 'done';
      return this.fail(ERROR_INVALID_HEADER_TOKEN, 'headers callback failed', pos);
    }
    if (action === 2) {
      this.phase = 'upgraded';
      this.consumed = pos;
      return PAUSED_UPGRADE;
    }
    if (action === 1) {
      const complete = this.completeMessage(pos);
      return complete === OK ? undefined : complete;
    }
    if (plan.kind === 'none') {
      const complete = this.completeMessage(pos);
      return complete === OK ? undefined : complete;
    }
    if (plan.kind === 'length') {
      this.phase = 'body';
      this.remaining = plan.length;
    } else if (plan.kind === 'chunked') {
      this.phase = 'chunk-size';
    } else {
      this.phase = 'eof-body';
    }
    if (action === PAUSED) {
      this.consumed = pos;
      return PAUSED;
    }
    return undefined;
  }

  execute(chunk) {
    const len = chunk.length;
    let pos = 0;
    try {
      for (;;) {
        switch (this.phase) {
          case 'start': {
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
            this.phase = 'start-line';
            break;
          }
          case 'start-line': {
            const got = this.takeLine(chunk, pos);
            if (got === null) {
              pos = len;
              break;
            }
            pos = got.next;
            const result = this.startLine(got.line, pos);
            if (result !== OK) {
              this.consumed = pos;
              return result;
            }
            this.phase = 'headers';
            break;
          }
          case 'headers': {
            const got = this.takeLine(chunk, pos);
            if (got === null) {
              pos = len;
              break;
            }
            pos = got.next;
            if (got.line.length === 0) {
              const outcome = this.finishHeaders(pos);
              if (outcome !== undefined) return outcome;
              break;
            }
            const colon = got.line.indexOf(58);
            if (colon <= 0) {
              this.consumed = pos;
              return this.fail(ERROR_INVALID_HEADER_TOKEN, 'invalid header line', pos);
            }
            const result = this.storeHeader(
              got.line.subarray(0, colon),
              got.line.subarray(colon + 1),
              pos,
            );
            if (result !== OK) {
              this.consumed = pos;
              return result;
            }
            break;
          }
          case 'body': {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            const take = Math.min(len - pos, this.remaining);
            const piece = chunk.subarray(pos, pos + take);
            const result = this.callbacks.onBody?.(piece);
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
              const complete = this.completeMessage(pos);
              if (complete !== OK) {
                this.consumed = pos;
                return complete;
              }
            }
            break;
          }
          case 'eof-body': {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            const piece = chunk.subarray(pos);
            const result = this.callbacks.onBody?.(piece);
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
          case 'chunk-size': {
            const got = this.takeLine(chunk, pos);
            if (got === null) {
              pos = len;
              break;
            }
            pos = got.next;
            let sizeText = got.line.toString('latin1');
            const semicolon = sizeText.indexOf(';');
            if (semicolon !== -1) sizeText = sizeText.slice(0, semicolon);
            sizeText = sizeText.trim();
            if (!/^[0-9a-fA-F]+$/.test(sizeText)) {
              this.consumed = pos;
              return this.fail(ERROR_INVALID_CHUNK_SIZE, 'invalid chunk size', pos);
            }
            const size = Number.parseInt(sizeText, 16);
            if (!Number.isSafeInteger(size) || size < 0) {
              this.consumed = pos;
              return this.fail(ERROR_INVALID_CHUNK_SIZE, 'invalid chunk size', pos);
            }
            if (size === 0) {
              this.phase = 'chunk-trailers';
              break;
            }
            this.remaining = size;
            this.phase = 'chunk-data';
            break;
          }
          case 'chunk-data': {
            if (pos >= len) {
              this.consumed = len;
              return OK;
            }
            const take = Math.min(len - pos, this.remaining);
            const piece = chunk.subarray(pos, pos + take);
            const result = this.callbacks.onBody?.(piece);
            if (typeof result === 'number' && result < 0) {
              return this.fail(ERROR_USER, 'body callback failed', pos + take);
            }
            pos += take;
            this.remaining -= take;
            if (result === PAUSED) {
              this.consumed = pos;
              return PAUSED;
            }
            if (this.remaining === 0) this.phase = 'chunk-crlf';
            break;
          }
          case 'chunk-crlf': {
            const got = this.takeLine(chunk, pos);
            if (got === null) {
              pos = len;
              break;
            }
            pos = got.next;
            if (got.line.length !== 0) {
              this.consumed = pos;
              return this.fail(ERROR_INVALID_CHUNK_SIZE, 'invalid chunk terminator', pos);
            }
            this.phase = 'chunk-size';
            break;
          }
          case 'chunk-trailers': {
            const got = this.takeLine(chunk, pos);
            if (got === null) {
              pos = len;
              break;
            }
            pos = got.next;
            if (got.line.length === 0) {
              const complete = this.completeMessage(pos);
              if (complete !== OK) {
                this.consumed = pos;
                return complete;
              }
            }
            break;
          }
          case 'headers-done':
          case 'upgraded':
          case 'done':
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
    if (this.phase === 'start' || this.phase === 'upgraded' || this.phase === 'done') {
      return OK;
    }
    if (this.phase === 'eof-body') {
      const result = this.completeMessage(0);
      this.consumed = 0;
      return result;
    }
    if (this.line.length !== 0) {
      return this.fail(ERROR_INVALID_EOF_STATE, 'invalid EOF state', 0);
    }
    if (this.phase === 'body' || this.phase === 'chunk-data' || this.phase === 'chunk-size' ||
        this.phase === 'chunk-crlf' || this.phase === 'chunk-trailers' ||
        this.phase === 'start-line' || this.phase === 'headers') {
      return this.fail(ERROR_INVALID_EOF_STATE, 'invalid EOF state', 0);
    }
    return OK;
  }
}

class Parser {
  #handlers;
  #parser;
  #maxHeaderSize;
  #headerSize = 0;
  #failure = null;

  constructor(type, handlers, maxHeaderSize) {
    this.#handlers = handlers;
    this.#maxHeaderSize = maxHeaderSize;
    const callbacks = {
      onMessageBegin: () => this.#onMessageBegin(),
      onUrl: (piece) => this.#onUrl(piece),
      onStatus: (piece) => this.#onStatus(piece),
      onHeaderField: (piece) => this.#onHeaderField(piece),
      onHeaderValue: (piece) => this.#onHeaderValue(piece),
      onHeadersComplete: (status, upgrade, keepAlive) =>
        this.#onHeadersComplete(status, upgrade, keepAlive),
      onBody: (piece) => this.#onBody(piece),
      onMessageComplete: () => this.#onMessageComplete(),
    };
    this.#parser = new HttpParser(type, callbacks);
  }

  get method() {
    return this.#parser.method;
  }

  get version() {
    return this.#parser.version;
  }

  get keepAlive() {
    return this.#parser.keepAlive;
  }

  execute(data) {
    this.#failure = null;
    const result = this.#parser.execute(data);
    if (this.#failure !== null) {
      const failure = this.#failure;
      this.#failure = null;
      throw failure;
    }
    if (result === OK) return null;
    if (result === PAUSED_UPGRADE) {
      return data.subarray(this.#parser.consumed);
    }
    if (result === PAUSED) return null;
    throw new ParseError(`Parse Error: ${this.#parser.errorReason}`);
  }

  finish() {
    this.#failure = null;
    const result = this.#parser.finish();
    if (this.#failure !== null) {
      const failure = this.#failure;
      this.#failure = null;
      throw failure;
    }
    if (result === OK || result === PAUSED || result === PAUSED_UPGRADE) return null;
    throw new ParseError(`Parse Error: ${this.#parser.errorReason}`);
  }

  destroy() {}

  #dispatch(name, ...args) {
    try {
      const result = this.#handlers[name]?.(...args);
      return typeof result === 'number' ? result : 0;
    } catch (error) {
      this.#failure = error;
      return -1;
    }
  }

  #count(piece) {
    this.#headerSize += piece.length;
    if (this.#headerSize > this.#maxHeaderSize) {
      this.#failure = new ParseError(
        `Parse Error: header size exceeds ${this.#maxHeaderSize} bytes`,
      );
      return false;
    }
    return true;
  }

  #onMessageBegin() {
    this.#headerSize = 0;
    return this.#dispatch('onMessageBegin');
  }

  #onUrl(piece) {
    return this.#count(piece) ? this.#dispatch('onUrl', piece) : -1;
  }

  #onStatus(piece) {
    return this.#count(piece) ? this.#dispatch('onStatus', piece) : -1;
  }

  #onHeaderField(piece) {
    return this.#count(piece) ? this.#dispatch('onHeaderField', piece) : -1;
  }

  #onHeaderValue(piece) {
    return this.#count(piece) ? this.#dispatch('onHeaderValue', piece) : -1;
  }

  #onHeadersComplete(status, upgrade, keepAlive) {
    return this.#dispatch('onHeadersComplete', status, upgrade, keepAlive);
  }

  #onBody(piece) {
    return this.#dispatch('onBody', piece);
  }

  #onMessageComplete() {
    return this.#dispatch('onMessageComplete');
  }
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
      state.consumed = 0;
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

module.exports = { Parser, ParseError, REQUEST, RESPONSE, createLlhttp };
