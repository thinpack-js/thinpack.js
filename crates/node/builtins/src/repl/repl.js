// Adapted from Node.js lib/repl.js and lib/internal/repl/utils.js (MIT,
// https://github.com/nodejs/node): REPLServer, defaultEval, createContext,
// resetContext, defineCommand, displayPrompt, isValidSyntax and isObjectLiteral,
// using Thinpack's existing readline, vm, util and console modules.
(() => {
  const { Console } = require("node:console");
  const { Interface } = require("node:readline");
  const util = require("node:util");
  const vm = require("node:vm");
  const { codes } = require("node:thinpack/internal/errors");

  const REPL_MODE_SLOPPY = Symbol("repl-sloppy");
  const REPL_MODE_STRICT = Symbol("repl-strict");
  const MULTILINE_PROMPT = "| ";

  class Recoverable extends SyntaxError {
    constructor(error) {
      super();
      this.err = error;
    }
  }

  const writer = (value) => util.inspect(value);

  const compiles = (source) => {
    try {
      vm.compileFunction(source, [], { filename: "<repl>" });
      return true;
    } catch {
      return false;
    }
  };

  // Node's isValidSyntax uses Acorn with allowAwaitOutsideFunction and an `_=${input}`
  // expression fallback (lib/internal/repl/utils.js). Thinpack has no Acorn parser, so the
  // adaptation uses the existing vm.compileFunction parser with the same fallback shape.
  const isValidSyntax = (code) => {
    const source = String(code);
    if (compiles(source)) return true;
    if (compiles(`_=${source}`)) return true;
    return /\bawait\b/.test(source) && compiles(`async () => { ${source} }`);
  };

  const isObjectLiteral = (code) =>
    /^\s*{/.test(code) && !/;\s*$/.test(code);

  const isSyntaxError = (error) =>
    error !== null &&
    typeof error === "object" &&
    error.name === "SyntaxError";

  // Node determines recoverability by parsing with Acorn and checking whether the error
  // point is at EOF (lib/internal/repl/utils.js:isRecoverableError). QuickJS exposes only
  // the message string, so this platform adaptation recognizes QuickJS's EOF/unterminated
  // syntax errors with the same wrapper step Node applies to leading-brace expressions.
  const isRecoverableError = (error, code) => {
    if (/^\s*\{/.test(code) && isRecoverableError(error, `(${code}`)) {
      return true;
    }
    if (!isSyntaxError(error)) return false;
    const message = String(error.message ?? "");
    return (
      /unexpected end/i.test(message) ||
      /unexpected token in expression:\s*''/i.test(message) ||
      /unterminated/i.test(message) ||
      /end of input/i.test(message) ||
      /invalid property name/i.test(message) ||
      /invalid switch statement/i.test(message)
    );
  };

  const createReplRequire = () => {
    const create = globalThis.__thinpack_create_require__;
    if (typeof create !== "function") return require;
    const cwd = process.cwd();
    const separator = cwd.endsWith("/") || cwd.endsWith("\\")
      ? ""
      : process.platform === "win32" ? "\\" : "/";
    return create(`${cwd}${separator}<repl>`);
  };

  const define = (target, key, value) => {
    Object.defineProperty(target, key, {
      configurable: true,
      writable: true,
      enumerable: false,
      value,
    });
  };

  const runScript = (self, source, context, file) => {
    const script = new vm.Script(source, { filename: file });
    return self.useGlobal
      ? script.runInThisContext()
      : script.runInContext(context);
  };

  const defaultEval = (self, input, context, file, callback) => {
    if (input === "\n" || input.trim() === "") {
      callback(null);
      return;
    }
    let code = input;
    let wrapped = false;
    if (isObjectLiteral(code) && isValidSyntax(code)) {
      // Match Node's lib/repl.js defaultEval wrapping of object literals.
      code = `(${input.trim()})\n`;
      wrapped = true;
    }
    if (self.replMode === REPL_MODE_STRICT) {
      code = `'use strict'; void 0;\n${code}`;
    }

    let result;
    let error = null;
    try {
      result = runScript(self, code, context, file);
    } catch (executionError) {
      error = executionError;
    }
    if (error === null) {
      callback(null, result);
      return;
    }

    if (wrapped && isSyntaxError(error)) {
      try {
        result = runScript(self, input, context, file);
        error = null;
      } catch (unwrappedError) {
        error = unwrappedError;
      }
      if (error === null) {
        callback(null, result);
        return;
      }
    }

    if (isRecoverableError(error, input)) {
      callback(new Recoverable(error));
      return;
    }
    callback(error ?? new Error("REPL evaluation failed"));
  };

  class REPLServer extends Interface {
    #buffered = "";
    #replRequire;

    constructor(
      prompt,
      stream,
      eval_,
      useGlobal,
      ignoreUndefined,
      replMode,
    ) {
      let options;
      if (prompt !== null && typeof prompt === "object") {
        options = { ...prompt };
        stream = options.stream || options.socket;
        eval_ = options.eval;
        useGlobal = options.useGlobal;
        ignoreUndefined = options.ignoreUndefined;
        prompt = options.prompt;
        replMode = options.replMode;
      } else {
        options = {};
      }

      if (!options.input && !options.output) {
        stream ||= process;
        options.input = stream.stdin || stream;
        options.output = stream.stdout || stream;
      }
      options.input ??= process.stdin;
      options.output ??= process.stdout;
      if (options.terminal === undefined) {
        options.terminal = Boolean(options.output?.isTTY);
      }
      options.terminal = Boolean(options.terminal);

      const initialPrompt = prompt === undefined ? "> " : String(prompt);
      super(options.input, options.output, {
        terminal: options.terminal,
        prompt: initialPrompt,
        historySize: options.historySize,
      });

      this.input = options.input;
      this.output = options.output;
      this.terminal = options.terminal;
      this.useColors = Boolean(options.useColors);
      this.useGlobal = Boolean(useGlobal);
      this.ignoreUndefined = Boolean(ignoreUndefined);
      this.replMode = replMode || REPL_MODE_SLOPPY;
      this.breakEvalOnSigint = Boolean(options.breakEvalOnSigint);
      this.editorMode = false;
      this.last = undefined;
      this.lastError = undefined;
      this.underscoreAssigned = false;
      this.underscoreErrAssigned = false;
      this.lines = [];
      this.lines.level = [];
      this.commands = Object.create(null);
      this._initialPrompt = initialPrompt;
      this.closed = false;
      this.isCompletionEnabled = false;
      this.allowBlockingCompletions = false;
      this.writer = options.writer || writer;
      this.#replRequire = createReplRequire();

      const self = this;
      this.eval = (code, context, file, callback) => {
        const evaluate = eval_ ||
          ((source, ctx, filename, cb) =>
            defaultEval(self, source, ctx, filename, cb));
        evaluate(code, context, file, callback);
      };

      this.defineDefaultCommands();
      this.resetContext();

      this.on("close", () => {
        this.closed = true;
        this.emit("exit");
      });

      this.on("line", (line) => {
        if (this.closed) return;
        const cmd = line ?? "";
        const trimmed = cmd.trim();
        if (trimmed === "" && this.#buffered === "") {
          this.displayPrompt();
          return;
        }

        if (
          trimmed &&
          trimmed[0] === "." &&
          trimmed[1] !== "." &&
          Number.isNaN(Number.parseFloat(trimmed))
        ) {
          const match = /^\.([^\s]+)\s*(.*)$/.exec(trimmed);
          if (match) {
            const command = this.commands[match[1]];
            if (command !== undefined) {
              command.action.call(this, match[2] ?? "");
              return;
            }
          }
          if (this.#buffered === "") {
            this.output.write("Invalid REPL keyword\n");
            this.displayPrompt();
            return;
          }
        }

        const code = this.#buffered + cmd + "\n";
        this.eval(code, this.context, "<repl>", (error, ...results) => {
          const result = results[0];
          const hasResult = results.length > 0;
          if (error instanceof Recoverable) {
            this.#buffered += cmd + "\n";
            this.displayPrompt();
            return;
          }
          if (error) {
            this.lastError = error;
            const isErrorLike = error !== null &&
              typeof error === "object" &&
              typeof error.name === "string" &&
              typeof error.message === "string";
            this.output.write(
              `Uncaught ${isErrorLike
                ? `${error.name}: ${error.message}`
                : this.writer(error)}\n`,
            );
            this.#buffered = "";
            this.lines.level = [];
            if (!this.closed) this.displayPrompt();
            return;
          }
          this.#buffered = "";
          this.lines.level = [];
          if (
            hasResult &&
            (!this.ignoreUndefined || result !== undefined)
          ) {
            if (!this.underscoreAssigned) this.last = result;
            this.output.write(this.writer(result) + "\n");
          }
          if (!this.closed) this.displayPrompt();
        });
      });

      this.displayPrompt();
    }

    get inputStream() {
      return this.input;
    }

    set inputStream(value) {
      this.input = value;
    }

    get outputStream() {
      return this.output;
    }

    set outputStream(value) {
      this.output = value;
    }

    createContext() {
      let context;
      if (this.useGlobal) {
        context = globalThis;
      } else {
        context = vm.createContext({});
        for (const name of Object.getOwnPropertyNames(globalThis)) {
          if (name in context) continue;
          const descriptor = Object.getOwnPropertyDescriptor(globalThis, name);
          if (descriptor === undefined) continue;
          try {
            Object.defineProperty(context, name, descriptor);
          } catch {
            // Some global bindings are not configurable in a fresh realm.
          }
        }
        define(context, "global", context);
        define(context, "console", new Console(this.output));
      }

      const replModule = {
        id: "<repl>",
        filename: "<repl>",
        exports: {},
        paths: [],
        require: this.#replRequire,
      };
      if (typeof context.require !== "function") {
        define(context, "require", this.#replRequire);
      }
      define(context, "module", replModule);
      return context;
    }

    resetContext() {
      this.context = this.createContext();
      this.underscoreAssigned = false;
      this.underscoreErrAssigned = false;
      this.lines = [];
      this.lines.level = [];

      Object.defineProperty(this.context, "_", {
        configurable: true,
        get: () => this.last,
        set: (value) => {
          this.last = value;
          if (!this.underscoreAssigned) {
            this.underscoreAssigned = true;
            this.output.write("Expression assignment to _ now disabled.\n");
          }
        },
      });
      Object.defineProperty(this.context, "_error", {
        configurable: true,
        get: () => this.lastError,
        set: (value) => {
          this.lastError = value;
          if (!this.underscoreErrAssigned) {
            this.underscoreErrAssigned = true;
            this.output.write(
              "Expression assignment to _error now disabled.\n",
            );
          }
        },
      });

      this.emit("reset", this.context);
    }

    defineCommand(keyword, cmd) {
      const command = typeof cmd === "function" ? { action: cmd } : cmd;
      if (
        command === null ||
        typeof command !== "object" ||
        typeof command.action !== "function"
      ) {
        throw new codes.ERR_INVALID_ARG_TYPE(
          "cmd.action",
          "function",
          command?.action,
        );
      }
      this.commands[String(keyword)] = command;
    }

    defineDefaultCommands() {
      this.defineCommand("break", {
        help: "Sometimes you get stuck, this gets you out",
        action() {
          this.clearBufferedCommand();
          this.displayPrompt();
        },
      });
      this.defineCommand("clear", {
        help: this.useGlobal
          ? "Alias for .break"
          : "Break, and also clear the local context",
        action() {
          this.clearBufferedCommand();
          if (!this.useGlobal) {
            this.output.write("Clearing context...\n");
            this.resetContext();
          }
          this.displayPrompt();
        },
      });
      this.defineCommand("exit", {
        help: "Exit the REPL",
        action() {
          this.close();
        },
      });
      this.defineCommand("help", {
        help: "Print this help message",
        action() {
          const names = Object.keys(this.commands).sort();
          const longest = Math.max(0, ...names.map((name) => name.length));
          for (const name of names) {
            const cmd = this.commands[name];
            const spaces = " ".repeat(longest - name.length + 3);
            const help = cmd.help ? spaces + cmd.help : "";
            this.output.write(`.${name}${help}\n`);
          }
          this.output.write(
            "\nPress Ctrl+C to abort current expression, " +
              "Ctrl+D to exit the REPL\n",
          );
          this.displayPrompt();
        },
      });
    }

    clearBufferedCommand() {
      this.#buffered = "";
    }

    setPrompt(prompt) {
      this._initialPrompt = String(prompt);
      super.setPrompt(this._initialPrompt);
    }

    displayPrompt(preserveCursor) {
      if (this.closed) return;
      const prompt = this.#buffered.length > 0
        ? MULTILINE_PROMPT
        : this._initialPrompt;
      super.setPrompt(prompt);
      this.prompt(preserveCursor);
    }

    setupHistory(_path, callback) {
      if (typeof callback === "function") process.nextTick(callback, null);
      return this;
    }

    close() {
      super.close();
      return this;
    }
  }

  const start = (prompt, stream, eval_, useGlobal, ignoreUndefined, replMode) =>
    new REPLServer(prompt, stream, eval_, useGlobal, ignoreUndefined, replMode);

  module.exports = {
    start,
    writer,
    REPLServer,
    REPL_MODE_SLOPPY,
    REPL_MODE_STRICT,
    Recoverable,
    isValidSyntax,
  };
})();
