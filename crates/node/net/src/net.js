(() => {
  const core = globalThis.__thinpack.core;
  const {
    op_net_accept,
    op_net_cancel_connect,
    op_net_cancel_read,
    op_net_close,
    op_net_close_listener,
    op_net_connect,
    op_net_connect_unix,
    op_net_from_fd,
    op_net_info,
    op_net_listen,
    op_net_listen_fd,
    op_net_listen_info,
    op_net_listen_unix,
    op_net_read,
    op_net_set_keep_alive,
    op_net_set_no_delay,
    op_net_shutdown,
    op_net_try_write,
    op_net_try_writev,
    op_net_write,
  } = core.ops;
  const { refOpPromise, unrefOpPromise } = core;
  const { Duplex } = require("node:stream");
  const { EventEmitter } = require("node:events");
  const { codes, opErrorParts } = require("node:thinpack/internal/errors");
  const { BlockList, SocketAddress } = require("node:thinpack/internal/blocklist");
  const { isIP, isIPv4, isIPv6 } = require("node:thinpack/internal/net");
  const { UVException } = require("node:thinpack/internal/errors");
  const { parseAddress } = require("node:thinpack/internal/net/address");
  // Set by the cluster child; absent in a primary or a process that does not use cluster.
  const kClusterListen = Symbol.for("thinpack.cluster.listen");

  // Node's active socket handles keep the event loop alive even when user code drops the
  // only JS reference. The runtime's lifetime follows pending ops, so retain the socket
  // object (and with it its read pump) until it closes.
  const activeSockets = new Set();
  const invalidFdType = (type) => {
    const error = new TypeError(`Unsupported fd type: ${type}`);
    error.code = "ERR_INVALID_FD_TYPE";
    return error;
  };
  const socketError = (error, syscall, path) => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) {
      const errno = Number(code);
      return Number.isInteger(errno) ? new UVException({ errno, syscall, path }) : error;
    }
    if (/^-?\d+$/.test(code)) return new UVException({ errno: Number(code), syscall, path });
    if (code === "ERR_INVALID_FD_TYPE") return invalidFdType(detail);
    const failure = new Error(detail);
    failure.code = code;
    return failure;
  };
  const socketOptions = (args) => {
    const first = args[0];
    if (typeof first === "number" ||
        (typeof first === "string" && !Number.isNaN(Number(first)))) {
      return { port: first, host: typeof args[1] === "string" ? args[1] : undefined };
    }
    if (typeof first === "string") return { path: first };
    return { ...first };
  };

  const lastFunction = (args) => {
    for (let index = args.length - 1; index >= 0; index -= 1) {
      if (typeof args[index] === "function") return args[index];
    }
    return undefined;
  };

  // Streams encode string writes through the generic Buffer.from path, which is
  // comparatively expensive for the short ASCII headers and payloads network code
  // sends (callers only use this path for short strings; longer strings encode
  // through the stream's native write op). Non-ASCII and other encodings keep the
  // stream's normal conversion.
  const FastBuffer = Buffer[Symbol.species];
  const asciiBuffer = (chunk, encoding) => {
    if (typeof encoding === "function") encoding = undefined;
    if (encoding !== undefined && encoding !== null && encoding !== "" &&
        encoding !== "utf8" && encoding !== "utf-8" &&
        encoding !== "latin1" && encoding !== "binary" && encoding !== "ascii") {
      return null;
    }
    const length = chunk.length;
    const bytes = new FastBuffer(length);
    for (let index = 0; index < length; index += 1) {
      const code = chunk.charCodeAt(index);
      if (code > 127) return null;
      bytes[index] = code;
    }
    return bytes;
  };

  class Socket extends Duplex {
    #id = 0;
    #connecting = false;
    #isStream = false;
    #handle = null;
    #timeout = null;
    #timeoutDuration = 0;
    #reading = false;
    #readPending = null;
    #connectPending = null;
    #unrefed = false;
    #released = false;
    #releaseWaiters = [];
    #attempt = 0;
    #localFamily = undefined;
    #pending = null;
    #writeCallback = null;

    #readSuccess = (chunk) => {
      try {
        this.#onReadChunk(chunk);
      } catch (error) {
        this.#readError(error);
      }
    };

    #readFailure = (error) => {
      this.#readError(error);
    };

    #writeSuccess = (written) => {
      const callback = this.#writeCallback;
      this.#writeCallback = null;
      this.bytesWritten += written;
      callback();
    };

    #writeFailure = (error) => {
      const callback = this.#writeCallback;
      this.#writeCallback = null;
      callback(socketError(error, "write", this.remoteAddress));
    };

    constructor(options = {}) {
      super({ ...options, allowHalfOpen: options.allowHalfOpen ?? false });
      this.connecting = false;
      this.encrypted = false;
      this.timeout = 0;
      this.remoteAddress = undefined;
      this.remotePort = undefined;
      this.remoteFamily = undefined;
      this.localAddress = undefined;
      this.localPort = undefined;
      this.bytesRead = 0;
      this.bytesWritten = 0;
      if (options.handle) {
        this.#adopt(options.handle);
      } else if (options.fd !== undefined) {
        this.#adoptFd(options.fd);
      }
    }

    write(chunk, encoding, callback) {
      if (typeof chunk === "string" && chunk.length <= 48 &&
          this._writableState?.decodeStrings !== false) {
        const bytes = asciiBuffer(chunk, encoding);
        if (bytes !== null) {
          chunk = bytes;
          if (typeof encoding !== "function") encoding = undefined;
        }
      }
      return Duplex.prototype.write.call(this, chunk, encoding, callback);
    }

    end(chunk, encoding, callback) {
      if (typeof chunk === "string" && chunk.length <= 48 &&
          this._writableState?.decodeStrings !== false) {
        const bytes = asciiBuffer(chunk, encoding);
        if (bytes !== null) {
          chunk = bytes;
          if (typeof encoding !== "function") encoding = undefined;
        }
      }
      return Duplex.prototype.end.call(this, chunk, encoding, callback);
    }

    get pending() {
      return this.#connecting;
    }

    get readyState() {
      if (this.connecting) return "opening";
      if (this.readable && this.writable) return "open";
      if (this.readable) return "readOnly";
      if (this.writable) return "writeOnly";
      return "closed";
    }
    #adoptFd(fd) {
      if (!Number.isInteger(fd) || fd < 0) {
        throw new codes.ERR_INVALID_ARG_TYPE("options.fd", "integer", fd);
      }
      let id;
      try {
        id = op_net_from_fd(fd);
      } catch (error) {
        throw socketError(error, "open");
      }
      this.#adopt(id);
    }

    #adopt(id) {
      this.#id = id;
      activeSockets.add(this);
      this.once("close", () => activeSockets.delete(this));
      this._thinpackConnectionId = id;
      const [kind, localRaw, remoteRaw] = op_net_info(id).split("\0");
      this.connecting = false;
      this.#connecting = false;
      if (kind !== "tcp") {
        this.#isStream = true;
      } else {
        const local = parseAddress(localRaw);
        const remote = parseAddress(remoteRaw);
        this.localAddress = local.address;
        this.localPort = local.port;
        this.#localFamily = local.family;
        this.remoteAddress = remote.address;
        this.remotePort = remote.port;
        this.remoteFamily = remote.family;
      }
      this._read();
    }

    connect(...args) {
      const options = socketOptions(args);
      const callback = lastFunction(args);
      const path = typeof options.path === "string" ? options.path : undefined;
      const host = options.host ?? "localhost";
      const port = Number(options.port);
      if (path === undefined && (!Number.isInteger(port) || port <= 0 || port > 65535)) {
        throw new codes.ERR_OUT_OF_RANGE("options.port", `1 <= port <= 65535`, port);
      }

      this.connecting = true;
      this.#connecting = true;
      this.#attempt = (Socket.nextAttempt = (Socket.nextAttempt ?? 0) + 1);
      if (callback) this.once("connect", callback);
      if (options.timeout) {
        this.setTimeout(options.timeout);
      }

      const connecting = path === undefined
        ? op_net_connect(String(host), port, this.#attempt)
        : op_net_connect_unix(path, this.#attempt);
      this.#connectPending = connecting;
      if (this.#unrefed) unrefOpPromise(connecting);
      connecting
        .then((id) => {
          this.#connectPending = null;
          if (this.destroyed) {
            op_net_close(id);
            return;
          }
          this.#adopt(id);
          this.emit("connect");
          this.emit("ready");
          this.#replayPending();
        })
        .catch((error) => {
          this.#connectPending = null;
          this.connecting = false;
          this.#connecting = false;
          this.destroy(socketError(error, "connect", path ?? `${host}:${port}`));
        });
      return this;
    }

    // `Writable` serializes `_write` and `_final`, so at most one of them waits
    // for the connection. Keep that one continuation instead of queueing data;
    // the stream's own buffering holds everything behind it.
    #defer(run, fail) {
      this.#pending = { run, fail };
    }

    #replayPending() {
      const pending = this.#pending;
      this.#pending = null;
      if (pending === null) return;
      if (this.destroyed || this.#id === 0) {
        // The socket was destroyed while 'connect' listeners ran. Node reports
        // the closed handle to the write; an end just settles the stream.
        if (pending.fail !== null) pending.fail(new codes.ERR_SOCKET_CLOSED());
        return;
      }
      pending.run();
    }

    #pump() {
      const pending = op_net_read(this.#id);
      this.#readPending = pending;
      if (this.#unrefed) unrefOpPromise(pending);
      pending.then(this.#readSuccess, this.#readFailure);
    }

    #readError(error) {
      this.#readPending = null;
      this.#reading = false;
      if (this.#released) {
        this.#settleRelease();
        return;
      }
      if (!this.destroyed) this.destroy(socketError(error, "read", this.remoteAddress));
    }

    #onReadChunk(chunk) {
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
        // `net.Socket` closes its writable half on EOF unless allowHalfOpen is set,
        // even while the readable side is paused. The stream's own end hook only runs
        // once the readable side is consumed, which is too late for a paused socket.
        if (this.allowHalfOpen === false && !this.writableEnded) this.end();
        if (this.allowHalfOpen === false && this.readableFlowing === null) {
          // A paused readable never emits 'end', so release the handle explicitly once
          // the writable half has finished.
          if (this.writableFinished) this.destroy();
          else this.once("finish", () => this.destroy());
        }
        return;
      }
      this.bytesRead += chunk.length;
      const wantsMore = this.push(
        new FastBuffer(chunk.buffer, chunk.byteOffset, chunk.byteLength),
      );
      if (this.#timeoutDuration > 0) this.#refreshTimeout();
      if (this.#released) {
        this.#reading = false;
        this.#settleRelease();
      } else if (wantsMore && !this.destroyed) {
        this.#pump();
      } else {
        this.#reading = false;
      }
    }

    _read() {
      if (!this.readable || this.#released || this.#reading || this.#id === 0) return;
      this.#reading = true;
      this.#pump();
    }

    _write(chunk, encoding, callback) {
      if (this.#connecting) {
        this.#defer(() => this.#writeNow(chunk, callback), callback);
        return;
      }
      this.#writeNow(chunk, callback);
    }

    _writev(chunks, callback) {
      if (this.#connecting) {
        this.#defer(() => this.#writevNow(chunks, callback), callback);
        return;
      }
      this.#writevNow(chunks, callback);
    }

    #writevNow(chunks, callback) {
      if (this.#timeoutDuration > 0) this.#refreshTimeout();
      const total = chunks.length;
      if (total === 0) {
        callback();
        return;
      }
      if (total === 1) {
        const entry = chunks[0];
        const buf = typeof entry.chunk === "string"
          ? Buffer.from(entry.chunk, entry.encoding)
          : entry.chunk;
        this.#writeNow(buf, callback);
        return;
      }
      const buffers = new Array(total);
      let count = 0;
      for (let i = 0; i < total; i += 1) {
        const entry = chunks[i];
        const raw = entry.chunk;
        const buf = typeof raw === "string" ? Buffer.from(raw, entry.encoding) : raw;
        if (buf.byteLength > 0) buffers[count++] = buf;
      }
      if (count === 0) {
        callback();
        return;
      }
      if (count === 1) {
        this.#writeNow(buffers[0], callback);
        return;
      }
      let index = 0;
      while (index < count) {
        const remaining = count - index;
        if (remaining === 1) {
          this.#writeNow(buffers[index], callback);
          return;
        }
        const b0 = buffers[index];
        const b1 = buffers[index + 1];
        const b2 = remaining > 2 ? buffers[index + 2] : undefined;
        const b3 = remaining > 3 ? buffers[index + 3] : undefined;
        const batchCount = remaining > 4 ? 4 : remaining;
        const batchTotal = b0.byteLength + b1.byteLength +
          (b2 === undefined ? 0 : b2.byteLength) +
          (b3 === undefined ? 0 : b3.byteLength);
        let written;
        try {
          written = op_net_try_writev(this.#id, b0, b1, b2, b3);
        } catch (error) {
          callback(socketError(error, "write", this.remoteAddress));
          return;
        }
        this.bytesWritten += written;
        if (written === batchTotal) {
          index += batchCount;
          continue;
        }
        // Partial vectored write (socket send buffer full / Windows pipe): advance past
        // the already-written prefix and finish only the unwritten remainder asynchronously.
        let skip = written;
        while (index < count && skip >= buffers[index].byteLength) {
          skip -= buffers[index].byteLength;
          index += 1;
        }
        if (index >= count) break;
        const first = skip === 0 ? buffers[index] : buffers[index].subarray(skip);
        let tail;
        if (index + 1 === count) {
          tail = first;
        } else {
          const rest = new Array(count - index);
          rest[0] = first;
          for (let j = 1; j < rest.length; j += 1) rest[j] = buffers[index + j];
          tail = Buffer.concat(rest);
        }
        this.#writeCallback = callback;
        op_net_write(this.#id, tail).then(this.#writeSuccess, this.#writeFailure);
        return;
      }
      callback();
    }

    #writeNow(chunk, callback) {
      if (this.#timeoutDuration > 0) this.#refreshTimeout();
      let written;
      try {
        written = op_net_try_write(this.#id, chunk);
      } catch (error) {
        callback(socketError(error, "write", this.remoteAddress));
        return;
      }
      this.bytesWritten += written;
      if (written === chunk.byteLength) {
        callback();
        return;
      }
      this.#writeCallback = callback;
      op_net_write(this.#id, written === 0 ? chunk : chunk.subarray(written))
        .then(this.#writeSuccess, this.#writeFailure);
    }

    _final(callback) {
      if (this.#connecting) {
        // An empty end still waits for the connection; shutting down (or
        // closing) the pending handle would fail, and the readable half has to
        // stay open for the peer's response after the FIN.
        this.#defer(() => this.#shutdownNow(callback), null);
        return;
      }
      this.#shutdownNow(callback);
    }

    #shutdownNow(callback) {
      try {
        op_net_shutdown(this.#id);
      } catch (error) {
        callback(socketError(error, "shutdown", this.remoteAddress));
        return;
      }
      callback();
    }

    _destroy(error, callback) {
      if (this._thinpackUpgraded) {
        callback(error);
        return;
      }
      const pending = this.#pending;
      const connected = this.#id !== 0;
      if (this.#timeout) {
        clearTimeout(this.#timeout);
        this.#timeout = null;
      }
      if (connected) {
        // Cancel the pending read first, mirroring `_thinpackReleaseSocket`:
        // `op_net_close` only shuts the fd down (a no-op on a pipe-backed fd),
        // so a blocked read would keep the transport alive and the event loop
        // could never drain.
        if (this.#readPending !== null) op_net_cancel_read(this.#id);
        op_net_close(this.#id);
        this.#id = 0;
      } else {
        this.#pending = null;
        if (this.#attempt !== 0) {
          op_net_cancel_connect(this.#attempt);
        }
      }
      this.connecting = false;
      this.#connecting = false;
      callback(error);
      // `Writable` only runs buffered callbacks once the in-flight write
      // finishes. Report the closed connection to that write first, after the
      // destroy notifications above, so the stream can then settle the rest.
      if (pending !== null && !connected && pending.fail !== null) {
        process.nextTick(
          pending.fail,
          new codes.ERR_SOCKET_CLOSED_BEFORE_CONNECTION(),
        );
      }
    }
    _thinpackReleaseSocket() {
      this.#released = true;
      if (this.#readPending !== null) op_net_cancel_read(this.#id);
      if (!this.#reading) return Promise.resolve();
      return new Promise((resolve) => this.#releaseWaiters.push(resolve));
    }

    #settleRelease() {
      const waiters = this.#releaseWaiters;
      this.#releaseWaiters = [];
      for (const resolve of waiters) resolve();
    }

    // Node's socket timeout is idle-based: each read or write re-arms it, and a
    // timeout is advisory unless someone destroys the socket.
    #refreshTimeout() {
      if (this.#timeout !== null) {
        this.#timeout.refresh();
        return;
      }
      if (this.#timeoutDuration > 0) {
        this.#timeout = setTimeout(() => {
          this.#timeout = null;
          this.emit("timeout");
        }, this.#timeoutDuration);
        this.#timeout.unref?.();
      }
    }

    setTimeout(milliseconds, callback) {
      if (milliseconds !== this.#timeoutDuration) {
        clearTimeout(this.#timeout);
        this.#timeout = null;
        this.#timeoutDuration = milliseconds;
      }
      this.timeout = milliseconds;
      if (callback) {
        if (milliseconds > 0) this.once("timeout", callback);
        else this.removeListener("timeout", callback);
      }
      this.#refreshTimeout();
      return this;
    }
    setNoDelay(noDelay = true) {
      if (this.#isStream || this.#id === 0) return this;
      op_net_set_no_delay(this.#id, Boolean(noDelay));
      return this;
    }

    setKeepAlive(enable = false, initialDelay = 0) {
      if (this.#isStream || this.#id === 0) return this;
      const delay = Number(initialDelay);
      const seconds = Number.isFinite(delay) && delay > 0
        ? Math.min(0xffffffff, Math.trunc(delay / 1000))
        : 0;
      op_net_set_keep_alive(this.#id, Boolean(enable), seconds);
      return this;
    }

    address() {
      if (this.#id === 0) return {};
      if (this.#isStream) return {};
      return { address: this.localAddress, family: this.#localFamily, port: this.localPort };
    }

    ref() {
      this.#unrefed = false;
      if (this.#readPending !== null) refOpPromise(this.#readPending);
      if (this.#connectPending !== null) refOpPromise(this.#connectPending);
      return this;
    }

    unref() {
      this.#unrefed = true;
      if (this.#readPending !== null) unrefOpPromise(this.#readPending);
      if (this.#connectPending !== null) unrefOpPromise(this.#connectPending);
      return this;
    }
  }

  const connect = (...args) => {
    const socket = new Socket();
    return socket.connect(...args);
  };


  class Server extends EventEmitter {
    #listenerId = 0;
    #accepting = null;
    #unrefed = false;
    #connections = new Set();
    #local = "";
    #tcp = true;
    #path = null;
    #options;
    #abort;

    constructor(options, connectionListener) {
      super();
      if (typeof options === "function") {
        connectionListener = options;
        options = {};
      }
      this.#options = options === null || options === undefined ? {} : options;
      if (typeof this.#options !== "object") {
        throw new codes.ERR_INVALID_ARG_TYPE("options", "object", this.#options);
      }
      this.listening = false;
      this.maxConnections = this.#options.maxConnections;
      this.dropMaxConnection = this.#options.dropMaxConnection ?? false;
      if (connectionListener) this.on("connection", connectionListener);
      const signal = this.#options.signal;
      if (signal !== undefined) {
        if (signal === null || typeof signal.addEventListener !== "function") {
          throw new codes.ERR_INVALID_ARG_TYPE("options.signal", "AbortSignal", signal);
        }
        this.#abort = () => this.close();
        signal.addEventListener("abort", this.#abort, { once: true });
      }
    }

    listen(...args) {
      const options = socketOptions(args);
      const callback = lastFunction(args);
      if (options.fd !== undefined) {
        this.#listenFd(options.fd, callback);
        return this;
      }
      const path = typeof options.path === "string" ? options.path : undefined;
      if (path !== undefined) {
        if (options.exclusive !== true && Server[kClusterListen] !== undefined) {
          throw new codes.ERR_NOT_IMPLEMENTED("cluster sharing a UNIX socket");
        }
        this.#listenUnix(path, callback);
        return this;
      }
      const port = Number(options.port ?? 0);
      // An omitted host selects the unspecified address: the native bind tries
      // dual-stack `::` first and falls back to `0.0.0.0` when IPv6 is unavailable.
      const host = options.host || "";
      const ipv6Only = options.ipv6Only === true;
      // Node treats an explicit reusePort as an exclusive listener, which is exactly the
      // independent binding a cluster worker needs.
      if (options.reusePort === true) options.exclusive = true;
      if (options.exclusive !== true && Server[kClusterListen] !== undefined) {
        Server[kClusterListen](this, { address: host, port }, (bindPort) => {
          this.#bindTcp(host, bindPort, true, ipv6Only, callback);
        });
        return this;
      }
      this.#bindTcp(host, port, options.reusePort === true, ipv6Only, callback);
      return this;
    }

    #bindTcp(host, port, reusePort, ipv6Only, callback) {
      op_net_listen(String(host), port, reusePort === true, ipv6Only)
        .then((id) => this.#listening(id, callback))
        .catch((error) => this.emit("error", socketError(error, "listen", `${host}:${port}`)));
    }
    #listenFd(fd, callback) {
      if (!Number.isInteger(fd) || fd < 0) {
        throw new codes.ERR_INVALID_ARG_TYPE("options.fd", "integer", fd);
      }
      let id;
      try {
        id = op_net_listen_fd(fd);
      } catch (error) {
        const failure = socketError(error, "listen");
        process.nextTick(() => this.emit("error", failure));
        return;
      }
      this.#listening(id, callback);
    }

    #listenUnix(path, callback) {
      queueMicrotask(() => {
        let id;
        try {
          id = op_net_listen_unix(path);
        } catch (error) {
          this.emit("error", socketError(error, "listen", path));
          return;
        }
        this.#path = path;
        this.#listening(id, callback);
      });
    }

    #listening(id, callback) {
      this.#listenerId = id;
      const [kind, local] = op_net_listen_info(id).split("\0");
      this.#local = local;
      this.#tcp = kind === "tcp";
      this.listening = true;
      this.emit("listening");
      // Node invokes the listen callback with the server as `this`.
      if (callback) callback.call(this);
      this.#accept();
    }

    #accept() {
      const listenerId = this.#listenerId;
      if (listenerId === 0 || this.#accepting !== null) return;
      const pending = op_net_accept(listenerId);
      this.#accepting = pending;
      if (this.#unrefed) unrefOpPromise(pending);
      pending
        .then((id) => {
          this.#accepting = null;
          if (this.#listenerId === 0) {
            if (id) op_net_close(id);
            return;
          }
          const max = this.maxConnections;
          if (max !== undefined && this.#connections.size >= max) {
            const dropped = new Socket({ handle: id });
            this.emit("drop", dropped);
            dropped.destroy();
            this.#accept();
            return;
          }
          const socket = new Socket({
            handle: id,
            allowHalfOpen: this.#options.allowHalfOpen ?? false,
            readable: this.#options.readable !== false,
            writable: this.#options.writable !== false,
            highWaterMark: this.#options.highWaterMark,
          });
          if (this.#options.noDelay === false) socket.setNoDelay(false);
          if (this.#options.keepAlive) {
            socket.setKeepAlive(true, this.#options.keepAliveInitialDelay ?? 0);
          }
          this.#connections.add(socket);
          socket.on("close", () => {
            this.#connections.delete(socket);
            if (this.listening) this.#accept();
          });
          if (this.#options.pauseOnConnect) socket.pause();
          this.emit("connection", socket);
          this.#accept();
        })
        .catch((error) => {
          this.#accepting = null;
          if (this.listening) this.emit("error", socketError(error, "accept", this.#local));
        });
    }

    address() {
      if (!this.listening) return null;
      if (!this.#tcp) return this.#path;
      return parseAddress(this.#local);
    }

    getConnections(callback) {
      if (typeof callback !== "function") {
        throw new codes.ERR_INVALID_ARG_TYPE("callback", "function", callback);
      }
      process.nextTick(callback, null, this.#connections.size);
    }

    closeAllConnections() {
      for (const socket of this.#connections) socket.destroy();
    }

    closeIdleConnections() {
      for (const socket of this.#connections) {
        if (socket.readableLength === 0 && socket.writableLength === 0) socket.destroy();
      }
    }

    close(callback) {
      const id = this.#listenerId;
      this.#listenerId = 0;
      this.listening = false;
      if (id) op_net_close_listener(id);
      if (this.#abort !== undefined) {
        this.#options.signal.removeEventListener("abort", this.#abort);
        this.#abort = undefined;
      }

      const accepting = this.#accepting;
      this.#accepting = null;
      const acceptSettled = accepting
        ? accepting.then(() => {}, () => {})
        : Promise.resolve();
      const closed = () => {
        this.emit("close");
        if (callback) callback();
      };
      // Node stops accepting new connections but keeps the existing ones; 'close' waits
      // until they have all ended.
      const finish = () => {
        if (this.#connections.size === 0) acceptSettled.then(closed);
      };
      if (this.#connections.size === 0) {
        finish();
      } else {
        for (const socket of this.#connections) socket.once("close", finish);
      }
      return this;
    }

    ref() {
      this.#unrefed = false;
      if (this.#accepting !== null) refOpPromise(this.#accepting);
      return this;
    }

    unref() {
      this.#unrefed = true;
      if (this.#accepting !== null) unrefOpPromise(this.#accepting);
      return this;
    }
  }

  // Node's net.Server and net.Socket are callable without `new`; keep that shape while
  // retaining the class internals that private fields need.
  const callable = (Ctor) =>
    new Proxy(Ctor, {
      apply: (target, _thisArg, args) => new target(...args),
    });
  const SocketExport = callable(Socket);
  const ServerExport = callable(Server);

  module.exports = {
    Socket: SocketExport,
    Stream: SocketExport,
    Server: ServerExport,
    BlockList,
    SocketAddress,
    createServer: (options, connectionListener) => new Server(options, connectionListener),
    connect,
    createConnection: connect,
    isIP,
    isIPv4,
    isIPv6,
  };
})();
