// Razor-thin JS adapter over the native Rust incremental HTTP/1.1 parser in
// `crates/node/builtins/src/http/{parser.rs, ops.rs}`, shared by `node:http`
// and undici's HTTP/1.1 client.
'use strict';

const {
  op_http_parser_new: opNew,
  op_http_parser_free: opFree,
  op_http_parser_reset: opReset,
  op_http_parser_execute: opExecute,
  op_http_parser_finish: opFinish,
  op_http_parser_pause: opPause,
  op_http_parser_resume: opResume,
  op_http_parser_buffered: opBuffered,
  op_http_parser_error_reason: opErrorReason,
} = globalThis.__thinpack.core.ops;

const REQUEST = 1;
const RESPONSE = 2;

const OK = 0;
const STATUS_HEADERS_COMPLETE = 100;
const STATUS_MORE = 101;
const STATUS_GROW_OUT = 102;
const PAUSED = 21;
const PAUSED_UPGRADE = 22;
const FINISH_COMPLETE = 100;
const ERROR_INTERNAL = 1;
const ERROR_USER = 24;

const EV_MESSAGE_BEGIN = 1;
const EV_REQUEST_LINE = 2;
const EV_STATUS_LINE = 3;
const EV_HEADERS_BLOCK = 4;
const EV_HEADERS_COMPLETE = 5;
const EV_BODY = 6;
const EV_TRAILER = 7;
const EV_MESSAGE_COMPLETE = 8;

const PAUSE_KEEP_CURRENT = 0;
const PAUSE_START = 1;

const OUT_WORDS = 2048;
const sharedOut = new Uint32Array(OUT_WORDS);
let sharedOutInUse = false;

class ParseError extends Error {}

const TypedArraySubarray = Uint8Array.prototype.subarray;
const latin1Slice = Buffer.prototype.latin1Slice;
const fromCharCode = String.fromCharCode;
const SAB = typeof SharedArrayBuffer === 'function' ? SharedArrayBuffer : null;

// Fast latin1 decoder for short HTTP tokens; delegates longer runs to Buffer's latin1Slice.
const decodeLatin1 = (b, s, e) => {
  const n = e - s;
  if (n === 0) return '';
  if (n > 10) return latin1Slice.call(b, s, e);
  switch (n) {
    case 1: return fromCharCode(b[s]);
    case 2: return fromCharCode(b[s], b[s + 1]);
    case 3: return fromCharCode(b[s], b[s + 1], b[s + 2]);
    case 4: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3]);
    case 5: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4]);
    case 6: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4], b[s + 5]);
    case 7: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4], b[s + 5], b[s + 6]);
    case 8: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4], b[s + 5], b[s + 6], b[s + 7]);
    case 9: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4], b[s + 5], b[s + 6], b[s + 7], b[s + 8]);
    default: return fromCharCode(b[s], b[s + 1], b[s + 2], b[s + 3], b[s + 4], b[s + 5], b[s + 6], b[s + 7], b[s + 8], b[s + 9]);
  }
};

// RFC 9110 tchar lookup table exposed via `node:_http_common` and `node:http`.
const TOKEN = new Uint8Array(128);
{
  const chars = "!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
  for (let i = 0; i < chars.length; i += 1) TOKEN[chars.charCodeAt(i)] = 1;
}

const checkIsHttpToken = (value) => {
  if (value.length === 0) return false;
  for (let i = 0; i < value.length; i += 1) {
    if (!TOKEN[value.charCodeAt(i)]) return false;
  }
  return true;
};

const STRICT_HEADER_CHAR_REGEX = /[^\t\x20-\x7e\x80-\xff]/;
const LENIENT_HEADER_CHAR_REGEX = /[\x00\x0a\x0d]|[^\x00-\xff]/;
const checkInvalidHeaderChar = (value, lenient = false) =>
  (lenient ? LENIENT_HEADER_CHAR_REGEX : STRICT_HEADER_CHAR_REGEX).test(value);

const normalizeMaxHeaderSize = (value) =>
  typeof value === 'number' && Number.isFinite(value) && value > 0 && value <= 0xffffffff
    ? (value >>> 0)
    : null;

const sliceOf = (chunk, start, end) =>
  start === 0 && end === chunk.length ? chunk : TypedArraySubarray.call(chunk, start, end);

/**
 * Streaming HTTP/1.1 parser wrapper over the Rust parser resource in `ops.rs`.
 * Used directly by `node:http` (`Parser`) and via `createLlhttp` by undici.
 */
class Parser {
  #handle;
  #handlers;
  #llhttp;

  constructor(type, handlers, maxHeaderSize, llhttpState = null) {
    this.#handle = opNew(type, normalizeMaxHeaderSize(maxHeaderSize));
    this.#handlers = handlers;
    this.#llhttp = llhttpState;
    this.#resetMeta();
    this.consumed = 0;
    this.errorCode = 0;
    this.errorReason = '';
  }

