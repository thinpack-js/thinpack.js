(() => {
  const { EventEmitter } = require("node:events");
  const { codes } = require("node:thinpack/internal/errors");

  const notImplemented = (name) =>
    new codes.ERR_NOT_IMPLEMENTED(`readline.${name}`);

  const invalidArgument = (name, expected) => {
    const error = new TypeError(
      'The "' + name + '" argument must be of type ' + expected,
    );
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };

  const invalidArgumentValue = (name, value, reason) => {
    const error = new TypeError(
      "The argument '" + name + "' " + reason + ". Received " +
        JSON.stringify(value),
    );
    error.code = "ERR_INVALID_ARG_VALUE";
    return error;
  };
  const kEscape = "\x1b[";
  const kClearToLineBeginning = kEscape + "1K";
  const kClearToLineEnd = kEscape + "0K";
  const kClearLine = kEscape + "2K";
  const kClearScreenDown = kEscape + "0J";

  const deferred = (callback) => {
    if (typeof callback === "function") process.nextTick(callback, null);
    return true;
  };

  const cursorTo = (stream, x, y, callback) => {
    if (typeof y === "function") {
      callback = y;
      y = undefined;
    }
    if (Number.isNaN(x)) throw invalidArgumentValue("x", x, "is invalid");
    if (Number.isNaN(y)) throw invalidArgumentValue("y", y, "is invalid");
    if (stream === null || stream === undefined ||
        (typeof x !== "number" && typeof y !== "number")) {
      return deferred(callback);
    }
    if (typeof x !== "number") {
      const error = new TypeError(
        "Cannot set cursor row without setting its column",
      );
      error.code = "ERR_INVALID_CURSOR_POS";
      throw error;
    }
    const data = typeof y !== "number"
      ? kEscape + (x + 1) + "G"
      : kEscape + (y + 1) + ";" + (x + 1) + "H";
    return stream.write(data, callback);
  };

  const moveCursor = (stream, dx, dy, callback) => {
    if (stream === null || stream === undefined || !(dx || dy)) {
      return deferred(callback);
    }
    let data = "";
    if (dx < 0) data += kEscape + -dx + "D";
    else if (dx > 0) data += kEscape + dx + "C";
    if (dy < 0) data += kEscape + -dy + "A";
    else if (dy > 0) data += kEscape + dy + "B";
    return stream.write(data, callback);
  };

  const clearLine = (stream, dir, callback) => {
    if (stream === null || stream === undefined) return deferred(callback);
    const type = dir < 0
      ? kClearToLineBeginning
      : dir > 0
        ? kClearToLineEnd
        : kClearLine;
    return stream.write(type, callback);
  };

  const clearScreenDown = (stream, callback) => {
    if (stream === null || stream === undefined) return deferred(callback);
    return stream.write(kClearScreenDown, callback);
  };
  const kCsiPattern = /^\x1b\[([0-9;]*)([A-Za-z~])/;
  const kSs3Pattern = /^\x1bO([A-Za-z])/;
  const kIncompleteEscape = /^\x1b(\[[0-9;]*|O)?$/;

  const kCsiNames = {
    A: "up", B: "down", C: "right", D: "left",
    H: "home", F: "end", G: "column", J: "clearScreen", K: "clearLine",
  };
  const kTildeNames = {
    1: "home", 2: "insert", 3: "delete", 4: "end",
    5: "pageup", 6: "pagedown", 7: "home", 8: "end",
  };
  const kSs3Names = {
    A: "up", B: "down", C: "right", D: "left", H: "home", F: "end",
  };
  const parseEscape = (input, index) => {
    const rest = input.slice(index);
    const csi = kCsiPattern.exec(rest);
    if (csi !== null) {
      const name = csi[2] === "~"
        ? (kTildeNames[csi[1]] ?? "")
        : (kCsiNames[csi[2]] ?? "");
      return { name, length: csi[0].length };
    }
    const ss3 = kSs3Pattern.exec(rest);
    if (ss3 !== null) {
      return { name: kSs3Names[ss3[1]] ?? "", length: ss3[0].length };
    }
    if (kIncompleteEscape.test(rest)) return null;
    return { name: "", length: 1 };
  };

  const kAnsiPattern = new RegExp(
    "(?:\\u001B\\][\\s\\S]*?(?:\\u0007|\\u001B\\u005C|\\u009C))" +
      "|[\\u001B\\u009B][[\\]()#;?]*" +
      "(?:\\d{1,4}(?:[;:]\\d{0,4})*)?[\\dA-PR-TZcf-nq-uy=><~]",
    "g",
  );

  const stripVTControlCharacters = (str) =>
    str.includes("\u001b") || str.includes("\u009b")
      ? str.replace(kAnsiPattern, "")
      : str;

  const isZeroWidthCodePoint = (code) =>
    code <= 0x1f ||
    (code >= 0x7f && code <= 0x9f) ||
    (code >= 0x300 && code <= 0x36f) ||
    (code >= 0x200b && code <= 0x200f) ||
    (code >= 0x20d0 && code <= 0x20ff) ||
    (code >= 0xfe00 && code <= 0xfe0f) ||
    (code >= 0xfe20 && code <= 0xfe2f) ||
    (code >= 0xe0100 && code <= 0xe01ef);

  const isFullWidthCodePoint = (code) =>
    code >= 0x1100 && (
      code <= 0x115f ||
      code === 0x2329 ||
      code === 0x232a ||
      (code >= 0x2e80 && code <= 0x3247 && code !== 0x303f) ||
      (code >= 0x3250 && code <= 0x4dbf) ||
      (code >= 0x4e00 && code <= 0xa4c6) ||
      (code >= 0xa960 && code <= 0xa97c) ||
      (code >= 0xac00 && code <= 0xd7a3) ||
      (code >= 0xf900 && code <= 0xfaff) ||
      (code >= 0xfe10 && code <= 0xfe19) ||
      (code >= 0xfe30 && code <= 0xfe6b) ||
      (code >= 0xff01 && code <= 0xff60) ||
      (code >= 0xffe0 && code <= 0xffe6) ||
      (code >= 0x1b000 && code <= 0x1b001) ||
      (code >= 0x1f200 && code <= 0x1f251) ||
      (code >= 0x1f300 && code <= 0x1f64f) ||
      (code >= 0x20000 && code <= 0x3fffd)
    );

  const charDisplayWidth = (char) => {
    const code = char.codePointAt(0);
    if (isFullWidthCodePoint(code)) return 2;
    if (isZeroWidthCodePoint(code)) return 0;
    return 1;
  };

  const kEnter = "enter";
  const kBackspace = "backspace";

  const kControlKeys = {
    "\r": kEnter,
    "\n": kEnter,
    "\x7f": kBackspace,
    "\x08": kBackspace,
    "\x03": "sigint",
    "\x04": "eof",
    "\x01": "home",
    "\x05": "end",
    "\x02": "left",
    "\x06": "right",
    "\x0b": "deleteToEnd",
    "\x15": "deleteToStart",
    "\x17": "deleteWordLeft",
    "\x0c": "clearScreen",
    "\x10": "historyPrev",
    "\x0e": "historyNext",
  };

  const isControl = (character) => {
    const code = character.charCodeAt(0);
    return code < 0x20 || code === 0x7f;
  };

  const wordStartBefore = (line, cursor) => {
    let index = cursor;
    while (index > 0 && /\s/.test(line[index - 1])) index -= 1;
    while (index > 0 && !/\s/.test(line[index - 1])) index -= 1;
    return index;
  };

  class Interface extends EventEmitter {
    #buffer = "";
    #bufferOffset = 0;
    #closed = false;
    #questionWaiters = [];
    #prompt = "> ";
    #oldPrompt = "> ";
    #multiline = false;
    #onData;
    #onEnd;
    #pendingEscape = "";
    #historyIndex = -1;
    #draft = "";

    constructor(input, output, options = {}) {
      super();
      if (input?.input !== undefined) {
        const source = input;
        options = {
          terminal: source.terminal,
          history: source.history,
          historySize: source.historySize,
          prompt: source.prompt,
          completer: source.completer,
          escapeCodeTimeout: source.escapeCodeTimeout,
          tabSize: source.tabSize,
        };
        input = source.input;
        output = source.output;
      }
      this.escapeCodeTimeout = 500;
      if (options.escapeCodeTimeout !== undefined) {
        if (!Number.isFinite(options.escapeCodeTimeout)) {
          throw invalidArgumentValue(
            "escapeCodeTimeout",
            options.escapeCodeTimeout,
            "must be a finite number",
          );
        }
        this.escapeCodeTimeout = options.escapeCodeTimeout;
      }
      this.input = input;
      this.output = output;
      this.tabSize = 8;
      if (options.tabSize !== undefined) this.tabSize = options.tabSize;
      this.terminal = options.terminal !== undefined
        ? Boolean(options.terminal)
        : Boolean(input.isTTY && output?.isTTY);
      this.line = "";
      this.cursor = 0;
      this.history = Array.isArray(options.history) ? options.history : [];
      this.historySize = options.historySize ?? 30;
      this.setPrompt(options.prompt !== undefined ? String(options.prompt) : "> ");
      if (this.terminal && typeof options.completer === "function") {
        throw notImplemented("tab completion (completer)");
      }

      if (this.terminal) {
        this.#onData = (chunk) => this.#keys(String(chunk));
        this.#onEnd = () => this.#finish();
        input.setEncoding("utf8");
        if (typeof input.setRawMode === "function") input.setRawMode(true);
      } else {
        this.#onData = (chunk) => this.#consume(chunk);
        this.#onEnd = () => this.#finish();
        input.setEncoding?.("utf8");
      }

      input.on("data", this.#onData);
      input.on("end", this.#onEnd);
      input.on("error", (error) => this.emit("error", error));
      input.resume?.();
    }
    #consume(chunk) {
      this.#buffer += chunk;
      try {
        let newline;
        while ((newline = this.#buffer.indexOf("\n", this.#bufferOffset)) !== -1) {
          const end = this.#buffer[newline - 1] === "\r" ? newline - 1 : newline;
          const line = this.#buffer.slice(this.#bufferOffset, end);
          this.#bufferOffset = newline + 1;
          this.emit("line", line);
          if (this.#questionWaiters.length > 0) {
            this.setPrompt(this.#oldPrompt);
            this.#questionWaiters.shift()(line);
          }
        }
      } finally {
        if (this.#bufferOffset !== 0) {
          this.#buffer = this.#buffer.slice(this.#bufferOffset);
          this.#bufferOffset = 0;
        }
      }
    }
    #writeToOutput(text) {
      if (this.output !== null && this.output !== undefined) {
        this.output.write(text);
      }
    }
    #refreshLine() {
      const column = this.#prompt.length + this.cursor + 1;
      this.#writeToOutput(
        kEscape + "1G" + kClearScreenDown + this.#prompt + this.line +
          kEscape + column + "G",
      );
    }

    #setLine(line) {
      this.line = line;
      this.#multiline = line.includes("\n");
      this.cursor = line.length;
      this.#refreshLine();
    }

    #keys(chunk) {
      const input = this.#pendingEscape + chunk;
      this.#pendingEscape = "";
      for (let index = 0; index < input.length; index += 1) {
        const character = input[index];
        if (character === "\x1b") {
          const parsed = parseEscape(input, index);
          if (parsed === null) {
            this.#pendingEscape = input.slice(index);
            return;
          }
          index += parsed.length - 1;
          if (parsed.name !== "") this.#key(parsed.name, "");
          continue;
        }
        if (isControl(character)) {
          this.#key(kControlKeys[character] ?? "", character);
        } else {
          const start = index;
          while (index + 1 < input.length && !isControl(input[index + 1])) {
            index++;
          }
          this.#key("insert", input.slice(start, index + 1));
        }
      }
    }

    #key(name, text) {
      switch (name) {
        case "insert":
          this.line = this.line.slice(0, this.cursor) + text +
            this.line.slice(this.cursor);
          this.#multiline = this.line.includes("\n");
          this.cursor += text.length;
          this.#refreshLine();
          break;
        case kEnter:
          this.#accept();
          break;
        case kBackspace:
          if (this.cursor > 0) {
            this.line = this.line.slice(0, this.cursor - 1) +
              this.line.slice(this.cursor);
            this.#multiline = this.line.includes("\n");
            this.cursor -= 1;
            this.#refreshLine();
          }
          break;
        case "delete":
          if (this.cursor < this.line.length) {
            this.line = this.line.slice(0, this.cursor) +
              this.line.slice(this.cursor + 1);
            this.#multiline = this.line.includes("\n");
            this.#refreshLine();
          }
          break;
        case "left":
          if (this.cursor > 0) {
            this.cursor -= 1;
            this.#refreshLine();
          }
          break;
        case "right":
          if (this.cursor < this.line.length) {
            this.cursor += 1;
            this.#refreshLine();
          }
          break;
        case "home":
          this.cursor = 0;
          this.#refreshLine();
          break;
        case "end":
          this.cursor = this.line.length;
          this.#refreshLine();
          break;
        case "deleteToStart":
          this.line = this.line.slice(this.cursor);
          this.#multiline = this.line.includes("\n");
          this.cursor = 0;
          this.#refreshLine();
          break;
        case "deleteToEnd":
          this.line = this.line.slice(0, this.cursor);
          this.#multiline = this.line.includes("\n");
          this.#refreshLine();
          break;
        case "deleteWordLeft": {
          const start = wordStartBefore(this.line, this.cursor);
          this.line = this.line.slice(0, start) + this.line.slice(this.cursor);
          this.#multiline = this.line.includes("\n");
          this.cursor = start;
          this.#refreshLine();
          break;
        }
        case "historyPrev":
        case "up":
          this.#historyPrev();
          break;
        case "historyNext":
        case "down":
          this.#historyNext();
          break;
        case "sigint":
          if (this.listenerCount("SIGINT") > 0) this.emit("SIGINT");
          else this.close();
          break;
        case "eof":
          if (this.line.length === 0) this.close();
          else this.#key("delete", "");
          break;
        case "clearScreen":
          this.#writeToOutput(kEscape + "2J" + kEscape + "1;1H");
          this.#refreshLine();
          break;
        default:
          break;
      }
    }

    #accept() {
      this.#writeToOutput("\r\n");
      const line = this.line;
      this.line = "";
      this.#multiline = false;
      this.cursor = 0;
      this.#pendingEscape = "";
      this.#historyIndex = -1;
      this.#draft = "";
      if (line.length > 0) {
        this.history.push(line);
        if (this.history.length > this.historySize) {
          this.history.splice(0, this.history.length - this.historySize);
        }
      }
      if (this.#questionWaiters.length > 0) {
        const waiter = this.#questionWaiters.shift();
        this.setPrompt(this.#oldPrompt);
        waiter(line);
      } else {
        this.emit("line", line);
      }
    }

    #historyPrev() {
      if (this.history.length === 0) return;
      if (this.#historyIndex === -1) {
        this.#draft = this.line;
        this.#historyIndex = this.history.length - 1;
      } else if (this.#historyIndex > 0) {
        this.#historyIndex -= 1;
      } else {
        return;
      }
      this.#setLine(this.history[this.#historyIndex]);
    }

    #historyNext() {
      if (this.#historyIndex === -1) return;
      if (this.#historyIndex < this.history.length - 1) {
        this.#historyIndex += 1;
        this.#setLine(this.history[this.#historyIndex]);
      } else {
        this.#historyIndex = -1;
        const draft = this.#draft;
        this.#draft = "";
        this.#setLine(draft);
      }
    }
    #finish() {
      if (this.#closed) return;
      if (!this.terminal && this.#bufferOffset < this.#buffer.length) {
        const line = this.#buffer.slice(
          this.#bufferOffset,
          this.#buffer.endsWith("\r") ? -1 : undefined,
        );
        this.#buffer = "";
        this.#bufferOffset = 0;
        this.emit("line", line);
        if (this.#questionWaiters.length > 0) {
          this.setPrompt(this.#oldPrompt);
          this.#questionWaiters.shift()(line);
        }
      }
      this.#closed = true;
      this.input.pause?.();
      this.input.removeListener("data", this.#onData);
      this.input.removeListener("end", this.#onEnd);
      if (this.terminal) {
        if (typeof this.input.setRawMode === "function") {
          this.input.setRawMode(false);
        }
      }
      this.emit("close");
    }

    pause() {
      this.input.pause?.();
      return this;
    }

    resume() {
      this.input.resume?.();
      return this;
    }

    close() {
      this.#finish();
      return this;
    }

    question(query, callback) {
      const text = String(query);
      this.#oldPrompt = this.#prompt;
      this.setPrompt(text);
      if (this.terminal) {
        this.line = "";
        this.#multiline = false;
        this.cursor = 0;
      }
      this.prompt();
      const answer = new Promise((resolve) => this.#questionWaiters.push(
        resolve,
      ));
      if (typeof callback === "function") {
        answer.then(callback);
        return undefined;
      }
      return answer;
    }

    prompt(preserveCursor) {
      if (this.terminal) {
        if (!preserveCursor) this.cursor = 0;
        this.#refreshLine();
        return;
      }
      if (!this.#closed) this.#writeToOutput(this.#prompt);
    }

    setPrompt(prompt) {
      this._prompt = String(prompt);
    }

    getPrompt() {
      return this.#prompt;
    }

    get _prompt() {
      return this.#prompt;
    }

    set _prompt(value) {
      this.#prompt = value;
    }

    get columns() {
      if (this.output?.columns) return this.output.columns;
      return Infinity;
    }

    #displayPos(str) {
      let offset = 0;
      const col = this.columns;
      let rows = 0;
      const multiline = this.#multiline;
      for (const char of stripVTControlCharacters(str)) {
        if (char === "\n") {
          rows += Math.ceil(offset / col) || 1;
          offset = multiline ? 2 : 0;
          continue;
        }
        if (char === "\t") {
          offset += this.tabSize - (offset % this.tabSize);
          continue;
        }
        const width = charDisplayWidth(char);
        if (width === 0 || width === 1) {
          offset += width;
        } else {
          if ((offset + 1) % col === 0) offset++;
          offset += 2;
        }
      }
      const cols = offset % col;
      rows += (offset - cols) / col;
      return { cols, rows };
    }

    getCursorPos() {
      const beforeCursor = this.#prompt + this.line.slice(0, this.cursor);
      return this.#displayPos(beforeCursor);
    }

    write(data) {
      if (typeof data !== "string") {
        throw invalidArgument("data", "string");
      }
      this.output?.write(data);
    }

    [Symbol.asyncIterator]() {
      const queue = [];
      const waiters = [];
      let done = false;
      const push = (line) => {
        const waiter = waiters.shift();
        if (waiter) waiter({ value: line, done: false });
        else queue.push(line);
      };
      this.on("line", push);
      this.on("close", () => {
        done = true;
        for (const waiter of waiters) waiter({ value: undefined, done: true });
      });
      return {
        next: () => {
          if (queue.length > 0) {
            return Promise.resolve({ value: queue.shift(), done: false });
          }
          if (done) return Promise.resolve({ value: undefined, done: true });
          return new Promise((resolve) => waiters.push(resolve));
        },
        return: () => Promise.resolve({ value: undefined, done: true }),
      };
    }
  }
  Interface.prototype._getCursorPos = Interface.prototype.getCursorPos;

  const createInterface = (input, output, completer, terminal) =>
    new Interface(input, output, { completer, terminal });

  // Keypress decoding follows Node.js v26.13.1 lib/internal/readline/utils.js and
  // lib/internal/readline/emitKeypressEvents.js (MIT, https://github.com/nodejs/node).
  const kKeyEscape = "\x1b";
  const kKeypressDecoder = Symbol("keypress-decoder");
  const kEscapeDecoder = Symbol("escape-decoder");
  const kSawKeyPress = Symbol("saw-key-press");
  const kEscapeCodeTimeout = 500;

  const charLengthAt = (str, index) => {
    if (str.length <= index) return 1;
    return str.codePointAt(index) >= 0x10000 ? 2 : 1;
  };

  const createKeypressDecoder = () => {
    let decoder;
    return {
      write(input) {
        if (typeof input === "string") return input;
        if (decoder === undefined) {
          const { TextDecoder } = require("node:thinpack/internal/encoding");
          decoder = new TextDecoder("utf-8", { ignoreBOM: true });
        }
        return decoder.decode(input, { stream: true });
      },
    };
  };

  function* emitKeys(stream) {
    while (true) {
      let ch = yield;
      let s = ch;
      let escaped = false;
      const key = {
        sequence: null,
        name: undefined,
        ctrl: false,
        meta: false,
        shift: false,
      };

      if (ch === kKeyEscape) {
        escaped = true;
        s += (ch = yield);
        if (ch === kKeyEscape) s += (ch = yield);
      }

      if (escaped && (ch === "O" || ch === "[")) {
        let code = ch;
        let modifier = 0;
        if (ch === "O") {
          s += (ch = yield);
          if (ch >= "0" && ch <= "9") {
            modifier = (ch >> 0) - 1;
            s += (ch = yield);
          }
          code += ch;
        } else {
          s += (ch = yield);
          if (ch === "[") {
            code += ch;
            s += (ch = yield);
          }
          const cmdStart = s.length - 1;
          if (ch >= "0" && ch <= "9") {
            s += (ch = yield);
            if (ch >= "0" && ch <= "9") {
              s += (ch = yield);
              if (ch >= "0" && ch <= "9") s += (ch = yield);
            }
          }
          if (ch === ";") {
            s += (ch = yield);
            if (ch >= "0" && ch <= "9") s += yield;
          }
          const cmd = s.slice(cmdStart);
          let match;
          if ((match = /^(?:(\d\d?)(?:;(\d))?([~^$])|(\d{3}~))$/.exec(cmd))) {
            if (match[4]) {
              code += match[4];
            } else {
              code += match[1] + match[3];
              modifier = (match[2] || 1) - 1;
            }
          } else if (
            (match = /^((\d;)?(\d))?([A-Za-z])$/.exec(cmd))
          ) {
            code += match[4];
            modifier = (match[3] || 1) - 1;
          } else {
            code += cmd;
          }
        }

        key.ctrl = !!(modifier & 4);
        key.meta = !!(modifier & 10);
        key.shift = !!(modifier & 1);
        key.code = code;

        switch (code) {
          case "[P": key.name = "f1"; break;
          case "[Q": key.name = "f2"; break;
          case "[R": key.name = "f3"; break;
          case "[S": key.name = "f4"; break;
          case "OP": key.name = "f1"; break;
          case "OQ": key.name = "f2"; break;
          case "OR": key.name = "f3"; break;
          case "OS": key.name = "f4"; break;
          case "[11~": key.name = "f1"; break;
          case "[12~": key.name = "f2"; break;
          case "[13~": key.name = "f3"; break;
          case "[14~": key.name = "f4"; break;
          case "[200~": key.name = "paste-start"; break;
          case "[201~": key.name = "paste-end"; break;
          case "[[A": key.name = "f1"; break;
          case "[[B": key.name = "f2"; break;
          case "[[C": key.name = "f3"; break;
          case "[[D": key.name = "f4"; break;
          case "[[E": key.name = "f5"; break;
          case "[15~": key.name = "f5"; break;
          case "[17~": key.name = "f6"; break;
          case "[18~": key.name = "f7"; break;
          case "[19~": key.name = "f8"; break;
          case "[20~": key.name = "f9"; break;
          case "[21~": key.name = "f10"; break;
          case "[23~": key.name = "f11"; break;
          case "[24~": key.name = "f12"; break;
          case "[A": key.name = "up"; break;
          case "[B": key.name = "down"; break;
          case "[C": key.name = "right"; break;
          case "[D": key.name = "left"; break;
          case "[E": key.name = "clear"; break;
          case "[F": key.name = "end"; break;
          case "[H": key.name = "home"; break;
          case "OA": key.name = "up"; break;
          case "OB": key.name = "down"; break;
          case "OC": key.name = "right"; break;
          case "OD": key.name = "left"; break;
          case "OE": key.name = "clear"; break;
          case "OF": key.name = "end"; break;
          case "OH": key.name = "home"; break;
          case "[1~": key.name = "home"; break;
          case "[2~": key.name = "insert"; break;
          case "[3~": key.name = "delete"; break;
          case "[4~": key.name = "end"; break;
          case "[5~": key.name = "pageup"; break;
          case "[6~": key.name = "pagedown"; break;
          case "[[5~": key.name = "pageup"; break;
          case "[[6~": key.name = "pagedown"; break;
          case "[7~": key.name = "home"; break;
          case "[8~": key.name = "end"; break;
          case "[a": key.name = "up"; key.shift = true; break;
          case "[b": key.name = "down"; key.shift = true; break;
          case "[c": key.name = "right"; key.shift = true; break;
          case "[d": key.name = "left"; key.shift = true; break;
          case "[e": key.name = "clear"; key.shift = true; break;
          case "[2$": key.name = "insert"; key.shift = true; break;
          case "[3$": key.name = "delete"; key.shift = true; break;
          case "[5$": key.name = "pageup"; key.shift = true; break;
          case "[6$": key.name = "pagedown"; key.shift = true; break;
          case "[7$": key.name = "home"; key.shift = true; break;
          case "[8$": key.name = "end"; key.shift = true; break;
          case "Oa": key.name = "up"; key.ctrl = true; break;
          case "Ob": key.name = "down"; key.ctrl = true; break;
          case "Oc": key.name = "right"; key.ctrl = true; break;
          case "Od": key.name = "left"; key.ctrl = true; break;
          case "Oe": key.name = "clear"; key.ctrl = true; break;
          case "[2^": key.name = "insert"; key.ctrl = true; break;
          case "[3^": key.name = "delete"; key.ctrl = true; break;
          case "[5^": key.name = "pageup"; key.ctrl = true; break;
          case "[6^": key.name = "pagedown"; key.ctrl = true; break;
          case "[7^": key.name = "home"; key.ctrl = true; break;
          case "[8^": key.name = "end"; key.ctrl = true; break;
          case "[Z": key.name = "tab"; key.shift = true; break;
          default: key.name = "undefined"; break;
        }
      } else if (ch === "\r") {
        key.name = "return";
        key.meta = escaped;
      } else if (ch === "\n") {
        key.name = "enter";
        key.meta = escaped;
      } else if (ch === "\t") {
        key.name = "tab";
        key.meta = escaped;
      } else if (ch === "\b" || ch === "\x7f") {
        key.name = "backspace";
        key.meta = escaped;
      } else if (ch === kKeyEscape) {
        key.name = "escape";
        key.meta = escaped;
      } else if (ch === " ") {
        key.name = "space";
        key.meta = escaped;
      } else if (!escaped && ch <= "\x1a") {
        key.name = String.fromCharCode(
          ch.charCodeAt(0) + "a".charCodeAt(0) - 1,
        );
        key.ctrl = true;
      } else if (/^[0-9A-Za-z]$/.test(ch)) {
        key.name = ch.toLowerCase();
        key.shift = /^[A-Z]$/.test(ch);
        key.meta = escaped;
      } else if (escaped) {
        key.name = ch.length ? undefined : "escape";
        key.meta = true;
      }

      key.sequence = s;
      if (s.length !== 0 && (key.name !== undefined || escaped)) {
        stream.emit("keypress", escaped ? undefined : s, key);
      } else if (charLengthAt(s, 0) === s.length) {
        stream.emit("keypress", s, key);
      }
    }
  }

  const emitKeypressEvents = (stream, iface = { __proto__: null }) => {
    if (stream[kKeypressDecoder] !== undefined) return;
    stream[kKeypressDecoder] = createKeypressDecoder();
    stream[kEscapeDecoder] = emitKeys(stream);
    stream[kEscapeDecoder].next();
    const triggerEscape = () => stream[kEscapeDecoder].next("");
    const { escapeCodeTimeout = kEscapeCodeTimeout } = iface;
    let timeoutId;

    function onData(input) {
      if (stream.listenerCount("keypress") > 0) {
        const string = stream[kKeypressDecoder].write(input);
        if (string) {
          clearTimeout(timeoutId);
          iface[kSawKeyPress] = charLengthAt(string, 0) === string.length;
          iface.isCompletionEnabled = false;
          let length = 0;
          for (const character of string) {
            length += character.length;
            if (length === string.length) iface.isCompletionEnabled = true;
            try {
              stream[kEscapeDecoder].next(character);
              if (length === string.length && character === kKeyEscape) {
                timeoutId = setTimeout(triggerEscape, escapeCodeTimeout);
              }
            } catch (error) {
              stream[kEscapeDecoder] = emitKeys(stream);
              stream[kEscapeDecoder].next();
              throw error;
            }
          }
        }
      } else {
        stream.removeListener("data", onData);
        stream.on("newListener", onNewListener);
      }
    }

    function onNewListener(event) {
      if (event === "keypress") {
        stream.on("data", onData);
        stream.removeListener("newListener", onNewListener);
      }
    }

    if (stream.listenerCount("keypress") > 0) {
      stream.on("data", onData);
    } else {
      stream.on("newListener", onNewListener);
    }
  };

  module.exports = {
    Interface,
    createInterface,
    clearLine,
    clearScreenDown,
    cursorTo,
    moveCursor,
    emitKeypressEvents,
    get promises() {
      return module.exports.promises = require("node:readline/promises");
    },
    set promises(value) {
      Object.defineProperty(module.exports, "promises", {
        value, writable: true, configurable: true, enumerable: true,
      });
    },
  };
  globalThis.__thinpack_declare_builtin_exports__("node:readline", ["promises"]);
})();
