(() => {
  const { EventEmitter } = require("node:events");
  const { isAbsolute, posix, resolve } = require("node:path");
  const process = require("node:process");
  const { codes } = require("node:thinpack/internal/errors");
  const { toPathIfFileURL } = require("node:thinpack/internal/url");
  const {
    EventTarget,
    MessageEvent,
    defineEventHandler,
  } = require("node:thinpack/internal/event_target");
  const {
    privateSymbols: { untransferable_object_private_symbol },
  } = require("node:thinpack/internal/binding/util");

  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const brand = core.hostObjectBrand;
  const notImplemented = (name) => new codes.ERR_NOT_IMPLEMENTED(`worker_threads.${name}`);
  const dataCloneError = (message) =>
    new globalThis.__thinpack_dom_exception(message, "DataCloneError");
  const deserializers = {
    MessagePort: (value) => new MessagePort(value.port, value.peer),
  };

  // Node's message serializer accepts only transferable values in a transfer
  // list (`src/node_messaging.cc`): ArrayBuffers and MessagePorts. Reject
  // invalid and duplicate entries before serialization can detach anything.
  const validateTransferList = (transferList, name = "transferList") => {
    if (transferList === undefined) return undefined;
    if (!Array.isArray(transferList)) {
      throw new codes.ERR_INVALID_ARG_TYPE(name, ["Array"], transferList);
    }
    const buffers = [];
    const seen = new Set();
    for (const item of transferList) {
      if (item instanceof ArrayBuffer) {
        if (seen.has(item)) {
          throw dataCloneError("Transfer list contains duplicate ArrayBuffer");
        }
        seen.add(item);
        buffers.push(item);
      } else if (item instanceof MessagePort) {
        if (item._isClosed()) {
          throw dataCloneError("MessagePort in transfer list is already detached");
        }
      } else {
        throw dataCloneError("Found invalid value in transferList.");
      }
    }
    return buffers;
  };

  // Packed payload paths are POSIX absolute paths. Win32 `path.resolve` rebases
  // them onto the current drive (`/__thinpack__/main.js` -> `C:\__thinpack__\main.js`), a path the
  // virtual fs never holds, so absolute payload paths keep their POSIX root and
  // only relative scripts resolve against the host working directory.
  const scriptPath = (filename) =>
    filename.startsWith("/") ? posix.normalize(filename) : resolve(filename);

  class MessagePort extends EventEmitter {
    #port;
    #peer;
    #closed = false;
    #started = false;
    #unrefed = false;
    #waiting = null;

    constructor(port, peer) {
      super();
      if (typeof port !== "number" || typeof peer !== "number") {
        throw notImplemented("new MessagePort()");
      }
      this.#port = port;
      this.#peer = peer;
    }

    [brand]() {
      if (this.#started) throw notImplemented("transferring a started MessagePort");
      this.#closed = true;
      return { type: "MessagePort", port: this.#port, peer: this.#peer };
    }

    on(event, listener) {
      super.on(event, listener);
      if (event === "message") this.start();
      return this;
    }

    addListener(event, listener) {
      return this.on(event, listener);
    }

    once(event, listener) {
      super.once(event, listener);
      if (event === "message") this.start();
      return this;
    }

    postMessage(value, transferList) {
      if (this.#closed) throw notImplemented("postMessage after the port was transferred");
      if (transferList !== undefined && !Array.isArray(transferList)) {
        throw new codes.ERR_INVALID_ARG_TYPE("transferList", ["Array"], transferList);
      }
      ops.op_port_send(
        this.#peer,
        core.serialize(value, {
          transferredArrayBuffers: validateTransferList(transferList),
        }),
      );
    }
    _take() {
      if (this.#closed) return undefined;
      const bytes = ops.op_port_take(this.#port);
      return bytes.length === 0 ? undefined : core.deserialize(bytes, { deserializers });
    }

    _isClosed() {
      return this.#closed;
    }

    start() {
      if (this.#started || this.#closed) return this;
      this.#started = true;
      this.#pump();
      return this;
    }

    async #pump() {
      while (!this.#closed) {
        const promise = ops.op_port_wait(this.#port);
        this.#waiting = promise;
        if (this.#unrefed) core.unrefOpPromise(promise);
        const bytes = await promise;
        this.#waiting = null;
        if (bytes.length === 0) {
          // An empty read means the channel closed; when the peer initiated it,
          // Node still fires `close` on this end.
          if (!this.#closed) {
            this.#closed = true;
            ops.op_port_close(this.#port);
            this.emit("close");
          }
          break;
        }
        this.emit("message", core.deserialize(bytes, { deserializers }));
      }
    }

    close() {
      if (this.#closed) return;
      this.#closed = true;
      ops.op_port_close(this.#port);
      this.emit("close");
    }

    _finishAfterDrain() {
      if (this.#closed) return Promise.resolve();
      if (!this.#started) {
        ops.op_port_finish(this.#port);
        this.close();
        return Promise.resolve();
      }
      return new Promise((resolve) => {
        this.once("close", resolve);
        ops.op_port_finish(this.#port);
      });
    }

    ref() {
      this.#unrefed = false;
      if (this.#waiting !== null) core.refOpPromise(this.#waiting);
      return this;
    }

    unref() {
      this.#unrefed = true;
      if (this.#waiting !== null) core.unrefOpPromise(this.#waiting);
      return this;
    }

    hasRef() {
      return !this.#unrefed;
    }
  }

  class MessageChannel {
    constructor() {
      const [a, b] = ops.op_worker_channel();
      this.port1 = new MessagePort(a, b);
      this.port2 = new MessagePort(b, a);
    }
  }

  const rawContext = ops.op_worker_context();
  const isMainThread = rawContext === null;
  const [threadId, parentPortId, parentPeerId] = rawContext ?? [0, 0, 0];
  const parentPort = isMainThread ? null : new MessagePort(parentPortId, parentPeerId);
  const workerData = isMainThread
    ? null
    : core.deserialize(ops.op_worker_data(), { deserializers });
  // Node keeps environment data in a per-realm SafeMap and sends a cloned
  // snapshot in the worker's LOAD_SCRIPT message (`lib/internal/worker.js`).
  const environmentData = isMainThread
    ? new Map()
    : core.deserialize(ops.op_worker_environment_data());

  class Worker extends EventEmitter {
    #id;
    #parent;
    #port;
    #pumping = false;
    #waiting = null;
    #exited;
    #unrefed = false;

    constructor(filename, options = {}) {
      super();
      const isEval = Boolean(options.eval);
      if (isEval) {
        if (typeof filename !== "string") {
          throw new codes.ERR_INVALID_ARG_VALUE(
            "options.eval",
            options.eval,
            "must be false when 'filename' is not a string",
          );
        }
      } else {
        filename = toPathIfFileURL(filename);
        if (typeof filename !== "string") {
          throw new codes.ERR_INVALID_ARG_TYPE("filename", ["string", "URL"], filename);
        }
        // Node's Worker constructor accepts absolute paths and paths starting
        // with "./" or "../" (`lib/internal/worker.js`).
        if (
          !filename.startsWith("/") &&
          !isAbsolute(filename) &&
          !/^\.\.?[\\/]/.test(filename)
        ) {
          throw new codes.ERR_WORKER_PATH(filename);
        }
      }
      let argv = [];
      if (options.argv) {
        if (!Array.isArray(options.argv)) {
          throw new codes.ERR_INVALID_ARG_TYPE("options.argv", ["Array"], options.argv);
        }
        argv = options.argv.map((value) => String(value));
      }
      const evalMode = !isEval
        ? false
        : options.type === "module"
          ? true
          : options.type === "commonjs"
            ? false
            : options.type === undefined
              ? null
              : false;
      const script = isEval ? "[worker eval]" : scriptPath(filename);
      const env = JSON.stringify(process.env);
      const workerEnvironment = core.serialize(environmentData);
      const data = core.serialize(options.workerData, {
        transferredArrayBuffers: validateTransferList(
          options.transferList,
          "options.transferList",
        ),
      });
      const [port, parent] = ops.op_worker_channel();
      this.#parent = parent;
      this.#port = new MessagePort(port, parent);
      this.#id = ops.op_worker_spawn(
        script,
        isEval ? filename : null,
        evalMode,
        argv,
        data,
        workerEnvironment,
        env,
        parent,
        port,
      );
      this.#exited = this.#watch();
    }

    on(event, listener) {
      super.on(event, listener);
      if (event === "message") this.#pump();
      return this;
    }

    addListener(event, listener) {
      return this.on(event, listener);
    }

    once(event, listener) {
      super.once(event, listener);
      if (event === "message") this.#pump();
      return this;
    }

    #pump() {
      if (this.#pumping) return;
      this.#pumping = true;
      if (this.#unrefed) this.#port.unref();
      this.#port.on("message", (message) => this.emit("message", message));
    }

    #watch() {
      const promise = ops.op_worker_exit(this.#id);
      this.#waiting = promise;
      if (this.#unrefed) core.unrefOpPromise(promise);
      return promise.then(async ({ code, error: failure }) => {
        this.#waiting = null;
        await this.#port._finishAfterDrain();
        this.#port.close();
        if (failure !== null) {
          const error = new Error(failure.message);
          error.name = failure.name;
          if (failure.code !== null) error.code = failure.code;
          this.emit("error", error);
        }
        this.emit("exit", code);
        return code;
      });
    }

    postMessage(value, transferList) {
      ops.op_port_send(
        this.#parent,
        core.serialize(value, {
          transferredArrayBuffers: validateTransferList(transferList),
        }),
      );
    }

    terminate() {
      this.#port.close();
      ops.op_worker_terminate(this.#id);
      if (this.#waiting !== null) core.refOpPromise(this.#waiting);
      return this.#exited;
    }

    ref() {
      this.#unrefed = false;
      this.#port.ref();
      if (this.#waiting !== null) core.refOpPromise(this.#waiting);
      return this;
    }

    unref() {
      this.#unrefed = true;
      this.#port.unref();
      if (this.#waiting !== null) core.unrefOpPromise(this.#waiting);
      return this;
    }

    get threadId() {
      return this.#id;
    }
  }
  const receiveMessageOnPort = (port) => {
    if (!(port instanceof MessagePort)) {
      throw new codes.ERR_INVALID_ARG_TYPE("port", ["MessagePort"], port);
    }
    const message = port._take();
    return message === undefined ? undefined : { message };
  };

  const kBroadcastBrand = Symbol("broadcast-channel");
  const isBroadcastChannel = (value) =>
    value !== null && typeof value === "object" &&
    value[kBroadcastBrand] === true;
  const invalidBroadcastThis = () =>
    new codes.ERR_INVALID_THIS("BroadcastChannel");
  const broadcastChannels = new Set();

  class BroadcastChannel extends EventTarget {
    #name;
    #handle;
    #waiting = null;
    #unrefed = false;

    constructor(name) {
      if (arguments.length === 0) throw new codes.ERR_MISSING_ARGS("name");
      super();
      this[kBroadcastBrand] = true;
      this.#name = `${name}`;
      this.#handle = ops.op_broadcast_open(this.#name);
      broadcastChannels.add(this);
      this.#pump();
    }

    get name() {
      if (!isBroadcastChannel(this)) throw invalidBroadcastThis();
      return this.#name;
    }

    close() {
      if (!isBroadcastChannel(this)) throw invalidBroadcastThis();
      if (this.#handle === null) return;
      const handle = this.#handle;
      this.#handle = null;
      broadcastChannels.delete(this);
      ops.op_broadcast_close(handle, this.#name);
    }

    postMessage(message) {
      if (!isBroadcastChannel(this)) throw invalidBroadcastThis();
      if (arguments.length === 0) throw new codes.ERR_MISSING_ARGS("message");
      if (this.#handle === null) {
        throw new globalThis.__thinpack_dom_exception(
          "BroadcastChannel is closed.",
          "InvalidStateError",
        );
      }
      ops.op_broadcast_post(
        this.#handle,
        this.#name,
        core.serialize(message),
      );
    }

    ref() {
      if (!isBroadcastChannel(this)) throw invalidBroadcastThis();
      if (this.#handle !== null && this.#unrefed) {
        this.#unrefed = false;
        if (this.#waiting !== null) core.refOpPromise(this.#waiting);
      }
      return this;
    }

    unref() {
      if (!isBroadcastChannel(this)) throw invalidBroadcastThis();
      if (this.#handle !== null) {
        this.#unrefed = true;
        if (this.#waiting !== null) core.unrefOpPromise(this.#waiting);
      }
      return this;
    }

    async #pump() {
      while (this.#handle !== null) {
        const handle = this.#handle;
        const pending = ops.op_port_wait(handle);
        this.#waiting = pending;
        if (this.#unrefed) core.unrefOpPromise(pending);
        const bytes = await pending;
        this.#waiting = null;
        if (this.#handle !== handle) break;
        if (bytes.length === 0) break;
        this.dispatchEvent(new MessageEvent("message", {
          data: core.deserialize(bytes),
        }));
      }
    }
  }
  defineEventHandler(BroadcastChannel.prototype, "message");
  defineEventHandler(BroadcastChannel.prototype, "messageerror");
  Object.defineProperty(BroadcastChannel.prototype, Symbol.toStringTag, {
    value: "BroadcastChannel",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (typeof globalThis.__thinpack_on_finish === "function") {
    globalThis.__thinpack_on_finish(() => {
      for (const channel of broadcastChannels) channel.close();
    });
  }

  const module_ = {
    isMainThread,
    threadId,
    workerData,
    parentPort,
    SHARE_ENV: Symbol("SHARE_ENV"),
    markAsUncloneable(value) {
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        return;
      }
      globalThis.__thinpack_uncloneable.add(value);
    },
    markAsUntransferable(value) {
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        return;
      }
      value[untransferable_object_private_symbol] = true;
      globalThis.__thinpack_untransferable.add(value);
    },
    isMarkedAsUntransferable(value) {
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        return false;
      }
      return (
        globalThis.__thinpack_untransferable.has(value) ||
        value[untransferable_object_private_symbol] === true
      );
    },
    getEnvironmentData(key) {
      return environmentData.get(key);
    },
    setEnvironmentData(key, value) {
      if (value === undefined) environmentData.delete(key);
      else environmentData.set(key, value);
    },
    receiveMessageOnPort,
    BroadcastChannel,
    MessageChannel,
    MessagePort,
    Worker,
  };

  module.exports = module_;
})();
