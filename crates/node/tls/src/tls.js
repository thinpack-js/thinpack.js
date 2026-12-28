(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { Duplex } = require("node:stream");
  const { Socket, isIP } = require("node:net");
  const { EventEmitter } = require("node:events");
  const { codes, opErrorParts, UVException } = require("node:thinpack/internal/errors");
  const { parseAddress } = require("node:thinpack/internal/net/address");

  const notImplemented = (api) => new codes.ERR_NOT_IMPLEMENTED(api);

  const pem = (value) => {
    if (value === undefined || value === null) return "";
    if (Array.isArray(value)) return value.map(pem).join("\n");
    return Buffer.isBuffer(value) ? value.toString("utf8") : String(value);
  };
  const alpnOf = (options) =>
    Array.isArray(options.ALPNProtocols) ? options.ALPNProtocols.join(",") : "";
  const clientAlpnOf = (options) =>
    Array.isArray(options.ALPNProtocols)
      ? options.ALPNProtocols.join(",")
      : options.ALPNProtocols ?? "http/1.1";
  const isDuplex = (value) =>
    value !== null &&
    typeof value === "object" &&
    typeof value.on === "function" &&
    typeof value.read === "function" &&
    typeof value.write === "function" &&
    typeof value.end === "function";
  const streamWrapError = () => {
    const error = new Error("JSStreamSocket requires a byte-mode Duplex");
    error.code = "ERR_STREAM_WRAP";
    return error;
  };

  // Adapted from Node's lib/internal/js_stream_socket.js (Copyright Joyent,
  // Inc. and other Node contributors, MIT) and Deno's
  // ext/node/polyfills/internal/js_stream_socket.js (MIT). It gives TLS a
  // genuine stream handle and is also the class http2-wrapper recovers from
  // `_handle._parentWrap.constructor`. I/O stays in JavaScript; no native
  // handle is invented.
  class JSStreamSocket extends Socket {
    #stream;
    #ended = false;
    #eofQueued = false;
    #sourcePaused = false;
    #flushPending = false;
    #pendingData = [];
    #released = false;

    constructor(stream) {
      super({ allowHalfOpen: stream.allowHalfOpen === true });
      this.#stream = stream;
      this.stream = stream;
      this.encrypted = false;
      // Node's handle is an extensible JSStream object; h1-over-h2 patches
      // `getpeername` on it because a generic Duplex has no peer address.
      this._handle = {};
      stream.pause();
      // Deliver readable data and EOF from a fresh microtask, like a real
      // socket. Forwarding them synchronously through an in-memory Duplex
      // nests the peer's TLS processing and data handlers inside the writer's
      // stack.
      stream.on("data", (chunk) => {
        if (typeof chunk === "string" || stream.readableObjectMode === true) {
          stream.pause();
          this.destroy(streamWrapError());
          return;
        }
        this.#pendingData.push(chunk);
        if (this.#flushPending) {
          if (!this.#sourcePaused) {
            this.#sourcePaused = true;
            stream.pause();
          }
        } else {
          this.#scheduleDataFlush();
        }
      });
      stream.once("end", () => {
        this.#ended = true;
        this.#scheduleDataFlush();
      });
      stream.once("close", () => {
        if (this.destroyed) return;
        if (!this.#ended) {
          this.destroy();
          return;
        }
        // A clean `end` queued EOF on our readable side. Let buffered bytes
        // and that EOF reach the consumer before closing, or a TLS peer's
        // close_notify would be discarded and misread as an unclean EOF.
        if (this.readableEnded) {
          this.destroy();
        } else {
          this.once("end", () => {
            if (!this.destroyed) this.destroy();
          });
        }
      });
      stream.on("error", (error) => {
        if (!this.destroyed) this.destroy(error);
      });
    }

    ref() {
      this.#stream.ref?.();
      return this;
    }

    unref() {
      this.#stream.unref?.();
      return this;
    }

    #scheduleDataFlush() {
      if (this.#flushPending) return;
      this.#flushPending = true;
      queueMicrotask(() => {
        this.#flushPending = false;
        if (this.destroyed) {
          this.#pendingData.length = 0;
          return;
        }
        while (this.#pendingData.length > 0) {
          if (!this.push(this.#pendingData.shift())) {
            this.#sourcePaused = true;
            this.#stream.pause();
            return;
          }
        }
        if (this.#ended) {
          if (!this.#eofQueued) {
            this.#eofQueued = true;
            this.push(null);
          }
          return;
        }
        if (this.#sourcePaused) {
          this.#sourcePaused = false;
          this.#stream.resume();
        }
      });
    }

    _read() {
      if (this.#pendingData.length > 0) {
        this.#scheduleDataFlush();
      } else if (!this.#ended) {
        this.#sourcePaused = false;
        this.#stream.resume();
      }
    }

    _write(chunk, encoding, callback) {
      try {
        this.#stream.write(chunk, callback);
      } catch (error) {
        callback(error);
      }
    }

    _final(callback) {
      this.#stream.end(callback);
    }

    _destroy(error, callback) {
      this.#pendingData.length = 0;
      if (!this.#released) {
        this.#released = true;
        this.#stream.destroy(error);
      }
      callback(error);
    }
  }

  // Shape of Node's TLSWrap for the JavaScript transport path: `_parentWrap` is
  // the real adapter, and the rustls session lives in the ops table behind id.
  class TlsStreamHandle {
    constructor(adapter) {
      this._parentWrap = adapter;
      this.id = 0;
    }
  }

  class SecureContext {
    constructor(options = {}) {
      this.ca = options.ca;
      this.cert = options.cert;
      this.key = options.key;
      this.requestCert = options.requestCert;
      this.ALPNProtocols = options.ALPNProtocols;
    }
  }
  // The legacy subject/issuer and certificate shapes follow Node's
  // `lib/internal/tls/common.js::translatePeerCertificate` and Deno's
  // `ext/node/polyfills/_tls_common.ts`. The field values come from Deno's
  // `ext/node_crypto/x509.rs::Certificate::to_object`.
  const toNameObject = (subject) => {
    const object = Object.create(null);
    if (subject) {
      for (const key of Object.keys(subject)) object[key] = subject[key];
    }
    return object;
  };
  const toCertificateObject = (info) => {
    let infoAccess;
    if (info.infoAccess) {
      infoAccess = Object.create(null);
      for (const [key, values] of info.infoAccess) infoAccess[key] = values;
    }
    return {
      subject: toNameObject(info.subject),
      issuer: toNameObject(info.issuer),
      subjectaltname: info.subjectaltname ?? undefined,
      infoAccess,
      ca: Boolean(info.ca),
      modulus: info.modulus ?? undefined,
      exponent: info.exponent ?? undefined,
      pubkey: info.pubkey
        ? Buffer.from(info.pubkey.buffer, info.pubkey.byteOffset, info.pubkey.byteLength)
        : undefined,
      bits: info.bits ?? undefined,
      valid_from: info.valid_from,
      valid_to: info.valid_to,
      fingerprint: info.fingerprint,
      fingerprint256: info.fingerprint256,
      fingerprint512: info.fingerprint512,
      ext_key_usage: info.ext_key_usage?.length ? info.ext_key_usage : undefined,
      serialNumber: info.serialNumber,
      raw: Buffer.from(info.raw.buffer, info.raw.byteOffset, info.raw.byteLength),
      asn1Curve: info.asn1Curve ?? undefined,
      nistCurve: info.nistCurve ?? undefined,
    };
  };

  // Adapted from Deno `ext/node/polyfills/_tls_wrap.js`:
  // `splitPEMCertificates`, `toLegacyCACertificates`,
  // `sameDistinguishedName`, `completePeerCertificateChainFromCA` and
  // `buildPeerLegacyCertificate`. Node builds this chain inside OpenSSL; the
  // Deno port completes it against the configured CA list in JS.
  const pemCertificatePattern = /-----BEGIN CERTIFICATE-----[\s\S]*?-----END CERTIFICATE-----/g;
  const splitPEMCertificates = (value) => {
    const text = typeof value === "string" ? value : String(value);
    return text.match(pemCertificatePattern) ?? [];
  };
  const pemToDer = (pem) => Buffer.from(
    pem.replace(/-----[^-]+-----/g, "").replace(/\s+/g, ""),
    "base64",
  );
  const parseCertificateValue = (value) => {
    if (typeof value === "string") {
      const parsed = [];
      for (const pem of splitPEMCertificates(value)) {
        parsed.push(ops.op_tls_parse_certificate(pemToDer(pem)));
      }
      return parsed;
    }
    if (value instanceof Uint8Array) {
      const bytes = Buffer.from(value.buffer, value.byteOffset, value.byteLength);
      const text = bytes.toString("utf8");
      if (text.includes("-----BEGIN CERTIFICATE-----")) {
        return parseCertificateValue(text);
      }
      return [ops.op_tls_parse_certificate(bytes)];
    }
    return [];
  };
  const toLegacyCACertificates = (ca) => {
    if (!ca) return [];
    const values = Array.isArray(ca) ? ca : [ca];
    const certificates = [];
    for (const value of values) {
      for (const info of parseCertificateValue(value)) {
        certificates.push(toCertificateObject(info));
      }
    }
    return certificates;
  };
  const sameDistinguishedName = (left, right) => {
    if (left === right) return true;
    if (!left || !right) return false;
    const leftKeys = Object.keys(left);
    const rightKeys = Object.keys(right);
    if (leftKeys.length !== rightKeys.length) return false;
    for (let i = 0; i < leftKeys.length; i += 1) {
      const key = leftKeys[i];
      if (!Object.hasOwn(right, key)) return false;
      const a = left[key];
      const b = right[key];
      if (a === b) continue;
      if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
      for (let j = 0; j < a.length; j += 1) {
        if (a[j] !== b[j]) return false;
      }
    }
    return true;
  };
  const completePeerCertificateChainFromCA = (lastCert, ca) => {
    const caCerts = toLegacyCACertificates(ca);
    let current = lastCert;
    for (;;) {
      if (!current?.issuer ||
          sameDistinguishedName(current.subject, current.issuer)) {
        return current;
      }
      const issuer = caCerts.find(
        (certificate) => sameDistinguishedName(certificate.subject, current.issuer),
      );
      if (!issuer) return current;
      current.issuerCertificate = issuer;
      current = issuer;
    }
  };
  const buildPeerLegacyCertificate = (chainInfos, ca) => {
    if (!chainInfos || chainInfos.length === 0) return {};
    const certificate = toCertificateObject(chainInfos[0]);
    let current = certificate;
    for (let index = 1; index < chainInfos.length; index += 1) {
      const issuer = toCertificateObject(chainInfos[index]);
      current.issuerCertificate = issuer;
      current = issuer;
    }
    current = completePeerCertificateChainFromCA(current, ca);
    if (current.subject && current.issuer &&
        sameDistinguishedName(current.subject, current.issuer)) {
      current.issuerCertificate = current;
    }
    return certificate;
  };

  // Synthetic session buffers adapted from Deno
  // `ext/node/polyfills/_tls_wrap.js` (`SYNTHETIC_SESSION_PREFIXES` and
  // `onConnectSecure`). rustls owns resumption state internally and does not
  // expose an OpenSSL-style SSL_SESSION, so the Buffer encodes the destination
  // it was issued for.
  const sessionKey = (options) =>
    `${options?.servername || options?.host || ""}:${options?.port ?? ""}`;

  const tlsError = (error, syscall, path) => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) return error;
    if (/^-?\d+$/.test(code)) {
      return new UVException({ errno: Number(code), syscall, path });
    }
    const failure = new Error(detail);
    failure.code = code;
    return failure;
  };

  const STREAM_WRITE = 16 * 1024;
  const TLS_NEED_FLUSH = 0xffffffff;
  const EMPTY_UINT8 = new Uint8Array(0);

  class TLSSocket extends Duplex {
    #id = 0;
    #attempt = 0;
    #reading = false;
    #readPending = null;
    #connectPending = null;
    #unrefed = false;
    #released = false;
    #releaseWaiters = [];
    #timeout = null;
    #timeoutDuration = 0;
    #pendingWrite = null;
    #pendingFinal = null;
    #tlsOptions = {};
    #transport = null;
    #streamId = 0;
    #started = false;
    #earlyError = null;
    #secureEstablished = false;
    #peerClosed = false;
    #transportEnded = false;
    #readEnded = false;
    #draining = false;
    #activeDone = null;
    #pumping = false;
    #transportReleased = false;
    #customCheck = null;
    #rejectUnauthorized = true;
    #isServer = false;
    #session = null;
    #pendingSession = null;
    #sessionReused = false;
    #protocol = null;
    #cipher = null;

    constructor(socketOrOptions = {}, tlsOptions) {
      const socket = isDuplex(socketOrOptions) ? socketOrOptions : undefined;
      const options = socket === undefined
        ? socketOrOptions ?? tlsOptions ?? {}
        : tlsOptions ?? {};
      super({
        ...options,
        allowHalfOpen: socket?.allowHalfOpen ?? options.allowHalfOpen ?? false,
      });
      this.encrypted = true;
      this.authorized = false;
      this.alpnProtocol = undefined;
      this.servername = undefined;
      this.connecting = false;
      this.secureConnecting = false;
      this.timeout = 0;
      this.server = options.server;
      this.#isServer = options.isServer === true;
      this.#tlsOptions = options;
      if (options.timeout !== undefined) this.setTimeout(options.timeout);
      if (options.session !== undefined) this.setSession(options.session);
      if (socket !== undefined) {
        this.#attach(socket);
        if (this.#isServer) this.#startStream();
      }
    }

    #attach(stream) {
      this.#transport = new JSStreamSocket(stream);
      if (this.#unrefed) this.#transport.unref();
      this.#transport.on("error", (error) => {
        if (!this.#started) {
          this.#earlyError ??= error;
          return;
        }
        if (!this.destroyed) this.destroy(error);
      });
      this._handle = new TlsStreamHandle(this.#transport);
    }

    #configureIdentity(options) {
      const hook = options.checkServerIdentity ?? module.exports.checkServerIdentity;
      this.#customCheck = hook === checkServerIdentity ? null : hook;
      this.#rejectUnauthorized = options.rejectUnauthorized !== false;
    }

    #identityFailure() {
      if (this.#customCheck === null || this.#isServer) return undefined;
      let failure;
      try {
        failure = this.#customCheck(this.servername, this.getPeerCertificate());
      } catch (error) {
        failure = error;
      }
      if (failure && this.#rejectUnauthorized !== false) {
        return failure instanceof Error ? failure : new Error(String(failure));
      }
      return undefined;
    }

    #setNegotiated(protocol, cipherName, cipherStandard, cipherVersion) {
      this.#protocol = protocol || null;
      this.#cipher = cipherName
        ? { name: cipherName, standardName: cipherStandard, version: cipherVersion }
        : null;
    }

    #setupSyntheticSession() {
      if (this.#protocol === null) return;
      if (this.#protocol === "TLSv1.2") {
        if (!this.#isServer) this.#pendingSession = "tls12";
      } else if (this.#protocol === "TLSv1.3") {
        if (!this.#isServer) {
          this.#pendingSession = "tls13";
          this.prependOnceListener("close", () => this.#emitPendingSession());
        }
      }
    }

    #emitPendingSession() {
      const kind = this.#pendingSession;
      if (kind === null) return;
      this.#pendingSession = null;
      if (this.listenerCount("session") === 0) return;
      if (kind === "tls13") {
        const key = sessionKey(this.#tlsOptions);
        this.emit("session", Buffer.from(`deno-tls13-session-ticket-1:${key}`));
        this.emit("session", Buffer.from(`deno-tls13-session-ticket-2:${key}`));
      } else {
        const session = this.getSession();
        if (session) this.emit("session", session);
      }
    }

    #adopt(id) {
      this.#id = id;
      const [alpn, authorized, reused, protocol, cipherName, cipherStandard, cipherVersion] =
        ops.op_tls_info(id).split("\0");
      this.alpnProtocol = alpn || false;
      this.authorized = authorized === "1";
      this.#sessionReused = reused === "1";
      this.#setNegotiated(protocol, cipherName, cipherStandard, cipherVersion);
      this.connecting = false;
      this.secureConnecting = false;
      this.#secureEstablished = true;
      this.#refreshTimeout();
      const failure = this.#identityFailure();
      if (failure !== undefined) {
        this.destroy(failure);
        return;
      }
      this.#flushWrites();
      this.#setupSyntheticSession();
      this.emit("secureConnect");
      if (this.#pendingSession === "tls12") this.#emitPendingSession();
      this.emit("connect");
      this._read();
    }

    #flushWrites() {
      if (this.#pendingWrite !== null) {
        const { chunk, callback } = this.#pendingWrite;
        this.#pendingWrite = null;
        this.#writeNow(chunk, callback);
        return;
      }
      if (this.#pendingFinal !== null) {
        const callback = this.#pendingFinal;
        this.#pendingFinal = null;
        this.#shutdownNow(callback);
      }
    }

    #writeNow(chunk, callback) {
      this.#refreshTimeout();
      let written;
      try {
        written = ops.op_tls_try_write(this.#id, chunk);
      } catch (error) {
        callback(tlsError(error, "write", this.servername));
        return;
      }
      if (written === chunk.byteLength) {
        if (chunk.byteLength >= this.writableHighWaterMark) {
          queueMicrotask(callback);
        } else {
          callback();
        }
        return;
      }
      const remaining = written === TLS_NEED_FLUSH
        ? EMPTY_UINT8
        : written === 0
          ? chunk
          : chunk.subarray(written);
      ops
        .op_tls_write(this.#id, remaining)
        .then(() => callback())
        .catch((error) => callback(tlsError(error, "write", this.servername)));
    }

    #shutdownNow(callback) {
      ops.op_tls_shutdown(this.#id).then(
        () => callback(),
        (error) => callback(tlsError(error, "shutdown", this.servername)),
      );
    }

    #startStream() {
      if (this.#started || this.#transport === null || this.destroyed) return;
      this.#started = true;
      const options = this.#tlsOptions;
      this.#configureIdentity(options);
      if (this.#earlyError !== null) {
        this.destroy(this.#earlyError);
        return;
      }
      if (this.#transport.destroyed) {
        this.destroy();
        return;
      }
      if (options.isServer === true) {
        this.#isServer = true;
        this.connecting = false;
        this.secureConnecting = false;
        const context = options.secureContext ?? {};
        try {
          this.#streamId = ops.op_tls_stream_server(
            pem(options.cert ?? context.cert),
            pem(options.key ?? context.key),
            pem(options.ca ?? context.ca),
            Boolean(options.requestCert ?? context.requestCert),
            alpnOf({
              ALPNProtocols: options.ALPNProtocols ?? context.ALPNProtocols,
            }),
          );
          this._handle.id = this.#streamId;
        } catch (error) {
          this.destroy(tlsError(error, "handshake"));
          return;
        }
        this.#resumeStreamTransport();
        return;
      }
      const context = options.secureContext ?? {};
      const servername = options.servername || options.host ||
        options.hostname || "localhost";
      this.servername = servername;
      this.connecting = true;
      this.secureConnecting = true;
      try {
        this.#streamId = ops.op_tls_stream_client(
          String(servername),
          pem(options.ca ?? context.ca),
          pem(options.cert ?? context.cert),
          pem(options.key ?? context.key),
          String(clientAlpnOf(options)),
          options.rejectUnauthorized !== false,
          this.#customCheck === null,
        );
        this._handle.id = this.#streamId;
      } catch (error) {
        this.destroy(tlsError(error, "connect", this.servername));
        return;
      }
      this.#resumeStreamTransport();
    }

    #resumeStreamTransport() {
      const transport = this.#transport;
      transport.on("data", (chunk) => this.#onStreamData(chunk));
      transport.once("end", () => this.#onStreamEnd());
      transport.once("close", () => this.#onStreamClose());
      transport.resume();
      this.#pump();
      this.#updateStreamState();
      this.#flushPending();
    }

    #onStreamData(chunk) {
      if (this.destroyed || this.#streamId === 0) return;
      if (chunk.length > 0) this.#refreshTimeout();
      try {
        ops.op_tls_stream_feed(this.#streamId, chunk);
      } catch (error) {
        this.destroy(tlsError(error, "read", this.servername));
        return;
      }
      this.#drainStream();
      if (this.destroyed) return;
      this.#pump();
      this.#flushPending();
    }

    #onStreamEnd() {
      if (this.#transportEnded || this.destroyed) return;
      this.#transportEnded = true;
      if (!this.#started || this.#streamId === 0) {
        if (!this.#readEnded) {
          this.#readEnded = true;
          this.push(null);
        }
        return;
      }
      try {
        ops.op_tls_stream_eof(this.#streamId);
      } catch (error) {
        this.destroy(tlsError(error, "read", this.servername));
        return;
      }
      this.#drainStream();
      if (this.destroyed) return;
      this.#pump();
      this.#flushPending();
    }

    #onStreamClose() {
      if (this.destroyed) return;
      this.#onStreamEnd();
      if (!this.destroyed && !this.#peerClosed) {
        this.destroy(new Error("TLS transport closed"));
      }
    }

    // Pull plaintext into the readable side. A full readable pauses the
    // transport, but buffered rustls plaintext is drained first on every
    // resume, and EOF is queued only after that buffer is empty.
    #drainStream() {
      if (this.#draining || this.#readEnded || this.destroyed || this.#streamId === 0) {
        return false;
      }
      this.#draining = true;
      try {
        let stateUpdated = false;
        for (;;) {
          let chunk;
          try {
            chunk = ops.op_tls_stream_read(this.#streamId);
          } catch (error) {
            this.destroy(tlsError(error, "read", this.servername));
            return false;
          }
          if (chunk.length === 0) break;
          this.#refreshTimeout();
          // The handshake can complete in the same feed as the peer's first
          // application data. Publish authorized/secureConnect before that
          // plaintext reaches user data handlers, and stop if one destroys us.
          if (!stateUpdated) {
            stateUpdated = true;
            this.#updateStreamState();
            if (this.destroyed) return false;
          }
          if (!this.push(chunk)) {
            this.#transport.pause();
            this.#updateStreamState();
            return false;
          }
        }
        this.#updateStreamState();
        if (this.destroyed) return false;
        if (this.#peerClosed && !this.#readEnded) {
          this.#readEnded = true;
          this.push(null);
          return false;
        }
        return true;
      } finally {
        this.#draining = false;
      }
    }

    #updateStreamState() {
      if (this.#streamId === 0 || this.destroyed) return;
      const [
        alpn,
        authorized,
        handshaking,
        peerClosed,
        reused,
        protocol,
        cipherName,
        cipherStandard,
        cipherVersion,
      ] = ops.op_tls_stream_info(this.#streamId).split("\0");
      this.alpnProtocol = alpn || false;
      this.authorized = authorized === "1";
      this.#peerClosed = peerClosed === "1";
      this.#sessionReused = reused === "1";
      this.#setNegotiated(protocol, cipherName, cipherStandard, cipherVersion);
      if (handshaking === "1" || this.#secureEstablished) return;
      const failure = this.#identityFailure();
      if (failure !== undefined) {
        this.destroy(failure);
        return;
      }
      this.#secureEstablished = true;
      this.connecting = false;
      this.secureConnecting = false;
      this.#refreshTimeout();
      this.#setupSyntheticSession();
      this.emit("secureConnect");
      if (this.#pendingSession === "tls12") this.#emitPendingSession();
      this.emit("connect");
      this.emit("secure");
    }

    // One ciphertext write at a time. The next chunk is taken directly from
    // rustls only after the transport reports the previous write complete, and
    // completion arrives on a fresh microtask so a synchronous Duplex cannot
    // re-enter the TLS engine.
    #pump(done = null) {
      if (done !== null) {
        const previous = this.#activeDone;
        this.#activeDone = previous === null
          ? done
          : (error) => {
              previous(error);
              done(error);
            };
      }
      if (this.#transport === null || this.destroyed || this.#pumping) return;
      if (this.#streamId === 0) {
        if (this.#activeDone !== null) {
          this.#finishPump(new Error("Connection closed"));
        }
        return;
      }
      this.#pumping = true;
      // Flush encrypted output from a fresh microtask, matching Deno's
      // JSStreamSocket TLSWrap pump. A synchronous in-memory Duplex must not
      // nest the peer's TLS processing and data handlers in the local stack.
      queueMicrotask(() => {
        if (this.destroyed) {
          this.#pumping = false;
          return;
        }
        if (this.#streamId === 0) {
          this.#finishPump(new Error("Connection closed"));
          return;
        }
        this.#pumpOnce();
      });
    }

    #pumpOnce() {
      let chunk;
      try {
        chunk = ops.op_tls_stream_output(this.#streamId);
      } catch (error) {
        const failure = tlsError(error, "write", this.servername);
        this.#finishPump(failure);
        this.destroy(failure);
        return;
      }
      if (chunk.length === 0) {
        this.#finishPump();
        return;
      }
      try {
        this.#transport.write(chunk, (error) => {
          queueMicrotask(() => {
            if (this.destroyed) {
              this.#pumping = false;
              return;
            }
            if (error) {
              this.#finishPump(error);
              this.destroy(error);
              return;
            }
            this.#pumpOnce();
          });
        });
      } catch (error) {
        this.#finishPump(error);
        this.destroy(error);
      }
    }

    #finishPump(error = null) {
      this.#pumping = false;
      const done = this.#activeDone;
      this.#activeDone = null;
      if (done !== null) done(error ?? undefined);
    }

    #writeStream(chunk, callback) {
      const step = (offset) => {
        if (this.destroyed || this.#streamId === 0) {
          callback(new Error("Connection closed"));
          return;
        }
        const end = Math.min(offset + STREAM_WRITE, chunk.length);
        try {
          ops.op_tls_stream_write(
            this.#streamId,
            chunk.subarray(offset, end),
          );
        } catch (error) {
          callback(tlsError(error, "write", this.servername));
          return;
        }
        if (end === chunk.length) {
          this.#pump(callback);
        } else {
          // A transport error belongs to the user's write. Do not queue the
          // remaining plaintext slices as though the previous one succeeded.
          this.#pump((error) => {
            if (error) callback(error);
            else step(end);
          });
        }
      };
      step(0);
    }

    #shutdownStream(callback) {
      if (this.#streamId === 0) {
        callback();
        return;
      }
      try {
        ops.op_tls_stream_shutdown(this.#streamId);
      } catch (error) {
        callback(tlsError(error, "shutdown", this.servername));
        return;
      }
      // Flush close_notify before completing the writable side. Do not end
      // the underlying Duplex here: a half-open peer may still be reading the
      // reply while the transport closes on destroy after both TLS directions
      // have finished, matching Deno's JSStreamSocket TLSWrap wrapper.
      this.#pump(callback);
    }

    #flushPending() {
      if (!this.#secureEstablished || this.#streamId === 0 || this.destroyed) return;
      if (this.#pendingWrite !== null) {
        const { chunk, callback } = this.#pendingWrite;
        this.#pendingWrite = null;
        this.#writeStream(chunk, callback);
        return;
      }
      if (this.#pendingFinal !== null) {
        const callback = this.#pendingFinal;
        this.#pendingFinal = null;
        this.#shutdownStream(callback);
      }
    }

    #releaseStream(error) {
      const failure = error ?? new Error("Connection closed");
      this.#pumping = false;
      if (this.#streamId !== 0) {
        ops.op_tls_stream_close(this.#streamId);
        this.#streamId = 0;
      }
      if (this.#activeDone !== null) {
        const done = this.#activeDone;
        this.#activeDone = null;
        done(failure);
      }
      if (this.#pendingWrite !== null) {
        const { callback } = this.#pendingWrite;
        this.#pendingWrite = null;
        callback(failure);
      }
      if (this.#pendingFinal !== null) {
        const callback = this.#pendingFinal;
        this.#pendingFinal = null;
        callback(failure);
      }
      if (!this.#transportReleased) {
        this.#transportReleased = true;
        this.#transport.destroy(error);
      }
      this._handle = null;
      this.connecting = false;
      this.secureConnecting = false;
    }

    connect(options = {}) {
      if (this.#transport !== null) {
        if (this.#streamId === 0) {
          this.#tlsOptions = { ...this.#tlsOptions, ...options };
          this.#startStream();
        }
        return this;
      }
      this.#tlsOptions = { ...this.#tlsOptions, ...options };
      if (options.timeout !== undefined) this.setTimeout(options.timeout);
      if (options.session !== undefined) this.setSession(options.session);
      const connectionOptions = this.#tlsOptions;
      const path = typeof connectionOptions.path === "string"
        ? connectionOptions.path
        : undefined;
      const port = Number(connectionOptions.port ?? 443);
      const host = connectionOptions.host ?? connectionOptions.hostname ?? "localhost";
      const servername = connectionOptions.servername || host;
      this.servername = servername;
      this.#configureIdentity(connectionOptions);
      const verifyHostname = this.#customCheck === null;
      const upgrade = connectionOptions.socket;
      if (upgrade !== undefined && upgrade._thinpackConnectionId === undefined) {
        if (!isDuplex(upgrade)) {
          this.destroy(notImplemented("tls.connect with a non-thinpack socket"));
          return this;
        }
        this.#attach(upgrade);
        this.#startStream();
        return this;
      }
      this.connecting = true;
      this.#attempt = (TLSSocket.nextAttempt = (TLSSocket.nextAttempt ?? 0) + 1);
      const alpn = clientAlpnOf(connectionOptions);
      const context = connectionOptions.secureContext ?? {};
      const ca = pem(connectionOptions.ca ?? context.ca);
      const cert = pem(connectionOptions.cert ?? context.cert);
      const key = pem(connectionOptions.key ?? context.key);
      const rejectUnauthorized = connectionOptions.rejectUnauthorized !== false;
      const track = (promise) => {
        this.#connectPending = promise;
        if (this.#unrefed) core.unrefOpPromise(promise);
        return promise;
      };
      const operation = upgrade !== undefined && upgrade._thinpackConnectionId !== undefined
        ? (async () => {
            const tcpId = upgrade._thinpackConnectionId;
            upgrade._thinpackUpgraded = true;
            await upgrade._thinpackReleaseSocket?.();
            return track(ops.op_tls_connect_over(
              tcpId,
              String(servername),
              ca,
              cert,
              key,
              String(alpn),
              rejectUnauthorized,
              verifyHostname,
              this.#attempt,
            ));
          })()
        : path !== undefined
          ? track(ops.op_tls_connect_unix(
              path,
              String(servername),
              ca,
              cert,
              key,
              String(alpn),
              rejectUnauthorized,
              verifyHostname,
              this.#attempt,
            ))
          : track(ops.op_tls_connect(
              String(host),
              port,
              String(servername),
              ca,
              cert,
              key,
              String(alpn),
              rejectUnauthorized,
              verifyHostname,
              this.#attempt,
            ));
      operation
        .then((id) => {
          this.#connectPending = null;
          if (this.destroyed) {
            ops.op_tls_close(id);
            return;
          }
          this.#adopt(id);
        })
        .catch((error) => {
          this.#connectPending = null;
          this.connecting = false;
          this.destroy(tlsError(error, "connect", path ?? `${host}:${port}`));
        });
      return this;
    }
    _acceptServer(id) {
      this.#id = id;
      const [alpn, authorized, reused, protocol, cipherName, cipherStandard, cipherVersion] =
        ops.op_tls_info(id).split("\0");
      this.alpnProtocol = alpn || false;
      this.authorized = authorized === "1";
      this.#sessionReused = reused === "1";
      this.#setNegotiated(protocol, cipherName, cipherStandard, cipherVersion);
      this.encrypted = true;
      this.connecting = false;
      this.#secureEstablished = true;
      this.#setupSyntheticSession();
      this._read();
    }

    _start() {
      if (this.#transport !== null) this.#startStream();
    }

    _read() {
      if (this.#transport !== null) {
        if (!this.#started || this.destroyed) return;
        if (!this.#drainStream()) return;
        if (!this.#transportEnded) this.#transport.resume();
        return;
      }
      if (this.#released || this.#reading || this.#id === 0) return;
      this.#reading = true;
      const pump = () => {
        const pending = ops.op_tls_read(this.#id);
        this.#readPending = pending;
        if (this.#unrefed) core.unrefOpPromise(pending);
        pending
          .then((chunk) => {
            this.#readPending = null;
            if (this.#released) {
              this.#reading = false;
              this.#settleRelease();
              return;
            }
            if (this.destroyed) {
              this.#reading = false;
              return;
            }
            if (chunk.length === 0) {
              this.#reading = false;
              this.push(null);
              return;
            }
            this.#refreshTimeout();
            const wantsMore = this.push(
              Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength),
            );
            if (this.#released) {
              this.#reading = false;
              this.#settleRelease();
            } else if (wantsMore && !this.destroyed) {
              pump();
            } else {
              this.#reading = false;
            }
          })
          .catch((error) => {
            this.#readPending = null;
            this.#reading = false;
            if (this.#released) {
              this.#settleRelease();
              return;
            }
            if (!this.destroyed) {
              this.destroy(tlsError(error, "read", this.servername));
            }
          });
      };
      pump();
    }
    _thinpackReleaseTls() {
      this.#released = true;
      if (this.#readPending !== null) ops.op_tls_cancel_read(this.#id);
      if (!this.#reading) return Promise.resolve();
      return new Promise((resolve) => this.#releaseWaiters.push(resolve));
    }

    get _thinpackTlsId() {
      return this.#id;
    }

    #settleRelease() {
      const waiters = this.#releaseWaiters;
      this.#releaseWaiters = [];
      for (const resolve of waiters) resolve();
    }

    _write(chunk, encoding, callback) {
      this.#refreshTimeout();
      if (this.#transport !== null) {
        if (!this.#secureEstablished || this.#streamId === 0) {
          this.#pendingWrite = { chunk, callback };
          return;
        }
        this.#writeStream(chunk, callback);
        return;
      }
      if (this.#id === 0) {
        this.#pendingWrite = { chunk, callback };
        return;
      }
      this.#writeNow(chunk, callback);
    }

    _final(callback) {
      if (this.#transport !== null) {
        if (!this.#secureEstablished || this.#streamId === 0) {
          if (this.#pendingFinal !== null) {
            this.#pendingFinal(new Error("Connection closed"));
          }
          this.#pendingFinal = callback;
          return;
        }
        this.#shutdownStream(callback);
        return;
      }
      if (this.#id === 0) {
        this.#pendingFinal = callback;
        return;
      }
      this.#shutdownNow(callback);
    }

    _destroy(error, callback) {
      if (this.#timeout) {
        clearTimeout(this.#timeout);
        this.#timeout = null;
      }
      if (this.#transport !== null) {
        this.#releaseStream(error);
        callback(error);
        return;
      }
      const pending = this.#pendingWrite;
      this.#pendingWrite = null;
      if (pending !== null) {
        pending.callback(error ?? new Error("Connection closed"));
      }
      if (this.#pendingFinal) {
        const finalCallback = this.#pendingFinal;
        this.#pendingFinal = null;
        finalCallback(error ?? new Error("Connection closed"));
      }
      if (this.#released) {
        this.#id = 0;
        callback(error);
        return;
      }
      if (this.#id !== 0) {
        ops.op_tls_close(this.#id);
        this.#id = 0;
      } else if (this.#attempt !== 0) {
        ops.op_tls_cancel_connect(this.#attempt);
      }
      this.connecting = false;
      callback(error);
    }

    #refreshTimeout() {
      if (this.#timeoutDuration === 0) return;
      if (this.#timeout !== null) {
        this.#timeout.refresh();
        return;
      }
      this.#timeout = setTimeout(() => {
        this.#timeout = null;
        this.emit("timeout");
      }, this.#timeoutDuration);
      this.#timeout.unref?.();
    }

    setTimeout(milliseconds, callback) {
      if (milliseconds !== this.#timeoutDuration) {
        if (this.#timeout) clearTimeout(this.#timeout);
        this.#timeout = null;
        this.#timeoutDuration = milliseconds;
      }
      this.timeout = milliseconds;
      if (callback) {
        if (milliseconds > 0) this.once("timeout", callback);
        else this.removeListener("timeout", callback);
      }
      if (milliseconds > 0) this.#refreshTimeout();
      else if (this.#timeout) {
        clearTimeout(this.#timeout);
        this.#timeout = null;
      }
      return this;
    }

    setNoDelay() {
      return this;
    }

    setKeepAlive() {
      return this;
    }

    #peerCertificateChain() {
      const id = this.#transport !== null ? this.#streamId : this.#id;
      if (id === 0) return [];
      try {
        const chain = this.#transport !== null
          ? ops.op_tls_stream_peer_certificates(id)
          : ops.op_tls_peer_certificates(id);
        return Array.isArray(chain) ? chain : [];
      } catch {
        return [];
      }
    }

    getPeerCertificate(detailed = false) {
      const chain = this.#peerCertificateChain();
      if (chain.length === 0) return {};
      if (detailed !== true) return toCertificateObject(chain[0]);
      const context = this.#tlsOptions.secureContext ?? {};
      return buildPeerLegacyCertificate(chain, this.#tlsOptions.ca ?? context.ca);
    }

    getSession() {
      if (!this.#secureEstablished) return undefined;
      if (this.#session === null && this.#protocol !== null) {
        const key = sessionKey(this.#tlsOptions);
        if (this.#protocol === "TLSv1.2") {
          this.#session = Buffer.from(`deno-tls12-session:${key}`);
        } else if (this.#protocol === "TLSv1.3") {
          this.#session = Buffer.from(`deno-tls13-dummy-session:${key}`);
        }
      }
      return this.#session ?? undefined;
    }

    setSession(session) {
      if (typeof session === "string") session = Buffer.from(session, "latin1");
      this.#session = session ? Buffer.from(session) : null;
    }

    isSessionReused() {
      return this.#sessionReused;
    }

    getProtocol() {
      return this.#secureEstablished ? this.#protocol : null;
    }

    getCipher() {
      return this.#secureEstablished ? this.#cipher : null;
    }

    ref() {
      this.#unrefed = false;
      if (this.#readPending !== null) core.refOpPromise(this.#readPending);
      if (this.#connectPending !== null) core.refOpPromise(this.#connectPending);
      this.#transport?.ref?.();
      return this;
    }

    unref() {
      this.#unrefed = true;
      if (this.#readPending !== null) core.unrefOpPromise(this.#readPending);
      if (this.#connectPending !== null) core.unrefOpPromise(this.#connectPending);
      this.#transport?.unref?.();
      return this;
    }
  }

  const connect = (...args) => {
    let options = args[0];
    let callback = args[args.length - 1];
    if (typeof callback !== "function") callback = undefined;
    if (typeof options === "number" ||
        (typeof options === "string" && !Number.isNaN(Number(options)))) {
      options = { port: Number(options), host: typeof args[1] === "string" ? args[1] : undefined };
    } else if (typeof options === "string") {
      options = {
        path: options,
        ...(typeof args[1] === "object" && args[1] !== null ? args[1] : {}),
      };
    } else {
      options = { ...options };
    }
    if (options.socket !== undefined &&
        options.socket._thinpackConnectionId === undefined &&
        isDuplex(options.socket)) {
      const socket = new TLSSocket(options.socket, options);
      if (callback) socket.once("secureConnect", callback);
      socket._start();
      return socket;
    }
    const socket = new TLSSocket(options);
    if (callback) socket.once("secureConnect", callback);
    return socket.connect(options);
  };

  class Server extends EventEmitter {
    #listenerId = 0;
    #accepting = null;
    #unrefed = false;
    #closed = false;
    #options;
    #local = "";
    #path = null;

    constructor(options, listener) {
      super();
      if (typeof options === "function") {
        listener = options;
        options = {};
      }
      this.#options = options ?? {};
      this.listening = false;
      if (listener) this.on("secureConnection", listener);
    }

    listen(...args) {
      let options = args[0];
      let callback = args[args.length - 1];
      if (typeof callback !== "function") callback = undefined;
      const numericString = typeof options === "string" && !Number.isNaN(Number(options));
      if (typeof options === "number" || numericString) {
        options = {
          port: Number(options),
          host: typeof args[1] === "string" ? args[1] : undefined,
        };
      } else if (typeof options === "string") {
        options = { path: options };
      } else if (typeof args[1] === "string") {
        options = { ...options, host: args[1] };
      } else {
        options = { ...options };
      }
      const path = typeof options.path === "string" ? options.path : undefined;
      const port = Number(options.port ?? 0);
      const host = options.host ?? "0.0.0.0";
      const source = this.#options;
      const alpn = alpnOf(source);
      const pending = Promise.resolve().then(() => path !== undefined
        ? ops.op_tls_listen_unix(
            path,
            pem(source.cert),
            pem(source.key),
            pem(source.ca),
            Boolean(source.requestCert),
            alpn,
          )
        : ops.op_tls_listen(
            String(host),
            port,
            pem(source.cert),
            pem(source.key),
            pem(source.ca),
            Boolean(source.requestCert),
            alpn,
          ));
      pending
        .then((payload) => {
          const [id, local] = payload.split("\0");
          this.#listenerId = Number(id);
          this.#local = local;
          this.#path = path ?? null;
          this.listening = true;
          this.emit("listening");
          if (callback) callback.call(this);
          this.#accept();
        })
        .catch((error) => {
          this.emit("error", tlsError(error, "listen", path ?? `${host}:${port}`));
        });
      return this;
    }

    async #accept() {
      while (!this.#closed && this.#listenerId !== 0) {
        try {
          const pending = ops.op_tls_accept(this.#listenerId);
          this.#accepting = pending;
          if (this.#unrefed) core.unrefOpPromise(pending);
          const id = await pending;
          this.#accepting = null;
          if (this.#closed) {
            ops.op_tls_close(id);
            break;
          }
          const socket = new TLSSocket({
            isServer: true,
            secureContext: this.#options,
          });
          socket.server = this;
          socket._acceptServer(id);
          this.emit("secureConnection", socket);
        } catch (error) {
          this.#accepting = null;
          if (this.#closed) break;
          this.emit("tlsClientError", tlsError(error, "handshake"));
        }
      }
    }

    address() {
      if (this.#local === "") return null;
      if (this.#path !== null) return this.#path;
      return parseAddress(this.#local);
    }
    setSecureContext(options = {}) {
      const next = { ...this.#options, ...options };
      next.cert = options.cert;
      next.key = options.key;
      next.ca = options.ca;
      this.#options = next;
      if (this.#listenerId !== 0) {
        ops.op_tls_set_secure_context(
          this.#listenerId,
          pem(next.cert),
          pem(next.key),
          pem(next.ca),
          Boolean(next.requestCert),
          alpnOf(next),
        );
      }
    }

    close(callback) {
      if (this.#closed) {
        if (callback) queueMicrotask(callback);
        return this;
      }
      this.#closed = true;
      if (this.#listenerId !== 0) {
        ops.op_tls_listener_close(this.#listenerId);
        this.#listenerId = 0;
      }
      queueMicrotask(() => {
        this.emit("close");
        if (callback) callback();
      });
      return this;
    }

    ref() {
      this.#unrefed = false;
      if (this.#accepting !== null) core.refOpPromise(this.#accepting);
      return this;
    }

    unref() {
      this.#unrefed = true;
      if (this.#accepting !== null) core.unrefOpPromise(this.#accepting);
      return this;
    }
  }

  // -------------------------------------------------------------------------
  // checkServerIdentity - certificate hostname verification
  //
  // Adapted from Deno `ext/node/polyfills/_tls_wrap.js` (itself ported from
  // Node.js `lib/tls.js::checkServerIdentity`, MIT).
  // -------------------------------------------------------------------------

  const canonicalizeIP = (ip) => ops.op_tls_canonicalize_ipv4_address(ip);
  const domainToASCII = (hostname) => {
    try {
      const internalUrl = require("node:thinpack/internal/url");
      if (typeof internalUrl.domainToASCII === "function") {
        return internalUrl.domainToASCII(hostname);
      }
    } catch {
      // IDNA support is an optional capability; fail closed below.
    }
    return "";
  };

  const jsonStringPattern =
    /^"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/;
  const fqdnDotPattern = /[.]$/;
  const upperCasePattern = /[A-Z]/g;
  const nonAsciiPattern = /[^\u0021-\u007F]/u;

  const splitEscapedAltNames = (altNames) => {
    const result = [];
    let currentToken = "";
    let offset = 0;
    while (offset !== altNames.length) {
      const nextSep = altNames.indexOf(",", offset);
      const nextQuote = altNames.indexOf('"', offset);
      if (nextQuote !== -1 && (nextSep === -1 || nextQuote < nextSep)) {
        currentToken += altNames.substring(offset, nextQuote);
        const match = jsonStringPattern.exec(altNames.substring(nextQuote));
        if (!match) {
          const error = new Error("Invalid alt name format");
          error.code = "ERR_TLS_CERT_ALTNAME_FORMAT";
          throw error;
        }
        currentToken += JSON.parse(match[0]);
        offset = nextQuote + match[0].length;
      } else if (nextSep !== -1) {
        currentToken += altNames.substring(offset, nextSep);
        result.push(currentToken);
        currentToken = "";
        offset = nextSep + 2;
      } else {
        currentToken += altNames.substring(offset);
        offset = altNames.length;
      }
    }
    result.push(currentToken);
    return result;
  };

  const unfqdn = (host) => host.replace(fqdnDotPattern, "");
  const toLowerCase = (c) => String.fromCharCode(32 + c.charCodeAt(0));
  const splitHost = (host) =>
    unfqdn(host).replace(upperCasePattern, toLowerCase).split(".");

  const check = (hostParts, pattern, wildcards) => {
    if (!pattern) return false;
    const patternParts = splitHost(pattern);
    if (hostParts.length !== patternParts.length) return false;
    if (patternParts.includes("")) return false;
    const isBad = (value) => nonAsciiPattern.test(value);
    if (patternParts.some(isBad)) return false;

    for (let i = hostParts.length - 1; i > 0; i -= 1) {
      if (hostParts[i] !== patternParts[i]) return false;
    }

    const hostSubdomain = hostParts[0];
    const patternSubdomain = patternParts[0];
    const patternSubdomainParts = patternSubdomain.split("*", 3);
    if (patternSubdomainParts.length === 1 ||
        patternSubdomain.includes("xn--")) {
      return hostSubdomain === patternSubdomain;
    }
    if (!wildcards) return false;
    if (patternSubdomainParts.length > 2) return false;
    if (patternParts.length <= 2) return false;

    const [prefix, suffix] = patternSubdomainParts;
    if (prefix.length + suffix.length > hostSubdomain.length) return false;
    if (!hostSubdomain.startsWith(prefix)) return false;
    if (!hostSubdomain.endsWith(suffix)) return false;
    return true;
  };

  const certAltNameError = (reason, hostname, cert) => {
    const error = new Error(
      `Hostname/IP does not match certificate's altnames: ${reason}`,
    );
    error.code = "ERR_TLS_CERT_ALTNAME_INVALID";
    error.reason = reason;
    error.host = hostname;
    error.cert = cert;
    return error;
  };

  const checkServerIdentity = (hostname, cert) => {
    const subject = cert.subject;
    const altNames = cert.subjectaltname;
    const dnsNames = [];
    const ips = [];

    hostname = "" + hostname;

    if (altNames) {
      const splitAltNames = altNames.includes('"')
        ? splitEscapedAltNames(altNames)
        : altNames.split(", ");
      for (const name of splitAltNames) {
        if (name.startsWith("DNS:")) {
          dnsNames.push(name.slice(4));
        } else if (name.startsWith("IP Address:")) {
          ips.push(canonicalizeIP(name.slice(11)));
        }
      }
    }

    let valid = false;
    let reason = "Unknown reason";

    // Remove trailing dots for error messages and matching.
    hostname = unfqdn(hostname);

    // An IP literal must not be IDNA-normalized. Match IP hosts against the
    // hostname as given; `isIP` rejects non-ASCII so there is no IDNA
    // confusion to guard against here.
    if (isIP(hostname)) {
      valid = ips.includes(canonicalizeIP(hostname));
      if (!valid) {
        reason = `IP: ${hostname} is not in the cert's list: ${ips.join(", ")}`;
      }
    } else if (dnsNames.length > 0 || subject?.CN) {
      const hostParts = splitHost(
        nonAsciiPattern.test(hostname) ? domainToASCII(hostname) : hostname,
      );
      const wildcard = (pattern) => check(hostParts, pattern, true);
      if (dnsNames.length > 0) {
        valid = dnsNames.some(wildcard);
        if (!valid) {
          reason = `Host: ${hostname}. is not in the cert's altnames: ${altNames}`;
        }
      } else {
        const cn = subject.CN;
        if (Array.isArray(cn)) {
          valid = cn.some(wildcard);
        } else if (cn) {
          valid = wildcard(cn);
        }
        if (!valid) reason = `Host: ${hostname}. is not cert's CN: ${cn}`;
      }
    } else {
      reason = "Cert does not contain a DNS name";
    }

    if (!valid) return certAltNameError(reason, hostname, cert);
    return undefined;
  };

  // Adapted from Deno `ext/node/polyfills/tls.ts::getCACertificates` and Node
  // `lib/tls.js::getCACertificates`: validate the type, cache the frozen list,
  // and expose `rootCertificates`.
  const caCertificateCache = new Map();
  const getCACertificates = (type = "default") => {
    if (typeof type !== "string") {
      throw new codes.ERR_INVALID_ARG_TYPE("type", "string", type);
    }
    if (type !== "default" && type !== "system" &&
        type !== "bundled" && type !== "extra") {
      throw new codes.ERR_INVALID_ARG_VALUE("type", type);
    }
    let certificates = caCertificateCache.get(type);
    if (certificates === undefined) {
      certificates = Object.freeze(ops.op_tls_ca_certificates(type));
      caCertificateCache.set(type, certificates);
    }
    return certificates;
  };

  const callable = (Ctor) =>
    new Proxy(Ctor, {
      apply: (target, _thisArg, args) => new target(...args),
    });

  module.exports = {
    TLSSocket: callable(TLSSocket),
    Server: callable(Server),
    SecureContext,
    createServer: (options, listener) => new Server(options, listener),
    connect,
    createSecureContext: (options) => new SecureContext(options),
    checkServerIdentity,
    getCACertificates,
    DEFAULT_MIN_VERSION: "TLSv1.2",
    DEFAULT_MAX_VERSION: "TLSv1.3",
  };
  Object.defineProperty(module.exports, "rootCertificates", {
    __proto__: null,
    configurable: false,
    enumerable: true,
    get: () => getCACertificates("bundled"),
  });
})();
