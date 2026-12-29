(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { EventEmitter } = require("node:events");
  const { Readable, Writable } = require("node:stream");
  const { codes, opError, opErrorParts } = require("node:thinpack/internal/errors");

  // Node's `lib/internal/constants.js`: `child_process` and `cluster` translate between the
  // same host signal names, so macOS and Windows do not inherit Linux numbering.
  const { signals: SIGNALS } = require("node:thinpack/internal/constants").os;
  const SIGNAL_NAMES = {};
  // Keep the first name for a number: the table lists canonical names before aliases
  // (SIGABRT before SIGIOT, SIGIO before SIGPOLL).
  for (const [name, number] of Object.entries(SIGNALS)) SIGNAL_NAMES[number] ??= name;

  const signalNumber = (signal) => {
    if (signal === undefined || signal === null) return SIGNALS.SIGTERM;
    if (typeof signal === "number") return signal;
    const number = SIGNALS[String(signal)];
    if (number === undefined) throw new codes.ERR_UNKNOWN_SIGNAL(signal);
    return number;
  };

  const signalName = (signal) =>
    signal > 0 ? (SIGNAL_NAMES[signal] ?? `SIG${signal}`) : null;

  // One spawned process with its stdio pipes: the half `node:child_process` and the cluster
  // primary both need (the same split Node makes in `lib/internal/child_process.js`). A
  // subclass runs its own spawn — a cluster worker also needs an inherited IPC descriptor —
  // and hands the resulting table entry to `_attach`.
  class Child extends EventEmitter {
    // The table entry, kept as an internal field because a subclass's ops (cluster channel
    // reads and writes) address the same entry.
    _id = 0;
    #waiting = null;
    #drained = [];
    #readers = [];
    #ipcDrained = null;

    constructor() {
      super();
      this.pid = undefined;
      this.exitCode = undefined;
      this.signalCode = null;
      this.killed = false;
      this.connected = false;
      this.channel = null;
      this.stdin = null;
      this.stdout = null;
      this.stderr = null;
      this.stdio = [];
    }

    /// Binds this object to a spawned entry: starts the stdio pumps and the exit reporting.
    /// `pipes` marks every stdio slot spawned as `'pipe'`; other slots keep `null` in
    /// `stdio`, as in Node. Extra piped slots are bidirectional streams.
    _attach(id, pid, pipes) {
      this._id = id;
      this.pid = pid;
      this.stdio = [];
      for (let slot = 0; slot < pipes.length; slot += 1) {
        if (!pipes[slot]) {
          this.stdio.push(null);
        } else if (slot === 0) {
          this.stdin = this.#writable(0);
          this.stdio.push(this.stdin);
        } else if (slot === 1) {
          this.stdout = this.#readable(1);
          this.stdio.push(this.stdout);
        } else if (slot === 2) {
          this.stderr = this.#readable(2);
          this.stdio.push(this.stderr);
        } else {
          this.stdio.push(this.#duplex(slot));
        }
      }
      this.#wait();
    }

    _setIpcDrained(done) {
      this.#ipcDrained = done;
    }

    kill(signal) {
      if (this.signalCode !== null || this.exitCode !== undefined) return false;
      // An unknown signal is a usage error and throws, as Node's `kill()` does; only the
      // signal itself failing to reach the process becomes an `error` event.
      const number = signalNumber(signal);
      try {
        ops.op_child_kill(this._id, number);
      } catch (error) {
        // `ESRCH` means the process is already gone, which `kill()` reports as false
        // rather than as an event, the same as Node.
        if (opErrorParts(error)[0] !== "ESRCH") {
          queueMicrotask(() => this.emit("error", opError(error)));
        }
        return false;
      }
      this.killed = true;
      return true;
    }

    ref() {
      if (this.#waiting !== null) core.refOpPromise(this.#waiting);
      return this;
    }

    unref() {
      if (this.#waiting !== null) core.unrefOpPromise(this.#waiting);
      return this;
    }

    #readPump(slot, stream, finish) {
      let reading = false;
      let ended = false;
      const pump = () => {
        if (reading || ended) return;
        reading = true;
        ops.op_child_read(this._id, slot).then(
          (chunk) => {
            if (chunk.length === 0) {
              ended = true;
              finish();
              stream.push(null);
              return;
            }
            const wantsMore = stream.destroyed || stream.push(chunk);
            reading = false;
            if (wantsMore || stream.destroyed) pump();
          },
          (error) => {
            ended = true;
            finish();
            stream.destroy(opError(error));
          },
        );
      };
      return pump;
    }

    #readable(slot) {
      let finish;
      const done = new Promise((resolve) => { finish = resolve; });
      this.#drained.push(done);
      let pump;
      const stream = new Readable({ read: () => pump() });
      this.#readers.push({ stream, done });
      pump = this.#readPump(slot, stream, finish);
      stream.once("close", pump);
      pump();
      return stream;
    }

    #writable(slot) {
      return new Writable({
        write: (chunk, encoding, callback) => {
          ops.op_child_write(this._id, slot, chunk).then(
            () => callback(),
            (error) => callback(opError(error)),
          );
        },
        final: (callback) => {
          ops.op_child_close_write(this._id, slot).then(
            () => callback(),
            (error) => callback(opError(error)),
          );
        },
      });
    }

    #duplex(slot) {
      // Extra stdio is rare; resolve `Duplex` on use so loading child_process does
      // not deepen the nested stream -> buffer require chain.
      const { Duplex } = require("node:stream");
      let finish;
      const done = new Promise((resolve) => { finish = resolve; });
      this.#drained.push(done);
      let pump;
      const stream = new Duplex({
        read: () => pump(),
        write: (chunk, encoding, callback) => {
          ops.op_child_write(this._id, slot, chunk).then(
            () => callback(),
            (error) => callback(opError(error)),
          );
        },
        final: (callback) => {
          ops.op_child_close_write(this._id, slot).then(
            () => callback(),
            (error) => callback(opError(error)),
          );
        },
      });
      this.#readers.push({ stream, done });
      pump = this.#readPump(slot, stream, finish);
      stream.once("close", pump);
      pump();
      return stream;
    }

    async #wait() {
      let payload;
      this.#waiting = ops.op_child_wait(this._id);
      try {
        payload = await this.#waiting;
      } catch (error) {
        this.#waiting = null;
        this.emit("error", opError(error));
        return;
      }
      this.#waiting = null;
      const [code, signal] = payload.split("\0").map(Number);
      this.exitCode = code >= 0 ? code : null;
      this.signalCode = signalName(signal);
      // Let the IPC reader deliver frames already sent by the exiting child
      // and observe EOF before reporting `exit`. Closing the channel here would
      // discard its queued last message under load.
      if (this.#ipcDrained !== null) {
        await this.#ipcDrained;
      } else if (this.connected && this.channel !== null) {
        this.channel.close();
      }
      // Let flowing stdio pipes flush data already buffered by the exiting child
      // before reporting `exit`, bounded so grandchildren keeping a pipe open
      // cannot delay `exit` indefinitely.
      const flowing = this.#readers
        .filter(({ stream }) => stream.readableFlowing === true)
        .map(({ done }) => done);
      if (flowing.length > 0 && typeof setTimeout === "function") {
        let timer = null;
        await Promise.race([
          Promise.all(flowing),
          new Promise((resolve) => {
            timer = setTimeout(resolve, 10);
          }),
        ]);
        if (timer !== null) clearTimeout(timer);
      }
      this.emit("exit", this.exitCode, this.signalCode);
      // Drain untouched pipes so they can close even when no one reads them.
      process.nextTick(() => {
        for (const stream of this.stdio) {
          if (stream?.readableFlowing === null) stream.resume();
        }
      });
      // `close` follows `exit` once every stdio stream has ended, as in Node, so a listener
      // that waits for it has seen all of the output.
      await Promise.all(this.#drained);
      this.emit("close", this.exitCode, this.signalCode);
    }
  }

  module.exports = {
    Child,
    signalName,
  };
})();
