(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { codes, opErrorParts } = require("node:thinpack/internal/errors");
  const {
    Child,
    signalName,
  } = require("node:thinpack/internal/child_process");
  const ipc = require("node:thinpack/internal/child_process/channel");
  const NODE_QUERY_ENV = "THINPACK_INTERNAL_NODE_QUERY";
  const IPC_ADVANCED_ENV = "THINPACK_INTERNAL_IPC_ADVANCED";

  // Libraries such as v8flags ask the Node executable itself for its V8
  // options. A packed executable normally runs its app for every argument;
  // this narrow runtime query still reaches the runtime instead of recursing
  // into the app.
  const nodeQuery = (command, args, options) =>
    !options.shell &&
    ops.op_loader_is_packed() &&
    String(command) === process.execPath &&
    args.length === 1 &&
    String(args[0]) === "--v8-options" &&
    (options.env ?? process.env).THINPACK_INTERNAL_FORK_ENTRY === undefined
      ? "--v8-options"
      : null;

  const withNodeQuery = (options, query) =>
    query === null
      ? options
      : {
        ...options,
        env: { ...(options.env ?? process.env), [NODE_QUERY_ENV]: query },
      };

  // Node's `shell` spawn option: run the command line through the platform
  // shell. String shells use `-c` on POSIX; Windows follows cmd.exe's `/d /s /c`.
  const shellCommand = (command, args, options) => {
    if (!options.shell) return [command, args];
    const windows = process.platform === "win32";
    const shell = typeof options.shell === "string"
      ? options.shell
      : windows
        ? ((options.env ?? process.env).ComSpec ?? process.env.ComSpec ?? "cmd.exe")
        : "/bin/sh";
    const commandLine = [command, ...args].join(" ");
    return [
      shell,
      windows ? ["/d", "/s", "/c", commandLine] : ["-c", commandLine],
    ];
  };

  const spawnError = (error, command) => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) return error;
    const failure = new Error(detail);
    failure.code = code;
    const errno = error.errno !== undefined ? Number(error.errno) : NaN;
    failure.errno = Number.isInteger(errno) ? errno : undefined;
    failure.syscall = "spawn";
    failure.path = command;
    return failure;
  };

  const commandFailedError = (label, { code, status, stdout, stderr, suffix = "" }) => {
    const error = new Error(`Command failed: ${label}${suffix}`);
    if (code !== undefined) error.code = code;
    if (status !== undefined) error.status = status;
    error.stdout = stdout;
    error.stderr = stderr;
    return error;
  };

  const unwrapSync = (result, label) => {
    if (result.error) throw result.error;
    if (result.status !== 0) {
      throw commandFailedError(label, {
        status: result.status,
        stdout: result.stdout,
        stderr: result.stderr,
      });
    }
    return result.stdout;
  };

  // `exec` runs the command through the platform shell; Windows resolves the shell the
  // way Node does, through ComSpec.
  const shell = () =>
    process.platform === "win32"
      ? [process.env.ComSpec ?? "cmd.exe", "/d", "/s", "/c"]
      : ["/bin/sh", "-c"];

  const envString = (env) => {
    if (!env) return "";
    return Object.entries(env)
      .filter(([, value]) => value !== undefined)
      .map(([key, value]) => `${key}=${value}`)
      .join("\0");
  };

  const stdioError = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };

  // Node's `stdio` option, narrowed to the connections this runtime supports. A standard
  // slot is piped, inherited, ignored, or an explicit descriptor moved to that slot; one
  // further slot may be `'ipc'`. Slots beyond stderr may only be ignored or `'ipc'`, since
  // the runtime exposes no `child.stdio` array for extra pipes.
  const stdioOf = (options, sync = false) => {
    const value = options.stdio ?? "pipe";
    let entries;
    if (typeof value === "string") {
      if (value === "inherit") entries = [0, 1, 2];
      else if (value === "ignore" || value === "overlapped" || value === "pipe") {
        entries = [value, value, value];
      } else {
        throw new codes.ERR_INVALID_ARG_VALUE("stdio", value);
      }
    } else if (Array.isArray(value)) {
      entries = [...value];
    } else {
      throw new codes.ERR_INVALID_ARG_VALUE("stdio", value);
    }
    while (entries.length < 3) entries.push(undefined);

    const streams = [];
    let ipcSlot = -1;
    const useIpc = (index) => {
      if (ipcSlot !== -1) {
        throw stdioError("ERR_IPC_ONE_PIPE", "Child process can have only one IPC pipe");
      }
      ipcSlot = index;
    };
    for (let index = 0; index < 3; index += 1) {
      let entry = entries[index] ?? "pipe";
      // Node accepts a stream object carrying an integer `fd` in a stdio
      // slot; callers such as nodemon pass `process.stdout`/`process.stderr`.
      if (entry !== null && typeof entry === "object" && typeof entry.fd === "number") {
        entry = entry.fd;
      }
      if (entry === "pipe" || entry === "overlapped") {
        streams.push("pipe");
      } else if (entry === "ignore") {
        streams.push("ignore");
      } else if (entry === "inherit") {
        streams.push("inherit");
      } else if (entry === "ipc") {
        useIpc(index);
        // The IPC descriptor replaces this stream in the child.
        streams.push("ignore");
      } else if (typeof entry === "number") {
        if (entry < 0) streams.push("pipe");
        else if (entry === index) streams.push("inherit");
        else streams.push(`fd:${entry}`);
      } else {
        throw new codes.ERR_INVALID_ARG_VALUE("stdio", entry);
      }
    }
    for (let index = 3; index < entries.length; index += 1) {
      const entry = entries[index] ?? "ignore";
      if (entry === "ignore") continue;
      if (entry === "ipc") {
        useIpc(index);
        continue;
      }
      throw new codes.ERR_INVALID_ARG_VALUE("stdio", entry);
    }
    if (sync && ipcSlot !== -1) {
      throw stdioError("ERR_IPC_SYNC_FORK", "IPC cannot be used with synchronous forks");
    }
    return { streams, ipc: ipcSlot };
  };

  class ChildProcess extends Child {
    #options;

    constructor(command, args, options) {
      super();
      this.spawnfile = command;
      this.spawnargs = [command, ...args];
      this.#options = options;
    }

    start() {
      const { streams, ipc: ipcSlot } = stdioOf(this.#options);
      const serialization = this.#options.serialization;
      if (
        serialization !== undefined &&
        serialization !== "json" &&
        serialization !== "advanced"
      ) {
        throw new codes.ERR_INVALID_ARG_VALUE("options.serialization", serialization);
      }
      const advanced = serialization === "advanced" && ipcSlot !== -1;
      let env = this.#options.env ?? process.env;
      if (advanced) {
        // The channel bootstrap removes this before running user code.
        env = { ...env, [IPC_ADVANCED_ENV]: "1" };
      }
      const argv = [this.spawnfile, ...this.spawnargs.slice(1)].join("\0");
      let spawned;
      try {
        spawned = ops.op_child_spawn(
          argv,
          envString(env),
          this.#options.cwd ? String(this.#options.cwd) : "",
          streams.join("\0"),
          ipcSlot,
        );
      } catch (error) {
        queueMicrotask(() => this.emit("error", spawnError(error, this.spawnfile)));
        return;
      }
      const [id, pid, channel, fd] = spawned;
      this._attach(id, pid, {
        stdin: streams[0] === "pipe",
        stdout: streams[1] === "pipe",
        stderr: streams[2] === "pipe",
      });
      if (channel >= 0) {
        ipc.attach(this, channel, {
          fd,
          connect: ops.op_child_channel_accept(channel, id),
          advanced,
        });
      }
      queueMicrotask(() => this.emit("spawn"));
    }
  }

  const spawn = (command, args = [], options = {}) => {
    const normalizedArgs = Array.isArray(args) ? args : [];
    const normalizedOptions = Array.isArray(args) ? options ?? {} : args ?? {};
    const [program, programArgs] = shellCommand(
      String(command),
      normalizedArgs.map(String),
      normalizedOptions,
    );
    const query = nodeQuery(command, normalizedArgs, normalizedOptions);
    const child = new ChildProcess(
      program,
      programArgs,
      withNodeQuery(normalizedOptions, query),
    );
    child.start();
    return child;
  };

  const fork = (modulePath, args = [], options = {}) => {
    if (args !== null && typeof args === "object" && !Array.isArray(args)) {
      options = args;
      args = [];
    }
    if (args === undefined || args === null) args = [];
    options = options ?? {};
    if (!Array.isArray(args)) {
      throw new codes.ERR_INVALID_ARG_TYPE("args", "Array", args);
    }

    let entry;
    if (typeof modulePath === "string") {
      entry = modulePath;
    } else if (Buffer.isBuffer(modulePath)) {
      entry = modulePath.toString();
    } else if (
      modulePath !== null &&
      typeof modulePath === "object" &&
      modulePath.protocol === "file:" &&
      typeof modulePath.href === "string"
    ) {
      entry = require("node:thinpack/internal/url").fileURLToPath(modulePath);
    } else {
      throw new codes.ERR_INVALID_ARG_TYPE(
        "modulePath",
        ["string", "Buffer", "URL"],
        modulePath,
      );
    }

    const forkOptions = { ...options };
    if (forkOptions.stdio === undefined || forkOptions.stdio === null) {
      forkOptions.stdio = forkOptions.silent ? "pipe" : "inherit";
    }
    if (typeof forkOptions.stdio === "string") {
      const value = forkOptions.stdio;
      if (value !== "pipe" && value !== "ignore" && value !== "inherit" && value !== "overlapped") {
        throw new codes.ERR_INVALID_ARG_VALUE("stdio", value);
      }
      forkOptions.stdio = [value, value, value, "ipc"];
    } else if (Array.isArray(forkOptions.stdio)) {
      const entries = [...forkOptions.stdio];
      if (!entries.includes("ipc")) {
        throw stdioError(
          "ERR_CHILD_PROCESS_IPC_REQUIRED",
          "Forked processes must have an IPC channel, missing value 'ipc' in options.stdio",
        );
      }
      forkOptions.stdio = entries;
    }

    const execArgvOption = forkOptions.execArgv === undefined
      ? process.execArgv
      : forkOptions.execArgv;
    if (!Array.isArray(execArgvOption)) {
      throw new codes.ERR_INVALID_ARG_TYPE("options.execArgv", "Array", execArgvOption);
    }
    const execArgv = execArgvOption.map(String);
    const forkArgs = args.map(String);
    const cwd = forkOptions.cwd !== undefined && forkOptions.cwd !== null
      ? String(forkOptions.cwd)
      : "";
    const packed = ops.op_loader_is_packed();
    const resolvedEntry = ops.op_child_resolve_entry(entry, cwd, packed);
    const execPath = forkOptions.execPath !== undefined
      ? String(forkOptions.execPath)
      : process.execPath;
    const packedEntry = packed && execPath === process.execPath;

    const sourceEnv = forkOptions.env ?? process.env;
    const childEnv = {};
    for (const [key, value] of Object.entries(sourceEnv)) {
      if (value !== undefined) childEnv[key] = String(value);
    }
    let spawnArgs;
    if (packedEntry) {
      // The child executable reads the entry path from its environment and
      // builds `process.argv` from the hidden invocation. Its OS arguments are
      // therefore only the user arguments after the module path.
      spawnArgs = forkArgs;
      childEnv.THINPACK_INTERNAL_FORK_ENTRY = resolvedEntry;
      if (forkOptions.argv0 !== undefined) {
        childEnv.THINPACK_INTERNAL_FORK_ARGV0 = String(forkOptions.argv0);
      }
      if (execArgv.length > 0) {
        childEnv.THINPACK_INTERNAL_FORK_EXEC_ARGV = execArgv.join("\0");
      }
    } else {
      spawnArgs = [...execArgv, resolvedEntry, ...forkArgs];
    }
    forkOptions.env = childEnv;

    const child = spawn(execPath, spawnArgs, forkOptions);
    const spawnArgv0 = forkOptions.argv0 !== undefined
      ? String(forkOptions.argv0)
      : execPath;
    child.spawnargs = [spawnArgv0, ...execArgv, entry, ...forkArgs];
    return child;
  };

  const execFile = (file, args = [], options = {}, callback) => {
    if (typeof args === "function") {
      callback = args;
      args = [];
      options = {};
    } else if (typeof options === "function") {
      callback = options;
      options = {};
    }
    // Node's `execFile` always pipes the child and does not forward `options.stdio`; its
    // callback needs the streams regardless of what the caller passed.
    const child = spawn(file, Array.isArray(args) ? args : [], { ...options, stdio: "pipe" });
    const encoding = options?.encoding ?? "utf8";
    let stdout = "";
    let stderr = "";
    child.stdout?.setEncoding(encoding);
    child.stderr?.setEncoding(encoding);
    child.stdout?.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr?.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", (error) => callback?.(error, stdout, stderr));
    child.on("close", (code) => {
      if (code === 0) {
        callback?.(null, stdout, stderr);
        return;
      }
      callback?.(
        commandFailedError(`${file} ${args.join(" ")}`, {
          code,
          stdout,
          stderr,
          suffix: `\n${stderr}`,
        }),
        stdout,
        stderr,
      );
    });
    return child;
  };

  const exec = (command, options = {}, callback) => {
    if (typeof options === "function") {
      callback = options;
      options = {};
    }
    const [file, ...flags] = shell();
    return execFile(file, [...flags, String(command)], options, callback);
  };

  const runSync = (file, args, options = {}) => {
    const { streams } = stdioOf(options, true);
    const [program, programArgs] = shellCommand(
      String(file),
      args.map(String),
      options,
    );
    const argv = [program, ...programArgs].join("\0");
    const query = nodeQuery(file, args, options);
    const env = query === null
      ? options.env
      : { ...(options.env ?? process.env), [NODE_QUERY_ENV]: query };
    let payload;
    try {
      payload = ops.op_child_spawn_sync(
        argv,
        envString(env ?? process.env),
        options.cwd ? String(options.cwd) : "",
        streams.join("\0"),
        options.input === undefined ? new Uint8Array() : toBytes(options.input),
      );
    } catch (error) {
      return { error: spawnError(error, String(file)), status: null, signal: null, stdout: null, stderr: null };
    }
    const [status, signalCode, pid, stdoutBytes, stderrBytes] = payload;
    const signal = signalName(signalCode);
    const stdout = streams[1] === "pipe"
      ? Buffer.from(stdoutBytes.buffer, stdoutBytes.byteOffset, stdoutBytes.byteLength)
      : null;
    const stderr = streams[2] === "pipe"
      ? Buffer.from(stderrBytes.buffer, stderrBytes.byteOffset, stderrBytes.byteLength)
      : null;
    const encoding = options.encoding;
    return {
      status: status >= 0 ? status : null,
      signal,
      stdout: stdout && encoding ? stdout.toString(encoding) : stdout,
      stderr: stderr && encoding ? stderr.toString(encoding) : stderr,
      output: [null, stdout, stderr],
      pid,
      error: undefined,
    };
  };

  const toBytes = (data) => {
    if (typeof data === "string") return new Uint8Array(Buffer.from(data));
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    return new Uint8Array(data);
  };

  const spawnSync = (command, args = [], options = {}) => {
    const normalizedArgs = Array.isArray(args) ? args : [];
    const normalizedOptions = Array.isArray(args) ? options ?? {} : args ?? {};
    return runSync(String(command), normalizedArgs, normalizedOptions);
  };

  const execFileSync = (file, args = [], options = {}) => {
    if (!Array.isArray(args)) {
      options = args ?? {};
      args = [];
    }
    return unwrapSync(runSync(String(file), args, options), `${file} ${args.join(" ")}`);
  };

  const execSync = (command, options = {}) => {
    const [file, ...flags] = shell();
    return unwrapSync(runSync(file, [...flags, String(command)], options), String(command));
  };

  module.exports = {
    ChildProcess,
    spawn,
    fork,
    execFile,
    exec,
    spawnSync,
    execFileSync,
    execSync,
  };
})();
