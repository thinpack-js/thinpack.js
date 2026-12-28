(() => {
  const core = globalThis.__thinpack.core;
  const { ops } = core;
  const { codes, ErrnoException, opErrorParts } = require("node:thinpack/internal/errors");
  const {
    Child,
    signalName,
  } = require("node:thinpack/internal/child_process");
  const ipc = require("node:thinpack/internal/child_process/channel");
  const {
    forkEntry: FORK_ENTRY_ENV,
    forkArgv0: FORK_ARGV0_ENV,
    forkExecArgv: FORK_EXEC_ARGV_ENV,
    nodeQuery: NODE_QUERY_ENV,
    selfExec: SELF_EXEC_ENV,
    selfScript: SELF_SCRIPT_ENV,
  } = Object.freeze(ops.op_thinpack_internal_env());
  const NODE_PRELOAD_OPTIONS = new Set([
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
  ]);

  const validateArgumentNullCheck = (
    value,
    name,
    reason = "must be a string without null bytes",
  ) => {
    if (typeof value === "string" && value.includes("\0")) {
      throw new codes.ERR_INVALID_ARG_VALUE(name, value, reason);
    }
  };

  const validateArgumentsNullCheck = (args, name) => {
    for (let index = 0; index < args.length; index += 1) {
      validateArgumentNullCheck(args[index], `${name}[${index}]`);
    }
  };

  const validateSpawnOptions = (options) => {
    if (typeof options.shell === "string") {
      validateArgumentNullCheck(options.shell, "options.shell");
    }
    if (options.argv0 != null) {
      validateArgumentNullCheck(String(options.argv0), "options.argv0");
    }
    if (options.cwd != null) {
      validateArgumentNullCheck(
        String(options.cwd),
        "options.cwd",
        "must be a string, Uint8Array, or URL without null bytes",
      );
    }
  };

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
    (options.env || process.env)[FORK_ENTRY_ENV] === undefined
      ? "--v8-options"
      : null;

  const hasNodePreloadOption = (args) => {
    for (const value of args) {
      const arg = String(value);
      if (arg === "--") break;
      const equals = arg.indexOf("=");
      const name = equals === -1 ? arg : arg.slice(0, equals);
      if (NODE_PRELOAD_OPTIONS.has(name)) return true;
    }
    return false;
  };

  // A packed executable does not interpret Node CLI options. A tool such as tsx
  // re-executes `process.execPath` with `--require`/`--import` on every run; if
  // those arguments simply reach the app again, each generation spawns another.
  // Mark a self-execution carrying those options so the runtime can stop a
  // repeated chain before the app runs. One level is still allowed because an
  // app may pass its own `--require` option to itself.
  const selfExecDepth = (command, args, options) => {
    if (
      options.shell ||
      !ops.op_loader_is_packed() ||
      String(command) !== process.execPath ||
      (options.env ?? process.env)[FORK_ENTRY_ENV] !== undefined
    ) {
      return null;
    }
    const depth = Number(ops.op_thinpack_self_exec_depth?.() ?? 0);
    const next = hasNodePreloadOption(args) ? depth + 1 : depth;
    return next > 0 ? next : null;
  };

  const SELF_EXEC_ACTION_FLAGS = new Set(["-v", "--version", "-e", "--eval", "-p", "--print"]);
  const SELF_EXEC_ACTION_PREFIXES = ["--eval=", "--print="];
  const SELF_EXEC_PREFIX_FLAGS = new Set(["--input-type", "--env-file", "--env-file-if-exists"]);
  const SELF_EXEC_PREFIX_VALUE_PREFIXES = [
    "--input-type=",
    "--env-file=",
    "--env-file-if-exists=",
  ];

  // A packed executable can run a script target or safe Node eval/version flags
  // when a child spawns `process.execPath` (commander's external subcommands,
  // wrapper launchers, `--env-file`/`-e`/`-p`/`-v` probes). Mark those
  // self-spawns so the runtime dispatches them while ordinary direct
  // invocations stay app args.
  //
  // Leading `--env-file`, `--env-file-if-exists`, and `--input-type` options
  // only arm self-exec when followed by a real action or script target (`--`,
  // non-option path, or `-v`/`-e`/`-p`), so an app passing bare `--env-file`
  // flags to itself keeps them as ordinary app arguments.
  const hasSelfExecTarget = (args) => {
    let index = 0;
    while (index < args.length) {
      const arg = String(args[index]);
      if (SELF_EXEC_PREFIX_FLAGS.has(arg)) {
        index += 2;
        continue;
      }
      if (SELF_EXEC_PREFIX_VALUE_PREFIXES.some((prefix) => arg.startsWith(prefix))) {
        index += 1;
        continue;
      }
      if (arg === "--") return index + 1 < args.length;
      if (!arg.startsWith("-")) return true;
      return (
        SELF_EXEC_ACTION_FLAGS.has(arg) ||
        SELF_EXEC_ACTION_PREFIXES.some((prefix) => arg.startsWith(prefix))
      );
    }
    return false;
  };

  const selfScript = (command, args, options) =>
    !options.shell &&
    ops.op_loader_is_packed() &&
    String(command) === process.execPath &&
    hasSelfExecTarget(args) &&
    (options.env ?? process.env)[FORK_ENTRY_ENV] === undefined;

  const withInternalEnv = (options, query, depth, script) => {
    if (query === null && depth === null && !script) return options;
    const env = { ...(options.env ?? process.env) };
    if (query !== null) env[NODE_QUERY_ENV] = query;
    if (depth !== null) env[SELF_EXEC_ENV] = String(depth);
    if (script) env[SELF_SCRIPT_ENV] = "1";
    return { ...options, env };
  };

  const isWindowsBatchFile = (file, options) =>
    process.platform === "win32" &&
    !options.shell &&
    /\.(?:bat|cmd)[ .]*$/i.test(file);

  const batchFileError = (file, args, sync) => {
    const syscall = (sync ? "spawnSync " : "spawn ") + file;
    const error = new ErrnoException(-4071, syscall);
    error.path = file;
    error.spawnargs = [file, ...args];
    return error;
  };

  // Node's `shell` spawn option: run the command line through the platform
  // shell. String shells use `-c` on POSIX; Windows cmd.exe uses `/d /s /c`
  // with outer quotes and verbatim arguments (no MSVCRT backslash escaping).
  const shellCommand = (command, args, options) => {
    if (!options.shell) {
      return [command, args, Boolean(options.windowsVerbatimArguments)];
    }
    const windows = process.platform === "win32";
    const shell = typeof options.shell === "string"
      ? options.shell
      : windows
        ? ((options.env || process.env).ComSpec ?? process.env.ComSpec ?? "cmd.exe")
        : "/bin/sh";
    const commandLine = [command, ...args].join(" ");
    if (windows && /^(?:.*[\\/])?cmd(?:\.exe)?$/i.test(shell)) {
      return [shell, ["/d", "/s", "/c", `"${commandLine}"`], true];
    }
    return [shell, ["-c", commandLine], Boolean(options.windowsVerbatimArguments)];
  };

  const spawnError = (error, command, spawnargs, sync = false) => {
    const [code, detail] = opErrorParts(error);
    if (detail === undefined) return error;
    const syscall = (sync ? "spawnSync " : "spawn ") + command;
    const errno = error.errno !== undefined ? Number(error.errno) : NaN;
    let failure;
    if (Number.isInteger(errno)) {
      failure = new ErrnoException(errno, syscall);
      if (failure.code === "UNKNOWN" && code) {
        failure.code = code;
        failure.message = `${syscall} ${code}`;
      }
    } else {
      failure = new Error(detail);
      failure.code = code;
      failure.syscall = syscall;
    }
    failure.path = command;
    failure.spawnargs = spawnargs;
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
  // way Node does, through ComSpec, with verbatim quoting for cmd.exe `/d /s /c`.
  const shellForExec = (command, options) => {
    const windows = process.platform === "win32";
    const shellPath = typeof options?.shell === "string"
      ? options.shell
      : windows
        ? ((options?.env || process.env).ComSpec ?? process.env.ComSpec ?? "cmd.exe")
        : "/bin/sh";
    if (windows && /^(?:.*[\\/])?cmd(?:\.exe)?$/i.test(shellPath)) {
      return [shellPath, ["/d", "/s", "/c", `"${command}"`], true];
    }
    return [shellPath, ["-c", command], Boolean(options?.windowsVerbatimArguments)];
  };

  // Node passes a child environment as `KEY=value` entries. The op receives them as
  // separate strings so a NUL byte cannot split one entry into two; skipping
  // `undefined` values leaves an explicit empty list, which clears the child's
  // environment instead of inheriting this process's.
  const envEntries = (env) => {
    const entries = [];
    for (const [key, value] of Object.entries(env)) {
      if (value === undefined) continue;
      const name = `options.env['${key}']`;
      validateArgumentNullCheck(key, name);
      const text = String(value);
      validateArgumentNullCheck(text, name);
      entries.push(`${key}=${text}`);
    }
    return entries;
  };

  const stdioError = (code, message) => {
    const error = new Error(message);
    error.code = code;
    return error;
  };

  // Node's `stdio` option, following `getValidStdio` in Node's
  // `lib/internal/child_process.js`: standard slots plus any extra slots beyond stderr.
  // Extra pipes, descriptors and inheritance are Unix-only; on Windows only
  // ignored/omitted extra slots and the single IPC slot are available, and anything else
  // throws loudly.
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

    const windows = process.platform === "win32";
    const streams = [];
    let ipcSlot = -1;
    const useIpc = (index) => {
      if (ipcSlot !== -1) {
        throw stdioError("ERR_IPC_ONE_PIPE", "Child process can have only one IPC pipe");
      }
      ipcSlot = index;
    };
    for (let index = 0; index < entries.length; index += 1) {
      let entry = entries[index] ?? (index < 3 ? "pipe" : "ignore");
      // Node accepts a stream object carrying an integer `fd` in a stdio
      // slot; callers such as nodemon pass `process.stdout`/`process.stderr`.
      if (entry !== null && typeof entry === "object" && typeof entry.fd === "number") {
        entry = entry.fd;
      }
      if (
        windows &&
        index >= 3 &&
        entry !== "ignore" &&
        entry !== "ipc"
      ) {
        throw stdioError(
          "ERR_NOT_IMPLEMENTED",
          `stdio slot ${index} is only supported on unix`,
        );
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
      const env = this.#options.env || process.env;
      const argv = [this.spawnfile, ...this.spawnargs.slice(1)];
      const envArg = envEntries(env);
      let spawned;
      try {
        spawned = ops.op_child_spawn(
          argv,
          envArg,
          this.#options.cwd ? String(this.#options.cwd) : "",
          streams.join("\0"),
          ipcSlot,
          advanced ? "advanced" : "json",
          Boolean(this.#options.windowsVerbatimArguments),
        );
      } catch (error) {
        queueMicrotask(() =>
          this.emit("error", spawnError(error, this.spawnfile, this.spawnargs.slice(1), false)),
        );
        return;
      }
      const [id, pid, channel, fd] = spawned;
      this._attach(id, pid, streams.map((stream) => stream === "pipe"));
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
    const file = String(command);
    validateArgumentNullCheck(file, "file");
    const normalizedArgv = normalizedArgs.map(String);
    validateArgumentsNullCheck(normalizedArgv, "args");
    validateSpawnOptions(normalizedOptions);
    if (isWindowsBatchFile(file, normalizedOptions)) {
      throw batchFileError(file, normalizedArgv, false);
    }
    const [program, programArgs, verbatim] = shellCommand(
      file,
      normalizedArgv,
      normalizedOptions,
    );
    const query = nodeQuery(command, normalizedArgs, normalizedOptions);
    const depth = selfExecDepth(command, normalizedArgs, normalizedOptions);
    const script = selfScript(command, normalizedArgs, normalizedOptions);
    const child = new ChildProcess(
      program,
      programArgs,
      withInternalEnv(
        { ...normalizedOptions, windowsVerbatimArguments: verbatim },
        query,
        depth,
        script,
      ),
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
    validateArgumentNullCheck(
      entry,
      "modulePath",
      "must be a string, Uint8Array, or URL without null bytes",
    );

    const forkOptions = { ...options };
    const execPath = forkOptions.execPath !== undefined
      ? String(forkOptions.execPath)
      : process.execPath;
    validateArgumentNullCheck(execPath, "options.execPath");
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
    validateArgumentsNullCheck(execArgv, "options.execArgv");
    const forkArgs = args.map(String);
    const argOffset = execArgv.length + 1;
    for (let index = 0; index < forkArgs.length; index += 1) {
      validateArgumentNullCheck(forkArgs[index], `args[${argOffset + index}]`);
    }
    const cwd = forkOptions.cwd !== undefined && forkOptions.cwd !== null
      ? String(forkOptions.cwd)
      : "";
    const packed = ops.op_loader_is_packed();
    const resolvedEntry = ops.op_child_resolve_entry(entry, cwd, packed);
    const packedEntry = packed && execPath === process.execPath;

    const sourceEnv = forkOptions.env || process.env;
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
      childEnv[FORK_ENTRY_ENV] = resolvedEntry;
      if (forkOptions.argv0 !== undefined) {
        childEnv[FORK_ARGV0_ENV] = String(forkOptions.argv0);
      }
      if (execArgv.length > 0) {
        childEnv[FORK_EXEC_ARGV_ENV] = execArgv
          .map((item) => item.replace(/\\/g, "\\\\").replace(/\x1f/g, "\\s"))
          .join("\x1f");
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
    const text = String(command);
    validateArgumentNullCheck(text, "command");
    const [file, args, verbatim] = shellForExec(text, options);
    return execFile(
      file,
      args,
      { ...options, shell: false, windowsVerbatimArguments: verbatim },
      callback,
    );
  };

  const runSync = (file, args, options = {}) => {
    const fileText = String(file);
    validateArgumentNullCheck(fileText, "file");
    const normalizedArgs = args.map(String);
    validateArgumentsNullCheck(normalizedArgs, "args");
    validateSpawnOptions(options);
    const { streams } = stdioOf(options, true);
    if (isWindowsBatchFile(fileText, options)) {
      return {
        error: batchFileError(fileText, normalizedArgs, true),
        status: null,
        signal: null,
        stdout: null,
        stderr: null,
        output: null,
        pid: 0,
      };
    }
    const [program, programArgs, verbatim] = shellCommand(fileText, normalizedArgs, options);
    const argv = [program, ...programArgs];
    const query = nodeQuery(file, normalizedArgs, options);
    const depth = selfExecDepth(file, normalizedArgs, options);
    const script = selfScript(file, normalizedArgs, options);
    const spawnOptions = withInternalEnv(options, query, depth, script);
    const envArg = envEntries(spawnOptions.env || process.env);
    let payload;
    try {
      payload = ops.op_child_spawn_sync(
        argv,
        envArg,
        options.cwd ? String(options.cwd) : "",
        streams.join("\0"),
        options.input === undefined ? new Uint8Array() : toBytes(options.input),
        verbatim,
      );
    } catch (error) {
      return {
        error: spawnError(error, program, programArgs, true),
        status: null,
        signal: null,
        stdout: null,
        stderr: null,
      };
    }
    const [status, signalCode, pid, stdoutBytes, stderrBytes, extraBytes] = payload;
    const signal = signalName(signalCode);
    const toBuffer = (bytes) =>
      Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const stdout = streams[1] === "pipe" ? toBuffer(stdoutBytes) : null;
    const stderr = streams[2] === "pipe" ? toBuffer(stderrBytes) : null;
    const encoding = options.encoding;
    const encode = (buffer) => buffer && encoding ? buffer.toString(encoding) : buffer;
    const output = [null, stdout, stderr];
    while (output.length < streams.length) output.push(null);
    for (const [slot, bytes] of extraBytes) {
      output[slot] = encode(toBuffer(bytes));
    }
    return {
      status: status >= 0 ? status : null,
      signal,
      stdout: encode(stdout),
      stderr: encode(stderr),
      output,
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
    const text = String(command);
    validateArgumentNullCheck(text, "command");
    const [file, args, verbatim] = shellForExec(text, options);
    return unwrapSync(
      runSync(file, args, { ...options, shell: false, windowsVerbatimArguments: verbatim }),
      text,
    );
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
