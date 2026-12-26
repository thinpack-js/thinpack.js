(() => {
  const { URL } = globalThis.__thinpack_url ?? require("node:thinpack/internal/url_impl");
  const { codes } = require("node:thinpack/internal/errors");

  const SPECIAL_SCHEMES = {
    __proto__: null,
    ftp: "21",
    file: "",
    http: "80",
    https: "443",
    ws: "80",
    wss: "443",
  };

  // Alphabetical order mandated by WebIDL dictionary conversion (tested by Node's test-urlpattern.js).
  const INIT_KEYS = [
    "baseURL",
    "hash",
    "hostname",
    "password",
    "pathname",
    "port",
    "protocol",
    "search",
    "username",
  ];

  const COMPONENT_KEYS = [
    "protocol",
    "username",
    "password",
    "hostname",
    "port",
    "pathname",
    "search",
    "hash",
  ];

  const ID_START = /^[$_\p{ID_Start}]/u;
  const ID_CONTINUE = /^[$\u200C\u200D\p{ID_Continue}]/u;
  const FULL_WILDCARD_REGEXP = ".*";
  const DEFAULT_OPTIONS = { delimiterCodePoint: "", prefixCodePoint: "", ignoreCase: false };
  const HOSTNAME_OPTIONS = { delimiterCodePoint: ".", prefixCodePoint: ".", ignoreCase: false };
  const PATHNAME_OPTIONS = { delimiterCodePoint: "/", prefixCodePoint: "/", ignoreCase: false };

  const patternState = new WeakMap();

  const constructRequiredError = () => {
    const error = new TypeError("Class constructor URLPattern cannot be invoked without 'new'");
    error.code = "ERR_CONSTRUCT_CALL_REQUIRED";
    return error;
  };

  const invalidPatternError = (message = "Failed to construct URLPattern") => {
    const error = new TypeError(message);
    error.code = "ERR_INVALID_URL_PATTERN";
    return error;
  };

  const operationFailedError = (message = "Failed to execute URLPattern operation") => {
    const error = new TypeError(message);
    error.code = "ERR_OPERATION_FAILED";
    return error;
  };

  const stateOf = (receiver) => {
    const state = receiver !== null && typeof receiver === "object"
      ? patternState.get(receiver)
      : undefined;
    if (state === undefined) {
      throw new TypeError("Illegal invocation");
    }
    return state;
  };

  const toUSVString = (value) =>
    (typeof value === "string" ? value : `${value}`).toWellFormed();

  const isAscii = (ch) => ch.charCodeAt(0) <= 0x7f;

  const isRegExpChar = (ch) => {
    const code = ch.charCodeAt(0);
    return code >= 0x20 && code <= 0x7e;
  };

  // WHATWG URLPattern §4.3.1: escape regexp syntax characters (safe in Unicode /u mode).
  const escapeRegexpString = (input) =>
    input.replace(/[.+*?^${}()[\]|/\\]/g, "\\$&");

  const escapeCharClass = (ch) =>
    ch.replace(/[\\^\]/-]/g, "\\$&");

  const escapePatternString = (input) =>
    input.replace(/[+*?:{}()\\]/g, "\\$&");

  const isSpecialScheme = (scheme) =>
    scheme !== undefined && Object.hasOwn(SPECIAL_SCHEMES, scheme);

  const defaultPortFor = (scheme) =>
    isSpecialScheme(scheme) ? SPECIAL_SCHEMES[scheme] : "";

  // ---------------------------------------------------------------------------
  // Canonicalization helpers (WHATWG URLPattern §3.3)
  // ---------------------------------------------------------------------------

  const canonicalizeProtocol = (value) => {
    if (value === "") return "";
    try {
      const dummy = new URL(`${value}://dummy.test`);
      return dummy.protocol.slice(0, -1);
    } catch {
      throw invalidPatternError(`Invalid protocol '${value}'`);
    }
  };

  const canonicalizeUsername = (value) => {
    if (value === "") return "";
    const dummy = new URL("http://dummy.test");
    dummy.username = value;
    return dummy.username;
  };

  const canonicalizePassword = (value) => {
    if (value === "") return "";
    const dummy = new URL("http://dummy.test");
    dummy.password = value;
    return dummy.password;
  };

  const canonicalizeHostname = (value) => {
    if (value === "") return "";
    try {
      const dummy = new URL(`http://${value}`);
      if (dummy.username !== "" || dummy.password !== "" || dummy.port !== "" || dummy.pathname !== "/") {
        throw invalidPatternError(`Invalid hostname '${value}'`);
      }
      return dummy.hostname;
    } catch (error) {
      if (error.code === "ERR_INVALID_URL_PATTERN") throw error;
      throw invalidPatternError(`Invalid hostname '${value}'`);
    }
  };

  const canonicalizeIPv6Hostname = (value) => {
    let result = "";
    for (let i = 0; i < value.length; i += 1) {
      const ch = value[i];
      if (!/[0-9a-fA-F:[\]]/.test(ch)) {
        throw invalidPatternError(`Invalid IPv6 hostname '${value}'`);
      }
      result += ch.toLowerCase();
    }
    return result;
  };

  const canonicalizePort = (value, protocol) => {
    if (value === "") return "";
    if (!/^[0-9]+$/.test(value)) {
      throw invalidPatternError(`Invalid port '${value}'`);
    }
    const portNum = Number(value);
    if (!Number.isInteger(portNum) || portNum > 65535) {
      throw invalidPatternError(`Invalid port '${value}'`);
    }
    const normalized = String(portNum);
    if (protocol !== undefined && defaultPortFor(protocol) === normalized) {
      return "";
    }
    return normalized;
  };

  const canonicalizePathname = (value) => {
    if (value === "") return "";
    const leadingSlash = value[0] === "/";
    const modified = leadingSlash ? value : `/-${value}`;
    try {
      const dummy = new URL(modified, "http://dummy.test");
      let result = dummy.pathname;
      if (!leadingSlash) result = result.slice(2);
      return result;
    } catch {
      throw invalidPatternError(`Invalid pathname '${value}'`);
    }
  };

  const canonicalizeOpaquePathname = (value) => {
    if (value === "") return "";
    try {
      const dummy = new URL(`dummy:${value}`);
      return dummy.pathname;
    } catch {
      throw invalidPatternError(`Invalid opaque pathname '${value}'`);
    }
  };

  const canonicalizeSearch = (value) => {
    if (value === "") return "";
    const dummy = new URL("http://dummy.test");
    dummy.search = value;
    return dummy.search.startsWith("?") ? dummy.search.slice(1) : dummy.search;
  };

  const canonicalizeHash = (value) => {
    if (value === "") return "";
    const dummy = new URL("http://dummy.test");
    dummy.hash = value;
    return dummy.hash.startsWith("#") ? dummy.hash.slice(1) : dummy.hash;
  };

  const processProtocolForInit = (value, type) => {
    const stripped = value.endsWith(":") ? value.slice(0, -1) : value;
    return type === "pattern" ? stripped : canonicalizeProtocol(stripped);
  };

  const processUsernameForInit = (value, type) =>
    type === "pattern" ? value : canonicalizeUsername(value);

  const processPasswordForInit = (value, type) =>
    type === "pattern" ? value : canonicalizePassword(value);

  const processHostnameForInit = (value, type) =>
    type === "pattern" ? value : canonicalizeHostname(value);

  const processPortForInit = (value, protocol, type) =>
    type === "pattern" ? value : canonicalizePort(value, protocol);

  const processPathnameForInit = (value, protocol, type) => {
    if (type === "pattern") return value;
    return isSpecialScheme(protocol) || protocol === undefined
      ? canonicalizePathname(value)
      : canonicalizeOpaquePathname(value);
  };

  const processSearchForInit = (value, type) => {
    const stripped = value.startsWith("?") ? value.slice(1) : value;
    return type === "pattern" ? stripped : canonicalizeSearch(stripped);
  };

  const processHashForInit = (value, type) => {
    const stripped = value.startsWith("#") ? value.slice(1) : value;
    return type === "pattern" ? stripped : canonicalizeHash(stripped);
  };

  const processBaseURLString = (input, type) =>
    type === "pattern" ? escapePatternString(input) : input;

  // ---------------------------------------------------------------------------
  // Pattern String Tokenizer (WHATWG URLPattern §4.2)
  // ---------------------------------------------------------------------------

  const tokenize = (input, policy) => {
    const tokens = [];
    const len = input.length;
    let index = 0;

    const fail = (message) => {
      if (policy === "strict") throw invalidPatternError(message);
      tokens.push({ type: "invalid-char", index, value: input[index] });
      index += 1;
    };

    const readCodePoint = (pos) => {
      const cp = input.codePointAt(pos);
      return String.fromCodePoint(cp);
    };

    while (index < len) {
      const ch = readCodePoint(index);
      const step = ch.length;

      if (ch === "*") {
        tokens.push({ type: "asterisk", index, value: "*" });
        index += 1;
        continue;
      }

      if (ch === "+" || ch === "?") {
        tokens.push({ type: "other-modifier", index, value: ch });
        index += 1;
        continue;
      }

      if (ch === "\\") {
        if (index + 1 >= len) {
          fail("Trailing escape in pattern");
          continue;
        }
        const escaped = readCodePoint(index + 1);
        tokens.push({ type: "escaped-char", index, value: escaped });
        index += 1 + escaped.length;
        continue;
      }

      if (ch === "{") {
        tokens.push({ type: "open", index, value: "{" });
        index += 1;
        continue;
      }

      if (ch === "}") {
        tokens.push({ type: "close", index, value: "}" });
        index += 1;
        continue;
      }

      if (ch === ":") {
        let namePos = index + 1;
        let name = "";
        while (namePos < len) {
          const nextCh = readCodePoint(namePos);
          const valid = namePos === index + 1
            ? ID_START.test(nextCh)
            : ID_CONTINUE.test(nextCh);
          if (!valid) break;
          name += nextCh;
          namePos += nextCh.length;
        }
        if (name.length === 0) {
          fail("Missing parameter name after ':'");
          continue;
        }
        tokens.push({ type: "name", index, value: name });
        index = namePos;
        continue;
      }

      if (ch === "(") {
        let depth = 1;
        let regexpPos = index + 1;
        let regexpVal = "";
        let failed = false;

        while (regexpPos < len) {
          const nextCh = input[regexpPos];
          if (!isAscii(nextCh)) {
            fail("Non-ASCII character in regexp group");
            failed = true;
            break;
          }
          if (regexpPos === index + 1 && nextCh === "?") {
            fail("Pattern regexp group cannot start with '?'");
            failed = true;
            break;
          }
          if (nextCh === "\\") {
            if (regexpPos + 1 >= len) {
              fail("Trailing escape in regexp group");
              failed = true;
              break;
            }
            const esc = input[regexpPos + 1];
            if (!isAscii(esc)) {
              fail("Non-ASCII escape in regexp group");
              failed = true;
              break;
            }
            regexpVal += "\\" + esc;
            regexpPos += 2;
            continue;
          }
          if (nextCh === ")") {
            depth -= 1;
            if (depth === 0) {
              regexpPos += 1;
              break;
            }
          } else if (nextCh === "(") {
            depth += 1;
            if (regexpPos + 1 >= len) {
              fail("Unclosed nested group in regexp");
              failed = true;
              break;
            }
            if (input[regexpPos + 1] !== "?") {
              fail("Capturing groups are not allowed inside regexp groups");
              failed = true;
              break;
            }
          }
          if (!isRegExpChar(nextCh)) {
            fail("Invalid character in regexp group");
            failed = true;
            break;
          }
          regexpVal += nextCh;
          regexpPos += 1;
        }

        if (failed) continue;
        if (depth !== 0 || regexpVal.length === 0) {
          fail("Unclosed or empty regexp group");
          continue;
        }
        tokens.push({ type: "regexp", index, value: regexpVal });
        index = regexpPos;
        continue;
      }

      tokens.push({ type: "char", index, value: ch });
      index += step;
    }

    tokens.push({ type: "end", index, value: "" });
    return tokens;
  };

  // ---------------------------------------------------------------------------
  // Pattern Parser & Compiler (WHATWG URLPattern §4.3-4.5)
  // ---------------------------------------------------------------------------

  const segmentWildcardRegexp = (options) =>
    `[^${escapeCharClass(options.delimiterCodePoint)}]+?`;

  const parsePatternString = (input, options, encodingCallback) => {
    const tokens = tokenize(input, "strict");
    const parts = [];
    const seenNames = new Set();
    let index = 0;
    let nextNumericName = 0;
    let pendingFixed = "";

    const tryConsume = (type) => {
      if (index < tokens.length && tokens[index].type === type) {
        return tokens[index++];
      }
      return null;
    };

    const tryConsumeModifier = () => {
      const token = tryConsume("other-modifier");
      if (token !== null) return token;
      return tryConsume("asterisk");
    };

    const tryConsumeRegexpOrWildcard = (nameToken) => {
      const token = tryConsume("regexp");
      if (nameToken === null && token === null) {
        return tryConsume("asterisk");
      }
      return token;
    };

    const consumeText = () => {
      let result = "";
      for (;;) {
        const token = tryConsume("char") ?? tryConsume("escaped-char");
        if (token === null) break;
        result += token.value;
      }
      return result;
    };

    const flushFixed = () => {
      if (pendingFixed === "") return;
      const encoded = encodingCallback(pendingFixed);
      if (encoded !== "") {
        parts.push({
          type: "fixed-text",
          value: encoded,
          modifier: "none",
          name: "",
          prefix: "",
          suffix: "",
        });
      }
      pendingFixed = "";
    };

    const convertModifier = (token) => {
      if (token === null) return "none";
      if (token.value === "?") return "optional";
      if (token.value === "*") return "zero-or-more";
      if (token.value === "+") return "one-or-more";
      return "none";
    };

    const addPart = (prefix, nameToken, regexpOrWildcardToken, suffix, modifierToken) => {
      const modifier = convertModifier(modifierToken);

      if (nameToken === null && regexpOrWildcardToken === null && modifier === "none") {
        pendingFixed += prefix;
        return;
      }

      flushFixed();

      if (nameToken === null && regexpOrWildcardToken === null) {
        if (prefix === "") return;
        const encoded = encodingCallback(prefix);
        parts.push({
          type: "fixed-text",
          value: encoded,
          modifier,
          name: "",
          prefix: "",
          suffix: "",
        });
        return;
      }

      let regexpValue;
      if (regexpOrWildcardToken === null) {
        regexpValue = segmentWildcardRegexp(options);
      } else if (regexpOrWildcardToken.type === "asterisk") {
        regexpValue = FULL_WILDCARD_REGEXP;
      } else {
        regexpValue = regexpOrWildcardToken.value;
      }

      let type = "regexp";
      let value = regexpValue;
      if (regexpValue === segmentWildcardRegexp(options)) {
        type = "segment-wildcard";
        value = "";
      } else if (regexpValue === FULL_WILDCARD_REGEXP) {
        type = "full-wildcard";
        value = "";
      }

      let name;
      if (nameToken !== null) {
        name = nameToken.value;
      } else {
        name = String(nextNumericName);
        nextNumericName += 1;
      }

      if (seenNames.has(name)) {
        throw invalidPatternError(`Duplicate group name '${name}'`);
      }
      seenNames.add(name);

      parts.push({
        type,
        value,
        modifier,
        name,
        prefix: encodingCallback(prefix),
        suffix: encodingCallback(suffix),
      });
    };

    while (index < tokens.length) {
      const charToken = tryConsume("char");
      const nameToken = tryConsume("name");
      const regexpOrWildcard = tryConsumeRegexpOrWildcard(nameToken);

      if (nameToken !== null || regexpOrWildcard !== null) {
        let prefix = "";
        if (charToken !== null) prefix = charToken.value;
        if (prefix !== "" && prefix !== options.prefixCodePoint) {
          pendingFixed += prefix;
          prefix = "";
        }
        flushFixed();
        const modifierToken = tryConsumeModifier();
        addPart(prefix, nameToken, regexpOrWildcard, "", modifierToken);
        continue;
      }

      const fixedToken = charToken ?? tryConsume("escaped-char");
      if (fixedToken !== null) {
        pendingFixed += fixedToken.value;
        continue;
      }

      const openToken = tryConsume("open");
      if (openToken !== null) {
        const prefix = consumeText();
        const innerName = tryConsume("name");
        const innerRegexpOrWildcard = tryConsumeRegexpOrWildcard(innerName);
        const suffix = consumeText();
        if (tryConsume("close") === null) {
          throw invalidPatternError("Unclosed '{' group in pattern");
        }
        const modifierToken = tryConsumeModifier();
        addPart(prefix, innerName, innerRegexpOrWildcard, suffix, modifierToken);
        continue;
      }

      flushFixed();
      if (tryConsume("end") === null) {
        throw invalidPatternError(`Unexpected token '${tokens[index].value}' in pattern`);
      }
    }

    return parts;
  };

  const generateRegexpAndNames = (parts, options) => {
    const segWildcard = segmentWildcardRegexp(options);
    const groupNameList = [];
    let source = "^";

    for (const part of parts) {
      if (part.type === "fixed-text") {
        if (part.modifier === "none") {
          source += escapeRegexpString(part.value);
        } else {
          const mod = part.modifier === "optional" ? "?" : part.modifier === "zero-or-more" ? "*" : "+";
          source += `(?:${escapeRegexpString(part.value)})${mod}`;
        }
        continue;
      }

      groupNameList.push(part.name);
      const regexpValue = part.type === "segment-wildcard"
        ? segWildcard
        : part.type === "full-wildcard"
          ? FULL_WILDCARD_REGEXP
          : part.value;

      if (part.prefix === "" && part.suffix === "") {
        if (part.modifier === "none" || part.modifier === "optional") {
          const mod = part.modifier === "optional" ? "?" : "";
          source += `(${regexpValue})${mod}`;
        } else {
          const mod = part.modifier === "zero-or-more" ? "*" : "+";
          source += `((?:${regexpValue})${mod})`;
        }
        continue;
      }

      const escPrefix = escapeRegexpString(part.prefix);
      const escSuffix = escapeRegexpString(part.suffix);
      if (part.modifier === "none" || part.modifier === "optional") {
        const mod = part.modifier === "optional" ? "?" : "";
        source += `(?:${escPrefix}(${regexpValue})${escSuffix})${mod}`;
      } else {
        const prefixMod = part.modifier === "zero-or-more" ? "?" : "";
        source += `(?:${escPrefix}((?:${regexpValue})(?:${escSuffix}${escPrefix}(?:${regexpValue}))*)${escSuffix})${prefixMod}`;
      }
    }

    source += "$";
    const flags = options.ignoreCase ? "ui" : "u";
    let regexp;
    try {
      regexp = new RegExp(source, flags);
    } catch {
      throw invalidPatternError("Invalid regular expression in pattern");
    }
    return { regexp, groupNameList };
  };

  const modifierToString = (modifier) => {
    if (modifier === "optional") return "?";
    if (modifier === "zero-or-more") return "*";
    if (modifier === "one-or-more") return "+";
    return "";
  };

  const generatePatternString = (parts, options) => {
    let result = "";
    for (let i = 0; i < parts.length; i += 1) {
      const part = parts[i];
      const prev = i > 0 ? parts[i - 1] : null;
      const next = i + 1 < parts.length ? parts[i + 1] : null;

      if (part.type === "fixed-text") {
        if (part.modifier === "none") {
          result += escapePatternString(part.value);
        } else {
          result += `{${escapePatternString(part.value)}}${modifierToString(part.modifier)}`;
        }
        continue;
      }

      const customName = part.name !== "" && !/^[0-9]/.test(part.name);
      let needsGrouping = part.suffix !== "" ||
        (part.prefix !== "" && part.prefix !== options.prefixCodePoint);

      if (
        !needsGrouping &&
        customName &&
        part.type === "segment-wildcard" &&
        part.modifier === "none" &&
        next !== null &&
        next.type === "fixed-text" &&
        next.value.length > 0 &&
        ID_CONTINUE.test(String.fromCodePoint(next.value.codePointAt(0)))
      ) {
        needsGrouping = true;
      }

      if (
        !needsGrouping &&
        part.prefix === "" &&
        prev !== null &&
        prev.type === "fixed-text" &&
        prev.value.length > 0 &&
        prev.value[prev.value.length - 1] === options.prefixCodePoint
      ) {
        needsGrouping = true;
      }

      if (needsGrouping) result += "{";
      result += escapePatternString(part.prefix);

      if (customName) result += `:${part.name}`;
      if (part.type === "regexp") {
        result += `(${part.value})`;
      } else if (part.type === "segment-wildcard") {
        if (!customName) result += `(${segmentWildcardRegexp(options)})`;
      } else if (part.type === "full-wildcard") {
        if (
          !customName &&
          (prev === null ||
            prev.type === "fixed-text" ||
            prev.modifier !== "none" ||
            needsGrouping ||
            part.prefix !== "")
        ) {
          result += "*";
        } else {
          result += `(${FULL_WILDCARD_REGEXP})`;
        }
      }

      if (
        part.type === "segment-wildcard" &&
        customName &&
        part.suffix !== "" &&
        ID_CONTINUE.test(String.fromCodePoint(part.suffix.codePointAt(0)))
      ) {
        result += "\\";
      }

      result += escapePatternString(part.suffix);
      if (needsGrouping) result += "}";
      result += modifierToString(part.modifier);
    }
    return result;
  };

  const compileComponent = (input, encodingCallback, options) => {
    const effective = input === undefined ? "*" : input;
    const parts = parsePatternString(effective, options, encodingCallback);
    const { regexp, groupNameList } = generateRegexpAndNames(parts, options);
    const patternString = generatePatternString(parts, options);
    const hasRegExpGroups = parts.some((part) => part.type === "regexp");
    return { patternString, regexp, groupNameList, hasRegExpGroups };
  };

  // ---------------------------------------------------------------------------
  // Constructor String Parser (WHATWG URLPattern §3.2)
  // ---------------------------------------------------------------------------

  const parseConstructorString = (input) => {
    const tokens = tokenize(input, "lenient");
    const result = {};
    let state = "init";
    let tokenIndex = 0;
    let componentStart = 0;
    let tokenIncrement = 1;
    let groupDepth = 0;
    let hostnameIPv6BracketDepth = 0;
    let protocolMatchesSpecial = false;

    const getSafeToken = (idx) =>
      idx < tokens.length ? tokens[idx] : tokens[tokens.length - 1];

    const isNonSpecialPatternChar = (idx, value) => {
      const token = getSafeToken(idx);
      if (token.value !== value) return false;
      return token.type === "char" || token.type === "escaped-char" || token.type === "invalid-char";
    };

    const isProtocolSuffix = () => isNonSpecialPatternChar(tokenIndex, ":");
    const isPasswordPrefix = () => isNonSpecialPatternChar(tokenIndex, ":");
    const isPortPrefix = () => isNonSpecialPatternChar(tokenIndex, ":");
    const isPathnameStart = () => isNonSpecialPatternChar(tokenIndex, "/");
    const isSearchPrefix = () => {
      if (isNonSpecialPatternChar(tokenIndex, "?")) return true;
      if (tokens[tokenIndex].value !== "?") return false;
      const prevIdx = tokenIndex - 1;
      if (prevIdx < 0) return true;
      const prev = getSafeToken(prevIdx);
      return prev.type !== "name" && prev.type !== "regexp" && prev.type !== "close" && prev.type !== "asterisk";
    };
    const isHashPrefix = () => isNonSpecialPatternChar(tokenIndex, "#");
    const isGroupOpen = () => tokens[tokenIndex].type === "open";
    const isGroupClose = () => tokens[tokenIndex].type === "close";
    const isIPv6Open = () => isNonSpecialPatternChar(tokenIndex, "[");
    const isIPv6Close = () => isNonSpecialPatternChar(tokenIndex, "]");

    const nextIsAuthoritySlashes = () =>
      isNonSpecialPatternChar(tokenIndex + 1, "/") &&
      isNonSpecialPatternChar(tokenIndex + 2, "/");

    const isIdentityTerminator = () => isNonSpecialPatternChar(tokenIndex, "@");

    const makeComponentString = () => {
      const token = tokens[tokenIndex];
      const startOffset = getSafeToken(componentStart).index;
      return input.slice(startOffset, token.index);
    };

    const rewind = () => {
      tokenIndex = componentStart;
      tokenIncrement = 0;
    };

    const rewindAndSetState = (newState) => {
      rewind();
      state = newState;
    };

    const computeProtocolMatchesSpecialSchemeFlag = () => {
      const protocolStr = makeComponentString();
      const comp = compileComponent(protocolStr, canonicalizeProtocol, DEFAULT_OPTIONS);
      protocolMatchesSpecial = Object.keys(SPECIAL_SCHEMES).some((s) => comp.regexp.test(s));
    };

    const changeState = (newState, skip) => {
      if (state !== "init" && state !== "authority" && state !== "done") {
        result[state] = makeComponentString();
      }
      if (state !== "init" && newState !== "done") {
        if (
          (state === "protocol" || state === "authority" || state === "username" || state === "password") &&
          (newState === "port" || newState === "pathname" || newState === "search" || newState === "hash")
        ) {
          result.hostname ??= "";
        }
        if (
          (state === "protocol" || state === "authority" || state === "username" || state === "password" || state === "hostname") &&
          (newState === "pathname" || newState === "search" || newState === "hash")
        ) {
          result.port ??= "";
        }
        if (
          (state === "protocol" || state === "authority" || state === "username" || state === "password" || state === "hostname" || state === "port") &&
          (newState === "search" || newState === "hash")
        ) {
          result.pathname ??= protocolMatchesSpecial ? "/" : "";
        }
        if (
          (state === "protocol" || state === "authority" || state === "username" || state === "password" || state === "hostname" || state === "port" || state === "pathname") &&
          newState === "hash"
        ) {
          result.search ??= "";
        }
      }
      state = newState;
      tokenIndex += skip;
      componentStart = tokenIndex;
      tokenIncrement = 0;
    };

    while (tokenIndex < tokens.length) {
      tokenIncrement = 1;
      if (tokens[tokenIndex].type === "end") {
        if (state === "init") {
          rewind();
          if (isHashPrefix()) {
            changeState("hash", 1);
          } else if (isSearchPrefix()) {
            changeState("search", 1);
          } else {
            changeState("pathname", 0);
          }
          continue;
        }
        if (state === "authority") {
          rewindAndSetState("hostname");
          continue;
        }
        changeState("done", 0);
        break;
      }

      if (isGroupOpen()) {
        groupDepth += 1;
        tokenIndex += tokenIncrement;
        continue;
      }
      if (groupDepth > 0) {
        if (isGroupClose()) groupDepth -= 1;
        tokenIndex += tokenIncrement;
        continue;
      }

      switch (state) {
        case "init":
          if (isProtocolSuffix()) {
            rewindAndSetState("protocol");
          }
          break;
        case "protocol":
          if (isProtocolSuffix()) {
            computeProtocolMatchesSpecialSchemeFlag();
            let nextState = "pathname";
            let skip = 1;
            if (nextIsAuthoritySlashes()) {
              nextState = "authority";
              skip = 3;
            } else if (protocolMatchesSpecial) {
              nextState = "authority";
            }
            changeState(nextState, skip);
          }
          break;
        case "authority":
          if (isIdentityTerminator()) {
            rewindAndSetState("username");
          } else if (isPathnameStart() || isSearchPrefix() || isHashPrefix()) {
            rewindAndSetState("hostname");
          }
          break;
        case "username":
          if (isPasswordPrefix()) {
            changeState("password", 1);
          } else if (isIdentityTerminator()) {
            changeState("hostname", 1);
          }
          break;
        case "password":
          if (isIdentityTerminator()) {
            changeState("hostname", 1);
          }
          break;
        case "hostname":
          if (isIPv6Open()) {
            hostnameIPv6BracketDepth += 1;
          } else if (isIPv6Close()) {
            hostnameIPv6BracketDepth -= 1;
          } else if (isPortPrefix() && hostnameIPv6BracketDepth === 0) {
            changeState("port", 1);
          } else if (isPathnameStart()) {
            changeState("pathname", 0);
          } else if (isSearchPrefix()) {
            changeState("search", 1);
          } else if (isHashPrefix()) {
            changeState("hash", 1);
          }
          break;
        case "port":
          if (isPathnameStart()) {
            changeState("pathname", 0);
          } else if (isSearchPrefix()) {
            changeState("search", 1);
          } else if (isHashPrefix()) {
            changeState("hash", 1);
          }
          break;
        case "pathname":
          if (isSearchPrefix()) {
            changeState("search", 1);
          } else if (isHashPrefix()) {
            changeState("hash", 1);
          }
          break;
        case "search":
          if (isHashPrefix()) {
            changeState("hash", 1);
          }
          break;
        case "hash":
          break;
        default:
          break;
      }

      tokenIndex += tokenIncrement;
    }

    // Strip any explicit baseURL-less trailing default empty port if hostname was given alone.
    if (result.hostname !== undefined && result.port === undefined) {
      result.port = "";
    }

    return result;
  };

  // ---------------------------------------------------------------------------
  // URLPatternInit Processor (WHATWG URLPattern §3.1)
  // ---------------------------------------------------------------------------

  const isAbsolutePathname = (pathname, type) => {
    if (pathname === "") return false;
    if (pathname[0] === "/") return true;
    if (type === "url") return false;
    if (pathname.length >= 2 && pathname[0] === "\\" && pathname[1] === "/") return true;
    if (pathname.length >= 2 && pathname[0] === "{" && pathname[1] === "/") return true;
    return false;
  };

  const processURLPatternInit = (init, type, protocol, username, password, hostname, port, pathname, search, hash) => {
    const result = {
      protocol,
      username,
      password,
      hostname,
      port,
      pathname,
      search,
      hash,
    };

    let baseURL = null;
    if (init.baseURL !== undefined) {
      try {
        baseURL = new URL(init.baseURL);
      } catch {
        throw invalidPatternError(`Invalid baseURL '${init.baseURL}'`);
      }

      const hasProtocol = init.protocol !== undefined;
      const hasUsername = init.username !== undefined;
      const hasPassword = init.password !== undefined;
      const hasHostname = init.hostname !== undefined;
      const hasPort = init.port !== undefined;
      const hasPathname = init.pathname !== undefined;
      const hasSearch = init.search !== undefined;
      const hasHash = init.hash !== undefined;

      if (!hasProtocol) {
        result.protocol = processBaseURLString(baseURL.protocol.slice(0, -1), type);
      }
      if (
        type !== "pattern" &&
        !hasProtocol &&
        !hasHostname &&
        !hasPort &&
        !hasUsername
      ) {
        result.username = processBaseURLString(baseURL.username, type);
      }
      if (
        type !== "pattern" &&
        !hasProtocol &&
        !hasHostname &&
        !hasPort &&
        !hasUsername &&
        !hasPassword
      ) {
        result.password = processBaseURLString(baseURL.password, type);
      }
      if (!hasProtocol && !hasHostname) {
        result.hostname = processBaseURLString(baseURL.hostname, type);
      }
      if (!hasProtocol && !hasHostname && !hasPort) {
        result.port = baseURL.port;
      }
      if (!hasProtocol && !hasHostname && !hasPort && !hasPathname) {
        result.pathname = processBaseURLString(baseURL.pathname, type);
      }
      if (!hasProtocol && !hasHostname && !hasPort && !hasPathname && !hasSearch) {
        const baseSearch = baseURL.search.startsWith("?") ? baseURL.search.slice(1) : baseURL.search;
        result.search = processBaseURLString(baseSearch, type);
      }
      if (!hasProtocol && !hasHostname && !hasPort && !hasPathname && !hasSearch && !hasHash) {
        const baseHash = baseURL.hash.startsWith("#") ? baseURL.hash.slice(1) : baseURL.hash;
        result.hash = processBaseURLString(baseHash, type);
      }
    }

    if (init.protocol !== undefined) {
      result.protocol = processProtocolForInit(init.protocol, type);
    }
    if (type !== "pattern" && init.protocol === undefined && result.protocol === undefined) {
      result.protocol = "";
    }
    if (init.username !== undefined) {
      result.username = processUsernameForInit(init.username, type);
    }
    if (init.password !== undefined) {
      result.password = processPasswordForInit(init.password, type);
    }
    if (init.hostname !== undefined) {
      result.hostname = processHostnameForInit(init.hostname, type);
    }

    const basePort = result.port;
    if (init.port !== undefined) {
      result.port = processPortForInit(init.port, result.protocol, type);
    } else if (basePort !== undefined && result.protocol !== undefined && type !== "pattern") {
      result.port = canonicalizePort(basePort, result.protocol);
    }

    if (init.pathname !== undefined) {
      let pathVal = init.pathname;
      if (
        baseURL !== null &&
        !isAbsolutePathname(pathVal, type) &&
        isSpecialScheme(baseURL.protocol.slice(0, -1))
      ) {
        const basePath = processBaseURLString(baseURL.pathname, type);
        const slashIdx = basePath.lastIndexOf("/");
        if (slashIdx !== -1) {
          pathVal = basePath.slice(0, slashIdx + 1) + pathVal;
        }
      }
      result.pathname = processPathnameForInit(pathVal, result.protocol, type);
    }

    if (init.search !== undefined) {
      result.search = processSearchForInit(init.search, type);
    }
    if (init.hash !== undefined) {
      result.hash = processHashForInit(init.hash, type);
    }

    return result;
  };

  const readInitDict = (source) => {
    const out = {};
    for (const key of INIT_KEYS) {
      const value = source[key];
      if (value !== undefined) {
        out[key] = toUSVString(value);
      }
    }
    return out;
  };

  const protocolComponentMatchesSpecial = (protocolComponent) =>
    Object.keys(SPECIAL_SCHEMES).some((scheme) => protocolComponent.regexp.test(scheme));

  const hostnamePatternIsIPv6 = (input) => {
    if (input.length < 2) return false;
    if (input[0] === "[") return true;
    if (input[0] === "{" && input[1] === "[") return true;
    if (input[0] === "\\" && input[1] === "[") return true;
    return false;
  };

  const buildComponentResult = (component, input) => {
    const match = component.regexp.exec(input);
    if (match === null) return null;
    const groups = {};
    for (let i = 0; i < component.groupNameList.length; i += 1) {
      groups[component.groupNameList[i]] = match[i + 1];
    }
    return { groups, input };
  };

  const validateInputArg = (value, name) => {
    if (value === undefined || value === null) return "dict";
    if (typeof value === "string") return "string";
    if (typeof value === "object") return "dict";
    throw new codes.ERR_INVALID_ARG_TYPE(name, ["string", "Object"], value);
  };

  const validateOptionsArg = (value, name) => {
    if (value === undefined || value === null) return {};
    if (typeof value === "object") return value;
    throw new codes.ERR_INVALID_ARG_TYPE(name, "Object", value);
  };

  // ---------------------------------------------------------------------------
  // URLPattern Constructor & Prototype
  // ---------------------------------------------------------------------------

  function URLPattern(input, baseURLOrOptions, optionsArg) {
    if (new.target === undefined) {
      throw constructRequiredError();
    }

    let rawInput = {};
    let baseURL;
    let rawOptions = {};

    if (arguments.length === 0) {
      rawInput = {};
    } else {
      const inputKind = validateInputArg(input, "input");
      rawInput = input === undefined || input === null ? {} : input;

      if (arguments.length === 2) {
        if (baseURLOrOptions === undefined || baseURLOrOptions === null) {
          rawOptions = {};
        } else if (typeof baseURLOrOptions === "string") {
          baseURL = baseURLOrOptions;
        } else if (typeof baseURLOrOptions === "object") {
          rawOptions = baseURLOrOptions;
        } else {
          throw new codes.ERR_INVALID_ARG_TYPE("baseURL", ["string", "Object"], baseURLOrOptions);
        }
      } else if (arguments.length >= 3) {
        baseURL = toUSVString(baseURLOrOptions);
        rawOptions = validateOptionsArg(optionsArg, "options");
      }

      if (inputKind === "dict" && baseURL !== undefined) {
        throw invalidPatternError("Cannot provide baseURL with a URLPatternInit dictionary");
      }
    }

    let init;
    if (typeof rawInput === "string") {
      init = parseConstructorString(toUSVString(rawInput));
      if (baseURL === undefined && init.protocol === undefined) {
        throw invalidPatternError("Relative URLPattern requires a baseURL");
      }
      if (baseURL !== undefined) {
        init.baseURL = baseURL;
      }
    } else {
      init = readInitDict(rawInput);
    }

    const ignoreCase = Boolean(rawOptions.ignoreCase);

    const processed = processURLPatternInit(
      init,
      "pattern",
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
      undefined,
    );

    const protocolComp = compileComponent(
      processed.protocol,
      canonicalizeProtocol,
      DEFAULT_OPTIONS,
    );
    // Strip default port if protocol matches a single special scheme with a fixed default port.
    for (const scheme of Object.keys(SPECIAL_SCHEMES)) {
      const defaultPort = SPECIAL_SCHEMES[scheme];
      if (
        defaultPort !== "" &&
        protocolComp.patternString === scheme &&
        processed.port === defaultPort
      ) {
        processed.port = "";
      }
    }
    const usernameComp = compileComponent(
      processed.username,
      canonicalizeUsername,
      DEFAULT_OPTIONS,
    );
    const passwordComp = compileComponent(
      processed.password,
      canonicalizePassword,
      DEFAULT_OPTIONS,
    );
    const hostnameVal = processed.hostname === undefined ? "*" : processed.hostname;
    const hostnameEncoder = hostnamePatternIsIPv6(hostnameVal)
      ? canonicalizeIPv6Hostname
      : canonicalizeHostname;
    const hostnameComp = compileComponent(
      processed.hostname,
      hostnameEncoder,
      HOSTNAME_OPTIONS,
    );
    const portComp = compileComponent(
      processed.port,
      (value) => canonicalizePort(value, undefined),
      DEFAULT_OPTIONS,
    );
    const isSpecial = protocolComponentMatchesSpecial(protocolComp);
    const pathnameOptions = isSpecial
      ? { ...PATHNAME_OPTIONS, ignoreCase }
      : { ...DEFAULT_OPTIONS, ignoreCase };
    const pathnameEncoder = isSpecial ? canonicalizePathname : canonicalizeOpaquePathname;
    const pathnameComp = compileComponent(
      processed.pathname,
      pathnameEncoder,
      pathnameOptions,
    );
    const searchComp = compileComponent(
      processed.search,
      canonicalizeSearch,
      { ...DEFAULT_OPTIONS, ignoreCase },
    );
    const hashComp = compileComponent(
      processed.hash,
      canonicalizeHash,
      { ...DEFAULT_OPTIONS, ignoreCase },
    );

    const hasRegExpGroups =
      protocolComp.hasRegExpGroups ||
      usernameComp.hasRegExpGroups ||
      passwordComp.hasRegExpGroups ||
      hostnameComp.hasRegExpGroups ||
      portComp.hasRegExpGroups ||
      pathnameComp.hasRegExpGroups ||
      searchComp.hasRegExpGroups ||
      hashComp.hasRegExpGroups;

    patternState.set(this, {
      protocol: protocolComp,
      username: usernameComp,
      password: passwordComp,
      hostname: hostnameComp,
      port: portComp,
      pathname: pathnameComp,
      search: searchComp,
      hash: hashComp,
      hasRegExpGroups,
    });
  }

  const matchPattern = (state, inputArg, baseURLArg, hasBaseURL) => {
    const inputKind = validateInputArg(inputArg, "input");

    let baseURL;
    if (hasBaseURL && baseURLArg !== undefined) {
      if (baseURLArg !== null && typeof baseURLArg !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("baseURL", "string", baseURLArg);
      }
      baseURL = toUSVString(baseURLArg);
    }

    let protocol = "";
    let username = "";
    let password = "";
    let hostname = "";
    let port = "";
    let pathname = "";
    let search = "";
    let hash = "";
    let inputs;

    if (inputKind === "dict") {
      if (baseURL !== undefined) {
        throw operationFailedError("Cannot provide baseURL with a URLPatternInit input");
      }
      const rawDict = inputArg === undefined || inputArg === null ? {} : inputArg;
      const cleanInit = readInitDict(rawDict);
      inputs = [cleanInit];

      let processed;
      try {
        processed = processURLPatternInit(
          cleanInit,
          "url",
          "",
          "",
          "",
          "",
          "",
          "",
          "",
          "",
        );
      } catch {
        return null;
      }

      protocol = processed.protocol;
      username = processed.username;
      password = processed.password;
      hostname = processed.hostname;
      port = processed.port;
      pathname = processed.pathname;
      search = processed.search;
      hash = processed.hash;
    } else {
      const inputStr = toUSVString(inputArg);
      inputs = baseURL !== undefined ? [inputStr, baseURL] : [inputStr];
      let url;
      try {
        url = baseURL !== undefined ? new URL(inputStr, baseURL) : new URL(inputStr);
      } catch {
        return null;
      }
      protocol = url.protocol.slice(0, -1);
      username = url.username;
      password = url.password;
      hostname = url.hostname;
      port = url.port;
      pathname = url.pathname;
      search = url.search.startsWith("?") ? url.search.slice(1) : url.search;
      hash = url.hash.startsWith("#") ? url.hash.slice(1) : url.hash;
    }

    const protocolResult = buildComponentResult(state.protocol, protocol);
    if (protocolResult === null) return null;
    const usernameResult = buildComponentResult(state.username, username);
    if (usernameResult === null) return null;
    const passwordResult = buildComponentResult(state.password, password);
    if (passwordResult === null) return null;
    const hostnameResult = buildComponentResult(state.hostname, hostname);
    if (hostnameResult === null) return null;
    const portResult = buildComponentResult(state.port, port);
    if (portResult === null) return null;
    const pathnameResult = buildComponentResult(state.pathname, pathname);
    if (pathnameResult === null) return null;
    const searchResult = buildComponentResult(state.search, search);
    if (searchResult === null) return null;
    const hashResult = buildComponentResult(state.hash, hash);
    if (hashResult === null) return null;

    // Exact key order expected by Node's test-urlpattern.js.
    return {
      hash: hashResult,
      hostname: hostnameResult,
      inputs,
      password: passwordResult,
      pathname: pathnameResult,
      port: portResult,
      protocol: protocolResult,
      search: searchResult,
      username: usernameResult,
    };
  };

  for (const key of COMPONENT_KEYS) {
    Object.defineProperty(URLPattern.prototype, key, {
      configurable: true,
      enumerable: true,
      get() {
        return stateOf(this)[key].patternString;
      },
    });
  }

  Object.defineProperty(URLPattern.prototype, "hasRegExpGroups", {
    configurable: true,
    enumerable: true,
    get() {
      return stateOf(this).hasRegExpGroups;
    },
  });

  URLPattern.prototype.exec = function exec(input, baseURL) {
    const state = stateOf(this);
    return matchPattern(state, input, baseURL, arguments.length >= 2);
  };

  URLPattern.prototype.test = function test(input, baseURL) {
    const state = stateOf(this);
    return matchPattern(state, input, baseURL, arguments.length >= 2) !== null;
  };

  Object.defineProperty(URLPattern.prototype, Symbol.toStringTag, {
    __proto__: null,
    configurable: true,
    enumerable: false,
    writable: false,
    value: "URLPattern",
  });

  module.exports = { URLPattern };
})();
