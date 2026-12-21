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
    op_net_write,
  } = core.ops;
  const { refOpPromise, unrefOpPromise } = core;
  const { Duplex } = require("node:stream");
  const { EventEmitter } = require("node:events");
  const { codes, opErrorParts } = require("node:thinpack/internal/errors");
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
        this.setTimeout(options.timeout, () => this.destroy(new Error("Connect timeout")));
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
      const wantsMore = this.push(chunk);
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

    #writeNow(chunk, callback) {
      if (this.#timeoutDuration > 0) this.#refreshTimeout();
      this.#writeCallback = callback;
      op_net_write(this.#id, chunk).then(this.#writeSuccess, this.#writeFailure);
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

  const isIPv4 = (value) =>
    /^(\d{1,3}\.){3}\d{1,3}$/.test(value) &&
    value.split(".").every((part) => Number(part) <= 255);

  const isIPv6 = (value) => {
    if (typeof value !== "string") return false;
    // Node accepts a zone identifier (`fe80::1%eth0`) whose characters may be
    // alphanumeric or `-`, `.`, `:`; it is not part of the address itself.
    const zone = value.indexOf("%");
    if (zone !== -1) {
      if (!/^[0-9A-Za-z\-.:]+$/.test(value.slice(zone + 1))) return false;
      value = value.slice(0, zone);
    }
    // A trailing dotted quad (`::ffff:127.0.0.1`) stands for the last two groups;
    // substitute plain groups so a single count rule covers both spellings.
    let text = value;
    const lastColon = value.lastIndexOf(":");
    if (lastColon !== -1 && value.indexOf(".", lastColon) !== -1) {
      const tail = value.slice(lastColon + 1);
      if (!isIPv4(tail)) return false;
      text = `${value.slice(0, lastColon + 1)}0:0`;
    }
    // `::` may compress at most one run of zero groups.
    const sections = text.split("::");
    if (sections.length > 2) return false;
    const head = sections[0] === "" ? [] : sections[0].split(":");
    const tail = sections.length === 2 && sections[1] !== "" ? sections[1].split(":") : [];
    const groups = [...head, ...tail];
    if (!groups.every((group) => /^[0-9a-fA-F]{1,4}$/.test(group))) return false;
    return sections.length === 2 ? groups.length <= 7 : groups.length === 8;
  };

  const isIP = (value) => {
    if (typeof value !== "string") return 0;
    if (isIPv4(value)) return 4;
    return isIPv6(value) ? 6 : 0;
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
          if (this.#options.noDelay !== false) socket.setNoDelay(true);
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

  // Node's net.Server is callable without `new`; keep that shape while retaining the class
  // internals that private fields need.
  const ServerExport = new Proxy(Server, {
    apply: (target, thisArg, args) => new target(...args),
  });

  const invalidAddress = () => {
    const error = new Error("Invalid socket address");
    error.code = "ERR_INVALID_ADDRESS";
    return error;
  };
  const normalizeFamily = (family) => {
    if (family === undefined) return "ipv4";
    if (family === "ipv4" || family === "ipv6") return family;
    throw new codes.ERR_INVALID_ARG_VALUE("options.family", family);
  };
  const parseIPv4Value = (address) => {
    if (typeof address !== "string" || !isIPv4(address)) return null;
    let value = 0n;
    for (const part of address.split(".")) {
      value = (value << 8n) | BigInt(Number(part));
    }
    return value;
  };
  const parseIPv6Value = (address) => {
    if (typeof address !== "string") return null;
    const zone = address.indexOf("%");
    if (zone !== -1) address = address.slice(0, zone);
    let text = address;
    const lastColon = text.lastIndexOf(":");
    if (lastColon !== -1 && text.indexOf(".", lastColon) !== -1) {
      const tail = parseIPv4Value(text.slice(lastColon + 1));
      if (tail === null) return null;
      const high = ((tail >> 16n) & 0xFFFFn).toString(16);
      const low = (tail & 0xFFFFn).toString(16);
      text = `${text.slice(0, lastColon + 1)}${high}:${low}`;
    }
    if (!isIPv6(text)) return null;
    const sections = text.split("::");
    if (sections.length > 2) return null;
    let groups;
    if (sections.length === 2) {
      const head = sections[0] === "" ? [] : sections[0].split(":");
      const tail = sections[1] === "" ? [] : sections[1].split(":");
      const zeros = 8 - head.length - tail.length;
      if (zeros < 1) return null;
      groups = [...head, ...Array(zeros).fill("0"), ...tail];
    } else {
      groups = text.split(":");
      if (groups.length !== 8) return null;
    }
    let value = 0n;
    for (const group of groups) {
      if (!/^[0-9a-fA-F]{1,4}$/.test(group)) return null;
      value = (value << 16n) | BigInt(Number.parseInt(group, 16));
    }
    return value;
  };
  const parseAddressValue = (address, family) =>
    family === "ipv6" ? parseIPv6Value(address) : parseIPv4Value(address);
  const formatIPv6 = (value) => {
    const groups = [];
    for (let index = 7; index >= 0; index -= 1) {
      groups.push(Number((value >> BigInt(index * 16)) & 0xFFFFn).toString(16));
    }
    let bestStart = -1;
    let bestLength = 1;
    for (let index = 0; index < 8; ) {
      if (groups[index] !== "0") {
        index += 1;
        continue;
      }
      let end = index;
      while (end < 8 && groups[end] === "0") end += 1;
      if (end - index > bestLength) {
        bestStart = index;
        bestLength = end - index;
      }
      index = end;
    }
    if (bestStart === -1) return groups.join(":");
    const head = groups.slice(0, bestStart).join(":");
    const tail = groups.slice(bestStart + bestLength).join(":");
    return `${head}::${tail}`;
  };
  const formatAddressValue = (value, family) => {
    if (family === "ipv4") {
      return [24n, 16n, 8n, 0n]
        .map((shift) => String((value >> shift) & 0xFFn))
        .join(".");
    }
    return formatIPv6(value);
  };
  const blockLists = new WeakSet();
  class BlockList {
    #rules = [];

    constructor() {
      blockLists.add(this);
    }

    static isBlockList(value) {
      return blockLists.has(value);
    }

    get rules() {
      return this.#rules.slice().reverse().map((rule) => rule.text);
    }

    get size() {
      return this.#rules.length;
    }

    addAddress(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) throw invalidAddress();
      const bits = family === "ipv4" ? 32 : 128;
      this.#rules.push({
        kind: "Address",
        family,
        start: value,
        end: value,
        prefix: bits,
        text: `Address: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(value, family)}`,
      });
    }

    addRange(start, end, type) {
      const family = normalizeFamily(type);
      const from = parseAddressValue(start, family);
      const to = parseAddressValue(end, family);
      if (from === null || to === null) throw invalidAddress();
      if (from > to) {
        throw new codes.ERR_INVALID_ARG_VALUE("range", `${start}-${end}`);
      }
      const bits = family === "ipv4" ? 32 : 128;
      this.#rules.push({
        kind: "Range",
        family,
        start: from,
        end: to,
        prefix: bits,
        text: `Range: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(from, family)}-${formatAddressValue(to, family)}`,
      });
    }

    addSubnet(net, prefix, type) {
      const family = normalizeFamily(type);
      const bits = family === "ipv4" ? 32 : 128;
      if (!Number.isInteger(prefix)) {
        throw new codes.ERR_INVALID_ARG_TYPE("prefix", "number", prefix);
      }
      if (prefix < 0 || prefix > bits) {
        throw new codes.ERR_OUT_OF_RANGE("prefix", `>= 0 && <= ${bits}`, prefix);
      }
      const value = parseAddressValue(net, family);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules.push({
        kind: "Subnet",
        family,
        start,
        end,
        prefix,
        text: `Subnet: ${family === "ipv4" ? "IPv4" : "IPv6"} ${formatAddressValue(start, family)}/${prefix}`,
      });
    }

    addCIDR(cidr, type) {
      if (typeof cidr !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("cidr", "string", cidr);
      }
      const slash = cidr.lastIndexOf("/");
      const family = normalizeFamily(type);
      const address = slash === -1 ? cidr : cidr.slice(0, slash);
      const prefix = slash === -1
        ? (family === "ipv4" ? 32 : 128)
        : Number(cidr.slice(slash + 1));
      this.addSubnet(address, prefix, family);
    }

    addCIDRs(cidrs, type) {
      for (const cidr of cidrs) this.addCIDR(cidr, type);
    }

    addAddresses(addresses, type) {
      for (const address of addresses) this.addAddress(address, type);
    }

    removeAddress(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) throw invalidAddress();
      this.#rules = this.#rules.filter(
        (rule) => !(rule.kind === "Address" && rule.family === family && rule.start === value),
      );
    }

    removeRange(start, end, type) {
      const family = normalizeFamily(type);
      const from = parseAddressValue(start, family);
      const to = parseAddressValue(end, family);
      if (from === null || to === null) throw invalidAddress();
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Range" && rule.family === family &&
            rule.start === from && rule.end === to),
      );
    }

    removeSubnet(net, prefix, type) {
      const family = normalizeFamily(type);
      const bits = family === "ipv4" ? 32 : 128;
      const value = parseAddressValue(net, family);
      if (value === null) throw invalidAddress();
      const shift = BigInt(bits - prefix);
      const start = (value >> shift) << shift;
      const end = prefix === 0 ? (1n << BigInt(bits)) - 1n : start | ((1n << shift) - 1n);
      this.#rules = this.#rules.filter(
        (rule) =>
          !(rule.kind === "Subnet" && rule.family === family &&
            rule.start === start && rule.end === end),
      );
    }

    removeCIDR(cidr, type) {
      if (typeof cidr !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("cidr", "string", cidr);
      }
      const slash = cidr.lastIndexOf("/");
      const address = slash === -1 ? cidr : cidr.slice(0, slash);
      const prefix = slash === -1 ? undefined : Number(cidr.slice(slash + 1));
      const family = normalizeFamily(type);
      this.removeSubnet(address, prefix ?? (family === "ipv4" ? 32 : 128), family);
    }

    clear() {
      this.#rules.length = 0;
    }

    toJSON() {
      return this.rules;
    }

    fromJSON(data) {
      this.clear();
      if (!Array.isArray(data)) {
        throw new codes.ERR_INVALID_ARG_TYPE("data", "Array", data);
      }
      // `rules` is newest-first, so replay in reverse to preserve the order
      // a subsequent `rules` read reports.
      for (let index = data.length - 1; index >= 0; index -= 1) {
        const line = data[index];
        if (typeof line !== "string") {
          throw new codes.ERR_INVALID_ARG_TYPE("rule", "string", line);
        }
        const match = /^(Address|Range|Subnet): (IPv4|IPv6) (.+)$/.exec(line);
        if (!match) {
          throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
        }
        const family = match[2] === "IPv4" ? "ipv4" : "ipv6";
        if (match[1] === "Address") {
          this.addAddress(match[3], family);
        } else if (match[1] === "Range") {
          const dash = match[3].indexOf("-");
          if (dash === -1) {
            throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
          }
          this.addRange(match[3].slice(0, dash), match[3].slice(dash + 1), family);
        } else {
          const slash = match[3].lastIndexOf("/");
          if (slash === -1) {
            throw new codes.ERR_INVALID_ARG_VALUE("rule", line);
          }
          this.addSubnet(
            match[3].slice(0, slash),
            Number(match[3].slice(slash + 1)),
            family,
          );
        }
      }
    }

    check(address, type) {
      const family = normalizeFamily(type);
      const value = parseAddressValue(address, family);
      if (value === null) return false;
      const mapped = family === "ipv6" && (value >> 32n) === 0xFFFFn
        ? value & 0xFFFFFFFFn
        : null;
      for (const rule of this.#rules) {
        if (rule.family === family && value >= rule.start && value <= rule.end) {
          return true;
        }
        if (family === "ipv6" && rule.family === "ipv4" && mapped !== null) {
          if (mapped >= rule.start && mapped <= rule.end) return true;
        }
        if (family === "ipv4" && rule.family === "ipv6") {
          const mappedValue = (0xFFFFn << 32n) | value;
          if (mappedValue >= rule.start && mappedValue <= rule.end) return true;
        }
      }
      return false;
    }
  }
  BlockList.PRIVATE_RANGES = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "127.0.0.0/8",
    "::1/128",
    "169.254.0.0/16",
    "fe80::/10",
    "fc00::/7",
  ];

  module.exports = {
    Socket,
    Stream: Socket,
    Server: ServerExport,
    BlockList,
    createServer: (options, connectionListener) => new Server(options, connectionListener),
    connect,
    createConnection: connect,
    isIP,
    isIPv4,
    isIPv6,
  };
})();