  get handle() { return this.#handle; }
  get version() {
    return this.httpMajor === 1 && this.httpMinor === 1
      ? '1.1'
      : `${this.httpMajor}.${this.httpMinor}`;
  }

  #resetMeta() {
    this.method = '';
    this.url = '';
    this.statusCode = 0;
    this.statusText = '';
    this.httpMajor = 1;
    this.httpMinor = 1;
    this.keepAlive = false;
    this.upgrade = false;
  }

  #failUser(reason, pos) {
    this.errorCode = ERROR_USER;
    this.errorReason = reason;
    this.consumed = pos;
    return ERROR_USER;
  }

  #emitRaw(fn, src, s, e, srcFlag) {
    const ll = this.#llhttp;
    if (ll !== null) {
      if (srcFlag === 0) return fn(ll.pointer, ll.dataPtr + s, e - s);
      ll.env.extraPiece = Buffer.from(src.buffer, src.byteOffset + s, e - s);
      return fn(ll.pointer, -1, e - s);
    }
    return fn(sliceOf(src, s, e));
  }

  executeCode(rawChunk) {
    const handle = this.#handle;
    if (handle === 0) return ERROR_INTERNAL;
    const chunk = SAB !== null && rawChunk.buffer instanceof SAB
      ? new Uint8Array(rawChunk)
      : rawChunk;
    const h = this.#handlers;
    const ll = this.#llhttp;

    let owned = sharedOutInUse;
    let out = owned ? new Uint32Array(OUT_WORDS) : sharedOut;
    if (!owned) sharedOutInUse = true;

    let offset = 0;
    let action = 0;
    try {
      for (;;) {
        if (this.#handle === 0) {
          this.consumed = offset;
          return OK;
        }
        const status = opExecute(handle, chunk, offset, action, out);
        offset = out[0];
        if (status === STATUS_GROW_OUT) {
          const needed = out[1];
          if (!owned) {
            sharedOutInUse = false;
            owned = true;
          }
          out = new Uint32Array(needed);
          continue;
        }

        const end = out[1];
        let buffered = null;
        let headersAction = 0;
        action = 0;

        for (let i = 4; i < end;) {
          switch (out[i++]) {
            case EV_MESSAGE_BEGIN: {
              this.#resetMeta();
              if (h.onMessageBegin !== undefined) {
                const r = ll !== null ? h.onMessageBegin(ll.pointer) : h.onMessageBegin();
                if (typeof r === 'number' && r < 0) return this.#failUser('message begin failed', offset);
              }
              break;
            }
            case EV_REQUEST_LINE: {
              const f = out[i], ms = out[i + 1], me = out[i + 2], us = out[i + 3], ue = out[i + 4];
              i += 5;
              const src = f === 0 ? chunk : (buffered ?? (buffered = opBuffered(handle)));
              if (ll === null) {
                this.method = decodeLatin1(src, ms, me);
                this.url = decodeLatin1(src, us, ue);
              }
              if (h.onUrl !== undefined) {
                const r = this.#emitRaw(h.onUrl, src, us, ue, f);
                if (typeof r === 'number' && r < 0) return this.#failUser('url callback failed', offset);
              }
              break;
            }
            case EV_STATUS_LINE: {
              const f = out[i], code = out[i + 1], rs = out[i + 2], re = out[i + 3];
              i += 4;
              this.statusCode = code;
              if (re > rs) {
                const src = f === 0 ? chunk : (buffered ?? (buffered = opBuffered(handle)));
                if (ll === null) this.statusText = decodeLatin1(src, rs, re);
                if (h.onStatus !== undefined) {
                  const r = this.#emitRaw(h.onStatus, src, rs, re, f);
                  if (typeof r === 'number' && r < 0) return this.#failUser('status callback failed', offset);
                }
              } else {
                this.statusText = '';
              }
              break;
            }
            case EV_HEADERS_BLOCK: {
              const f = out[i], count = out[i + 1];
              i += 2;
              const src = f === 0 ? chunk : (buffered ?? (buffered = opBuffered(handle)));
              const onPair = h.onHeaderPair;
              if (onPair !== undefined) {
                for (let k = 0; k < count; k += 1, i += 4) {
                  onPair(src, out[i], out[i + 1], out[i + 2], out[i + 3]);
                }
              } else {
                const onField = h.onHeaderField;
                const onValue = h.onHeaderValue;
                for (let k = 0; k < count; k += 1, i += 4) {
                  if (onField !== undefined) {
                    const r = this.#emitRaw(onField, src, out[i], out[i + 1], f);
                    if (typeof r === 'number' && r < 0) return this.#failUser('header field failed', offset);
                  }
                  if (onValue !== undefined) {
                    const r = this.#emitRaw(onValue, src, out[i + 2], out[i + 3], f);
                    if (typeof r === 'number' && r < 0) return this.#failUser('header value failed', offset);
                  }
                }
              }
              break;
            }
            case EV_HEADERS_COMPLETE: {
              const code = out[i], ver = out[i + 1], flags = out[i + 2];
              i += 3;
              this.statusCode = code;
              this.httpMajor = ver >> 8;
              this.httpMinor = ver & 0xff;
              this.upgrade = (flags & 1) !== 0;
              this.keepAlive = (flags & 2) !== 0;
              if (h.onHeadersComplete !== undefined) {
                const r = ll !== null
                  ? h.onHeadersComplete(ll.pointer, code, flags & 1, (flags >> 1) & 1)
                  : h.onHeadersComplete(code, this.upgrade, this.keepAlive);
                if (typeof r === 'number') headersAction = r;
              }
              break;
            }
            case EV_BODY: {
              const bs = out[i], be = out[i + 1], pauseState = out[i + 2], remLo = out[i + 3], remHi = out[i + 4];
              i += 5;
              if (h.onBody !== undefined) {
                const r = ll !== null
                  ? h.onBody(ll.pointer, ll.dataPtr + bs, be - bs)
                  : h.onBody(sliceOf(chunk, bs, be));
                if (typeof r === 'number') {
                  if (r < 0) return this.#failUser('body callback failed', be);
                  if (r === PAUSED) {
                    if (this.#handle !== 0) opPause(handle, pauseState, remLo, remHi);
                    this.consumed = be;
                    return PAUSED;
                  }
                }
              }
              break;
            }
            case EV_TRAILER: {
              const f = out[i], ns = out[i + 1], ne = out[i + 2], vs = out[i + 3], ve = out[i + 4];
              i += 5;
              const src = f === 0 ? chunk : (buffered ?? (buffered = opBuffered(handle)));
              if (h.onTrailerPair !== undefined) {
                h.onTrailerPair(src, ns, ne, vs, ve);
              } else if (ll !== null) {
                if (h.onHeaderField !== undefined) {
                  const r = this.#emitRaw(h.onHeaderField, src, ns, ne, f);
                  if (typeof r === 'number' && r < 0) return this.#failUser('trailer field failed', offset);
                }
                if (h.onHeaderValue !== undefined) {
                  const r = this.#emitRaw(h.onHeaderValue, src, vs, ve, f);
                  if (typeof r === 'number' && r < 0) return this.#failUser('trailer value failed', offset);
                }
              }
              break;
            }
            case EV_MESSAGE_COMPLETE: {
              const donePos = out[i++];
              if (h.onMessageComplete !== undefined) {
                const r = ll !== null ? h.onMessageComplete(ll.pointer) : h.onMessageComplete();
                if (typeof r === 'number') {
                  if (r < 0) return this.#failUser('message complete failed', donePos);
                  if (r === PAUSED) {
                    if (this.#handle !== 0) opPause(handle, PAUSE_START, 0, 0);
                    this.consumed = donePos;
                    return PAUSED;
                  }
                }
              }
              break;
            }
          }
        }

        if (status === STATUS_HEADERS_COMPLETE) {
          action = headersAction;
          continue;
        }
        if (status === STATUS_MORE) continue;

        this.consumed = offset;
        if (status === OK || status === PAUSED || status === PAUSED_UPGRADE) return status;
        this.errorCode = status;
        this.errorReason = (this.#handle !== 0 && opErrorReason(handle)) || 'parse error';
        return status;
      }
    } catch (error) {
      this.errorCode = ERROR_USER;
      this.errorReason = error instanceof Error ? error.message : String(error);
      this.consumed = offset;
      throw error;
    } finally {
      if (!owned) sharedOutInUse = false;
    }
  }

  finishCode() {
    const handle = this.#handle;
    if (handle === 0) return OK;
    const outcome = opFinish(handle);
    this.consumed = 0;
    if (outcome === OK) return OK;
    if (outcome === FINISH_COMPLETE) {
      const cb = this.#handlers.onMessageComplete;
      if (cb !== undefined) {
        const ll = this.#llhttp;
        const r = ll !== null ? cb(ll.pointer) : cb();
        if (typeof r === 'number' && r < 0) return this.#failUser('message complete failed', 0);
      }
      return OK;
    }
    if (outcome === PAUSED || outcome === PAUSED_UPGRADE) return outcome;
    this.errorCode = outcome;
    this.errorReason = opErrorReason(handle) || 'unexpected EOF';
    return outcome;
  }

  execute(data) {
    const code = this.executeCode(data);
    if (code === OK || code === PAUSED) return null;
    if (code === PAUSED_UPGRADE) return TypedArraySubarray.call(data, this.consumed);
    throw new ParseError(`Parse Error: ${this.errorReason}`);
  }

  finish() {
    const code = this.finishCode();
    if (code === OK || code === PAUSED || code === PAUSED_UPGRADE) return null;
    throw new ParseError(`Parse Error: ${this.errorReason}`);
  }

  pause() { if (this.#handle !== 0) opPause(this.#handle, PAUSE_KEEP_CURRENT, 0, 0); }
  resume() { return this.#handle === 0 ? ERROR_INTERNAL : opResume(this.#handle); }

  reinitialize(type, maxHeaderSize) {
    this.#resetMeta();
    this.consumed = 0;
    this.errorCode = 0;
    this.errorReason = '';
    const limit = normalizeMaxHeaderSize(maxHeaderSize);
    if (this.#handle === 0) this.#handle = opNew(type, limit);
    else opReset(this.#handle, type, limit);
  }

  close() { this.destroy(); }

  destroy() {
    const handle = this.#handle;
    if (handle !== 0) {
      this.#handle = 0;
      opFree(handle);
    }
  }
}

// llhttp C-ABI facade for undici's HTTP/1.1 client parser.
function createLlhttp(env) {
  const REASON_OFFSET = 8;
  const REASON_SCRATCH = 256;
  const memory = { buffer: new ArrayBuffer(65536) };
  let heap = REASON_SCRATCH;
  let activeAllocPtr = 0;
  const states = new Map();

  const malloc = (size) => {
    const aligned = (heap + 7) & ~7;
    if (aligned + size > memory.buffer.byteLength) {
      let cap = memory.buffer.byteLength;
      while (cap < aligned + size) cap *= 2;
      const next = new ArrayBuffer(cap);
      new Uint8Array(next).set(new Uint8Array(memory.buffer));
      memory.buffer = next;
    }
    heap = aligned + size;
    activeAllocPtr = aligned;
    return aligned;
  };

  const writeReason = (text) => {
    const cap = REASON_SCRATCH - REASON_OFFSET - 1;
    const view = new Uint8Array(memory.buffer, REASON_OFFSET, cap + 1);
    const maxLen = Math.min(text.length, cap);
    for (let i = 0; i < maxLen; i += 1) view[i] = text.charCodeAt(i) & 0xff;
    view[maxLen] = 0;
  };

  const handlers = {
    onMessageBegin: env.wasm_on_message_begin,
    onUrl: env.wasm_on_url,
    onStatus: env.wasm_on_status,
    onHeaderField: env.wasm_on_header_field,
    onHeaderValue: env.wasm_on_header_value,
    onHeadersComplete: env.wasm_on_headers_complete,
    onBody: env.wasm_on_body,
    onMessageComplete: env.wasm_on_message_complete,
  };

  const finishOp = (state, code) => {
    state.consumed = state.parser.consumed;
    state.hasReason = code !== OK && code !== PAUSED && code !== PAUSED_UPGRADE;
    if (state.hasReason) writeReason(state.parser.errorReason || 'parse error');
    return code;
  };

  return {
    memory,
    malloc,
    free(pointer) {
      if (pointer === activeAllocPtr) {
        heap = REASON_SCRATCH;
        activeAllocPtr = 0;
      }
    },
    llhttp_alloc(type) {
      const state = { env, pointer: 0, dataPtr: 0, consumed: 0, hasReason: false, parser: null };
      const parser = new Parser(type, handlers, undefined, state);
      state.pointer = parser.handle;
      state.parser = parser;
      states.set(state.pointer, state);
      return state.pointer;
    },
    llhttp_free(pointer) {
      const state = states.get(pointer);
      if (state !== undefined) {
        states.delete(pointer);
        state.parser.destroy();
      }
    },
    llhttp_resume(pointer) {
      const state = states.get(pointer);
      return state === undefined ? ERROR_INTERNAL : state.parser.resume();
    },
    llhttp_execute(pointer, dataPtr, length) {
      const state = states.get(pointer);
      if (state === undefined) return ERROR_INTERNAL;
      state.dataPtr = dataPtr;
      return finishOp(state, state.parser.executeCode(new Uint8Array(memory.buffer, dataPtr, length)));
    },
    llhttp_finish(pointer) {
      const state = states.get(pointer);
      if (state === undefined) return ERROR_INTERNAL;
      return finishOp(state, state.parser.finishCode());
    },
    llhttp_get_error_pos(pointer) {
      const state = states.get(pointer);
      return state === undefined ? 0 : state.dataPtr + state.consumed;
    },
    llhttp_get_error_reason(pointer) {
      const state = states.get(pointer);
      return state !== undefined && state.hasReason ? REASON_OFFSET : 0;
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
