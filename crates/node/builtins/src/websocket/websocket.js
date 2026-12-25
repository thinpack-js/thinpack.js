"use strict";

// Self-contained RFC 6455 + WHATWG WebSocket client over node:net / node:tls /
// node:crypto (with optional permessage-deflate via node:zlib when linked).

const net = require("node:net");
const tls = require("node:tls");
const crypto = require("node:crypto");
const { Buffer, Blob } = require("node:buffer");
const {
  Event,
  EventTarget,
  CloseEvent,
  ErrorEvent,
  createFastMessageEvent,
  defineEventHandler,
} = require("node:thinpack/internal/event_impl");
const { isUtf8 } = require("node:thinpack/internal/binding/buffer");

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;

const OP_CONT = 0x0;
const OP_TEXT = 0x1;
const OP_BINARY = 0x2;
const OP_CLOSE = 0x8;
const OP_PING = 0x9;
const OP_PONG = 0xa;

const MAX_PAYLOAD_SIZE = 128 * 1024 * 1024;
const DEFLATE_TRAILER = Buffer.from([0x00, 0x00, 0xff, 0xff]);
const kRef = Symbol.for("nodejs.ref");
const kUnref = Symbol.for("nodejs.unref");

const hasBuiltin = (name) =>
  Array.isArray(globalThis.__thinpack_builtin_modules) &&
  globalThis.__thinpack_builtin_modules.includes(name);

function isValidSubprotocol(protocol) {
  if (protocol.length === 0) return false;
  for (let i = 0; i < protocol.length; i++) {
    const code = protocol.charCodeAt(i);
    if (
      code < 33 ||
      code > 126 ||
      code === 34 ||
      code === 40 ||
      code === 41 ||
      code === 44 ||
      code === 47 ||
      (code >= 58 && code <= 64) ||
      (code >= 91 && code <= 93) ||
      code === 123 ||
      code === 125
    ) {
      return false;
    }
  }
  return true;
}

function isValidReceiveCloseCode(code) {
  if (code >= 1000 && code < 1015) {
    return code !== 1004 && code !== 1005 && code !== 1006;
  }
  return code >= 3000 && code <= 4999;
}

const WS_TOKEN_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

function clampUnsignedShort(value) {
  const n = Number(value);
  if (Number.isNaN(n) || n <= 0) return 0;
  if (n >= 65535) return 65535;
  return Math.trunc(n);
}

function validateSendClose(code, reason) {
  if (code !== null && code !== 1000 && (code < 3000 || code > 4999)) {
    throw new DOMException("Invalid close status code", "InvalidAccessError");
  }
  if (reason !== null && Buffer.byteLength(reason) > 123) {
    throw new DOMException("Close reason must not exceed 123 bytes", "SyntaxError");
  }
}

function parseWebSocketUrl(rawUrl) {
  let url;
  try {
    url = new URL(String(rawUrl));
  } catch (err) {
    throw new DOMException(err.message, "SyntaxError");
  }
  if (url.protocol === "http:") url.protocol = "ws:";
  else if (url.protocol === "https:") url.protocol = "wss:";
  if (url.protocol !== "ws:" && url.protocol !== "wss:") {
    throw new DOMException("Expected a ws: or wss: URL", "SyntaxError");
  }
  if (url.hash.length > 0 || url.href.endsWith("#")) {
    throw new DOMException("WebSocket URL cannot contain a fragment", "SyntaxError");
  }
  return url;
}

function parseInitArg(protocolsOrOptions) {
  if (protocolsOrOptions === undefined) {
    return { protocols: [], headers: null };
  }
  if (typeof protocolsOrOptions === "string") {
    return { protocols: [protocolsOrOptions], headers: null };
  }
  if (
    protocolsOrOptions !== null &&
    typeof protocolsOrOptions === "object" &&
    typeof protocolsOrOptions[Symbol.iterator] === "function"
  ) {
    return { protocols: Array.from(protocolsOrOptions, String), headers: null };
  }
  if (protocolsOrOptions !== null && typeof protocolsOrOptions === "object") {
    let protocols = protocolsOrOptions.protocols ?? [];
    if (typeof protocols === "string") protocols = [protocols];
    else protocols = Array.from(protocols, String);
    return { protocols, headers: protocolsOrOptions.headers ?? null };
  }
  throw new TypeError("WebSocket constructor: invalid protocols or options argument");
}

