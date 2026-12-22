// Adapted from Node.js lib/repl.js, lib/internal/repl/utils.js,
// lib/internal/repl/await.js and lib/internal/repl/history.js (MIT,
// https://github.com/nodejs/node): REPLServer, defaultEval, createContext,
// resetContext, defineCommand, displayPrompt, setupHistory, completion,
// processTopLevelAwait, isValidSyntax and isObjectLiteral, using Thinpack's
// existing readline, vm, util and console modules (and lazy node:fs).
(() => {
  const { Console } = require("node:console");
  const { Interface } = require("node:readline");
  const util = require("node:util");
  const vm = require("node:vm");
  const { codes } = require("node:thinpack/internal/errors");

  const REPL_MODE_SLOPPY = Symbol("repl-sloppy");
  const REPL_MODE_STRICT = Symbol("repl-strict");
  const MULTILINE_PROMPT = "| ";
  const REPL_CTX_PARAM = "__thinpack_repl_ctx__";
  const REPL_RESULT_VAR = "__thinpack_repl_result__";

  const JS_KEYWORDS = [
    "async", "await", "break", "case", "catch", "class", "const", "continue",
    "debugger", "default", "delete", "do", "else", "enum", "export", "extends",
    "false", "finally", "for", "function", "if", "import", "in", "instanceof",
    "let", "new", "null", "return", "static", "super", "switch", "this",
    "throw", "true", "try", "typeof", "undefined", "var", "void", "while",
    "with", "yield",
  ];

  const REGEX_PREFIX_KEYWORDS = new Set([
    "await", "case", "delete", "do", "else", "in", "instanceof", "new", "of",
    "return", "throw", "typeof", "void", "yield",
  ]);

  const NON_TERMINATING_KEYWORDS = new Set([
    "async", "await", "case", "catch", "class", "const", "delete", "do", "else",
    "export", "extends", "finally", "function", "import", "in", "instanceof",
    "let", "new", "of", "try", "typeof", "var", "void",
  ]);

  const CONTINUING_KEYWORDS = new Set([
    "catch", "else", "finally", "in", "instanceof",
  ]);

  const NON_TERMINATING_PUNCT = new Set([
    ".", "?.", ",", ":", "?", "=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=",
    ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??=", "+", "-", "*", "/",
    "%", "**", "&&", "||", "??", "&", "|", "^", "~", "!", "<<", ">>", ">>>",
    "==", "!=", "===", "!==", "<", "<=", ">", ">=", "(", "[", "{", "=>",
  ]);

  const CONTINUING_PUNCT = new Set([
    ".", "?.", "(", "[", ",", "?", ":", "&&", "||", "??", "==", "!=", "===",
    "!==", "<", "<=", ">", ">=", "+", "-", "*", "/", "%", "**", "&", "|", "^",
    "<<", ">>", ">>>", "=>",
  ]);

  const NON_VALUE_KEYWORDS = new Set([
    "class", "const", "debugger", "do", "for", "function", "if", "let",
    "switch", "throw", "try", "var", "while", "with",
  ]);

  const BLOCK_DECL_KEYWORDS = new Set([
    "class", "for", "function", "if", "switch", "try", "while",
  ]);

  const MULTI_PUNCT = [
    ">>>=", "===", "!==", ">>>", "<<=", ">>=", "**=", "&&=", "||=", "??=",
    "...", "=>", "++", "--", "**", "<<", ">>", "<=", ">=", "==", "!=", "&&",
    "||", "??", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
  ];

  let cachedFs;
  const loadFs = () => {
    if (cachedFs !== undefined) return cachedFs;
    try {
      cachedFs = require("node:fs");
    } catch {
      cachedFs = null;
    }
    return cachedFs;
  };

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
    return /\bawait\b/.test(source) && (
      compiles(`async () => { ${source} }`) ||
      compiles(`async () => { _=${source} }`)
    );
  };

  const hasTopLevelAwait = (code) =>
    /\bawait\b/.test(code) &&
    !compiles(code) &&
    !compiles(`_=${code}`) &&
    compiles(`async () => { ${code} }`);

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

  const isIdentStart = (code) =>
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 95 ||
    code === 36 ||
    code >= 128;

  const isIdentPart = (code) =>
    isIdentStart(code) || (code >= 48 && code <= 57);

  const isDigit = (code) => code >= 48 && code <= 57;

  const allowsRegexAfter = (prev) => {
    if (prev === null) return true;
    if (prev.type === "punct") {
      return prev.value !== ")" &&
        prev.value !== "]" &&
        prev.value !== "++" &&
        prev.value !== "--";
    }
    return prev.type === "ident" && REGEX_PREFIX_KEYWORDS.has(prev.value);
  };

  const tokenize = (source) => {
    const tokens = [];
    const templateBraces = [];
    let i = 0;
    let braceDepth = 0;
    let newlineBefore = false;

    const push = (type, value, start, end) => {
      tokens.push({ type, value, start, end, newlineBefore });
      newlineBefore = false;
    };

    const scanTemplate = (start, isHead) => {
      let j = start + 1;
      while (j < source.length) {
        const ch = source[j];
        if (ch === "\\") {
          j += 2;
          continue;
        }
        if (ch === "`") {
          push(
            isHead ? "template" : "template_tail",
            source.slice(start, j + 1),
            start,
            j + 1,
          );
          return j + 1;
        }
        if (ch === "$" && source[j + 1] === "{") {
          push(
            isHead ? "template_head" : "template_middle",
            source.slice(start, j + 2),
            start,
            j + 2,
          );
          templateBraces.push(braceDepth);
          braceDepth += 1;
          return j + 2;
        }
        j += 1;
      }
      return source.length;
    };

    while (i < source.length) {
      const code = source.charCodeAt(i);
      const ch = source[i];
      if (ch === " " || ch === "\t" || ch === "\f" || ch === "\v") {
        i += 1;
        continue;
      }
      if (ch === "\n" || ch === "\r" || code === 0x2028 || code === 0x2029) {
        newlineBefore = true;
        i += ch === "\r" && source[i + 1] === "\n" ? 2 : 1;
        continue;
      }
      if (ch === "/" && source[i + 1] === "/") {
        i += 2;
        while (
          i < source.length &&
          source[i] !== "\n" &&
          source[i] !== "\r" &&
          source.charCodeAt(i) !== 0x2028 &&
          source.charCodeAt(i) !== 0x2029
        ) {
          i += 1;
        }
        continue;
      }
      if (ch === "/" && source[i + 1] === "*") {
        i += 2;
        while (i < source.length && !(source[i] === "*" && source[i + 1] === "/")) {
          if (source[i] === "\n" || source[i] === "\r") newlineBefore = true;
          i += 1;
        }
        i += 2;
        continue;
      }
      if (ch === "'" || ch === '"') {
        const start = i;
        i += 1;
        while (i < source.length && source[i] !== ch) {
          i += source[i] === "\\" ? 2 : 1;
        }
        i += 1;
        push("string", source.slice(start, i), start, i);
        continue;
      }
      if (ch === "`") {
        i = scanTemplate(i, true);
        continue;
      }
      if (
        ch === "}" &&
        templateBraces.length > 0 &&
        braceDepth - 1 === templateBraces[templateBraces.length - 1]
      ) {
        templateBraces.pop();
        braceDepth -= 1;
        i = scanTemplate(i, false);
        continue;
      }
      if (ch === "/" && allowsRegexAfter(tokens[tokens.length - 1] ?? null)) {
        const start = i;
        let inClass = false;
        i += 1;
        while (i < source.length) {
          const rch = source[i];
          if (rch === "\\") {
            i += 2;
            continue;
          }
          if (rch === "[") inClass = true;
          else if (rch === "]") inClass = false;
          else if (rch === "/" && !inClass) {
            i += 1;
            while (i < source.length && isIdentPart(source.charCodeAt(i))) i += 1;
            break;
          }
          i += 1;
        }
        push("regex", source.slice(start, i), start, i);
        continue;
      }
      if (isIdentStart(code)) {
        const start = i;
        i += 1;
        while (i < source.length && isIdentPart(source.charCodeAt(i))) i += 1;
        push("ident", source.slice(start, i), start, i);
        continue;
      }
      if (isDigit(code) || (ch === "." && isDigit(source.charCodeAt(i + 1)))) {
        const start = i;
        if (ch === "0" && /[xXbBoO]/.test(source[i + 1] ?? "")) {
          i += 2;
          while (i < source.length && /[0-9a-fA-F_]/.test(source[i])) i += 1;
        } else {
          while (i < source.length && (isDigit(source.charCodeAt(i)) || source[i] === "_")) {
            i += 1;
          }
          if (source[i] === "." && source[i + 1] !== ".") {
            i += 1;
            while (i < source.length && (isDigit(source.charCodeAt(i)) || source[i] === "_")) {
              i += 1;
            }
          }
          if (source[i] === "e" || source[i] === "E") {
            i += 1;
            if (source[i] === "+" || source[i] === "-") i += 1;
            while (i < source.length && (isDigit(source.charCodeAt(i)) || source[i] === "_")) {
              i += 1;
            }
          }
        }
        if (source[i] === "n") i += 1;
        push("number", source.slice(start, i), start, i);
        continue;
      }
      if (ch === "?" && source[i + 1] === "." && !isDigit(source.charCodeAt(i + 2))) {
        push("punct", "?.", i, i + 2);
        i += 2;
        continue;
      }
      let matched = "";
      for (const punct of MULTI_PUNCT) {
        if (source.startsWith(punct, i)) {
          matched = punct;
          break;
        }
      }
      const value = matched || ch;
      if (value === "{") braceDepth += 1;
      else if (value === "}") braceDepth -= 1;
      push("punct", value, i, i + value.length);
      i += value.length;
    }
    return tokens;
  };

  const canTerminateBefore = (prev, next) => {
    if (prev.type === "punct") {
      if (NON_TERMINATING_PUNCT.has(prev.value)) return false;
    } else if (prev.type === "ident" && NON_TERMINATING_KEYWORDS.has(prev.value)) {
      return false;
    }
    if (next.type === "punct" && CONTINUING_PUNCT.has(next.value)) return false;
    if (next.type === "ident" && CONTINUING_KEYWORDS.has(next.value)) return false;
    return true;
  };

  const startsBlockDecl = (tokens) => {
    const first = tokens[0];
    if (!first || first.type !== "ident") return false;
    if (BLOCK_DECL_KEYWORDS.has(first.value)) return true;
    return first.value === "async" &&
      tokens[1]?.type === "ident" &&
      tokens[1].value === "function" &&
      !tokens[1].newlineBefore;
  };

  const splitStatements = (tokens) => {
    const statements = [];
    let current = [];
    let paren = 0;
    let bracket = 0;
    let brace = 0;
    let stmtEndedBlock = false;

    for (const token of tokens) {
      if (
        current.length > 0 &&
        paren === 0 &&
        bracket === 0 &&
        brace === 0 &&
        ((token.newlineBefore &&
          canTerminateBefore(current[current.length - 1], token)) ||
          (stmtEndedBlock &&
            !(token.type === "punct" && CONTINUING_PUNCT.has(token.value)) &&
            !(token.type === "ident" && CONTINUING_KEYWORDS.has(token.value))))
      ) {
        statements.push(current);
        current = [];
        stmtEndedBlock = false;
      }
      if (
        paren === 0 &&
        bracket === 0 &&
        brace === 0 &&
        token.type === "punct" &&
        token.value === ";"
      ) {
        if (current.length > 0) statements.push(current);
        current = [];
        stmtEndedBlock = false;
        continue;
      }
      stmtEndedBlock = false;
      current.push(token);
      if (token.type === "punct") {
        if (token.value === "(") paren += 1;
        else if (token.value === ")") paren -= 1;
        else if (token.value === "[") bracket += 1;
        else if (token.value === "]") bracket -= 1;
        else if (token.value === "{") brace += 1;
        else if (token.value === "}") {
          brace -= 1;
          if (paren === 0 && bracket === 0 && brace === 0 && startsBlockDecl(current)) {
            stmtEndedBlock = true;
          }
        }
      } else if (token.type === "template_head") {
        brace += 1;
      } else if (token.type === "template_tail") {
        brace -= 1;
      }
    }
    if (current.length > 0) statements.push(current);
    return statements;
  };

  const skipBalanced = (tokens, start) => {
    const open = tokens[start];
    const close = open.value === "(" ? ")" : open.value === "[" ? "]" : "}";
    let depth = 1;
    let i = start + 1;
    while (i < tokens.length && depth > 0) {
      const tok = tokens[i];
      if (tok.type === "punct") {
        if (tok.value === open.value) depth += 1;
        else if (tok.value === close) depth -= 1;
      } else if (open.value === "{" && tok.type === "template_head") {
        depth += 1;
      } else if (open.value === "{" && tok.type === "template_tail") {
        depth -= 1;
      }
      i += 1;
    }
    return i;
  };

  const skipDefaultExpr = (tokens, start) => {
    let i = start;
    let paren = 0;
    let bracket = 0;
    let brace = 0;
    while (i < tokens.length) {
      const tok = tokens[i];
      if (
        paren === 0 &&
        bracket === 0 &&
        brace === 0 &&
        tok.type === "punct" &&
        (tok.value === "," || tok.value === ")" || tok.value === "]" || tok.value === "}")
      ) {
        break;
      }
      if (tok.type === "punct") {
        if (tok.value === "(") paren += 1;
        else if (tok.value === ")") paren -= 1;
        else if (tok.value === "[") bracket += 1;
        else if (tok.value === "]") bracket -= 1;
        else if (tok.value === "{") brace += 1;
        else if (tok.value === "}") brace -= 1;
      } else if (tok.type === "template_head") {
        brace += 1;
      } else if (tok.type === "template_tail") {
        brace -= 1;
      }
      i += 1;
    }
    return i;
  };

  const extractPatternNames = (tokens, cursor, names) => {
    const tok = tokens[cursor.i];
    if (!tok) return;
    if (tok.type === "ident") {
      names.push(tok.value);
      cursor.i += 1;
      return;
    }
    if (tok.type === "punct" && tok.value === "{") {
      cursor.i += 1;
      while (cursor.i < tokens.length) {
        const cur = tokens[cursor.i];
        if (cur.type === "punct" && cur.value === "}") {
          cursor.i += 1;
          return;
        }
        if (cur.type === "punct" && cur.value === ",") {
          cursor.i += 1;
          continue;
        }
        if (cur.type === "punct" && cur.value === "...") {
          cursor.i += 1;
          extractPatternNames(tokens, cursor, names);
          continue;
        }
        if (cur.type === "punct" && cur.value === "[") {
          cursor.i = skipBalanced(tokens, cursor.i);
          if (tokens[cursor.i]?.value === ":") cursor.i += 1;
          extractPatternNames(tokens, cursor, names);
        } else if (tokens[cursor.i + 1]?.value === ":") {
          cursor.i += 2;
          extractPatternNames(tokens, cursor, names);
        } else {
          extractPatternNames(tokens, cursor, names);
        }
        if (tokens[cursor.i]?.value === "=") {
          cursor.i = skipDefaultExpr(tokens, cursor.i + 1);
        }
      }
      return;
    }
    if (tok.type === "punct" && tok.value === "[") {
      cursor.i += 1;
      while (cursor.i < tokens.length) {
        const cur = tokens[cursor.i];
        if (cur.type === "punct" && cur.value === "]") {
          cursor.i += 1;
          return;
        }
        if (cur.type === "punct" && cur.value === ",") {
          cursor.i += 1;
          continue;
        }
        if (cur.type === "punct" && cur.value === "...") {
          cursor.i += 1;
        }
        extractPatternNames(tokens, cursor, names);
        if (tokens[cursor.i]?.value === "=") {
          cursor.i = skipDefaultExpr(tokens, cursor.i + 1);
        }
      }
    }
  };

  const extractDeclarationNames = (tokens) => {
    const first = tokens[0];
    if (!first || first.type !== "ident") return null;

    if (first.value === "const" || first.value === "let" || first.value === "var") {
      const names = [];
      const cursor = { i: 1 };
      while (cursor.i < tokens.length) {
        extractPatternNames(tokens, cursor, names);
        if (tokens[cursor.i]?.value === "=") {
          cursor.i = skipDefaultExpr(tokens, cursor.i + 1);
        }
        if (tokens[cursor.i]?.value === ",") {
          cursor.i += 1;
          continue;
        }
        break;
      }
      return { kind: first.value, names };
    }

    if (
      first.value === "function" ||
      (first.value === "async" &&
        tokens[1]?.type === "ident" &&
        tokens[1].value === "function" &&
        !tokens[1].newlineBefore)
    ) {
      let idx = first.value === "async" ? 2 : 1;
      if (tokens[idx]?.value === "*") idx += 1;
      if (tokens[idx]?.type === "ident") {
        return { kind: "function", names: [tokens[idx].value] };
      }
      return null;
    }

    if (first.value === "class" && tokens[1]?.type === "ident") {
      return { kind: "class", names: [tokens[1].value] };
    }

    return null;
  };

  const isNonValueStatement = (tokens) => {
    const first = tokens[0];
    if (!first) return true;
    if (first.type === "punct" && first.value === "{") return true;
    if (first.type !== "ident") return false;
    if (tokens[1]?.type === "punct" && tokens[1].value === ":") return true;
    return NON_VALUE_KEYWORDS.has(first.value);
  };

  const exportBindingLines = (names) =>
    names.map((name) => `${REPL_CTX_PARAM}.${name} = ${name};`).join("\n");

  // Modeled after Node.js lib/internal/repl/await.js:processTopLevelAwait without Acorn.
  // Keeps native const/let/var/function/class semantics inside the async wrapper while
  // mirroring top-level bindings onto the REPL context object.
  const processTopLevelAwait = (source, strict) => {
    const tokens = tokenize(source);
    const statements = splitStatements(tokens);
    if (statements.length === 0) return null;

    const body = [];
    const mutableBindings = [];
    if (strict) body.push("'use strict';");

    for (let i = 0; i < statements.length; i += 1) {
      const stmt = statements[i];
      const text = source.slice(stmt[0].start, stmt[stmt.length - 1].end);
      const decl = extractDeclarationNames(stmt);
      const isLast = i === statements.length - 1;

      if (decl !== null) {
        body.push(`${text};`);
        if (decl.names.length > 0) {
          body.push(exportBindingLines(decl.names));
          if (decl.kind === "let" || decl.kind === "var") {
            mutableBindings.push(...decl.names);
          }
        }
        continue;
      }

      if (isLast && !isNonValueStatement(stmt)) {
        if (mutableBindings.length > 0) {
          body.push(`const ${REPL_RESULT_VAR} = (${text}\n);`);
          body.push(exportBindingLines([...new Set(mutableBindings)]));
          body.push(`return ${REPL_RESULT_VAR};`);
        } else {
          body.push(`return (${text}\n);`);
        }
        continue;
      }

      body.push(`${text};`);
    }

    if (
      mutableBindings.length > 0 &&
      isNonValueStatement(statements[statements.length - 1])
    ) {
      body.push(exportBindingLines([...new Set(mutableBindings)]));
    }

    return `(async (${REPL_CTX_PARAM}) => {\n${body.join("\n")}\n})`;
  };

  const getPropertyNames = (value) => {
    if (value === null || value === undefined) return [];
    const seen = new Set();
    let current = Object(value);
    while (current !== null) {
      for (const name of Object.getOwnPropertyNames(current)) {
        seen.add(name);
      }
      current = Object.getPrototypeOf(current);
    }
    return [...seen].sort();
  };

  const complete = (self, line) => {
    const text = String(line ?? "");
    const cmdMatch = /^\s*\.(\w*)$/.exec(text);
    if (cmdMatch) {
      const filter = cmdMatch[1];
      const hits = Object.keys(self.commands)
        .filter((name) => name.startsWith(filter))
        .sort()
        .map((name) => `.${name}`);
      return [hits, `.${filter}`];
    }

    const ctx = self.useGlobal ? globalThis : (self.context || globalThis);
    const memberMatch =
      /(?:^|[^.\w$])([A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*)\.([A-Za-z_$][\w$]*)?$/
        .exec(text);
    if (memberMatch) {
      const expr = memberMatch[1];
      const filter = memberMatch[2] || "";
      const substring = `${expr}.${filter}`;
      let target = ctx;
      for (const part of expr.split(".")) {
        if (target === null || target === undefined) {
          return [[], substring];
        }
        try {
          target = target[part];
        } catch {
          return [[], substring];
        }
      }
      const hits = getPropertyNames(target)
        .filter((name) => name.startsWith(filter))
        .map((name) => `${expr}.${name}`);
      return [hits, substring];
    }

    const idMatch = /(?:^|[^.\w$])([A-Za-z_$][\w$]*)$/.exec(text);
    const filter = idMatch
      ? idMatch[1]
      : (text.trim() === "" || /\s$/.test(text) ? "" : null);
    if (filter === null) return [[], ""];

    const names = new Set(JS_KEYWORDS);
    for (const name of getPropertyNames(ctx)) {
      names.add(name);
    }
    const hits = [...names]
      .filter((name) => name.startsWith(filter))
      .sort();
    return [hits, filter];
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

  const tryTopLevelAwait = (self, source, context, file, callback) => {
    const strict = self.replMode === REPL_MODE_STRICT;
    const rewritten = processTopLevelAwait(source, strict);
    if (rewritten === null) return false;
    let fn;
    try {
      fn = runScript(self, rewritten, context, file);
    } catch {
      return false;
    }
    const target = self.useGlobal ? globalThis : context;
    Promise.resolve(fn(target)).then(
      (value) => callback(null, value),
      (err) => callback(err),
    );
    return true;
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
    if (hasTopLevelAwait(code)) {
      if (tryTopLevelAwait(self, code, context, file, callback)) return;
    } else if (wrapped && hasTopLevelAwait(input)) {
      if (tryTopLevelAwait(self, input, context, file, callback)) return;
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
    #lineQueue = [];
    #evaluating = false;
    #historyPath = null;
    #historyLoaded = false;
    #historyDirty = false;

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
      // Do not forward completer to readline.Interface because Thinpack's
      // readline throws ERR_NOT_IMPLEMENTED for terminal completers.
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
      this.isCompletionEnabled = true;
      this.allowBlockingCompletions = false;
      this.writer = options.writer || writer;
      this.#replRequire = createReplRequire();

      if (typeof options.completer === "function") {
        const customCompleter = options.completer;
        this.completer = customCompleter.length >= 2
          ? customCompleter
          : (line, callback) => {
            const result = customCompleter(line);
            if (typeof callback === "function") callback(null, result);
            return result;
          };
      } else {
        this.completer = (line, callback) => {
          const result = complete(this, line);
          if (typeof callback === "function") callback(null, result);
          return result;
        };
      }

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
        this.#persistHistory();
        this.closed = true;
        this.emit("exit");
      });

      this.on("line", (line) => {
        if (this.closed) return;
        this.#lineQueue.push({ line: line ?? "", fromLoad: false });
        this.#drainQueue();
      });

      this.displayPrompt();
    }

    #recordHistory(cmd) {
      // Thinpack's readline.Interface pushes terminal entries to the end of
      // this.history; normalize them to Node's newest-first order.
      if (
        this.terminal &&
        this.history.length > 0 &&
        this.history[this.history.length - 1] === cmd
      ) {
        this.history.pop();
      }
      if (this.historySize <= 0 || cmd.length === 0) return;
      if (this.history[0] !== cmd) {
        this.history.unshift(cmd);
        if (this.history.length > this.historySize) {
          this.history.length = this.historySize;
        }
      }
      this.#historyDirty = true;
    }

    #mergeHistoryData(data) {
      const limit = Math.max(0, this.historySize);
      const existing = String(data).split(/\r?\n/).filter((line) => line.length > 0);
      const merged = [...this.history, ...existing];
      if (merged.length > limit) merged.length = limit;
      this.history = merged;
      this.#historyLoaded = true;
    }

    #persistHistory() {
      if (!this.#historyPath || !this.#historyDirty || this.historySize <= 0) {
        return;
      }
      const fs = loadFs();
      if (!fs) return;
      if (!this.#historyLoaded) {
        try {
          const data = fs.readFileSync(this.#historyPath, "utf8");
          this.#mergeHistoryData(data);
        } catch (err) {
          if (err?.code !== "ENOENT") return;
          this.#historyLoaded = true;
        }
      }
      const lines = this.history.slice(0, this.historySize);
      const content = lines.length > 0 ? `${lines.join("\n")}\n` : "";
      try {
        fs.writeFileSync(this.#historyPath, content, "utf8");
        this.#historyDirty = false;
      } catch {
        // Ignore unwritable history paths to match Node's non-fatal close behavior.
      }
    }

    #drainQueue() {
      while (!this.#evaluating && !this.closed && this.#lineQueue.length > 0) {
        const entry = this.#lineQueue.shift();
        this.#processLine(entry.line, entry.fromLoad);
      }
    }

    #processLine(cmd, fromLoad) {
      if (this.closed) return;
      if (!fromLoad && cmd.length > 0) this.#recordHistory(cmd);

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

      this.lines.push(cmd);
      const code = this.#buffered + cmd + "\n";
      this.#evaluating = true;
      let settled = false;
      let sync = true;
      try {
        this.eval(code, this.context, "<repl>", (error, ...results) => {
          if (settled) return;
          settled = true;
          this.#evaluating = false;
          const result = results[0];
          const hasResult = results.length > 0;
          if (error instanceof Recoverable) {
            this.#buffered += cmd + "\n";
            if (!this.closed) this.displayPrompt();
            if (!sync) this.#drainQueue();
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
            if (!sync) this.#drainQueue();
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
          if (!sync) this.#drainQueue();
        });
      } catch (error) {
        this.#evaluating = false;
        throw error;
      } finally {
        sync = false;
      }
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
      this.defineCommand("save", {
        help: "Save all evaluated commands in this REPL session to a file",
        action(file) {
          const target = file.trim();
          if (!target) {
            this.output.write('The "file" argument must be specified\n');
            this.displayPrompt();
            return;
          }
          const fs = loadFs();
          try {
            if (!fs) throw new Error("node:fs unavailable");
            fs.writeFileSync(target, this.lines.join("\n"), "utf8");
            this.output.write(`Session saved to: ${target}\n`);
          } catch {
            this.output.write(`Failed to save: ${target}\n`);
          }
          this.displayPrompt();
        },
      });
      this.defineCommand("load", {
        help: "Load JS from a file into the REPL session",
        action(file) {
          const target = file.trim();
          if (!target) {
            this.output.write('The "file" argument must be specified\n');
            this.displayPrompt();
            return;
          }
          const fs = loadFs();
          let data;
          try {
            if (!fs) throw new Error("node:fs unavailable");
            data = fs.readFileSync(target, "utf8");
          } catch {
            this.output.write(`Failed to load: ${target}\n`);
            this.displayPrompt();
            return;
          }
          const lines = data.split(/\r?\n/);
          if (lines.length > 0 && lines[lines.length - 1] === "") lines.pop();
          if (lines.length === 0) {
            this.displayPrompt();
            return;
          }
          const loaded = lines.map((line) => ({ line, fromLoad: true }));
          this.#lineQueue = loaded.concat(this.#lineQueue);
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

    setupHistory(historyPath, callback) {
      if (typeof historyPath === "function") {
        callback = historyPath;
        historyPath = undefined;
      }
      const resolvedPath =
        typeof historyPath === "string"
          ? historyPath
          : (typeof process.env?.NODE_REPL_HISTORY === "string"
            ? process.env.NODE_REPL_HISTORY
            : "");
      if (resolvedPath.length === 0) {
        if (typeof callback === "function") {
          process.nextTick(callback, null, this);
        }
        return this;
      }

      const fs = loadFs();
      if (!fs) {
        if (typeof callback === "function") {
          process.nextTick(callback, null, this);
        }
        return this;
      }

      this.#historyPath = resolvedPath;
      this.#historyLoaded = false;
      fs.readFile(resolvedPath, "utf8", (err, data) => {
        if (this.#historyPath !== resolvedPath) {
          if (typeof callback === "function") callback(null, this);
          return;
        }
        if (err && err.code !== "ENOENT") {
          this.#historyPath = null;
          this.#historyLoaded = true;
          if (typeof callback === "function") callback(err, this);
          return;
        }
        if (!this.closed) {
          this.#mergeHistoryData(err ? "" : data);
        }
        if (typeof callback === "function") callback(null, this);
      });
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
