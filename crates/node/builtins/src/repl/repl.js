(() => {
  const { EventEmitter } = require("node:events");
  const { codes } = require("node:thinpack/internal/errors");

  class Recoverable extends SyntaxError {
    constructor(error) {
      super();
      this.err = error;
    }
  }

  // Packages such as ts-node require `repl` eagerly even when they only run
  // non-interactive commands. The capability is present so those packages load;
  // an interactive REPL is not implemented yet.
  class REPLServer extends EventEmitter {
    constructor(options = {}) {
      super();
      this.options = options;
      this.context = options.useGlobal ? globalThis : {};
      this.commands = {};
      this.inputStream = options.input ?? process.stdin;
      this.outputStream = options.output ?? process.stdout;
    }

    defineCommand(name, options) {
      this.commands[name] = options;
    }

    displayPrompt() {}

    setupHistory(_path, callback) {
      if (typeof callback === "function") process.nextTick(callback, null);
      return this;
    }

    close() {
      this.emit("exit");
      return this;
    }
  }

  const notImplemented = () => new codes.ERR_NOT_IMPLEMENTED("repl.start");

  module.exports = {
    start() {
      throw notImplemented();
    },
    writer: (value) => require("node:util").inspect(value),
    REPLServer,
    REPL_MODE_SLOPPY: Symbol("repl-sloppy"),
    REPL_MODE_STRICT: Symbol("repl-strict"),
    Recoverable,
    isValidSyntax: () => true,
  };
})();