function encodeClientFrame(opcode, payload, fin = true) {
  const len = payload.length;
  let headerLen = 6;
  if (len >= 126 && len <= 65535) headerLen = 8;
  else if (len > 65535) headerLen = 14;

  const frame = Buffer.allocUnsafe(headerLen + len);
  frame[0] = (fin ? 0x80 : 0x00) | (opcode & 0x0f);
  let offset = 2;
  if (len < 126) {
    frame[1] = 0x80 | len;
  } else if (len <= 65535) {
    frame[1] = 0x80 | 126;
    frame.writeUInt16BE(len, 2);
    offset = 4;
  } else {
    frame[1] = 0x80 | 127;
    frame.writeUInt32BE(Math.floor(len / 0x100000000), 2);
    frame.writeUInt32BE(len >>> 0, 6);
    offset = 10;
  }

  const mask = crypto.randomBytes(4);
  frame[offset] = mask[0];
  frame[offset + 1] = mask[1];
  frame[offset + 2] = mask[2];
  frame[offset + 3] = mask[3];
  offset += 4;

  for (let i = 0; i < len; i++) {
    frame[offset + i] = payload[i] ^ mask[i & 3];
  }
  return frame;
}

function toArrayBuffer(buf) {
  if (buf.byteOffset === 0 && buf.byteLength === buf.buffer.byteLength) {
    return buf.buffer;
  }
  const copy = new Uint8Array(buf.byteLength);
  copy.set(buf);
  return copy.buffer;
}

function isIpLiteral(host) {
  return host.startsWith("[") || /^\d{1,3}(\.\d{1,3}){3}$/.test(host);
}

class WebSocket extends EventTarget {
  #url;
  #readyState = CONNECTING;
  #bufferedAmount = 0;
  #protocol = "";
  #extensions = "";
  #binaryType = "blob";
  #socket = null;
  #refed = true;
  #sentClose = false;
  #receivedClose = false;
  #closeCode = 1005;
  #closeReason = "";
  #handshakeDone = false;
  #handshakeBuf = Buffer.alloc(0);
  #frameBuf = Buffer.alloc(0);
  #fragments = [];
  #fragmentBytes = 0;
  #fragmentOpcode = 0;
  #fragmentCompressed = false;
  #deflateEnabled = false;
  #pendingBlobs = 0;
  #sendChain = Promise.resolve();
  #closedEmitted = false;
  #wsKey;
  #protocols;
  #extraHeaders;

  constructor(url, protocols = undefined) {
    if (arguments.length < 1) {
      throw new TypeError("WebSocket constructor: 1 argument required");
    }
    const urlObj = parseWebSocketUrl(url);
    const { protocols: protoList, headers } = parseInitArg(protocols);

    const seen = new Set();
    for (const p of protoList) {
      const lower = p.toLowerCase();
      if (seen.has(lower) || !isValidSubprotocol(p)) {
        throw new DOMException("Invalid Sec-WebSocket-Protocol value", "SyntaxError");
      }
      seen.add(lower);
    }

    super();
    globalThis.__thinpack_uncloneable?.add(this);
    this.#url = urlObj;
    this.#protocols = protoList;
    this.#extraHeaders = headers;
    this.#wsKey = crypto.randomBytes(16).toString("base64");
    this.#connect();
  }

