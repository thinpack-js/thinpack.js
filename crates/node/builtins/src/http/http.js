(() => {
  const net = require("node:net");
  const { EventEmitter } = require("node:events");
  const { Duplex, Readable, Writable } = require("node:stream");
  const { codes } = require("node:thinpack/internal/errors");
  const {
    Parser,
    ParseError,
    REQUEST,
    RESPONSE,
    decodeLatin1,
    checkIsHttpToken,
    checkInvalidHeaderChar,
  } = require("node:thinpack/internal/llhttp");
  const {
    validateInteger,
    validateNumber,
    validateObject,
    validateOneOf,
  } = require("node:thinpack/internal/validators");

  // Node treats non-finite or negative timeout properties as disabled rather than
  // letting them poison a deadline calculation.
  const timeoutValue = (value) =>
    Number.isFinite(value) && value >= 0 ? value : 0;

  let dateSecond;
  let dateLine;
  const date = () => {
    const now = Date.now();
    const second = Math.floor(now / 1000);
    if (second !== dateSecond) {
      dateSecond = second;
      dateLine = `Date: ${new Date(now).toUTCString()}\r\n`;
    }
    return dateLine;
  };

  const STATUS_CODES = {
    100: "Continue", 101: "Switching Protocols", 102: "Processing",
    103: "Early Hints", 200: "OK", 201: "Created", 202: "Accepted",
    203: "Non-Authoritative Information", 204: "No Content",
    205: "Reset Content", 206: "Partial Content", 207: "Multi-Status",
    208: "Already Reported", 226: "IM Used", 300: "Multiple Choices",
    301: "Moved Permanently", 302: "Found", 303: "See Other",
    304: "Not Modified", 305: "Use Proxy", 307: "Temporary Redirect",
    308: "Permanent Redirect", 400: "Bad Request", 401: "Unauthorized",
    402: "Payment Required", 403: "Forbidden", 404: "Not Found",
    405: "Method Not Allowed", 406: "Not Acceptable",
    407: "Proxy Authentication Required", 408: "Request Timeout",
    409: "Conflict", 410: "Gone", 411: "Length Required",
    412: "Precondition Failed", 413: "Payload Too Large",
    414: "URI Too Long", 415: "Unsupported Media Type",
    416: "Range Not Satisfiable", 417: "Expectation Failed",
    418: "I'm a Teapot", 421: "Misdirected Request",
    422: "Unprocessable Entity", 423: "Locked", 424: "Failed Dependency",
    425: "Too Early", 426: "Upgrade Required", 428: "Precondition Required",
    429: "Too Many Requests", 431: "Request Header Fields Too Large",
    451: "Unavailable For Legal Reasons", 500: "Internal Server Error",
    501: "Not Implemented", 502: "Bad Gateway", 503: "Service Unavailable",
    504: "Gateway Timeout", 505: "HTTP Version Not Supported",
    506: "Variant Also Negotiates", 507: "Insufficient Storage",
    508: "Loop Detected", 509: "Bandwidth Limit Exceeded",
    510: "Not Extended", 511: "Network Authentication Required",
  };

  const STATUS_LINES = [];
  for (const code of Object.keys(STATUS_CODES)) {
    STATUS_LINES[code] = `HTTP/1.1 ${code} ${STATUS_CODES[code]}\r\n`;
  }

  const METHODS = [
    "ACL", "BIND", "CHECKOUT", "CONNECT", "COPY", "DELETE", "GET", "HEAD",
    "LINK", "LOCK", "M-SEARCH", "MERGE", "MKACTIVITY", "MKCALENDAR", "MKCOL",
    "MOVE", "NOTIFY", "OPTIONS", "PATCH", "POST", "PROPFIND", "PROPPATCH",
    "PURGE", "PUT", "REBIND", "REPORT", "SEARCH", "SOURCE", "SUBSCRIBE",
    "TRACE", "UNBIND", "UNLINK", "UNLOCK", "UNSUBSCRIBE",
  ];

  // Node accepts only primitive strings as header names. Values are converted to
  // strings by the HTTP serializer, so validation runs the strict/relaxed
  // character check over their string form.
  const isValidHeaderName = (name) =>
    typeof name === "string" && checkIsHttpToken(name);

  const validateHeaderName = (name, label) => {
    if (!isValidHeaderName(name)) {
      throw new codes.ERR_INVALID_HTTP_TOKEN(label || "Header name", name);
    }
  };

  const isValidHeaderValue = (value, options) => {
    let lenient = false;
    if (options !== undefined) {
      validateObject(options, "options");
      const { httpValidation } = options;
      if (httpValidation === "relaxed") {
        lenient = true;
      } else if (httpValidation !== undefined && httpValidation !== "strict") {
        validateOneOf(httpValidation, "options.httpValidation", ["strict", "relaxed"]);
      }
    }
    if (value === undefined || typeof value === "symbol") return false;
    return !checkInvalidHeaderChar(value, lenient);
  };

  const validateHeaderValue = (name, value, lenient) => {
    if (value === undefined) {
      throw new codes.ERR_HTTP_INVALID_HEADER_VALUE(value, name);
    }
    if (checkInvalidHeaderChar(value, lenient)) {
      throw new codes.ERR_INVALID_CHAR("header content", name);
    }
  };

  // RFC 6455 masking helpers exposed by Node's http module. Views of any type
  // (Buffer, TypedArray, DataView) are treated as raw bytes.
  const maskKeyToUint32 = (key) => {
    if (!ArrayBuffer.isView(key)) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "mask",
        ["Buffer", "TypedArray", "DataView"],
        key,
      );
    }
    if (key.byteLength !== 4) {
      throw new codes.ERR_INVALID_ARG_VALUE("mask", key, "must be 4 bytes long");
    }
    const bytes = new Uint8Array(key.buffer, key.byteOffset, 4);
    return (bytes[0] | (bytes[1] << 8) | (bytes[2] << 16) | (bytes[3] << 24)) >>> 0;
  };

  const httpOps = globalThis.__thinpack?.core?.ops;
  const opWebSocketMask = httpOps?.op_http_websocket_mask;
  const opWebSocketUnmask = httpOps?.op_http_websocket_unmask;

  const isSharedBuffer = (buffer) =>
    typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;

  const asUint8Array = (view) =>
    view instanceof Uint8Array
      ? view
      : new Uint8Array(view.buffer, view.byteOffset, view.byteLength);

  const maskBytes = (source, output, offset, length, maskValue) => {
    if (length === 0) return;
    if (!isSharedBuffer(source.buffer) && !isSharedBuffer(output.buffer)) {
      if (source.buffer === output.buffer) {
        if (source.byteOffset === output.byteOffset + offset && opWebSocketUnmask !== undefined) {
          const view = new Uint8Array(output.buffer, output.byteOffset + offset, length);
          opWebSocketUnmask(view, maskValue);
          return;
        }
      } else if (opWebSocketMask !== undefined) {
        opWebSocketMask(asUint8Array(source), asUint8Array(output), offset, length, maskValue);
        return;
      }
    }
    const sourceBytes = asUint8Array(source);
    const outputBytes = asUint8Array(output);
    for (let index = 0; index < length; index += 1) {
      outputBytes[offset + index] = sourceBytes[index] ^ ((maskValue >>> ((index & 3) << 3)) & 0xff);
    }
  };

  const websocketMask = (source, key, output, offset, length) => {
    if (!ArrayBuffer.isView(source)) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "source",
        ["Buffer", "TypedArray", "DataView"],
        source,
      );
    }
    const maskValue = maskKeyToUint32(key);
    if (!ArrayBuffer.isView(output)) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "output",
        ["Buffer", "TypedArray", "DataView"],
        output,
      );
    }
    const outputLength = output.byteLength;
    validateInteger(offset, "offset", 0, outputLength);
    validateInteger(length, "length", 0, source.byteLength);
    if (length > outputLength - offset) {
      throw new codes.ERR_OUT_OF_RANGE("length", `<= ${outputLength - offset}`, length);
    }
    maskBytes(source, output, offset, length, maskValue);
  };

  const websocketUnmask = (buffer, key) => {
    if (!ArrayBuffer.isView(buffer)) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "buffer",
        ["Buffer", "TypedArray", "DataView"],
        buffer,
      );
    }
    const maskValue = maskKeyToUint32(key);
    maskBytes(buffer, buffer, 0, buffer.byteLength, maskValue);
  };

  const setMaxIdleHTTPParsers = (max) => {
    validateInteger(max, "max", 1);
  };

  // The parser hands a head back as pieces: a header name or value may arrive in
  // several callbacks. Client and server read the head through this.
  class Head {
    constructor() {
      this.headers = {};
      this.rawHeaders = [];
      this.name = "";
      this.value = null;
    }

    reset() {
      this.headers = {};
      this.rawHeaders = [];
      this.name = "";
      this.value = null;
    }

    onField(piece) {
      if (this.value !== null) this.commit();
      const text = decodeLatin1(piece, 0, piece.length);
      this.name = this.name === "" ? text : this.name + text;
    }

    onValue(piece) {
      const text = decodeLatin1(piece, 0, piece.length);
      this.value = this.value === null ? text : this.value + text;
    }

    onPair(source, nameStart, nameEnd, valStart, valEnd) {
      const name = decodeLatin1(source, nameStart, nameEnd).toLowerCase();
      const value = decodeLatin1(source, valStart, valEnd);
      this.rawHeaders.push(name, value);
      const headers = this.headers;
      const existing = headers[name];
      if (name === "set-cookie") {
        if (existing === undefined) headers[name] = [value];
        else existing.push(value);
      } else {
        headers[name] = existing === undefined ? value : existing + ", " + value;
      }
    }

    // Flushes the pair that is still open when the head ends.
    end() {
      if (this.name !== "") this.commit();
    }

    commit() {
      const name = this.name.toLowerCase();
      const value = this.value ?? "";
      const rawHeaders = this.rawHeaders;
      rawHeaders.push(name, value);
      const headers = this.headers;
      const existing = headers[name];
      if (name === "set-cookie") {
        if (existing === undefined) headers[name] = [value];
        else existing.push(value);
      } else {
        headers[name] = existing === undefined ? value : existing + ", " + value;
      }
      this.name = "";
      this.value = null;
    }
  }

  const addTrailer = (message, source, ns, ne, vs, ve) => {
    if (message === null) return;
    const rawName = decodeLatin1(source, ns, ne);
    const name = rawName.toLowerCase();
    const value = decodeLatin1(source, vs, ve);
    message.rawTrailers.push(rawName, value);
    if (name === "__proto__") return;
    const trailers = message.trailers;
    if (Object.hasOwn(trailers, name)) {
      trailers[name] = trailers[name] + ", " + value;
    } else {
      trailers[name] = value;
    }
  };

  class IncomingMessage extends Readable {
    constructor(socket, method, url, httpVersion, headers, rawHeaders) {
      super();
      this.socket = socket;
      this.connection = socket;
      this.method = method;
      this.url = url;
      this.httpVersion = httpVersion;
      this.headers = headers;
      this.rawHeaders = rawHeaders ?? [];
      this.trailers = {};
      this.rawTrailers = [];
      this.complete = false;
      this.aborted = false;
      this.res = null;
    }

    _read() {}

    _destroy(error, callback) {
      if (!this.readableEnded || !this.complete) {
        this.aborted = true;
        this.emit("aborted");
      }
      if (this.aborted && this.socket !== null && !this.socket.destroyed) {
        this.socket.destroy(error);
      }
      // Node only emits the error when a listener is attached.
      if (error && this.listenerCount("error") === 0) callback();
      else callback(error);
    }

    setTimeout(milliseconds, callback) {
      if (callback) this.on("timeout", callback);
      this.socket.setTimeout?.(milliseconds);
      return this;
    }
  }

  const kHeaders = Symbol("headers");
  const kChunked = Symbol("chunked");
  const kFinalChunk = Symbol("finalChunk");

  const headersSent = (action) => {
    const error = new Error(`Cannot ${action} headers after they are sent to the client`);
    error.code = "ERR_HTTP_HEADERS_SENT";
    return error;
  };

  // Response bodies are commonly short ASCII strings. Encoding those directly into
  // a Buffer avoids the generic Buffer.from string path (encoding lookup, size probe,
  // and write op) on every single end()/write() call. Longer or non-ASCII strings
  // keep the stream's normal conversion.
  const FastBuffer = Buffer[Symbol.species];
  const encodeAscii = (text, encoding) => {
    if (typeof encoding === "function") encoding = undefined;
    if (encoding !== undefined && encoding !== null && encoding !== "" &&
        encoding !== "utf8" && encoding !== "utf-8" &&
        encoding !== "latin1" && encoding !== "binary" && encoding !== "ascii") {
      return null;
    }
    const length = text.length;
    const bytes = new FastBuffer(length);
    for (let index = 0; index < length; index += 1) {
      const code = text.charCodeAt(index);
      if (code > 127) return null;
      bytes[index] = code;
    }
    return bytes;
  };

  // Node's OutgoingMessage and ServerResponse are function constructors:
  // injectors inherit from them with util.inherits() and call
  // `http.ServerResponse.call(this, req)`.
  function OutgoingMessage(options) {
    Writable.call(this, options);
    this.socket = null;
    this.outputData = [];
    this.outputSize = 0;
    this._last = false;
    this.chunkedEncoding = false;
    this.shouldKeepAlive = true;
    this.maxRequestsOnConnectionReached = false;
    this._defaultKeepAlive = true;
    this.useChunkedEncodingByDefault = true;
    this.sendDate = false;
    this._removedConnection = false;
    this._removedContLen = false;
    this._removedTE = false;
    this.strictContentLength = false;
    this._contentLength = null;
    this._hasBody = true;
    this._trailer = "";
    this.finished = false;
    this._header = null;
    this._headerSent = false;
    this._closed = false;
    this._keepAliveTimeout = 0;
    this[kHeaders] = null;
  }

  Object.setPrototypeOf(OutgoingMessage.prototype, Writable.prototype);
  Object.setPrototypeOf(OutgoingMessage, Writable);

  Object.defineProperty(OutgoingMessage.prototype, "connection", {
    get() {
      return this.socket;
    },
    set(socket) {
      this.socket = socket;
    },
  });

  Object.defineProperty(OutgoingMessage.prototype, "headersSent", {
    get() {
      return this._header !== null;
    },
    enumerable: true,
    configurable: true,
  });

  OutgoingMessage.prototype.setHeader = function setHeader(name, value) {
    if (this._header !== null) throw headersSent("set");
    const key = String(name).toLowerCase();
    if (key === "content-length") this._removedContLen = false;
    let headers = this[kHeaders];
    if (headers === null) {
      headers = new Map();
      this[kHeaders] = headers;
    }
    headers.set(key, value);
    return this;
  };

  OutgoingMessage.prototype.getHeader = function getHeader(name) {
    return this[kHeaders]?.get(String(name).toLowerCase());
  };

  OutgoingMessage.prototype.getHeaders = function getHeaders() {
    const headers = this[kHeaders];
    const result = Object.create(null);
    if (headers !== null) {
      for (const [key, value] of headers) result[key] = value;
    }
    return result;
  };

  OutgoingMessage.prototype.getHeaderNames = function getHeaderNames() {
    const headers = this[kHeaders];
    return headers === null ? [] : Array.from(headers.keys());
  };

  OutgoingMessage.prototype.getRawHeaderNames = function getRawHeaderNames() {
    return this.getHeaderNames();
  };

  OutgoingMessage.prototype.hasHeader = function hasHeader(name) {
    const headers = this[kHeaders];
    return headers !== null && headers.has(String(name).toLowerCase());
  };

  OutgoingMessage.prototype.removeHeader = function removeHeader(name) {
    if (this._header !== null) throw headersSent("remove");
    const key = String(name).toLowerCase();
    if (key === "content-length") this._removedContLen = true;
    this[kHeaders]?.delete(key);
  };

  OutgoingMessage.prototype.destroy = function destroy(error) {
    return Writable.prototype.destroy.call(this, error);
  };

  function ServerResponse(req) {
    OutgoingMessage.call(this);
    this.req = req;
    this.statusCode = 200;
    this.statusMessage = undefined;
    this.sendDate = true;
    // A standalone response is keep-alive until the server applies the request's
    // connection policy.
    this._keepAlive = true;
    this._hasBody = req?.method !== "HEAD";
    this[kChunked] = false;
  }

  Object.setPrototypeOf(ServerResponse.prototype, OutgoingMessage.prototype);
  Object.setPrototypeOf(ServerResponse, OutgoingMessage);

  ServerResponse.prototype.setTimeout = function setTimeout(milliseconds, callback) {
    if (callback) this.on("timeout", callback);
    if (this.socket === null) {
      this.once("socket", (socket) => socket.setTimeout(milliseconds));
    } else {
      this.socket.setTimeout(milliseconds);
    }
    return this;
  };

  ServerResponse.prototype.destroy = function destroy(error) {
    // Writable's autoDestroy calls destroy() after 'finish', by which point a
    // real server response has already detached from its keep-alive socket.
    if (!this.writableFinished && this.socket !== null) this.socket.destroy(error);
    // Node's OutgoingMessage records the error without emitting it on the
    // response; the socket carries the error instead.
    if (error !== undefined && error !== null) {
      const state = this._writableState;
      if (state && !state.errored) state.errored = error;
    }
    return Writable.prototype.destroy.call(this);
  };

  ServerResponse.prototype.writeHead = function writeHead(statusCode, statusMessage, headers) {
    if (this._header !== null) throw headersSent("write");
    this.statusCode = statusCode;
    if (typeof statusMessage === "string") {
      this.statusMessage = statusMessage;
    } else if (statusMessage !== undefined) {
      headers = statusMessage;
    }
    if (headers) {
      if (Array.isArray(headers)) {
        const seen = new Set();
        const addHeader = (name, value) => {
          const key = String(name).toLowerCase();
          if (!seen.has(key)) {
            seen.add(key);
            this.setHeader(name, Array.isArray(value) ? value.slice() : value);
            return;
          }
          const prev = this.getHeader(name);
          const next = Array.isArray(prev) ? prev : [prev];
          if (Array.isArray(value)) next.push(...value);
          else next.push(value);
          this.setHeader(name, next);
        };
        if (headers.length > 0 && Array.isArray(headers[0])) {
          for (const [name, value] of headers) {
            addHeader(name, value);
          }
        } else {
          if (headers.length % 2 !== 0) {
            throw new codes.ERR_INVALID_ARG_VALUE("headers", headers);
          }
          for (let i = 0; i < headers.length; i += 2) {
            addHeader(headers[i], headers[i + 1]);
          }
        }
      } else {
        const entries = typeof headers[Symbol.iterator] === "function"
          ? headers
          : Object.entries(headers);
        for (const [name, value] of entries) {
          this.setHeader(name, value);
        }
      }
    }
    this.statusMessage ??= STATUS_CODES[this.statusCode] ?? "Unknown";
    this._storeHeader();
    return this;
  };

  ServerResponse.prototype._storeHeader = function _storeHeader(finalLength) {
    const headers = this[kHeaders];
    const statusCode = this.statusCode;
    const statusMessage = this.statusMessage;
    let header;
    if (statusMessage === undefined || statusMessage === null) {
      header = STATUS_LINES[statusCode];
      if (header === undefined) {
        const defaultMessage = STATUS_CODES[statusCode] ?? "Unknown";
        header = `HTTP/1.1 ${statusCode} ${defaultMessage}\r\n`;
      }
    } else {
      const defaultMessage = STATUS_CODES[statusCode] ?? "Unknown";
      header = statusMessage === defaultMessage
        ? (STATUS_LINES[statusCode] ??
          `HTTP/1.1 ${statusCode} ${defaultMessage}\r\n`)
        : `HTTP/1.1 ${statusCode} ${statusMessage}\r\n`;
    }
    let length;
    let connection;
    let transferEncoding;
    let trailer;
    let hasDate = false;
    let hasKeepAlive = false;
    if (headers !== null && headers.size !== 0) {
      for (const entry of headers) {
        const name = entry[0];
        const value = entry[1];
        if (name === "content-length") {
          length = value;
          continue;
        }
        if (name === "transfer-encoding") {
          transferEncoding = value;
          continue;
        }
        if (name === "connection") {
          connection = value;
          continue;
        }
        if (name === "keep-alive") hasKeepAlive = true;
        if (name === "trailer") trailer = value;
        else if (name === "date") hasDate = true;
        if (Array.isArray(value)) {
          for (const item of value) header += name + ": " + item + "\r\n";
        } else {
          header += name + ": " + value + "\r\n";
        }
      }
    }
    if (connection !== undefined) {
      const closing = /(?:^|\W)close(?:$|\W)/i.test(String(connection));
      this._keepAlive = !closing;
      if (!closing) this.shouldKeepAlive = true;
    }
    // An implicit end() has a known body length. This framing is
    // serialization-only: getHeader never reports the inferred length.
    const expectsBody = this._hasBody && statusCode !== 204 && statusCode !== 304 &&
      !(statusCode >= 100 && statusCode < 200);
    const inferredLength = typeof finalLength === "number" &&
      expectsBody &&
      this.req?.httpVersion === "1.1" &&
      length === undefined &&
      !this._removedContLen &&
      transferEncoding === undefined &&
      trailer === undefined;
    this[kChunked] = length === undefined && this._hasBody &&
      this.req?.httpVersion === "1.1" && !inferredLength;

    if (length !== undefined) {
      header += "Content-Length: " + length + "\r\n";
    } else if (inferredLength) {
      header += "Content-Length: " + finalLength + "\r\n";
    } else if (this[kChunked]) {
      header += "Transfer-Encoding: chunked\r\n";
    }
    if (this.sendDate && !hasDate) header += date();
    if (this._keepAlive) {
      if (this.maxRequestsOnConnectionReached) {
        header += "Connection: close\r\n";
      } else {
        header += "Connection: keep-alive\r\n";
        const keepAliveTimeout = timeoutValue(this._keepAliveTimeout);
        if (!hasKeepAlive && connection === undefined && keepAliveTimeout > 0) {
          const max = Math.trunc(Number(this._maxRequestsPerSocket));
          header += `Keep-Alive: timeout=${Math.floor(keepAliveTimeout / 1000)}` +
            (Number.isFinite(max) && max > 0 ? `, max=${max}` : "") + "\r\n";
        }
      }
    } else {
      header += "Connection: close\r\n";
    }
    header += "\r\n";
    this._header = header;
  };

  ServerResponse.prototype._sendHead = function _sendHead(finalLength) {
    if (this._header === null) this._storeHeader(finalLength);
    if (this._headerSent) return;
    this._headerSent = true;
    this.socket.write(this._header);
  };

  // Repeated responses usually carry the same serialized header (Date is cached per
  // second). Remember its UTF-8 bytes so the header does not have to be encoded again
  // for every response; the buffer is immutable and only copied from.
  let cachedHeaderText = "";
  let cachedHeaderBuffer = null;
  const cachedHeaderBytes = (text) => {
    if (text === cachedHeaderText) {
      cachedHeaderBuffer ??= Buffer.from(text);
      return cachedHeaderBuffer;
    }
    cachedHeaderText = text;
    cachedHeaderBuffer = null;
    return null;
  };

  const writeAscii = (target, offset, text) => {
    for (let i = 0; i < text.length; i += 1) {
      target[offset + i] = text.charCodeAt(i);
    }
    return offset + text.length;
  };

  const encodeHead = (head) => {
    if (head.length <= 512) {
      const bytes = Buffer.allocUnsafe(head.length);
      for (let i = 0; i < head.length; i += 1) {
        const code = head.charCodeAt(i);
        if (code >= 0x80) return Buffer.from(head, "utf8");
        bytes[i] = code;
      }
      return bytes;
    }
    return Buffer.from(head, "utf8");
  };

  const CRLF_BUFFER = Buffer.from("\r\n");
  const VECTORED_THRESHOLD = 256;

  const writeHeadAndChunkToSocket = (socket, head, chunk) => {
    const headBuffer = cachedHeaderBytes(head) ?? encodeHead(head);
    if (chunk.byteLength > VECTORED_THRESHOLD && typeof socket._writev === "function") {
      socket.cork();
      try {
        socket.write(headBuffer);
        socket.write(chunk);
      } finally {
        socket.uncork();
      }
      return;
    }
    const payload = Buffer.allocUnsafe(headBuffer.length + chunk.length);
    payload.set(headBuffer, 0);
    payload.set(chunk, headBuffer.length);
    socket.write(payload);
  };

  const writeChunkedToSocket = (socket, head, chunk) => {
    const prefix = `${chunk.length.toString(16)}\r\n`;
    if (chunk.byteLength > VECTORED_THRESHOLD && typeof socket._writev === "function") {
      const prefixBuf = encodeAscii(prefix) ?? Buffer.from(prefix);
      socket.cork();
      try {
        if (head.length > 0) {
          socket.write(cachedHeaderBytes(head) ?? encodeHead(head));
        }
        socket.write(prefixBuf);
        socket.write(chunk);
        socket.write(CRLF_BUFFER);
      } finally {
        socket.uncork();
      }
      return;
    }
    const headBuffer = head.length === 0
      ? null
      : (cachedHeaderBytes(head) ?? encodeHead(head));
    const headLength = headBuffer === null ? 0 : headBuffer.length;
    const total = headLength + prefix.length + chunk.length + 2;
    const payload = Buffer.allocUnsafe(total);
    if (headLength > 0) payload.set(headBuffer, 0);
    let offset = writeAscii(payload, headLength, prefix);
    payload.set(chunk, offset);
    offset += chunk.length;
    payload[offset] = 13;
    payload[offset + 1] = 10;
    socket.write(payload);
  };

  ServerResponse.prototype._writeChunk = function _writeChunk(chunk) {
    if (!this._hasBody || chunk.length === 0) return;
    if (this[kChunked]) {
      writeChunkedToSocket(this.socket, "", chunk);
    } else {
      this.socket.write(chunk);
    }
  };

  ServerResponse.prototype._writeHeadAndChunk = function _writeHeadAndChunk(chunk) {
    const head = this._header;
    if (!this._hasBody || chunk.length === 0) {
      this.socket.write(head);
    } else if (this[kChunked]) {
      writeChunkedToSocket(this.socket, head, chunk);
    } else {
      writeHeadAndChunkToSocket(this.socket, head, chunk);
    }
  };

  ServerResponse.prototype._finish = function _finish() {
    // end() with no writes is the only path that reaches _finish before the head exists.
    if (this._header === null) this._storeHeader(0);
    if (this[kChunked]) {
      if (this._headerSent) {
        this.socket.write("0\r\n\r\n");
      } else {
        this._headerSent = true;
        this.socket.write(`${this._header}0\r\n\r\n`);
      }
    } else if (!this._headerSent) {
      this._headerSent = true;
      this.socket.write(this._header);
    }
    if (!this._keepAlive) this.socket.end();
  };

  const onServerResponseClose = function onServerResponseClose() {
    if (this._httpMessage) this._httpMessage.destroy();
  };

  ServerResponse.prototype.assignSocket = function assignSocket(socket) {
    if (socket._httpMessage) {
      const error = new Error("ServerResponse has an already assigned socket");
      error.code = "ERR_HTTP_SOCKET_ASSIGNED";
      throw error;
    }
    socket._httpMessage = this;
    socket.on("close", onServerResponseClose);
    this.socket = socket;
    this.emit("socket", socket);
    if (this._header !== null) this._sendHead();
  };

  ServerResponse.prototype.detachSocket = function detachSocket(socket) {
    socket.removeListener("close", onServerResponseClose);
    if (socket._httpMessage === this) socket._httpMessage = null;
    this.socket = null;
  };

  ServerResponse.prototype.flushHeaders = function flushHeaders() {
    if (this.socket === null) {
      if (this._header === null) this._storeHeader();
      return;
    }
    this._sendHead();
  };

  ServerResponse.prototype.write = function write(chunk, encoding, callback) {
    if (typeof chunk === "string" && chunk.length <= 48) {
      const bytes = encodeAscii(chunk, encoding);
      if (bytes !== null) {
        chunk = bytes;
        if (typeof encoding !== "function") encoding = undefined;
      }
    }
    return Writable.prototype.write.call(this, chunk, encoding, callback);
  };

  ServerResponse.prototype.end = function end(chunk, encoding, callback) {
    if (typeof chunk === "string" && chunk.length <= 48) {
      const bytes = encodeAscii(chunk, encoding);
      if (bytes !== null) {
        chunk = bytes;
        if (typeof encoding !== "function") encoding = undefined;
      }
    }
    const state = this._writableState;
    if (chunk == null || typeof chunk === "function" || this._header !== null ||
        state === undefined || state.length !== 0 || state.bufferedRequestCount !== 0) {
      return Writable.prototype.end.call(this, chunk, encoding, callback);
    }
    // Only the first write dispatched by end() is a complete body. Let Writable
    // normalize its arguments and encoding before measuring the actual bytes.
    this[kFinalChunk] = true;
    try {
      return Writable.prototype.end.call(this, chunk, encoding, callback);
    } finally {
      this[kFinalChunk] = false;
    }
  };

  ServerResponse.prototype._write = function _write(chunk, encoding, callback) {
    try {
      if (this._header === null) {
        this._storeHeader(this[kFinalChunk] ? chunk.byteLength : undefined);
      }
      if (this._headerSent) {
        this._writeChunk(chunk);
      } else {
        this._headerSent = true;
        this._writeHeadAndChunk(chunk);
      }
      callback();
    } catch (error) {
      callback(error);
    }
  };

  ServerResponse.prototype._final = function _final(callback) {
    try {
      this._finish();
      callback();
    } catch (error) {
      callback(error);
    }
  };

  // A socket timeout is advisory until the request, response, and server all ignore
  // it; this mirrors Node's socketOnTimeout.
  const socketOnTimeout = (socket, request) => {
    const requestHandled =
      request !== null && !request.complete && request.emit("timeout", socket);
    const responseHandled = socket._httpMessage?.emit("timeout", socket);
    const serverHandled = socket.server.emit("timeout", socket);
    if (!requestHandled && !responseHandled && !serverHandled) socket.destroy();
  };

  class Server extends net.Server {
    #connections = new Map();

    constructor(options, requestListener) {
      if (typeof options === "function") {
        requestListener = options;
        options = {};
      }
      super();
      // Node's connection and message deadlines. The socket timeout is idle-based;
      // headers and request deadlines cover the request currently being parsed.
      this.timeout = 0;
      const requestTimeout = options?.requestTimeout;
      if (requestTimeout !== undefined) validateInteger(requestTimeout, "requestTimeout", 0);
      this.requestTimeout = requestTimeout ?? 300000;
      const headersTimeout = options?.headersTimeout;
      if (headersTimeout !== undefined) validateInteger(headersTimeout, "headersTimeout", 0);
      this.headersTimeout = headersTimeout ?? Math.min(60000, this.requestTimeout);
      if (this.requestTimeout > 0 && this.headersTimeout > 0 &&
          this.headersTimeout > this.requestTimeout) {
        throw new codes.ERR_OUT_OF_RANGE("headersTimeout", "<= requestTimeout", headersTimeout);
      }
      const keepAliveTimeout = options?.keepAliveTimeout;
      if (keepAliveTimeout !== undefined) {
        validateInteger(keepAliveTimeout, "keepAliveTimeout", 0);
      }
      this.keepAliveTimeout = keepAliveTimeout ?? 5000;
      const keepAliveTimeoutBuffer = options?.keepAliveTimeoutBuffer;
      if (keepAliveTimeoutBuffer !== undefined) {
        validateInteger(keepAliveTimeoutBuffer, "keepAliveTimeoutBuffer", 0);
      }
      this.keepAliveTimeoutBuffer = keepAliveTimeoutBuffer ?? 1000;
      const connectionsCheckingInterval = options?.connectionsCheckingInterval;
      if (connectionsCheckingInterval !== undefined) {
        validateInteger(connectionsCheckingInterval, "connectionsCheckingInterval", 0);
      }
      // Deadlines are enforced with direct timers, but Node exposes this setting and
      // accepts it as a server option.
      this.connectionsCheckingInterval = connectionsCheckingInterval ?? 30000;
      this.maxRequestsPerSocket = 0;
      this.on("connection", (socket) => this.#connection(socket));
      if (requestListener) this.on("request", requestListener);
    }

    setTimeout(msecs, callback) {
      this.timeout = msecs;
      if (callback) this.on("timeout", callback);
      return this;
    }

    #connection(socket) {
      const server = this;
      let head = new Head();
      let request = null;
      let upgrade = false;
      let upgraded = false;
      let activeRequests = 0;
      let idle = false;
      let idleSince = 0;
      let idleTimer = null;
      let idleTimerAt = 0;
      let headersTimer = null;
      let requestTimer = null;
      let headersDeadline = 0;
      let requestDeadline = 0;
      let headersPending = false;
      let requestPending = false;
      let requestsCount = 0;
      const pending = [];

      const clearRequestTimers = () => {
        if (headersTimer !== null) {
          clearTimeout(headersTimer);
          headersTimer = null;
        }
        if (requestTimer !== null) {
          clearTimeout(requestTimer);
          requestTimer = null;
        }
        headersPending = false;
        requestPending = false;
        headersDeadline = 0;
        requestDeadline = 0;
      };

      // Start a fresh header/request deadline. The timer itself is armed after the
      // parser returns so fast synchronous requests never allocate one.
      const startRequestTimers = () => {
        clearRequestTimers();
        const now = Date.now();
        const headerTimeout = timeoutValue(server.headersTimeout);
        const bodyTimeout = timeoutValue(server.requestTimeout);
        headersPending = headerTimeout > 0;
        requestPending = bodyTimeout > 0;
        if (headersPending) headersDeadline = now + headerTimeout;
        if (requestPending) requestDeadline = now + bodyTimeout;
      };

      const requestTimedOut = () => {
        clearRequestTimers();
        if (socket.destroyed) return;
        // A response already on the wire cannot be replaced by an error page.
        if (socket._httpMessage?._headerSent) {
          socket.destroy();
          return;
        }
        socket.write(
          "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\n\r\n",
          () => socket.destroy(),
        );
      };

      // Fast requests are parsed completely inside one synchronous `parser.execute`
      // call. Arm their timers only if a phase is still pending when that call returns,
      // while keeping the deadline measured from the start of the request.
      const syncRequestTimers = () => {
        if (!headersPending && headersTimer !== null) {
          clearTimeout(headersTimer);
          headersTimer = null;
        }
        if (!requestPending && requestTimer !== null) {
          clearTimeout(requestTimer);
          requestTimer = null;
        }
        const armHeaders = headersPending && headersTimer === null;
        const armRequest = requestPending && requestTimer === null;
        if (!armHeaders && !armRequest) return;
        const now = Date.now();
        if (armHeaders) {
          const delay = headersDeadline - now;
          headersTimer = setTimeout(requestTimedOut, delay > 0 ? delay : 0);
          headersTimer.unref?.();
        }
        if (armRequest) {
          const delay = requestDeadline - now;
          requestTimer = setTimeout(requestTimedOut, delay > 0 ? delay : 0);
          requestTimer.unref?.();
        }
      };

      // Keep the idle deadline for a connection with no request in progress and no
      // response waiting to be written. The timer is reused across keep-alive
      // requests: if it fires while the connection is busy or before the latest
      // response has been idle long enough, it is rescheduled instead of churned
      // through clear/set on every request.
      const clearIdleTimer = () => {
        if (idleTimer !== null) {
          clearTimeout(idleTimer);
          idleTimer = null;
        }
      };

      const onIdleTimeout = () => {
        idleTimer = null;
        if (!idle || socket.destroyed) return;
        const timeout = timeoutValue(server.keepAliveTimeout) +
          timeoutValue(server.keepAliveTimeoutBuffer);
        if (!(timeout > 0)) return;
        const now = Date.now();
        const deadline = idleSince + timeout;
        if (now < deadline) {
          idleTimerAt = deadline;
          idleTimer = setTimeout(onIdleTimeout, deadline - now);
          idleTimer.unref?.();
          return;
        }
        socket.emit("timeout");
      };

      const armIdleTimeout = () => {
        const keepAliveTimeout = timeoutValue(server.keepAliveTimeout);
        if (idle || socket.destroyed || activeRequests !== 0 || pending.length !== 0 ||
            socket._httpMessage !== null || !(keepAliveTimeout > 0)) {
          return;
        }
        idle = true;
        idleSince = Date.now();
        // Node replaces the socket timeout with the keep-alive deadline once a
        // response finishes; the manual idle timer below owns that deadline here.
        socket.setTimeout(0);
        const timeout = keepAliveTimeout + timeoutValue(server.keepAliveTimeoutBuffer);
        const deadline = idleSince + timeout;
        if (idleTimer === null || deadline < idleTimerAt) {
          clearIdleTimer();
          idleTimerAt = deadline;
          idleTimer = setTimeout(onIdleTimeout, deadline - idleSince);
          idleTimer.unref?.();
        }
      };

      // The first bytes of the next request end the idle phase. Do not leave the
      // keep-alive deadline armed while that request is being parsed.
      const startRequest = () => {
        activeRequests += 1;
        if (!idle) return;
        idle = false;
        const serverTimeout = timeoutValue(server.timeout);
        if (serverTimeout > 0) socket.setTimeout(serverTimeout);
      };

      socket.server = server;
      const serverTimeout = timeoutValue(server.timeout);
      if (serverTimeout > 0) socket.setTimeout(serverTimeout);
      const onTimeout = () => socketOnTimeout(socket, request);
      socket.on("timeout", onTimeout);

      const onResponseFinish = function onResponseFinish() {
        this.removeListener("finish", onResponseFinish);
        this.detachSocket(socket);
        if (!this._keepAlive) return;
        const next = pending.length !== 0 ? pending.shift() : undefined;
        if (next !== undefined) next.start();
        else armIdleTimeout();
      };

      const startResponse = (request, response) => {
        response.assignSocket(socket);
        response.on("finish", onResponseFinish);
        server.emit("request", request, response);
      };

      const parser = new Parser(REQUEST, {
        onMessageBegin() {
          head.reset();
          request = null;
          startRequest();
          startRequestTimers();
        },
        onHeaderField: (piece) => head.onField(piece),
        onHeaderValue: (piece) => head.onValue(piece),
        onHeaderPair: (source, ns, ne, vs, ve) => head.onPair(source, ns, ne, vs, ve),
        onTrailerPair: (source, ns, ne, vs, ve) => addTrailer(request, source, ns, ne, vs, ve),
        onHeadersComplete() {
          headersPending = false;
          headersDeadline = 0;
          if (headersTimer !== null) {
            clearTimeout(headersTimer);
            headersTimer = null;
          }
          head.end();
          request = new IncomingMessage(
            socket,
            parser.method,
            parser.url,
            parser.version,
            head.headers,
            head.rawHeaders,
          );
          const expect = head.headers.expect;
          if (expect !== undefined && /^100-continue$/i.test(expect)) {
            socket.write("HTTP/1.1 100 Continue\r\n\r\n");
          }
          const upgradeHeader = head.headers.upgrade;
          if (upgradeHeader !== undefined && /^websocket$/i.test(upgradeHeader)) {
            upgrade = true;
            clearRequestTimers();
            return 2;
          }

          const response = new ServerResponse(request);
          const keepAlive = parser.keepAlive;
          response._keepAlive = keepAlive;
          response._keepAliveTimeout = server.keepAliveTimeout;
          response._maxRequestsPerSocket = server.maxRequestsPerSocket;
          response.shouldKeepAlive = keepAlive;
          request.shouldKeepAlive = keepAlive;
          request.res = response;
          let dropRequest = false;
          const maxRequests = typeof server.maxRequestsPerSocket === "number" &&
            server.maxRequestsPerSocket > 0 ? server.maxRequestsPerSocket : 0;
          if (request.httpVersion === "1.1" && maxRequests > 0) {
            requestsCount += 1;
            response.maxRequestsOnConnectionReached = maxRequests <= requestsCount;
            dropRequest = maxRequests < requestsCount;
          }
          if (dropRequest) {
            server.emit("dropRequest", request, socket);
            const respondDropped = () => {
              response.assignSocket(socket);
              response.on("finish", onResponseFinish);
              response.writeHead(503);
              response.end();
            };
            if (socket._httpMessage) {
              pending.push({ response, start: respondDropped });
            } else {
              respondDropped();
            }
          } else if (socket._httpMessage) {
            pending.push({ response, start: () => startResponse(request, response) });
          } else {
            startResponse(request, response);
          }
          return 0;
        },
        onBody: (piece) => request.push(piece),
        onMessageComplete() {
          clearRequestTimers();
          activeRequests -= 1;
          request.complete = true;
          if (!upgrade) request.push(null);
          // A response may finish before the request body; arm its idle deadline now.
          if (request.res?.writableFinished && request.res._keepAlive) armIdleTimeout();
        },
      }, http.maxHeaderSize);

      socket.on("data", (chunk) => {
        if (upgraded) return;
        let rest;
        try {
          rest = parser.execute(chunk);
        } catch (error) {
          if (!(error instanceof ParseError)) throw error;
          socket.destroy();
          return;
        }
        if (headersPending || requestPending) syncRequestTimers();
        if (rest === null) return;
        upgraded = true;
        clearIdleTimer();
        parser.destroy();
        // The socket belongs to the upgrade handler now; Node removes its HTTP timeout
        // listener at this handoff.
        socket.removeListener("timeout", onTimeout);
        if (server.listenerCount("upgrade") === 0) {
          socket.destroy();
        } else {
          server.emit("upgrade", request, socket, rest);
        }
      });

      socket.on("end", () => {
        try {
          parser.finish();
        } catch (error) {
          if (!(error instanceof ParseError)) throw error;
          socket.destroy();
        }
      });
      this.#connections.set(socket, () => {
        if (activeRequests === 0 && pending.length === 0 &&
            socket._httpMessage === null && !upgrade && !socket.destroyed &&
            socket.readableLength === 0 && socket.writableLength === 0) {
          socket.destroy();
        }
      });
      socket.on("close", () => {
        this.#connections.delete(socket);
        clearRequestTimers();
        clearIdleTimer();
        parser.destroy();
        for (const entry of pending) entry.response.destroy();
        pending.length = 0;
      });
      socket.on("error", () => socket.destroy());
      // A new connection has a header/request deadline even before its first byte.
      startRequestTimers();
      syncRequestTimers();
    }

    closeIdleConnections() {
      for (const closeIfIdle of this.#connections.values()) closeIfIdle();
    }

    close(callback) {
      const result = super.close(callback);
      this.closeIdleConnections();
      return result;
    }
  }

  const kOnKeylog = Symbol("onkeylog");
  const kRequestOptions = Symbol("requestOptions");
  const kProxyConfig = Symbol("proxyConfig");
  const kProxyAuth = Symbol("proxyAuth");

  const once = (fn) => {
    let called = false;
    return (...args) => {
      if (called) return undefined;
      called = true;
      return fn(...args);
    };
  };

  const freeSocketErrorListener = function freeSocketErrorListener() {
    this.destroy();
    this.emit("agentRemove");
  };

  function maybeEnableKeylog(eventName) {
    if (eventName !== "keylog") return;
    this.removeListener("newListener", maybeEnableKeylog);
    const agent = this;
    this[kOnKeylog] = function onkeylog(keylog) {
      agent.emit("keylog", keylog, this);
    };
    for (const buckets of [this.freeSockets, this.sockets]) {
      for (const sockets of Object.values(buckets)) {
        for (const socket of sockets) socket.on("keylog", this[kOnKeylog]);
      }
    }
  }

  // Node's Agent is callable with or without `new` and owns the connection
  // pool keyed by getName(). ClientRequest drives it through addRequest and
  // onSocket; sockets are returned to it through the socket's "free" event.
  function Agent(options) {
    if (!(this instanceof Agent)) return new Agent(options);
    EventEmitter.call(this);

    this.options = { __proto__: null, ...options };
    this.defaultPort = this.options.defaultPort || 80;
    this.protocol = this.options.protocol || "http:";
    if (this.options.noDelay === undefined) this.options.noDelay = true;
    // Don't confuse net into treating the HTTP request path as a pipe path.
    this.options.path = null;

    this.requests = { __proto__: null };
    this.sockets = { __proto__: null };
    this.freeSockets = { __proto__: null };
    this.keepAliveMsecs = this.options.keepAliveMsecs || 1000;
    this.keepAlive = this.options.keepAlive || false;
    this.maxSockets = this.options.maxSockets || Agent.defaultMaxSockets;
    this.maxFreeSockets = this.options.maxFreeSockets || 256;
    this.scheduling = this.options.scheduling || "lifo";
    this.maxTotalSockets = this.options.maxTotalSockets;
    this.totalSocketCount = 0;
    this.agentKeepAliveTimeoutBuffer =
      typeof this.options.agentKeepAliveTimeoutBuffer === "number" &&
        this.options.agentKeepAliveTimeoutBuffer >= 0 &&
        Number.isFinite(this.options.agentKeepAliveTimeoutBuffer)
        ? this.options.agentKeepAliveTimeoutBuffer
        : 1000;

    validateOneOf(this.scheduling, "scheduling", ["fifo", "lifo"]);
    if (this.maxTotalSockets !== undefined) {
      validateNumber(this.maxTotalSockets, "maxTotalSockets", 1);
    } else {
      this.maxTotalSockets = Infinity;
    }

    this.on("free", (socket, options) => {
      const name = this.getName(options);
      if (!socket.writable) {
        socket.destroy();
        return;
      }

      const requests = this.requests[name];
      if (requests?.length) {
        const req = requests.shift();
        setRequestSocket(this, req, socket);
        if (requests.length === 0) delete this.requests[name];
        return;
      }

      const req = socket._httpMessage;
      if (!req || !req.shouldKeepAlive || !this.keepAlive) {
        socket.destroy();
        return;
      }

      if (socket.readableLength > 0) {
        socket.destroy();
        return;
      }

      const freeSockets = this.freeSockets[name] || [];
      const freeLen = freeSockets.length;
      let count = freeLen;
      if (this.sockets[name]) count += this.sockets[name].length;
      if (this.totalSocketCount > this.maxTotalSockets ||
          count > this.maxSockets ||
          freeLen >= this.maxFreeSockets ||
          !this.keepSocketAlive(socket)) {
        socket.destroy();
        return;
      }

      this.freeSockets[name] = freeSockets;
      socket._httpMessage = null;
      this.removeSocket(socket, options);
      socket.once("error", freeSocketErrorListener);
      freeSockets.push(socket);
    });
    this.on("newListener", maybeEnableKeylog);
  }
  Object.setPrototypeOf(Agent.prototype, EventEmitter.prototype);
  Object.setPrototypeOf(Agent, EventEmitter);
  Agent.defaultMaxSockets = Infinity;

  Agent.prototype.createConnection = function createConnection(...args) {
    return net.createConnection(...args);
  };

  Agent.prototype.getName = function getName(options = {}) {
    let name = options.host || "localhost";
    name += ":";
    if (options.port) name += options.port;
    name += ":";
    if (options.localAddress) name += options.localAddress;
    if (options.family === 4 || options.family === 6) {
      name += `:${options.family}`;
    }
    if (options.socketPath) name += `:${options.socketPath}`;
    const proxy = options[kProxyConfig];
    if (proxy !== undefined) {
      name += `:proxy:${proxy.protocol}//${formatAuthorityHost(proxy.host)}:${proxy.port}`;
      const effectiveAuth = options[kProxyAuth] ?? proxy.auth;
      if (effectiveAuth) name += `:${effectiveAuth}`;
      if (proxy.protocol === "https:") {
        if (options.rejectUnauthorized === false) name += ":insecure";
        if (options.ca) name += `:ca:${String(options.ca).length}`;
      }
    }
    return name;
  };

  Agent.prototype.addRequest = function addRequest(req, options, port, localAddress) {
    if (typeof options === "string") {
      options = { __proto__: null, host: options, port, localAddress };
    }
    const requestOptions = { __proto__: null, ...options, ...this.options };
    if (requestOptions.socketPath) requestOptions.path = requestOptions.socketPath;
    normalizeServerName(requestOptions, req);

    const proxyEnv = this.options.proxyEnv;
    if (proxyEnv) {
      const proxy = resolveProxy(proxyEnv, requestOptions, this.protocol);
      if (proxy !== null) {
        requestOptions[kProxyConfig] = proxy;
        const userProxyAuth = req.getHeader("proxy-authorization");
        if (userProxyAuth !== undefined) {
          requestOptions[kProxyAuth] = String(userProxyAuth);
        }
        req[kProxyConfig] = proxy;
      }
    }

    const name = this.getName(requestOptions);
    if (!this.sockets[name]) this.sockets[name] = [];
    const freeSockets = this.freeSockets[name];
    let socket;
    if (freeSockets) {
      while (freeSockets.length) {
        const candidate = this.scheduling === "fifo"
          ? freeSockets.shift()
          : freeSockets.pop();
        if (candidate.destroyed || !candidate.writable ||
            candidate.readableLength > 0) {
          candidate.destroy();
          continue;
        }
        socket = candidate;
        break;
      }
      if (!freeSockets.length) delete this.freeSockets[name];
    }

    const freeLen = freeSockets ? freeSockets.length : 0;
    const sockLen = freeLen + this.sockets[name].length;
    if (socket) {
      if (requestOptions.highWaterMark != null &&
          socket.writableHighWaterMark !== requestOptions.highWaterMark) {
        socket._writableState.highWaterMark = requestOptions.highWaterMark;
      }
      this.reuseSocket(socket, req);
      setRequestSocket(this, req, socket);
      this.sockets[name].push(socket);
    } else if (sockLen < this.maxSockets &&
               this.totalSocketCount < this.maxTotalSockets) {
      this.createSocket(req, requestOptions, (error, newSocket) => {
        if (error) {
          req.onSocket(null, error);
          return;
        }
        setRequestSocket(this, req, newSocket);
      });
    } else {
      if (!this.requests[name]) this.requests[name] = [];
      req[kRequestOptions] = requestOptions;
      this.requests[name].push(req);
    }
  };

  Agent.prototype.createSocket = function createSocket(req, options, callback) {
    options = { __proto__: null, ...options, ...this.options };
    if (options.socketPath) options.path = options.socketPath;
    normalizeServerName(options, req);

    const timeout = req.timeout || this.options.timeout || undefined;
    if (timeout) options.timeout = timeout;

    const name = this.getName(options);
    options._agentKey = name;
    options.encoding = null;

    const oncreate = once((error, socket) => {
      if (error) return callback(error);
      if (!this.sockets[name]) this.sockets[name] = [];
      this.sockets[name].push(socket);
      this.totalSocketCount += 1;
      installListeners(this, socket, options);
      callback(null, socket);
    });
    if (this.keepAlive) {
      options.keepAlive = this.keepAlive;
      options.keepAliveInitialDelay = this.keepAliveMsecs;
    }

    const proxy = options[kProxyConfig];
    if (proxy !== undefined) {
      if (proxy.targetProtocol === "https:") {
        establishProxyTunnel(proxy, req, options, (error, tunnelSocket) => {
          if (error) {
            oncreate(error);
            return;
          }
          const tlsOptions = {
            ...options,
            host: stripHostBrackets(proxy.targetHost),
            socket: tunnelSocket,
          };
          if (tlsOptions.servername === undefined) {
            normalizeServerName(tlsOptions, req);
          }
          let newSocket;
          try {
            newSocket = this.createConnection(tlsOptions, oncreate);
          } catch (createError) {
            if (!tunnelSocket.destroyed) tunnelSocket.destroy();
            oncreate(createError);
            return;
          }
          if (newSocket) oncreate(null, newSocket);
        });
        return;
      }
      const proxySocket = createProxyConnection(proxy, options, true);
      oncreate(null, proxySocket);
      return;
    }

    const newSocket = this.createConnection(options, oncreate);
    if (newSocket) oncreate(null, newSocket);
  };

  function normalizeServerName(options, req) {
    if (!options.servername && options.servername !== "") {
      options.servername = calculateServerName(options, req);
    }
  }

  function calculateServerName(options, req) {
    let servername = options.host;
    const hostHeader = req.getHeader("host");
    if (hostHeader) {
      const header = String(hostHeader);
      if (header.startsWith("[")) {
        const index = header.indexOf("]");
        servername = index === -1 ? header : header.slice(1, index);
      } else {
        servername = header.split(":", 1)[0];
      }
    }
    if (net.isIP(servername)) servername = "";
    return servername;
  }

  function installListeners(agent, socket, options) {
    function onFree() {
      agent.emit("free", socket, options);
    }
    socket.on("free", onFree);

    function onClose() {
      agent.totalSocketCount -= 1;
      agent.removeSocket(socket, options);
    }
    socket.on("close", onClose);

    function onTimeout() {
      for (const sockets of Object.values(agent.freeSockets)) {
        if (sockets.includes(socket)) {
          socket.destroy();
          return;
        }
      }
    }
    socket.on("timeout", onTimeout);

    function onRemove() {
      agent.totalSocketCount -= 1;
      agent.removeSocket(socket, options);
      socket.removeListener("close", onClose);
      socket.removeListener("free", onFree);
      socket.removeListener("timeout", onTimeout);
      socket.removeListener("agentRemove", onRemove);
    }
    socket.on("agentRemove", onRemove);

    if (agent[kOnKeylog]) socket.on("keylog", agent[kOnKeylog]);
  }

  Agent.prototype.removeSocket = function removeSocket(socket, options) {
    const name = this.getName(options);
    const sets = [this.sockets];
    if (!socket.writable) sets.push(this.freeSockets);

    for (const sockets of sets) {
      if (sockets[name]) {
        const index = sockets[name].indexOf(socket);
        if (index !== -1) {
          sockets[name].splice(index, 1);
          if (sockets[name].length === 0) delete sockets[name];
        }
      }
    }

    let req;
    if (this.requests[name]?.length) {
      req = this.requests[name][0];
    } else {
      for (const origin of Object.keys(this.requests)) {
        if (this.sockets[origin]?.length) break;
        req = this.requests[origin][0];
        options = req[kRequestOptions];
        break;
      }
    }

    if (req && options) {
      req[kRequestOptions] = undefined;
      this.createSocket(req, options, (error, newSocket) => {
        if (error) {
          req.onSocket(null, error);
          return;
        }
        newSocket.emit("free");
      });
    }
  };

  Agent.prototype.keepSocketAlive = function keepSocketAlive(socket) {
    socket.setKeepAlive(true, this.keepAliveMsecs);
    socket.unref();

    let agentTimeout = this.options.timeout || 0;
    let canKeepSocketAlive = true;
    if (socket._httpMessage?.res) {
      const keepAliveHint = socket._httpMessage.res.headers["keep-alive"];
      if (keepAliveHint) {
        const hint = /^timeout=(\d+)/.exec(keepAliveHint)?.[1];
        if (hint) {
          let serverHintTimeout =
            (Number.parseInt(hint, 10) * 1000) - this.agentKeepAliveTimeoutBuffer;
          serverHintTimeout = serverHintTimeout > 0 ? serverHintTimeout : 0;
          if (serverHintTimeout === 0) {
            canKeepSocketAlive = false;
          } else if (serverHintTimeout < agentTimeout) {
            agentTimeout = serverHintTimeout;
          }
        }
      }
    }

    if (socket.timeout !== agentTimeout) socket.setTimeout(agentTimeout);
    return canKeepSocketAlive;
  };

  Agent.prototype.reuseSocket = function reuseSocket(socket, req) {
    socket.removeListener("error", freeSocketErrorListener);
    req.reusedSocket = true;
    socket.ref();
  };

  Agent.prototype.destroy = function destroy() {
    for (const set of [this.freeSockets, this.sockets]) {
      for (const sockets of Object.values(set)) {
        for (const socket of sockets) socket.destroy();
      }
    }
  };

  function setRequestSocket(agent, req, socket) {
    req.onSocket(socket);
    const agentTimeout = agent.options.timeout || 0;
    if (req.timeout === undefined || req.timeout === agentTimeout) return;
    socket.setTimeout(req.timeout);
  }

  const stripHostBrackets = (host) => {
    const text = String(host);
    return text.startsWith("[") && text.endsWith("]") ? text.slice(1, -1) : text;
  };

  const normalizeHost = (host) => stripHostBrackets(host).trim().toLowerCase();

  const formatAuthorityHost = (host) => {
    const bare = stripHostBrackets(host);
    return net.isIP(bare) === 6 ? `[${bare}]` : bare;
  };

  const decodeURIComponentSafe = (value) => {
    try {
      return decodeURIComponent(value);
    } catch {
      return value;
    }
  };

  const redactProxyUrl = (proxyUrl) => {
    const raw = `${proxyUrl}`;
    try {
      const parsedURL = new URL(raw);
      if (parsedURL.username || parsedURL.password) {
        parsedURL.username = "";
        parsedURL.password = "";
        return parsedURL.href;
      }
      return raw;
    } catch {
      return raw.replace(/\/\/[^/]*@/, "//[redacted]@");
    }
  };

  const parseProxyUrl = (env, protocol) => {
    const proxyUrl = protocol === "https:"
      ? (env.https_proxy || env.HTTPS_PROXY)
      : (env.http_proxy || env.HTTP_PROXY);
    if (!proxyUrl) return null;
    if (proxyUrl.includes("\r") || proxyUrl.includes("\n")) {
      throw new codes.ERR_PROXY_INVALID_CONFIG(
        `Invalid proxy URL: ${redactProxyUrl(proxyUrl)}`,
      );
    }
    return proxyUrl;
  };

  const validateProxyUrl = (proxyUrl) => {
    let parsed;
    try {
      parsed = new URL(proxyUrl);
    } catch {
      throw new codes.ERR_PROXY_INVALID_CONFIG(redactProxyUrl(proxyUrl));
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      throw new codes.ERR_PROXY_INVALID_CONFIG(
        `Unsupported proxy protocol: ${parsed.protocol}`,
      );
    }
    return parsed;
  };

  // Mirrors Node.js v26 NO_PROXY matching: `*`, exact host/IP, leading-dot
  // `.example.com` and bare domain `example.com`, optional `:port`, bracketed
  // IPv6 literals, and case-insensitive host comparison.
  const parseNoProxyEntry = (entry) => {
    const trimmed = entry.trim().toLowerCase();
    if (trimmed === "") return null;
    if (trimmed === "*") return { host: "*", port: null };

    let host;
    let portStr = null;
    if (trimmed.startsWith("[")) {
      const close = trimmed.indexOf("]");
      if (close === -1) return null;
      host = trimmed.slice(1, close);
      if (close + 1 < trimmed.length) {
        if (trimmed[close + 1] !== ":") return null;
        portStr = trimmed.slice(close + 2);
      }
    } else {
      const firstColon = trimmed.indexOf(":");
      const lastColon = trimmed.lastIndexOf(":");
      if (firstColon !== -1 && firstColon === lastColon) {
        host = trimmed.slice(0, firstColon);
        portStr = trimmed.slice(firstColon + 1);
      } else {
        host = trimmed;
      }
    }

    if (host === "") return null;
    let port = null;
    if (portStr !== null && portStr !== "") {
      if (!/^\d+$/.test(portStr)) return null;
      port = Number(portStr);
    }
    return { host, port };
  };

  const shouldBypassProxy = (env, rawTargetHost, targetPort) => {
    const noProxy = env.no_proxy || env.NO_PROXY;
    if (typeof noProxy !== "string" || noProxy.trim() === "") return false;

    const rawNormalized = normalizeHost(rawTargetHost);
    const firstColon = rawNormalized.indexOf(":");
    const targetHost =
      firstColon !== -1 && firstColon === rawNormalized.lastIndexOf(":")
        ? rawNormalized.slice(0, firstColon)
        : rawNormalized;
    const targetIsIP = net.isIP(targetHost) !== 0;
    const entries = noProxy.split(",");

    for (let i = 0; i < entries.length; i += 1) {
      const entry = parseNoProxyEntry(entries[i]);
      if (entry === null) continue;
      if (entry.port !== null && entry.port !== targetPort) continue;
      if (entry.host === "*") return true;
      if (entry.host === targetHost) return true;
      if (targetIsIP) continue;
      const bare = entry.host.startsWith(".") ? entry.host.slice(1) : entry.host;
      if (bare !== "" && (targetHost === bare || targetHost.endsWith("." + bare))) {
        return true;
      }
    }
    return false;
  };

  const resolveProxy = (env, options, defaultProtocol) => {
    if (options.socketPath) return null;
    const targetProtocol = options.protocol || defaultProtocol || "http:";
    const proxyUrl = parseProxyUrl(env, targetProtocol);
    if (proxyUrl === null) return null;

    const targetHost = options.hostname || options.host || "localhost";
    const targetPort = Number(options.port) || (targetProtocol === "https:" ? 443 : 80);
    if (shouldBypassProxy(env, targetHost, targetPort)) return null;

    const parsed = validateProxyUrl(proxyUrl);
    const auth = (parsed.username || parsed.password)
      ? `Basic ${Buffer.from(
        `${decodeURIComponentSafe(parsed.username)}:${decodeURIComponentSafe(parsed.password)}`,
      ).toString("base64")}`
      : null;

    return {
      protocol: parsed.protocol,
      host: stripHostBrackets(parsed.hostname),
      port: parsed.port ? Number(parsed.port) : (parsed.protocol === "https:" ? 443 : 80),
      auth,
      targetProtocol,
      targetHost,
      targetPort,
    };
  };

  const createProxyConnection = (proxy, options, withTimeout) => {
    if (proxy.protocol === "https:") {
      const tls = require("node:tls");
      const tlsOptions = {
        host: proxy.host,
        port: proxy.port,
        servername: net.isIP(proxy.host) ? "" : proxy.host,
      };
      if (options.ca !== undefined) tlsOptions.ca = options.ca;
      if (options.rejectUnauthorized !== undefined) {
        tlsOptions.rejectUnauthorized = options.rejectUnauthorized;
      }
      if (withTimeout && options.timeout !== undefined) {
        tlsOptions.timeout = options.timeout;
      }
      return tls.connect(tlsOptions);
    }

    const tcpOptions = {
      host: proxy.host,
      port: proxy.port,
    };
    if (options.localAddress !== undefined) tcpOptions.localAddress = options.localAddress;
    if (options.family !== undefined) tcpOptions.family = options.family;
    if (options.noDelay !== undefined) tcpOptions.noDelay = options.noDelay;
    if (withTimeout && options.timeout !== undefined) tcpOptions.timeout = options.timeout;
    if (options.keepAlive !== undefined) tcpOptions.keepAlive = options.keepAlive;
    if (options.keepAliveInitialDelay !== undefined) {
      tcpOptions.keepAliveInitialDelay = options.keepAliveInitialDelay;
    }
    return net.createConnection(tcpOptions);
  };

  // Mirrors Node.js v26 proxy tunneling for HTTPS requests via HTTP/HTTPS proxies.
  const establishProxyTunnel = (proxy, req, options, onComplete) => {
    const authority = `${formatAuthorityHost(proxy.targetHost)}:${proxy.targetPort}`;
    const userProxyAuth = req.getHeader("proxy-authorization");
    const proxyAuth = userProxyAuth !== undefined ? String(userProxyAuth) : proxy.auth;
    let connectRequest = `CONNECT ${authority} HTTP/1.1\r\nHost: ${authority}\r\n`;
    if (proxyAuth) connectRequest += `Proxy-Authorization: ${proxyAuth}\r\n`;
    connectRequest += "\r\n";

    let proxySocket;
    try {
      proxySocket = createProxyConnection(proxy, options, false);
    } catch (error) {
      onComplete(error);
      return;
    }

    const connectEvent = proxy.protocol === "https:" ? "secureConnect" : "connect";
    const handshakeTimeout =
      typeof options.timeout === "number" && options.timeout > 0 ? options.timeout : 0;
    let settled = false;
    let buffered = null;

    const cleanup = () => {
      if (handshakeTimeout > 0) proxySocket.setTimeout(0);
      proxySocket.removeListener(connectEvent, onConnect);
      proxySocket.removeListener("data", onData);
      proxySocket.removeListener("end", onEnd);
      proxySocket.removeListener("close", onClose);
      proxySocket.removeListener("error", onError);
      proxySocket.removeListener("timeout", onTimeout);
      req.removeListener("close", onRequestClose);
    };

    const fail = (error) => {
      if (settled) return;
      settled = true;
      cleanup();
      if (!proxySocket.destroyed) proxySocket.destroy();
      onComplete(error);
    };

    const onTimeout = () => {
      const error = new Error("Proxy CONNECT handshake timed out");
      error.code = "ETIMEDOUT";
      fail(error);
    };

    const onRequestClose = () => {
      if (settled) return;
      settled = true;
      cleanup();
      if (!proxySocket.destroyed) proxySocket.destroy();
    };

    const onError = (error) => fail(error);

    const onEnd = () => {
      const error = new Error("Proxy connection ended before receiving CONNECT response");
      error.code = "ECONNRESET";
      fail(error);
    };

    const onClose = () => {
      const error = new Error("Proxy connection closed before receiving CONNECT response");
      error.code = "ECONNRESET";
      fail(error);
    };

    const onConnect = () => {
      if (settled) return;
      if (req.destroyed) {
        onRequestClose();
        return;
      }
      proxySocket.write(connectRequest);
    };

    const onData = (chunk) => {
      if (settled) return;
      buffered = buffered === null ? chunk : Buffer.concat([buffered, chunk]);
      const headerEnd = buffered.indexOf("\r\n\r\n");
      if (headerEnd === -1) {
        if (buffered.length > http.maxHeaderSize) {
          const error = new Error("Proxy CONNECT response headers exceeded maxHeaderSize");
          error.code = "ERR_PROXY_TUNNEL";
          fail(error);
        }
        return;
      }
      if (headerEnd > http.maxHeaderSize) {
        const error = new Error("Proxy CONNECT response headers exceeded maxHeaderSize");
        error.code = "ERR_PROXY_TUNNEL";
        fail(error);
        return;
      }

      const headerText = buffered.toString("latin1", 0, headerEnd);
      const lines = headerText.split("\r\n");
      const statusLine = lines[0];
      const match = /^HTTP\/1\.[01] (\d{3})(?: (.*))?$/.exec(statusLine);
      if (!match) {
        const error = new Error(`Invalid proxy CONNECT response: ${statusLine}`);
        error.code = "ERR_PROXY_TUNNEL";
        fail(error);
        return;
      }
      const statusCode = Number(match[1]);
      const statusMessage = match[2] || STATUS_CODES[statusCode] || "";

      const headers = Object.create(null);
      for (let i = 1; i < lines.length; i += 1) {
        const line = lines[i];
        const colon = line.indexOf(":");
        if (colon <= 0) {
          const error = new Error(`Invalid proxy CONNECT response header: ${line}`);
          error.code = "ERR_PROXY_TUNNEL";
          fail(error);
          return;
        }
        const name = line.slice(0, colon).trim().toLowerCase();
        const value = line.slice(colon + 1).trim();
        headers[name] = headers[name] === undefined ? value : `${headers[name]}, ${value}`;
      }

      if (statusCode !== 200) {
        const error = new Error(
          `Proxy CONNECT failed with status ${statusCode}${statusMessage ? ` ${statusMessage}` : ""}`,
        );
        error.code = "ERR_PROXY_TUNNEL";
        error.statusCode = statusCode;
        error.statusMessage = statusMessage;
        error.headers = headers;
        fail(error);
        return;
      }

      settled = true;
      cleanup();
      if (req.destroyed) {
        if (!proxySocket.destroyed) proxySocket.destroy();
        return;
      }
      const rest = buffered.subarray(headerEnd + 4);
      proxySocket.pause();
      if (rest.length > 0) {
        proxySocket.unshift(rest);
        // Raw net.Sockets carry `_thinpackConnectionId` which `tls.connect`
        // upgrades via `op_tls_connect_over`, bypassing JS Readable buffers.
        // Wrap in a Duplex when leftover bytes arrived with the CONNECT 200
        // response so `tls.connect` preserves `rest` through JSStreamSocket.
        if (proxySocket._thinpackConnectionId !== undefined) {
          const bridge = new Duplex({
            read() {
              const chunk = proxySocket.read();
              if (chunk !== null) this.push(chunk);
            },
            write(chunk, encoding, callback) {
              proxySocket.write(chunk, encoding, callback);
            },
            final(callback) {
              proxySocket.end(callback);
            },
            destroy(err, callback) {
              if (!proxySocket.destroyed) proxySocket.destroy(err);
              callback(err);
            },
          });
          proxySocket.on("readable", () => {
            let chunk;
            while ((chunk = proxySocket.read()) !== null) {
              if (!bridge.push(chunk)) break;
            }
          });
          proxySocket.once("end", () => bridge.push(null));
          proxySocket.once("error", (err) => bridge.destroy(err));
          proxySocket.once("close", () => {
            if (!bridge.destroyed) bridge.destroy();
          });
          onComplete(null, bridge);
          return;
        }
      }
      onComplete(null, proxySocket);
    };

    if (handshakeTimeout > 0) {
      proxySocket.setTimeout(handshakeTimeout);
      proxySocket.once("timeout", onTimeout);
    }
    proxySocket.once(connectEvent, onConnect);
    proxySocket.on("data", onData);
    proxySocket.once("end", onEnd);
    proxySocket.once("close", onClose);
    proxySocket.once("error", onError);
    req.once("close", onRequestClose);
  };

  const shouldUseEnvProxy = () => {
    const env = process.env;
    let enabled = env?.NODE_USE_ENV_PROXY === "1";
    const applyFlags = (args) => {
      for (const arg of args) {
        if (arg === "--") break;
        if (arg === "--use-env-proxy") enabled = true;
        else if (arg === "--no-use-env-proxy") enabled = false;
      }
    };
    if (typeof env?.NODE_OPTIONS === "string" && env.NODE_OPTIONS.trim() !== "") {
      applyFlags(env.NODE_OPTIONS.trim().split(/\s+/));
    }
    if (Array.isArray(process.execArgv)) {
      applyFlags(process.execArgv);
    }
    return enabled;
  };

  const snapshotProxyEnv = (env) => ({
    http_proxy: env.http_proxy,
    HTTP_PROXY: env.HTTP_PROXY,
    https_proxy: env.https_proxy,
    HTTPS_PROXY: env.HTTPS_PROXY,
    no_proxy: env.no_proxy,
    NO_PROXY: env.NO_PROXY,
  });

  const getInitialProxyEnv = (protocol) => {
    if (!shouldUseEnvProxy()) return undefined;
    const proxyUrl = parseProxyUrl(process.env, protocol);
    if (proxyUrl === null) return undefined;
    validateProxyUrl(proxyUrl);
    return snapshotProxyEnv(process.env);
  };

  let globalAgent = new Agent({
    keepAlive: true,
    scheduling: "lifo",
    timeout: 5000,
    proxyEnv: getInitialProxyEnv("http:"),
  });

  const setGlobalProxyFromEnv = (env = process.env) => {
    validateObject(env, "proxyEnv");
    const httpProxy = parseProxyUrl(env, "http:");
    const httpsProxy = parseProxyUrl(env, "https:");
    if (!httpProxy && !httpsProxy) return () => {};

    for (const proxyUrl of [httpProxy, httpsProxy]) {
      if (proxyUrl === null) continue;
      validateProxyUrl(proxyUrl);
    }

    let originalHttpAgent;
    let originalHttpsAgent;
    let https;
    if (httpProxy) {
      originalHttpAgent = globalAgent;
      globalAgent = new Agent({
        keepAlive: true,
        scheduling: "lifo",
        timeout: 5000,
        proxyEnv: env,
      });
    }
    const modules = globalThis.__thinpack_builtin_modules ?? [];
    if (httpsProxy && modules.includes("node:https")) {
      https = require("node:https");
      originalHttpsAgent = https.globalAgent;
      https.globalAgent = new https.Agent({
        keepAlive: true,
        scheduling: "lifo",
        timeout: 5000,
        proxyEnv: env,
      });
    }

    return function restore() {
      if (originalHttpAgent !== undefined) globalAgent = originalHttpAgent;
      if (originalHttpsAgent !== undefined) https.globalAgent = originalHttpsAgent;
    };
  };

  const urlToHttpOptions = (url) => ({
    protocol: url.protocol,
    hostname: url.hostname,
    port: url.port || undefined,
    path: url.pathname + url.search,
    method: "GET",
  });

  const normalizeRequestOptions = (options) => {
    const copy = { ...options };
    copy.hostname ??= copy.host;
    copy.host ??= copy.hostname;
    copy.path ??= "/";
    return copy;
  };

  class ClientRequest extends OutgoingMessage {
    #options;
    #chunks = [];
    #secure;
    #ended = false;
    #sent = false;
    #timeoutMs = null;
    #socketErrorListener = null;
    #closed = false;

    constructor(input, options, callback) {
      super({ autoDestroy: false });
      if (typeof options === "function") {
        callback = options;
        options = undefined;
      }
      if (typeof input === "string") input = new URL(input);
      if (input instanceof URL) input = urlToHttpOptions(input);
      const merged = options === undefined
        ? input
        : { ...(input ?? {}), ...options };
      const requestOptions = normalizeRequestOptions(merged ?? {});
      const defaultAgent = requestOptions._defaultAgent || globalAgent;
      let agent = requestOptions.agent;
      if (agent === false) {
        agent = new defaultAgent.constructor();
      } else if (agent === null || agent === undefined) {
        if (typeof requestOptions.createConnection !== "function") agent = defaultAgent;
        else agent = null;
      } else if (typeof agent.addRequest !== "function") {
        throw new codes.ERR_INVALID_ARG_TYPE(
          "options.agent",
          ["Agent-like Object", "undefined", "false"],
          agent,
        );
      }
      this.agent = agent;
      this.#options = requestOptions;

      const protocol = requestOptions.protocol || defaultAgent.protocol;
      const expectedProtocol = agent?.protocol || defaultAgent.protocol;
      if (protocol !== expectedProtocol) {
        throw new codes.ERR_INVALID_PROTOCOL(protocol, expectedProtocol);
      }
      this.#secure = protocol === "https:" || agent?.protocol === "https:";
      const defaultPort = requestOptions.defaultPort || agent?.defaultPort || 80;
      requestOptions.port = requestOptions.port || defaultPort;
      requestOptions.host = requestOptions.hostname || requestOptions.host || "localhost";
      requestOptions.hostname ??= requestOptions.host;
      requestOptions.path ??= "/";
      requestOptions.method ??= "GET";

      this.method = requestOptions.method;
      this.path = requestOptions.path;
      this.socketPath = requestOptions.socketPath;
      for (const [name, value] of Object.entries(requestOptions.headers ?? {})) {
        this.setHeader(name, value);
      }
      this.res = null;
      this.aborted = false;
      this.reusedSocket = false;
      if (requestOptions.timeout !== undefined) {
        this.timeout = Number(requestOptions.timeout);
        this.#timeoutMs = this.timeout;
      }
      if (agent) {
        this.shouldKeepAlive = Boolean(
          agent.keepAlive || Number.isFinite(agent.maxSockets),
        );
      } else {
        this.shouldKeepAlive = false;
      }
      if (callback) this.once("response", callback);
      if (this.agent) {
        this.agent.addRequest(this, requestOptions);
      } else {
        this.#directConnect();
      }
    }

    onSocket(socket, error) {
      process.nextTick(() => this.#onSocket(socket, error));
    }

    _write(chunk, encoding, callback) {
      this.#chunks.push(Buffer.from(chunk));
      callback();
    }

    _final(callback) {
      try {
        this.#ended = true;
        this.#maybeSend();
        callback();
      } catch (error) {
        callback(error);
      }
    }

    abort() {
      if (this.aborted) return;
      this.aborted = true;
      process.nextTick(() => this.emit("abort"));
      this.destroy();
    }

    setTimeout(milliseconds, callback) {
      if (this.writableEnded) return this;
      this.#ensureTimeoutListener();
      if (callback) this.once("timeout", callback);
      this.#timeoutMs = milliseconds;
      if (this.socket !== null) this.#applySocketTimeout(this.socket, milliseconds);
      return this;
    }

    destroy(error) {
      if (this.destroyed) return this;
      if (this.writableFinished && this.res?.complete) return this;
      this.socket?.destroy();
      return super.destroy(error);
    }

    #directConnect() {
      let connectionOptions = this.#options;
      if (connectionOptions.path || connectionOptions.socketPath) {
        connectionOptions = { ...this.#options };
        if (connectionOptions.socketPath) {
          connectionOptions.path = connectionOptions.socketPath;
        } else {
          connectionOptions.path = undefined;
        }
      }
      const createConnection = connectionOptions.createConnection;
      if (typeof createConnection !== "function") {
        this.onSocket(net.connect(connectionOptions));
        return;
      }
      let settled = false;
      const oncreate = (error, socket) => {
        if (settled) return;
        settled = true;
        if (error) {
          process.nextTick(() => this.emit("error", error));
        } else {
          this.onSocket(socket);
        }
      };
      try {
        const socket = createConnection(connectionOptions, oncreate);
        if (socket) oncreate(null, socket);
      } catch (error) {
        oncreate(error);
      }
    }

    #onSocket(socket, error) {
      if (error) {
        if (socket && !socket.destroyed) socket.destroy();
        if (!this.destroyed) this.emit("error", error);
        return;
      }
      if (this.destroyed) {
        if (socket && !socket.destroyed) socket.destroy();
        return;
      }
      if (socket === null || socket === undefined) {
        const hangup = new Error("socket hang up");
        hangup.code = "ECONNRESET";
        this.emit("error", hangup);
        return;
      }
      this.socket = socket;
      socket._httpMessage = this;
      const onError = (socketError) => {
        if (socket._httpMessage === this) this.emit("error", socketError);
      };
      this.#socketErrorListener = onError;
      socket.on("error", onError);
      if (this.timeout !== undefined ||
          this.agent?.options?.timeout !== undefined ||
          this.#timeoutMs !== null) {
        this.#ensureTimeoutListener();
      }
      if (this.#timeoutMs !== null) {
        this.#applySocketTimeout(socket, this.#timeoutMs);
      }
      this.emit("socket", socket);
      if (this.destroyed) return;
      if (socket.connecting === true) {
        socket.once(socket.encrypted === true ? "secureConnect" : "connect",
          () => this.#maybeSend());
      } else {
        this.#maybeSend();
      }
    }

    #ensureTimeoutListener() {
      if (this.timeoutCb !== undefined) return;
      this.timeoutCb = () => {
        if (this.socket !== null && this.socket._httpMessage === this) {
          this.emit("timeout");
        }
      };
      if (this.socket !== null) {
        this.socket.once("timeout", this.timeoutCb);
      } else {
        this.once("socket", (socket) => {
          if (this.timeoutCb !== undefined && socket._httpMessage === this) {
            socket.once("timeout", this.timeoutCb);
          }
        });
      }
    }

    #applySocketTimeout(socket, milliseconds) {
      const apply = () => {
        if (!socket.destroyed && socket._httpMessage === this) {
          socket.setTimeout(milliseconds);
        }
      };
      if (socket.connecting === true) {
        socket.once(socket.encrypted === true ? "secureConnect" : "connect", apply);
      } else {
        apply();
      }
    }

    #maybeSend() {
      if (!this.#ended || this.socket === null || this.#sent || this.destroyed) return;
      if (this.socket.connecting === true) return;
      this.#sent = true;
      this.#writeRequest(this.socket);
    }

    #removeSocketListeners(socket) {
      if (this.#socketErrorListener !== null) {
        socket.removeListener("error", this.#socketErrorListener);
        this.#socketErrorListener = null;
      }
      if (this.timeoutCb !== undefined) {
        socket.removeListener("timeout", this.timeoutCb);
        this.timeoutCb = undefined;
      }
    }

    #releaseSocket(socket, keepAlive) {
      this.#removeSocketListeners(socket);
      const complete = () => {
        if (this.#closed) return;
        this.#closed = true;
        this.destroyed = true;
        this.emit("close");
      };
      if (keepAlive && this.agent) {
        process.nextTick(() => {
          complete();
          if (!socket.destroyed) socket.emit("free");
          else socket.destroy();
        });
      } else {
        socket.destroy();
        process.nextTick(complete);
      }
    }

    #detachSocket(socket) {
      this.#removeSocketListeners(socket);
      if (socket._httpMessage === this) socket._httpMessage = null;
      if (this.agent) socket.emit("agentRemove");
    }

    #writeRequest(socket) {
      const options = this.#options;
      const host = options.hostname ?? options.host ?? "localhost";
      const port = options.port === undefined || options.port === null || options.port === ""
        ? (this.#secure ? 443 : 80)
        : Number(options.port);
      const chunks = this.#chunks;
      const body = chunks.length === 0 ? null
        : chunks.length === 1 ? chunks[0]
        : Buffer.concat(chunks);
      const bodyLength = body === null ? 0 : body.length;
      const proxy = this[kProxyConfig];
      const isProxiedHttp = proxy !== undefined && !this.#secure;
      let hasHost = false;
      let hasConnection = false;
      let hasContentLength = false;
      let hasTransferEncoding = false;
      let hasProxyAuth = false;
      let requestTarget = this.path;
      if (isProxiedHttp && !/^https?:\/\//i.test(requestTarget)) {
        const pathPart = requestTarget.startsWith("/") || requestTarget === ""
          ? requestTarget
          : "/" + requestTarget;
        requestTarget = `http://${formatAuthorityHost(host)}:${port}${pathPart}`;
      }
      let head = this.method + " " + requestTarget + " HTTP/1.1\r\n";
      for (const header of this[kHeaders] ?? []) {
        const name = header[0];
        const value = header[1];
        if (name === "host") hasHost = true;
        else if (name === "connection") hasConnection = true;
        else if (name === "content-length") hasContentLength = true;
        else if (name === "transfer-encoding") hasTransferEncoding = true;
        else if (name === "proxy-authorization") hasProxyAuth = true;
        if (Array.isArray(value)) {
          for (const item of value) head += name + ": " + item + "\r\n";
        } else {
          head += name + ": " + value + "\r\n";
        }
      }
      if (!hasHost) head += "host: " + formatAuthorityHost(host) + ":" + port + "\r\n";
      if (isProxiedHttp && proxy.auth !== null && !hasProxyAuth) {
        head += "proxy-authorization: " + proxy.auth + "\r\n";
      }
      if (!hasConnection) {
        head += "connection: " +
          (this.shouldKeepAlive ? "keep-alive" : "close") + "\r\n";
      }
      if (bodyLength > 0 && !hasContentLength && !hasTransferEncoding) {
        head += "content-length: " + bodyLength + "\r\n";
      }
      head += "\r\n";
      this._header = head;
      this._headerSent = true;
      if (bodyLength > 0) {
        writeHeadAndChunkToSocket(socket, head, body);
      } else {
        socket.write(head);
      }
      parseClientResponse(socket, this, this.path, {
        keepAlive: this.shouldKeepAlive,
        release: (candidate, keepAlive) => this.#releaseSocket(candidate, keepAlive),
        upgrade: (candidate) => this.#detachSocket(candidate),
      });
    }
  }

  const parseClientResponse = (socket, request, path, options = {}) => {
    let head = new Head();
    let response = null;
    let keepAlive = Boolean(options.keepAlive);
    let complete = false;
    let finished = false;
    let handedOver = false;

    const cleanup = () => {
      socket.removeListener("data", onData);
      socket.removeListener("end", onEnd);
      socket.removeListener("error", onError);
      socket.removeListener("close", cleanup);
      parser.destroy();
    };

    const finish = () => {
      if (finished) return;
      finished = true;
      response.complete = true;
      response.push(null);
      cleanup();
      options.release?.(socket, keepAlive);
    };

    const parser = new Parser(RESPONSE, {
      onMessageBegin() {
        head.reset();
      },
      onHeaderField: (piece) => head.onField(piece),
      onHeaderValue: (piece) => head.onValue(piece),
      onHeaderPair: (source, ns, ne, vs, ve) => head.onPair(source, ns, ne, vs, ve),
      onTrailerPair: (source, ns, ne, vs, ve) => addTrailer(response, source, ns, ne, vs, ve),
      onBody: (piece) => response?.push(piece),
      onHeadersComplete(statusCode, _, shouldKeepAlive) {
        head.end();
        const message = new IncomingMessage(
          socket,
          null,
          path,
          parser.version,
          head.headers,
          head.rawHeaders,
        );
        message.statusCode = statusCode;
        message.statusMessage = parser.statusText;
        message.req = request;
        request.res = message;
        if (statusCode === 101) {
          response = message;
          return 2;
        }
        // A 1xx answer is informational; the response being waited for follows it.
        if (statusCode < 200) return 0;
        keepAlive = keepAlive && shouldKeepAlive;
        request.shouldKeepAlive = keepAlive;
        response = message;
        request.emit("response", message);
        return request.method === "HEAD" ? 1 : 0;
      },
      onMessageComplete() {
        if (response !== null) complete = true;
      },
    }, http.maxHeaderSize);

    // The message is settled outside the callbacks: the parser still owns the chunk it is
    // executing, and an upgrade hands the socket to the caller at that boundary.
    const settle = () => {
      if (!complete || handedOver) return;
      handedOver = true;
      finish();
    };

    const onData = (chunk) => {
      let rest;
      try {
        rest = parser.execute(chunk);
      } catch (error) {
        if (!(error instanceof ParseError)) throw error;
        cleanup();
        if (response === null) request.emit("error", error);
        else response.destroy(error);
        socket.destroy();
        return;
      }
      settle();
      if (rest === null) return;
      handedOver = true;
      cleanup();
      options.upgrade?.(socket);
      request.emit("upgrade", response, socket, rest);
    };

    const onEnd = () => {
      if (response === null) {
        if (finished) return;
        cleanup();
        const error = new Error("socket hang up");
        error.code = "ECONNRESET";
        request.emit("error", error);
        return;
      }
      try {
        parser.finish();
      } catch (error) {
        if (!(error instanceof ParseError)) throw error;
        cleanup();
        response.destroy(error);
        return;
      }
      settle();
    };

    const onError = (error) => {
      cleanup();
      if (response !== null && !finished) response.destroy(error);
    };

    socket.on("data", onData);
    socket.on("end", onEnd);
    socket.on("error", onError);
    socket.on("close", cleanup);
  };

  const request = (input, options, callback) =>
    new ClientRequest(input, options, callback);

  const get = (input, options, callback) => {
    const req = request(input, options, callback);
    req.end();
    return req;
  };

  const createServer = (options, requestListener) => {
    if (typeof options === "function") {
      requestListener = options;
      options = {};
    }
    return new Server(options, requestListener);
  };

  const { CloseEvent, MessageEvent } = require("node:thinpack/internal/event_impl");

  // Node lazily loads WebSocket from its bundled undici. Thinpack's fetch
  // capability owns that bundle, so the getter only resolves it when packed.
  const lazyWebSocket = () => {
    const builtin = "node:thinpack/internal/undici/websocket";
    if (!(globalThis.__thinpack_builtin_modules ?? []).includes(builtin)) {
      return undefined;
    }
    return globalThis.__thinpack_require__(builtin).WebSocket;
  };

  const ServerExport = new Proxy(Server, {
    apply: (target, _thisArg, args) => new target(...args),
  });

  const http = {
    STATUS_CODES,
    METHODS,
    maxHeaderSize: 16 * 1024,
    IncomingMessage,
    OutgoingMessage,
    ClientRequest,
    ServerResponse,
    Server: ServerExport,
    Agent,
    get globalAgent() {
      return globalAgent;
    },
    set globalAgent(value) {
      globalAgent = value;
    },
    createServer,
    request,
    get,
    isValidHeaderName,
    isValidHeaderValue,
    validateHeaderName,
    validateHeaderValue,
    setMaxIdleHTTPParsers,
    setGlobalProxyFromEnv,
    websocketMask,
    websocketUnmask,
    CloseEvent,
    MessageEvent,
  };

  Object.defineProperty(http, "WebSocket", {
    configurable: true,
    enumerable: true,
    get() {
      return lazyWebSocket();
    },
  });
  globalThis.__thinpack_declare_builtin_exports__("node:http", ["WebSocket"]);

  module.exports = http;
})();
