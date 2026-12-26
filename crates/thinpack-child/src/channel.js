(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { codes, opError } = require("node:thinpack/internal/errors");

  // Framing follows Node.js lib/internal/child_process/serialization.js (MIT):
  // newline-delimited JSON (`json.parseChannelMessages`), or 4-byte big-endian
  // length-prefixed serialized frames (`advanced.parseChannelMessages`).

  const ipcError = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };

  // Node treats every `NODE_*` command as internal: cluster's own messages and the handle
  // protocol use the same channel as user messages.
  const isInternal = (message) =>
    message !== null &&
    typeof message === "object" &&
    typeof message.cmd === "string" &&
    message.cmd.startsWith("NODE_");

  const setRefed = (state, refed) => {
    state.refed = refed;
    if (state.read === null) return;
    if (refed) core.refOpPromise(state.read);
    else core.unrefOpPromise(state.read);
  };

  const flushMessages = (state) => {
    if (state.target.listenerCount("message") === 0) return;
    for (const message of state.pendingMessages.splice(0)) {
      state.target.emit("message", message, undefined);
    }
  };

  const watchMessages = (state) => {
    state.target.on("newListener", (event) => {
      if (event !== "message") return;
      process.nextTick(() => flushMessages(state));
    });
  };

  const finish = (state) => {
    if (state.finished) return;
    state.finished = true;
    state.connected = false;
    state.closed = true;
    state.target.connected = false;
    state.target.channel = null;
    state.pendingMessages.length = 0;
    try {
      ops.op_child_channel_close(state.id);
    } catch {
      // The peer may already have closed the channel; the disconnect event still fires.
    }
    state.resolveDone();
    state.target.emit("disconnect");
  };

  const drain = (state) => {
    if (state.closing && state.pending === 0) finish(state);
  };

  const completeWrite = (state, callback) => {
    state.pending -= 1;
    try {
      callback?.(null);
    } finally {
      drain(state);
    }
  };

  const failWrite = (state, error, callback) => {
    state.pending -= 1;
    const failure = opError(error);
    failure.syscall = "write";
    try {
      if (callback !== undefined) callback(failure);
      else queueMicrotask(() => state.target.emit("error", failure));
    } finally {
      drain(state);
    }
  };

  const enqueueWrite = (state, payload, callback) => {
    let ticket;
    try {
      ticket = state.advanced
        ? ops.op_child_channel_try_write_bytes(state.id, payload)
        : ops.op_child_channel_try_write(state.id, payload);
    } catch (error) {
      queueMicrotask(() => failWrite(state, error, callback));
      return;
    }
    if (ticket === 0) {
      queueMicrotask(() => completeWrite(state, callback));
      return;
    }
    ops.op_child_channel_flush(state.id, ticket).then(
      () => completeWrite(state, callback),
      (error) => failWrite(state, error, callback),
    );
  };

  const write = (state, payload, callback) => {
    state.pending += 1;
    if (!state.ready) {
      state.preConnectQueue.push({ payload, callback });
      return;
    }
    enqueueWrite(state, payload, callback);
  };

  const serializeMessage = (state, message) => {
    if (state.advanced) {
      // The runtime's existing v8-compatible serializer returns a Uint8Array; pass it
      // directly to Rust, which prepends Node's 4-byte big-endian length prefix.
      return core.serialize(message);
    }
    const frame = JSON.stringify(message);
    if (frame === undefined) {
      throw ipcError("ERR_INVALID_ARG_TYPE", "message must be serializable");
    }
    return frame;
  };

  const send = (state, message, sendHandle, options, callback) => {
    if (typeof sendHandle === "function") {
      callback = sendHandle;
      sendHandle = null;
    } else if (typeof options === "function") {
      callback = options;
    }
    if (message === undefined) throw new codes.ERR_MISSING_ARGS("message");
    if (sendHandle !== undefined && sendHandle !== null) {
      throw ipcError("ERR_INVALID_HANDLE_TYPE", "handle passing is not supported");
    }
    if (!state.connected || state.closing) {
      const error = ipcError("ERR_IPC_CHANNEL_CLOSED", "channel closed");
      if (callback !== undefined) queueMicrotask(() => callback(error));
      else queueMicrotask(() => state.target.emit("error", error));
      return false;
    }
    if (
      typeof message !== "string" &&
      typeof message !== "object" &&
      typeof message !== "number" &&
      typeof message !== "boolean"
    ) {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "message",
        ["string", "object", "number", "boolean"],
        message,
      );
    }
    write(state, serializeMessage(state, message), callback);
    return true;
  };

  const sendInternal = (state, message, callback) => {
    if (!state.connected || state.closing) {
      if (callback !== undefined) {
        queueMicrotask(() =>
          callback(ipcError("ERR_IPC_CHANNEL_CLOSED", "channel closed")));
      }
      return false;
    }
    // Only a child request waits for a primary reply; every other internal message reports
    // write completion so the caller can safely close the channel afterwards.
    const seq = state.kind === "child" ? state.seq++ : (message.seq ?? state.seq++);
    const expectsReply =
      state.kind === "child" &&
      (message.act === "queryServer" || message.act === "exitedAfterDisconnect");
    if (expectsReply && callback !== undefined) state.callbacks.set(seq, callback);
    const frame = { cmd: "NODE_CLUSTER", ...message, seq };
    write(state, serializeMessage(state, frame), (error) => {
      if (error !== null) {
        state.callbacks.delete(seq);
        callback?.(error);
        return;
      }
      if (!expectsReply) callback?.(null);
    });
    return true;
  };

  const disconnect = (state) => {
    if (!state.connected) {
      state.target.emit(
        "error",
        ipcError("ERR_IPC_DISCONNECTED", "IPC channel is already disconnected"),
      );
      return;
    }
    // Do not allow new messages. Queued writes finish before the channel is torn down, as
    // in Node.
    state.connected = false;
    state.target.connected = false;
    state.closing = true;
    drain(state);
  };

  const dispatch = (state, frame) => {
    let message;
    try {
      message = state.advanced ? core.deserialize(frame) : JSON.parse(frame);
    } catch {
      return;
    }
    if (
      state.kind === "child" &&
      message !== null &&
      (message.act === "port" || message.act === "ack") &&
      state.callbacks.has(message.seq)
    ) {
      const callback = state.callbacks.get(message.seq);
      state.callbacks.delete(message.seq);
      callback(message);
      return;
    }
    if (isInternal(message)) {
      state.target.emit("internalMessage", message, undefined);
      return;
    }
    if (state.target.listenerCount("message") === 0) {
      state.pendingMessages.push(message);
      return;
    }
    state.target.emit("message", message, undefined);
  };

  const pump = async (state) => {
    try {
      await state.connect;
    } catch (error) {
      // The parent never connected its side (the Windows handshake failed); report it
      // instead of leaving a channel that can never read.
      for (const item of state.preConnectQueue.splice(0)) {
        failWrite(state, error, item.callback);
      }
      state.target.emit("error", opError(error));
      finish(state);
      return;
    }
    if (!state.ready) {
      state.ready = true;
      for (const item of state.preConnectQueue.splice(0)) {
        enqueueWrite(state, item.payload, item.callback);
      }
    }
    while (!state.finished) {
      let frame;
      try {
        state.read = state.advanced
          ? ops.op_child_channel_read_bytes(state.id)
          : ops.op_child_channel_read(state.id);
        if (!state.refed) core.unrefOpPromise(state.read);
        frame = await state.read;
      } catch {
        // A read error means the peer closed or reset the channel. That is the normal
        // disconnect path, not an error on this side; Node reports it as a write error on
        // the side that tried to send.
        break;
      }
      state.read = null;
      if (frame.length === 0) break;
      dispatch(state, frame);
    }
    finish(state);
  };

  const stateOf = (kind, target, id, options = {}) => {
    // Only the Windows parent waits for an asynchronous TCP accept before the
    // channel enters the table; Unix channels and the Windows child are already
    // connected synchronously before user code runs.
    const needsHandshake =
      kind === "parent" && process.platform === "win32" && options.connect !== undefined;
    const state = {
      kind,
      target,
      id,
      fd: options.fd ?? -1,
      advanced: options.advanced === true,
      ready: !needsHandshake,
      preConnectQueue: [],
      connected: true,
      closed: false,
      closing: false,
      finished: false,
      callbacks: new Map(),
      pendingMessages: [],
      seq: 0,
      read: null,
      refed: kind !== "child",
      explicitRef: false,
      pending: 0,
      connect: options.connect ?? Promise.resolve(),
      done: null,
      resolveDone: null,
    };
    state.done = new Promise((resolve) => {
      state.resolveDone = resolve;
    });
    return state;
  };

  const install = (target, state) => {
    target.channel = {
      ref() {
        state.explicitRef = true;
        setRefed(state, true);
        return this;
      },
      unref() {
        state.explicitRef = false;
        setRefed(state, false);
        return this;
      },
      hasRef() {
        return state.refed;
      },
      close() {
        disconnect(state);
      },
      get fd() {
        return state.fd;
      },
    };
    target.connected = true;
    target._setIpcDrained?.(state.done);
    target.send = (message, sendHandle, options, callback) =>
      send(state, message, sendHandle, options, callback);
    target.disconnect = () => disconnect(state);
    watchMessages(state);
    if (state.kind === "child") {
      const updateRef = () => {
        if (state.finished) return;
        const refed = state.explicitRef ||
          target.listenerCount("message") > 0 ||
          target.listenerCount("disconnect") > 0;
        if (refed !== state.refed) setRefed(state, refed);
      };
      target.on("newListener", (event) => {
        if (event === "message" || event === "disconnect") queueMicrotask(updateRef);
      });
      target.on("removeListener", (event) => {
        if (event === "message" || event === "disconnect") updateRef();
      });
    }
    pump(state);
    return state;
  };

  // The parent side of a channel: `node:child_process`'s ChildProcess and `node:cluster`'s
  // WorkerProcess both expose send/message/disconnect on their own event emitter.
  const attach = (target, id, options = {}) => {
    const state = install(target, stateOf("parent", target, id, options));
    target.sendInternal = (message, callback) => sendInternal(state, message, callback);
    return state;
  };

  let childState = null;

  // The child side adopts its channel during extension startup.
  const setup = () => {
    if (childState !== null) return childState;

    const port = Number(process.env.NODE_CHANNEL_PORT);
    const fd = Number(process.env.NODE_CHANNEL_FD);
    const advanced = process.env.NODE_CHANNEL_SERIALIZATION_MODE === "advanced";
    let channelFd = -1;
    let id;
    // Windows uses a loopback port because the runtime does not pass handles; unix uses
    // the inherited descriptor, as Node does on every platform.
    if (process.platform === "win32" && Number.isInteger(port) && port > 0) {
      id = ops.op_child_channel_adopt_port(port);
    } else if (Number.isInteger(fd) && fd >= 0) {
      channelFd = fd;
      id = ops.op_child_channel_adopt(fd);
    } else {
      throw ipcError("ERR_IPC_DISCONNECTED", "no IPC channel for this process");
    }
    // These describe the bootstrap, not the application; Node removes them before user
    // code runs so a grandchild cannot adopt a channel by accident.
    delete process.env.NODE_CHANNEL_FD;
    delete process.env.NODE_CHANNEL_PORT;
    delete process.env.NODE_CHANNEL_SERIALIZATION_MODE;

    childState = install(
      process,
      stateOf("child", process, id, { fd: channelFd, advanced }),
    );
    return childState;
  };

  const sendInternalSync = (message) => {
    const state = setup();
    const seq = state.seq++;
    const frame = JSON.stringify({ cmd: "NODE_CLUSTER", ...message, seq });
    ops.op_child_channel_write_sync(state.id, frame);
  };

  module.exports = {
    attach,
    setup,
    isInternal,
    sendInternal: (message, callback) => sendInternal(setup(), message, callback),
    sendInternalSync,
  };
})();