  #assertBrand() {
    if (!(#url in this)) throw new TypeError("Illegal invocation");
  }

  get readyState() { this.#assertBrand(); return this.#readyState; }
  get bufferedAmount() { this.#assertBrand(); return this.#bufferedAmount; }
  get url() { this.#assertBrand(); return this.#url.href; }
  get extensions() { this.#assertBrand(); return this.#extensions; }
  get protocol() { this.#assertBrand(); return this.#protocol; }
  get binaryType() { this.#assertBrand(); return this.#binaryType; }
  set binaryType(value) {
    this.#assertBrand();
    if (value === "blob" || value === "arraybuffer") {
      this.#binaryType = value;
    }
  }

  [kRef]() {
    this.#refed = true;
    this.#socket?.ref?.();
  }

  [kUnref]() {
    this.#refed = false;
    this.#socket?.unref?.();
  }

  send(data) {
    this.#assertBrand();
    if (arguments.length < 1) {
      throw new TypeError("WebSocket.send: 1 argument required");
    }
    if (this.#readyState === CONNECTING) {
      throw new DOMException("WebSocket is still in CONNECTING state.", "InvalidStateError");
    }
    if (this.#readyState !== OPEN) return;

    if (typeof data === "string") {
      const bytes = Buffer.from(data, "utf8");
      this.#enqueueSend(OP_TEXT, bytes);
    } else if (data instanceof ArrayBuffer) {
      const bytes = Buffer.from(new Uint8Array(data.slice(0)));
      this.#enqueueSend(OP_BINARY, bytes);
    } else if (ArrayBuffer.isView(data)) {
      const bytes = Buffer.from(data.buffer, data.byteOffset, data.byteLength);
      this.#enqueueSend(OP_BINARY, Buffer.from(bytes));
    } else if (data instanceof Blob) {
      const size = data.size;
      this.#bufferedAmount += size;
      this.#pendingBlobs += 1;
      this.#sendChain = this.#sendChain
        .then(async () => {
          const bytes = Buffer.from(await data.bytes());
          this.#bufferedAmount = Math.max(0, this.#bufferedAmount - size);
          if (!this.#sentClose && this.#readyState !== CLOSED && this.#socket && !this.#socket.destroyed) {
            this.#socket.write(encodeClientFrame(OP_BINARY, bytes));
          }
        })
        .catch(() => {
          this.#bufferedAmount = Math.max(0, this.#bufferedAmount - size);
        })
        .finally(() => {
          this.#pendingBlobs -= 1;
        });
    } else {
      const bytes = Buffer.from(String(data), "utf8");
      this.#enqueueSend(OP_TEXT, bytes);
    }
  }

  #enqueueSend(opcode, bytes) {
    if (this.#pendingBlobs === 0) {
      if (this.#readyState === OPEN && this.#socket && !this.#socket.destroyed) {
        this.#socket.write(encodeClientFrame(opcode, bytes));
      }
      return;
    }
    const size = bytes.length;
    this.#bufferedAmount += size;
    this.#sendChain = this.#sendChain.then(() => {
      this.#bufferedAmount = Math.max(0, this.#bufferedAmount - size);
      if (!this.#sentClose && this.#readyState !== CLOSED && this.#socket && !this.#socket.destroyed) {
        this.#socket.write(encodeClientFrame(opcode, bytes));
      }
    });
  }

  close(code = undefined, reason = undefined) {
    this.#assertBrand();
    const numCode = code === undefined ? null : clampUnsignedShort(code);
    const strReason = reason === undefined ? "" : String(reason);
    validateSendClose(numCode, strReason);

    if (this.#readyState === CLOSED || this.#readyState === CLOSING) return;
    if (this.#readyState === CONNECTING) {
      this.#readyState = CLOSING;
      this.#socket?.destroy();
      return;
    }
    if (this.#pendingBlobs > 0) {
      this.#readyState = CLOSING;
      this.#sendChain = this.#sendChain.then(() => {
        this.#sendCloseFrame(numCode, strReason);
      });
      return;
    }
    this.#sendCloseFrame(numCode, strReason);
  }

  #sendCloseFrame(code, reason) {
    if (this.#sentClose) return;
    this.#sentClose = true;
    this.#readyState = CLOSING;
    let payload;
    if (code === null && (!reason || reason.length === 0)) {
      payload = Buffer.alloc(0);
    } else {
      const effectiveCode = code ?? 1000;
      const reasonBuf = Buffer.from(reason || "", "utf8");
      payload = Buffer.allocUnsafe(2 + reasonBuf.length);
      payload.writeUInt16BE(effectiveCode, 0);
      reasonBuf.copy(payload, 2);
    }
    if (this.#socket && !this.#socket.destroyed) {
      this.#socket.write(encodeClientFrame(OP_CLOSE, payload));
    }
  }

  #connect() {
    const url = this.#url;
    const secure = url.protocol === "wss:";
    const bareHost = url.hostname.replace(/^\[|\]$/g, "");
    const port = url.port ? Number(url.port) : secure ? 443 : 80;

    let socket;
    try {
      if (secure) {
        const opts = { host: bareHost, port, ALPNProtocols: ["http/1.1"] };
        if (!isIpLiteral(url.hostname)) opts.servername = bareHost;
        socket = tls.connect(opts);
      } else {
        socket = net.connect({ host: bareHost, port });
      }
    } catch (err) {
      queueMicrotask(() => this.#failConnection(err));
      return;
    }

    this.#socket = socket;
    if (!this.#refed) socket.unref?.();
    socket.setNoDelay?.(true);

    const onReady = () => {
      if (this.#readyState !== CONNECTING) {
        socket.destroy();
        return;
      }
      const target = (url.pathname || "/") + url.search;
      const defaultPort = secure ? "443" : "80";
      const hostHeader =
        url.port && url.port !== defaultPort ? `${url.hostname}:${url.port}` : url.hostname;
      let req =
        `GET ${target} HTTP/1.1\r\n` +
        `Host: ${hostHeader}\r\n` +
        `Upgrade: websocket\r\n` +
        `Connection: Upgrade\r\n` +
        `Sec-WebSocket-Key: ${this.#wsKey}\r\n` +
        `Sec-WebSocket-Version: 13\r\n`;
      if (this.#protocols.length > 0) {
        req += `Sec-WebSocket-Protocol: ${this.#protocols.join(", ")}\r\n`;
      }
      if (hasBuiltin("node:zlib")) {
        req += `Sec-WebSocket-Extensions: permessage-deflate; server_no_context_takeover; client_max_window_bits\r\n`;
      }
      if (url.username || url.password) {
        const auth = Buffer.from(
          `${decodeURIComponent(url.username)}:${decodeURIComponent(url.password)}`,
        ).toString("base64");
        req += `Authorization: Basic ${auth}\r\n`;
      }
      if (this.#extraHeaders) {
        const entries =
          typeof this.#extraHeaders[Symbol.iterator] === "function"
            ? Array.from(this.#extraHeaders)
            : Object.entries(this.#extraHeaders);
        for (const [k, v] of entries) {
          const name = String(k);
          const val = String(v);
          if (!WS_TOKEN_RE.test(name) || /[\r\n\0]/.test(val)) continue;
          req += `${name}: ${val}\r\n`;
        }
      }
      req += "\r\n";
      socket.write(req);
    };

    socket.once(secure ? "secureConnect" : "connect", onReady);
    socket.on("data", (chunk) => this.#onData(chunk));
    socket.on("error", (err) => this.#failConnection(err));
    socket.on("close", () => this.#onSocketClose());
  }

  #onData(chunk) {
    if (!this.#handshakeDone) {
      this.#handshakeBuf =
        this.#handshakeBuf.length === 0 ? chunk : Buffer.concat([this.#handshakeBuf, chunk]);
      const headEnd = this.#handshakeBuf.indexOf("\r\n\r\n");
      if (headEnd === -1) {
        if (this.#handshakeBuf.length > 64 * 1024) {
          this.#failConnection(new Error("WebSocket handshake headers too large"));
        }
        return;
      }
      const headText = this.#handshakeBuf.subarray(0, headEnd).toString("latin1");
      const remainder = this.#handshakeBuf.subarray(headEnd + 4);
      this.#handshakeBuf = Buffer.alloc(0);

      if (!this.#verifyHandshake(headText)) {
        this.#failConnection(new Error("WebSocket opening handshake failed"));
        return;
      }

      this.#handshakeDone = true;
      this.#readyState = OPEN;
      this.dispatchEvent(new Event("open"));
      if (remainder.length > 0 && this.#readyState !== CLOSED) {
        this.#consumeFrames(remainder);
      }
      return;
    }

    this.#consumeFrames(chunk);
  }

  #verifyHandshake(headText) {
    const lines = headText.split("\r\n");
    for (let i = 0; i < lines.length; i++) {
      if (lines[i].includes("\n") || lines[i].includes("\r")) return false;
    }
    const statusLine = lines[0] ?? "";
    const statusMatch = /^HTTP\/1\.1\s+(\d{3})\b/.exec(statusLine);
    if (!statusMatch || Number(statusMatch[1]) !== 101) return false;

    const headers = new Map();
    for (let i = 1; i < lines.length; i++) {
      const colon = lines[i].indexOf(":");
      if (colon === -1) continue;
      const name = lines[i].slice(0, colon).trim().toLowerCase();
      const val = lines[i].slice(colon + 1).trim();
      const prev = headers.get(name);
      headers.set(name, prev === undefined ? val : `${prev}, ${val}`);
    }

    if ((headers.get("upgrade") ?? "").toLowerCase() !== "websocket") return false;
    const conn = (headers.get("connection") ?? "").toLowerCase();
    if (!conn.split(",").some((t) => t.trim() === "upgrade")) return false;

    const expectedAccept = crypto.hash("sha1", this.#wsKey + WS_GUID, "base64");
    if (headers.get("sec-websocket-accept") !== expectedAccept) return false;

    const respProtocol = headers.get("sec-websocket-protocol");
    if (this.#protocols.length > 0) {
      if (!respProtocol || !this.#protocols.includes(respProtocol)) return false;
      this.#protocol = respProtocol;
    } else if (respProtocol) {
      return false;
    }

    const respExt = headers.get("sec-websocket-extensions");
    if (respExt) {
      const params = respExt
        .split(";")
        .map((part) => part.split("=", 1)[0].trim().toLowerCase())
        .filter(Boolean);
      // Stateless inflateRawSync requires server_no_context_takeover per RFC 7692 §7.1.1.1.
      if (
        params[0] !== "permessage-deflate" ||
        !params.includes("server_no_context_takeover") ||
        !hasBuiltin("node:zlib")
      ) {
        return false;
      }
      this.#deflateEnabled = true;
      this.#extensions = respExt;
    }
    return true;
  }

  #consumeFrames(chunk) {
    this.#frameBuf =
      this.#frameBuf.length === 0 ? chunk : Buffer.concat([this.#frameBuf, chunk]);

    while (this.#frameBuf.length >= 2 && this.#readyState !== CLOSED) {
      const b0 = this.#frameBuf[0];
      const b1 = this.#frameBuf[1];
      const fin = (b0 & 0x80) !== 0;
      const rsv1 = (b0 & 0x40) !== 0;
      const rsv23 = (b0 & 0x30) !== 0;
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      let length = b1 & 0x7f;
      let offset = 2;

      if (rsv23 || (rsv1 && !this.#deflateEnabled) || masked) {
        this.#protocolError(1002, "Protocol error");
        return;
      }

      if (length === 126) {
        if (this.#frameBuf.length < 4) return;
        length = this.#frameBuf.readUInt16BE(2);
        offset = 4;
      } else if (length === 127) {
        if (this.#frameBuf.length < 10) return;
        const hi = this.#frameBuf.readUInt32BE(2);
        const lo = this.#frameBuf.readUInt32BE(6);
        if ((hi & 0x80000000) !== 0) {
          this.#protocolError(1002, "Invalid 64-bit payload length");
          return;
        }
        length = hi * 0x100000000 + lo;
        offset = 10;
      }

      if (length > MAX_PAYLOAD_SIZE) {
        this.#protocolError(1009, "Message too big");
        return;
      }
      if (this.#frameBuf.length < offset + length) return;

      const payload = this.#frameBuf.subarray(offset, offset + length);
      this.#frameBuf = this.#frameBuf.subarray(offset + length);

      if (!this.#handleFrame(fin, rsv1, opcode, Buffer.from(payload))) return;
    }
  }

  #handleFrame(fin, rsv1, opcode, payload) {
    const isControl = opcode >= 0x8;
    if (isControl) {
      if (!fin || payload.length > 125 || rsv1) {
        this.#protocolError(1002, "Invalid control frame");
        return false;
      }
      if (opcode === OP_CLOSE) {
        this.#handleCloseFrame(payload);
        return false;
      }
      if (opcode === OP_PING) {
        if (this.#readyState === OPEN && this.#socket && !this.#socket.destroyed) {
          this.#socket.write(encodeClientFrame(OP_PONG, payload));
        }
        return true;
      }
      if (opcode === OP_PONG) return true;
      this.#protocolError(1002, "Unknown control opcode");
      return false;
    }

    if (opcode === OP_TEXT || opcode === OP_BINARY) {
      if (this.#fragmentOpcode !== 0) {
        this.#protocolError(1002, "Unexpected data frame during fragmentation");
        return false;
      }
      if (fin) {
        return this.#deliverMessage(opcode, payload, rsv1);
      }
      this.#fragmentOpcode = opcode;
      this.#fragmentCompressed = rsv1;
      this.#fragments = [payload];
      this.#fragmentBytes = payload.length;
      return true;
    }

    if (opcode === OP_CONT) {
      if (this.#fragmentOpcode === 0 || rsv1) {
        this.#protocolError(1002, "Unexpected continuation frame");
        return false;
      }
      this.#fragmentBytes += payload.length;
      if (this.#fragmentBytes > MAX_PAYLOAD_SIZE) {
        this.#protocolError(1009, "Message too big");
        return false;
      }
      this.#fragments.push(payload);
      if (!fin) return true;
      const msgOpcode = this.#fragmentOpcode;
      const compressed = this.#fragmentCompressed;
      const combined = Buffer.concat(this.#fragments);
      this.#fragmentOpcode = 0;
      this.#fragmentCompressed = false;
      this.#fragments = [];
      this.#fragmentBytes = 0;
      return this.#deliverMessage(msgOpcode, combined, compressed);
    }

    this.#protocolError(1002, "Unknown data opcode");
    return false;
  }

  #deliverMessage(opcode, data, compressed) {
    if (this.#readyState !== OPEN) return false;
    let payload = data;
    if (compressed) {
      try {
        const zlib = require("node:zlib");
        payload = zlib.inflateRawSync(Buffer.concat([data, DEFLATE_TRAILER]), {
          maxOutputLength: MAX_PAYLOAD_SIZE,
        });
      } catch {
        this.#protocolError(1007, "Failed to inflate compressed message");
        return false;
      }
    }

    let messageData;
    if (opcode === OP_TEXT) {
      if (!isUtf8(payload)) {
        this.#protocolError(1007, "Received invalid UTF-8 in text frame.");
        return false;
      }
      messageData = payload.toString("utf8");
    } else if (this.#binaryType === "blob") {
      messageData = new Blob([payload]);
    } else {
      messageData = toArrayBuffer(payload);
    }

    this.dispatchEvent(
      createFastMessageEvent("message", {
        origin: this.#url.origin,
        data: messageData,
      }),
    );
    return true;
  }

  #handleCloseFrame(payload) {
    let code = 1005;
    let reason = "";
    if (payload.length === 1) {
      this.#protocolError(1002, "Invalid close frame payload");
      return;
    }
    if (payload.length >= 2) {
      code = payload.readUInt16BE(0);
      if (!isValidReceiveCloseCode(code)) {
        this.#protocolError(1002, "Invalid close code");
        return;
      }
      const reasonBytes = payload.subarray(2);
      if (!isUtf8(reasonBytes)) {
        this.#protocolError(1007, "Invalid UTF-8 in close reason");
        return;
      }
      reason = reasonBytes.toString("utf8");
    }
    this.#receivedClose = true;
    this.#closeCode = code;
    this.#closeReason = reason;
    if (!this.#sentClose) {
      this.#sendCloseFrame(code === 1005 ? null : code, reason);
    }
    this.#socket?.end();
  }

  #protocolError(code, reason) {
    if (this.#readyState === OPEN) {
      this.#sendCloseFrame(code, reason);
    }
    this.#closeCode = 1006;
    this.#closeReason = reason;
    this.#receivedClose = false;
    this.#socket?.destroy();
  }

  #failConnection(err) {
    if (this.#closedEmitted) return;
    this.#receivedClose = false;
    this.#closeCode = 1006;
    this.#closeReason = err?.message ?? "";
    if (this.#socket && !this.#socket.destroyed) {
      this.#socket.destroy();
    } else {
      this.#onSocketClose();
    }
  }

  #onSocketClose() {
    if (this.#closedEmitted) return;
    this.#closedEmitted = true;
    const wasClean = this.#sentClose && this.#receivedClose;
    const code = this.#receivedClose ? this.#closeCode : 1006;
    const reason = this.#receivedClose ? this.#closeReason : "";
    this.#readyState = CLOSED;

    if (!this.#receivedClose) {
      this.dispatchEvent(
        new ErrorEvent("error", {
          message: this.#closeReason || "WebSocket connection failed",
          error: new TypeError(this.#closeReason || "WebSocket connection failed"),
        }),
      );
    }
    this.dispatchEvent(new CloseEvent("close", { wasClean, code, reason }));
  }
}

const constantDescriptor = (value) => ({
  value,
  writable: false,
  enumerable: true,
  configurable: false,
});

Object.defineProperties(WebSocket, {
  CONNECTING: constantDescriptor(CONNECTING),
  OPEN: constantDescriptor(OPEN),
  CLOSING: constantDescriptor(CLOSING),
  CLOSED: constantDescriptor(CLOSED),
});

Object.defineProperties(WebSocket.prototype, {
  CONNECTING: constantDescriptor(CONNECTING),
  OPEN: constantDescriptor(OPEN),
  CLOSING: constantDescriptor(CLOSING),
  CLOSED: constantDescriptor(CLOSED),
  url: { enumerable: true },
  readyState: { enumerable: true },
  bufferedAmount: { enumerable: true },
  binaryType: { enumerable: true },
  extensions: { enumerable: true },
  protocol: { enumerable: true },
  send: { enumerable: true },
  close: { enumerable: true },
  [Symbol.toStringTag]: {
    value: "WebSocket",
    writable: false,
    enumerable: false,
    configurable: true,
  },
});

defineEventHandler(WebSocket.prototype, "open");
defineEventHandler(WebSocket.prototype, "message");
defineEventHandler(WebSocket.prototype, "error");
defineEventHandler(WebSocket.prototype, "close");

module.exports = { WebSocket };
