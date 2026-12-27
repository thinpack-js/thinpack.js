(() => {
  const { ops } = globalThis.__thinpack.core;
  const cache = Object.create(null);
  // Node keeps built-in records out of `require.cache`/`Module._cache`; evicting
  // cache entries must not re-evaluate a builtin (and re-register its bindings).
  const builtinRecords = Object.create(null);
  const builtinCache = new Map();
  const isPacked = ops.op_loader_is_packed();
  const virtualRootPrefix = `${ops.op_loader_virtual_root()}/`;
  const packedTargetCache = isPacked ? new Map() : null;
  const split = (raw) => {
    const first = raw.indexOf("\0");
    const second = raw.indexOf("\0", first + 1);
    const third = raw.indexOf("\0", second + 1);
    return [
      raw.slice(0, first),
      raw.slice(first + 1, second),
      raw.slice(second + 1, third),
      raw.slice(third + 1),
    ];
  };

  // Module ids are native host paths when the app runs from disk, and POSIX
  // `/__thinpack__/...` payload paths when it runs from a packed binary.
  const lastSeparator = (filename) => filename[0] === "/"
    ? filename.lastIndexOf("/")
    : Math.max(filename.lastIndexOf("/"), filename.lastIndexOf("\\"));
  const dirname = (filename) => {
    const slash = lastSeparator(filename);
    if (slash < 0) return ".";
    return slash === 0 ? "/" : filename.slice(0, slash);
  };

  const fail = (code, message) => {
    const error = new Error(message);
    error.code = code;
    // Mark the property so the engine preserves `code` when the error crosses
    // an execution boundary.
    Object.defineProperty(error, Symbol.for("errorAdditionalPropertyKeys"), {
      value: ["code"],
    });
    return error;
  };

  const report = (stack) => {
    if (stack === null) return "";
    const entries = [];
    for (let node = stack; node !== null; node = node.prev) entries.push("- " + node.id);
    entries.reverse();
    return "\nRequire stack:\n" + entries.join("\n");
  };

  // A CommonJS file that contains ESM syntax fails in the compiler, and the
  // engine's message alone names neither the file nor the format it was read
  // as. Keep the engine message and add both, plus the two ways to ask for ESM.
  const compileFailure = (failure, id) => {
    if (!(failure instanceof SyntaxError)) return failure;
    const frames = String(failure.stack).split("\n").slice(1);
    const isTs = id.endsWith(".ts") || id.endsWith(".cts");
    const esmExt = isTs ? ".mts" : ".mjs";
    failure.message = `${failure.message} (${id}, loaded as CommonJS)`;
    failure.stack = [
      `${failure.name}: ${failure.message}`,
      `${id} is loaded as CommonJS; if it is an ES module, rename it to ${esmExt} ` +
        `or add "type": "module" to the nearest package.json.`,
      ...frames,
    ].join("\n");
    return failure;
  };

  // CommonJS `module.require` is bound to the module whose record it belongs to.
  // It shares the module's require stack so failures report the same chain as
  // the wrapper's `require`; a built-in Module instance keeps its own method.
  const bindModuleRequire = (module, id, stack) => {
    if (typeof module.require === "function") return;
    const moduleStack = { id, prev: stack };
    Object.defineProperty(module, "require", {
      value: function require(specifier) {
        return load(specifier, id, moduleStack);
      },
      writable: true,
      configurable: true,
    });
  };

  const invokeFactory = (module, id, factory, stack) => {
    bindModuleRequire(module, id, stack);
    // Node runs the wrapper with the initial `module.exports` as `this`, even when
    // the module later replaces `exports`.
    const exports = module.exports;
    return factory.call(
      exports,
      exports,
      makeRequire(id, { id, prev: stack }),
      module,
      id,
      dirname(id),
    );
  };

  // Compiles and runs one CommonJS source in an existing module record. Loading a
  // file and compiling caller-owned source share this half; callers own caching
  // and formats. Source arrives unwrapped; this adds the one wrapper. Node
  // compiles CommonJS scripts under their filesystem path, so stack frames keep
  // plain paths while ES modules retain their file URLs.
  const execute = (module, id, source, stack, transformed = false) => {
    const rewritten =
      !transformed && source.length > 65536
        ? ops.op_transform_large_scope_source(source)
        : "";
    const body = rewritten || source;
    if (!transformed && body.includes("sourceMappingURL")) {
      const sourceKey = canonicalSourceKey(id);
      inMemorySources.set(sourceKey, body);
      sourceMapCache.delete(sourceKey);
    }
    const code =
      "(function (exports, require, module, __filename, __dirname) {" +
      body +
      "\n})";
    const [factory, error] = globalThis.__thinpack.core.evalContext(code, id);
    if (error) {
      throw error.isCompileError ? compileFailure(error.thrown, id) : error.thrown;
    }

    return invokeFactory(module, id, factory, stack);
  };

  // What `evaluate` already read for a record whose extension handler is a
  // wrapper: its source and the require stack the load path built. A wrapper
  // delegates files it does not transform to `defaultJs`, which compiles that
  // source through `_compile`. The synchronous handler call owns the entry.
  const handlerLoads = new WeakMap();

  // The half `Module.prototype._compile` and a delegated default `.js` handler
  // share: compile caller-owned source into an existing module record. A module
  // the loader is not loading has no require stack of its own.
  const compile = (module, id, source) => {
    const pending = handlerLoads.get(module);
    return execute(
      module,
      id,
      source,
      pending === undefined ? null : pending.stack,
    );
  };

  // Node hands `require.extensions` a Module whose `_compile` compiles the source
  // a wrapper supplies. Hooks such as pirates replace that method to transform
  // what the default loader reads, so the record carries it on its prototype.
  const modulePrototype = {
    _compile(source, filename) {
      return compile(this, String(filename), source);
    },
  };

  // `require.extensions`/`Module._extensions`. JSON and native addons are
  // sentinels that keep the loader's own parse path. `.js` keeps Node's default
  // loader: a wrapper stores the handler it replaced and delegates the files it
  // passes through. CommonJS source arrives unwrapped, so this never reads the
  // file again. `evaluate` recognises the default and never needs the map.
  const defaultJs = (module, filename) => {
    const pending = handlerLoads.get(module);
    if (pending === undefined) {
      throw fail("ERR_INTERNAL_LOADER", "the default .js loader has no source for " + filename);
    }
    module._compile(pending.source, String(filename));
  };
  const defaultJson = () => {};
  const defaultNode = () => {};
  const extensions = {
    ".js": defaultJs,
    ".json": defaultJson,
    ".node": defaultNode,
  };

  const extensionHandler = (filename) => {
    const base = filename.slice(lastSeparator(filename) + 1);
    for (let index = base.indexOf("."); index !== -1; index = base.indexOf(".", index + 1)) {
      const handler = extensions[base.slice(index)];
      if (handler !== undefined) return handler;
    }
    return defaultJs;
  };

  const evaluate = (kind, id, url, source, stack, parent = null, isMain = false) => {
    const module = {
      __proto__: modulePrototype,
      id,
      filename: id,
      exports: {},
      loaded: false,
      // Node keeps the first requiring module; the entry module has no parent.
      parent: parent === null ? null : cache[parent] ?? null,
    };
    bindModuleRequire(module, id, stack);
    const records = kind === "b" ? builtinRecords : cache;
    if (isMain) {
      mainModule = module;
      if (globalThis.process !== undefined) globalThis.process.mainModule = module;
    }
    records[id] = module;

    try {
      const handler = kind === "f" || kind === "j" || kind === "n"
        ? extensionHandler(id)
        : defaultJs;
      if (handler !== defaultJs && handler !== defaultJson && handler !== defaultNode) {
        // A wrapper only delegates during this call, so release the load however
        // the handler returns.
        handlerLoads.set(module, { source, stack });
        try {
          handler(module, id);
        } finally {
          handlerLoads.delete(module);
        }
      } else if (kind === "n") {
        module.exports = globalThis.__thinpack.core.loadNativeAddon(
          id,
          ops.op_require_source_bytes(url),
        );
      } else if (kind === "j" || handler === defaultJson) {
        module.exports = JSON.parse(source);
      } else {
        execute(module, id, source, stack, kind === "f");
      }
    } catch (failure) {
      delete records[id];
      throw failure;
    }
    module.loaded = true;
    return module.exports;
  };

  const evaluateFactory = (kind, id, factory, stack, parent = null, isMain = false) => {
    const isBuiltin = kind === "b";
    const module = {
      __proto__: modulePrototype,
      id,
      filename: id,
      exports: {},
      loaded: false,
      parent: isBuiltin || parent === null ? null : cache[parent] ?? null,
    };
    bindModuleRequire(module, id, stack);
    const records = isBuiltin ? builtinRecords : cache;
    if (isMain && !isBuiltin) {
      mainModule = module;
      if (globalThis.process !== undefined) globalThis.process.mainModule = module;
    }
    records[id] = module;
    globalThis.__thinpack.core.recordCjsFile(id);
    try {
      invokeFactory(module, id, factory, stack);
    } catch (failure) {
      delete records[id];
      throw failure;
    }
    module.loaded = true;
    return module.exports;
  };

  const loadTarget = ({ kind, id, url }, parent, stack, isMain) => {
    const cached = (kind === "b" ? builtinRecords : cache)[id];
    if (cached !== undefined) return cached.exports;
    switch (kind) {
      case "f":
        if (isPacked && id.startsWith(virtualRootPrefix) && extensionHandler(id) === defaultJs) {
          const factory = ops.op_require_bytecode(url);
          if (typeof factory === "function") {
            return evaluateFactory(kind, id, factory, stack, parent, isMain);
          }
        }
        return evaluate(
          kind,
          id,
          url,
          ops.op_require_source(url, false),
          stack,
          parent,
          isMain,
        );
      case "b": {
        const factory = ops.op_require_bytecode(url);
        if (typeof factory === "function") {
          return evaluateFactory("b", id, factory, stack, null, isMain);
        }
        return evaluate(
          kind,
          id,
          url,
          ops.op_require_source(url, false),
          stack,
          null,
          isMain,
        );
      }
      case "j":
        return evaluate(
          kind,
          id,
          url,
          ops.op_require_source(url, true),
          stack,
          parent,
          isMain,
        );
      case "t":
      case "T":
      case "M": {
        if (extensionHandler(id) !== defaultJs) {
          return evaluate(
            "f",
            id,
            url,
            ops.op_require_source(url, false),
            stack,
            parent,
            isMain,
          );
        }
        const strip = ops.op_module_strip_typescript_types;
        if (kind !== "t" && typeof strip === "function") {
          if (kind === "M") {
            return requireEsm(id, url, parent);
          }
          const stripped = strip(ops.op_require_source(url, false), id);
          const source = ops.op_rewrite_source(stripped) || stripped;
          return evaluate("v", id, url, source, stack, parent, isMain);
        }
        throw fail(
          "ERR_UNKNOWN_FILE_EXTENSION",
          `${id}: TypeScript outside the packed payload is not type-stripped; pack the app instead of running its source`,
        );
      }
      case "m":
        return requireEsm(id, url, parent);
      case "n":
        return evaluate("n", id, url, "", stack, parent, isMain);
      default:
        throw fail("ERR_INTERNAL_LOADER", "unexpected loader reply: " + kind);
    }
  };

  const cacheLocal = (localCache, request, kind, id) => {
    if (localCache === null || kind !== "f" || localCache.size >= 16384) return;
    const record = cache[id];
    if (record !== undefined) localCache.set(request, { id, record });
  };

  const load = (specifier, parent, stack, isMain = false, localCache = null) => {
    const request = typeof specifier === "string" ? specifier : String(specifier);
    const builtin = builtinCache.get(request);
    if (builtin !== undefined) {
      const cached = builtinRecords[builtin];
      if (cached !== undefined) return cached.exports;
      return loadTarget({ kind: "b", id: builtin, url: builtin }, parent, stack, isMain);
    }

    const key = packedTargetCache !== null && parent.startsWith(virtualRootPrefix)
      ? parent + "\0" + request
      : null;
    if (key !== null) {
      const target = packedTargetCache.get(key);
      if (target !== undefined) {
        const cached = cache[target.id];
        if (cached !== undefined) {
          cacheLocal(localCache, request, target.kind, target.id);
          return cached.exports;
        }
        // A cache eviction re-runs the extension handler. A failing handler
        // leaves the next request to resolve normally.
        packedTargetCache.delete(key);
        const exports = loadTarget(target, parent, stack, isMain);
        packedTargetCache.set(key, target);
        cacheLocal(localCache, request, target.kind, target.id);
        return exports;
      }
    }

    const [kind, id, url] = split(ops.op_require_target(request, parent));
    if (kind === "e") {
      if (id === "MODULE_NOT_FOUND") {
        throw fail(id, "Cannot find module '" + request + "'" + report(stack));
      }
      throw fail(id, url);
    }
    if (kind === "b") builtinCache.set(request, id);
    const target = { kind, id, url };
    const exports = loadTarget(target, parent, stack, isMain);
    if (key !== null && id.startsWith(virtualRootPrefix) && packedTargetCache.size < 16384) {
      packedTargetCache.set(key, target);
    }
    cacheLocal(localCache, request, kind, id);
    return exports;
  };
  const requireEsm = (filename, url, parent) => {
    let exports;
    try {
      exports = globalThis.__thinpack.core.requireEsm(url);
    } catch (error) {
      // The engine tags top-level await with the standard `code\0detail`
      // message prefix and/or a `code` property.
      const code = error?.code ?? String(error?.message ?? "").split("\0")[0];
      if (code === "ERR_REQUIRE_ASYNC_MODULE") {
        throw fail(
          code,
          "require() cannot be used on an ES module with top-level await: " + filename,
        );
      }
      throw error;
    }
    const module = {
      id: filename,
      filename,
      exports,
      loaded: true,
      parent: parent ? cache[parent] ?? null : null,
    };
    cache[filename] = module;
    return exports;
  };
  let mainModule = null;

  let moduleGlobalPaths;
  const moduleGlobalPathsNow = () =>
    moduleGlobalPaths ??= ops.op_module_global_paths().split("\0").filter(Boolean);
  const lookupPaths = (request, parent) => {
    if (typeof request !== "string") {
      const { codes } = globalThis.__thinpack_require__(
        "node:thinpack/internal/errors",
      );
      throw new codes.ERR_INVALID_ARG_TYPE("request", "string", request);
    }
    const reply = ops.op_module_lookup_paths(
      request,
      parent,
      moduleGlobalPathsNow().join("\0"),
    );
    return reply === "n" ? null : reply.slice(2).split("\0");
  };

  const argumentError = (name, expected, value) => {
    const { codes } = globalThis.__thinpack_require__(
      "node:thinpack/internal/errors",
    );
    return new codes.ERR_INVALID_ARG_TYPE(name, expected, value);
  };

  // Node's `isRelative`: a `.`/`..` request or one starting with `./`, `../`
  // or the Windows separators. Accepting `.\\` everywhere only changes which
  // error a malformed path list reports on a non-Windows host.
  const isRelative = (specifier) =>
    typeof specifier === "string" &&
    specifier[0] === "." &&
    (specifier.length === 1 ||
      specifier === ".." ||
      specifier.startsWith("./") ||
      specifier.startsWith("../") ||
      specifier.startsWith(".\\") ||
      specifier.startsWith("..\\"));

  const makeRequire = (filename, stack) => {
    // Only absolute parents ignore `process.chdir()` when resolving relative
    // requests; `[eval]`, `[worker eval]`, and relative `createRequire` bases
    // must keep resolving through `op_require_target`.
    const isAbsoluteParent = filename[0] === "/" ||
      (filename.length >= 3 && filename.charCodeAt(1) === 58 &&
        (filename.charCodeAt(2) === 92 || filename.charCodeAt(2) === 47));
    const localCache = isAbsoluteParent ? new Map() : null;
    const require = function require(specifier) {
      if (localCache !== null && typeof specifier === "string") {
        const entry = localCache.get(specifier);
        if (entry !== undefined) {
          const record = cache[entry.id];
          if (record === entry.record) return record.exports;
          localCache.delete(specifier);
        }
      }
      return load(specifier, filename, stack, false, localCache);
    };
    const resolve = (specifier, options) => {
      const paths = options !== null && typeof options === "object"
        ? options.paths
        : undefined;
      if (paths === undefined) {
        return ops.op_require_resolve(specifier, filename);
      }
      if (!Array.isArray(paths)) {
        // Node resolves a builtin before it validates the options object.
        if (lookupPaths(specifier, filename) === null) {
          return ops.op_require_resolve(specifier, filename);
        }
        const { codes } = globalThis.__thinpack_require__(
          "node:thinpack/internal/errors",
        );
        throw new codes.ERR_INVALID_ARG_VALUE("options.paths", paths);
      }
      for (let index = 0; index < paths.length; index++) {
        if (typeof paths[index] === "string") continue;
        if (!isRelative(specifier)) {
          // Node resolves a builtin before it validates the options object.
          if (lookupPaths(specifier, filename) === null) {
            return ops.op_require_resolve(specifier, filename);
          }
          // `path.resolve` validates the single entry it receives, so the
          // index in Node's message is always zero.
          throw argumentError("paths[0]", "string", paths[index]);
        }
        // `_findPath` walks a relative search list, so only the entries before
        // an invalid one are searched.
        try {
          return ops.op_require_resolve_paths(
            specifier,
            filename,
            paths.slice(0, index),
          );
        } catch (error) {
          if (error.code === "MODULE_NOT_FOUND") {
            throw argumentError("paths", "array of strings", paths);
          }
          throw error;
        }
      }
      return ops.op_require_resolve_paths(specifier, filename, paths);
    };
    resolve.paths = (request) => lookupPaths(request, filename);
    require.resolve = resolve;
    require.extensions = extensions;
    require.cache = cache;
    require.main = mainModule ?? undefined;
    return require;
  };

  const runMainFile = (request) => {
    try {
      load(String(request), "", null, true);
    } catch (error) {
      // Node reports a top-level throw from the CommonJS main module through the
      // process listeners before the runtime gives up on it.
      const fatal = globalThis.process?._fatalException;
      if (!fatal || !fatal(error, false)) throw error;
    }
  };

  const runMain = () => {
    const [kind, id, url, source] = split(ops.op_entry());
    if (kind === "e") {
      throw fail(id, url);
    }
    if (kind === "v") {
      if (cache[id] === undefined) evaluate("v", id, url, source, null);
      const require = makeRequire(id, { id, prev: null });
      Object.defineProperty(globalThis, "require", {
        value: require,
        configurable: true,
        writable: true,
      });
      return;
    }
    runMainFile(id);
  };

  // --- Source Map v3 (lazy VLQ decoding, inline data: + external .map) ---
  const inMemorySources = new Map();
  const sourceMapCache = new Map();
  let vlqTable = null;
  let b64Table = null;
  let supportFallbackEnabled = false;
  let supportExplicit = false;
  let supportNodeModules = false;
  let supportGeneratedCode = false;

  const getVlqTable = () => {
    if (vlqTable !== null) return vlqTable;
    const table = new Int8Array(128);
    table.fill(-1);
    const chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for (let i = 0; i < chars.length; i++) {
      table[chars.charCodeAt(i)] = i;
    }
    vlqTable = table;
    return table;
  };

  const getB64Table = () => {
    if (b64Table !== null) return b64Table;
    const table = new Int8Array(128);
    table.set(getVlqTable());
    table[45] = 62; // '-'
    table[95] = 63; // '_'
    b64Table = table;
    return table;
  };

  const decodeUtf8 = (bytes) => {
    const len = bytes.length;
    let out = "";
    let i = 0;
    while (i < len) {
      const b0 = bytes[i++];
      if (b0 < 0x80) {
        out += String.fromCharCode(b0);
      } else if ((b0 & 0xe0) === 0xc0 && i < len) {
        const b1 = bytes[i++];
        out += String.fromCharCode(((b0 & 0x1f) << 6) | (b1 & 0x3f));
      } else if ((b0 & 0xf0) === 0xe0 && i + 1 < len) {
        const b1 = bytes[i++];
        const b2 = bytes[i++];
        out += String.fromCharCode(((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f));
      } else if ((b0 & 0xf8) === 0xf0 && i + 2 < len) {
        const b1 = bytes[i++];
        const b2 = bytes[i++];
        const b3 = bytes[i++];
        const cp = (((b0 & 0x07) << 18) | ((b1 & 0x3f) << 12) | ((b2 & 0x3f) << 6) | (b3 & 0x3f)) - 0x10000;
        out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
      } else {
        out += "\ufffd";
      }
    }
    return out;
  };

  const decodeBase64Utf8 = (input) => {
    const table = getB64Table();
    const out = new Uint8Array((input.length * 3) >>> 2);
    let outLen = 0;
    let acc = 0;
    let bits = 0;
    for (let i = 0; i < input.length; i++) {
      const ch = input.charCodeAt(i);
      if (ch === 61) break; // '='
      if (ch <= 32) continue;
      if (ch >= 128) return null;
      const val = table[ch];
      if (val < 0) return null;
      acc = (acc << 6) | val;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out[outLen++] = (acc >> bits) & 0xff;
      }
    }
    return decodeUtf8(out.subarray(0, outLen));
  };

  const decodeVlqSegment = (str, start, end, out) => {
    const table = getVlqTable();
    let idx = start;
    let count = 0;
    while (idx < end && count < 5) {
      let result = 0;
      let mult = 1;
      let cont = true;
      while (cont) {
        if (idx >= end) return -1;
        const code = str.charCodeAt(idx++);
        if (code >= 128) return -1;
        const digit = table[code];
        if (digit < 0) return -1;
        cont = (digit & 32) !== 0;
        result += (digit & 31) * mult;
        mult *= 32;
      }
      const neg = (result & 1) === 1;
      const mag = Math.floor(result / 2);
      out[count++] = neg ? (mag === 0 ? 0 : -mag) : mag;
    }
    return count;
  };

  const appendSectionEntries = (mappings, lineOffset, colOffset, srcBase, nameBase, entries) => {
    if (typeof mappings !== "string" || mappings.length === 0) return true;
    let genLine = lineOffset;
    let genCol = colOffset;
    let srcIdx = 0;
    let origLine = 0;
    let origCol = 0;
    let nameIdx = 0;
    const fields = [0, 0, 0, 0, 0];
    let sorted = true;
    let prevLine = entries.length >= 6 ? entries[entries.length - 6] : -1;
    let prevCol = entries.length >= 6 ? entries[entries.length - 5] : -1;
    let pos = 0;
    const len = mappings.length;
    while (pos < len) {
      const ch = mappings.charCodeAt(pos);
      if (ch === 59) { // ';'
        genLine += 1;
        genCol = 0;
        pos += 1;
        continue;
      }
      if (ch === 44) { // ','
        pos += 1;
        continue;
      }
      let segEnd = pos;
      while (segEnd < len) {
        const c = mappings.charCodeAt(segEnd);
        if (c === 44 || c === 59) break;
        segEnd += 1;
      }
      const count = decodeVlqSegment(mappings, pos, segEnd, fields);
      pos = segEnd;
      if (count < 1) continue;
      genCol += fields[0];
      if (genLine < prevLine || (genLine === prevLine && genCol < prevCol)) {
        sorted = false;
      }
      prevLine = genLine;
      prevCol = genCol;
      if (count >= 4) {
        srcIdx += fields[1];
        origLine += fields[2];
        origCol += fields[3];
        let mappedName = -1;
        if (count >= 5) {
          nameIdx += fields[4];
          mappedName = nameBase + nameIdx;
        }
        entries.push(genLine, genCol, srcBase + srcIdx, origLine, origCol, mappedName);
      } else {
        entries.push(genLine, genCol, -1, -1, -1, -1);
      }
    }
    return sorted;
  };

  const sortDecodedEntries = (entries) => {
    const count = entries.length / 6;
    const order = new Array(count);
    for (let i = 0; i < count; i++) order[i] = i;
    order.sort((a, b) => {
      const ai = a * 6;
      const bi = b * 6;
      const lineDiff = entries[ai] - entries[bi];
      if (lineDiff !== 0) return lineDiff;
      const colDiff = entries[ai + 1] - entries[bi + 1];
      return colDiff !== 0 ? colDiff : a - b;
    });
    const out = new Array(entries.length);
    for (let i = 0; i < count; i++) {
      const src = order[i] * 6;
      const dst = i * 6;
      out[dst] = entries[src];
      out[dst + 1] = entries[src + 1];
      out[dst + 2] = entries[src + 2];
      out[dst + 3] = entries[src + 3];
      out[dst + 4] = entries[src + 4];
      out[dst + 5] = entries[src + 5];
    }
    return out;
  };

  class SourceMap {
    #payload;
    #lineLengths;
    #decoded = null;

    constructor(payload = {}, options) {
      this.#payload = payload;
      if (options !== undefined && options !== null && typeof options === "object" &&
          Array.isArray(options.lineLengths)) {
        this.#lineLengths = options.lineLengths.slice();
      } else {
        this.#lineLengths = undefined;
      }
    }

    get payload() {
      return this.#payload;
    }

    get lineLengths() {
      return this.#lineLengths;
    }

    #ensureDecoded() {
      if (this.#decoded !== null) return this.#decoded;
      const payload = this.#payload;
      const entries = [];
      let sources = [];
      let names = [];
      let sorted = true;
      if (payload !== null && typeof payload === "object") {
        if (Array.isArray(payload.sections)) {
          for (let i = 0; i < payload.sections.length; i++) {
            const section = payload.sections[i];
            if (!section || !section.map || !section.offset) continue;
            const map = section.map;
            const srcBase = sources.length;
            const nameBase = names.length;
            if (Array.isArray(map.sources)) {
              for (let j = 0; j < map.sources.length; j++) sources.push(map.sources[j]);
            }
            if (Array.isArray(map.names)) {
              for (let j = 0; j < map.names.length; j++) names.push(map.names[j]);
            }
            const ok = appendSectionEntries(
              map.mappings,
              section.offset.line | 0,
              section.offset.column | 0,
              srcBase,
              nameBase,
              entries,
            );
            if (!ok) sorted = false;
          }
        } else {
          sources = Array.isArray(payload.sources) ? payload.sources : [];
          names = Array.isArray(payload.names) ? payload.names : [];
          sorted = appendSectionEntries(payload.mappings, 0, 0, 0, 0, entries);
        }
      }
      const finalEntries = sorted ? entries : sortDecodedEntries(entries);
      this.#decoded = { entries: finalEntries, sources, names };
      return this.#decoded;
    }

    findEntry(lineOffset, columnOffset) {
      const { entries, sources, names } = this.#ensureDecoded();
      const count = entries.length / 6;
      if (count === 0) return {};
      const targetLine = lineOffset | 0;
      const targetCol = columnOffset | 0;
      let lo = 0;
      let hi = count - 1;
      let best = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >>> 1;
        const base = mid * 6;
        const entryLine = entries[base];
        const entryCol = entries[base + 1];
        if (entryLine < targetLine || (entryLine === targetLine && entryCol <= targetCol)) {
          best = mid;
          lo = mid + 1;
        } else {
          hi = mid - 1;
        }
      }
      if (best === -1) return {};
      const base = best * 6;
      const srcIdx = entries[base + 2];
      if (srcIdx < 0) {
        return {
          generatedLine: entries[base],
          generatedColumn: entries[base + 1],
          originalSource: undefined,
          originalLine: undefined,
          originalColumn: undefined,
          name: undefined,
        };
      }
      const nameIdx = entries[base + 5];
      return {
        generatedLine: entries[base],
        generatedColumn: entries[base + 1],
        originalSource: sources[srcIdx],
        originalLine: entries[base + 3],
        originalColumn: entries[base + 4],
        name: nameIdx >= 0 ? names[nameIdx] : undefined,
      };
    }

    findOrigin(lineNumber, columnNumber) {
      const lineOffset = (lineNumber | 0) - 1;
      const columnOffset = (columnNumber | 0) - 1;
      const entry = this.findEntry(lineOffset, columnOffset);
      if (entry.originalSource === undefined) return {};
      const deltaLine = lineOffset - entry.generatedLine;
      const origLine = entry.originalLine + deltaLine + 1;
      const origCol = entry.originalColumn + (columnOffset - entry.generatedColumn) + 1;
      return {
        name: entry.name,
        fileName: entry.originalSource,
        lineNumber: origLine,
        columnNumber: origCol,
      };
    }
  }

  const normalizePosixPath = (input) => {
    const parts = input.split("/");
    const stack = [];
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      if (part === "" || part === ".") continue;
      if (part === "..") {
        if (stack.length > 0) stack.pop();
      } else {
        stack.push(part);
      }
    }
    return "/" + stack.join("/");
  };

  const toFileUrlString = (pathOrUrl) => {
    if (pathOrUrl.startsWith("file://")) return pathOrUrl;
    let normalized = pathOrUrl;
    if (/^[A-Za-z]:[\\/]/.test(normalized)) {
      normalized = "/" + normalized.replaceAll("\\", "/");
    } else if (normalized.includes("\\") && !normalized.startsWith("/")) {
      normalized = normalized.replaceAll("\\", "/");
    }
    if (!normalized.startsWith("/")) return pathOrUrl;
    const segments = normalizePosixPath(normalized).split("/");
    let out = "file://";
    for (let i = 1; i < segments.length; i++) {
      out += "/" + encodeURIComponent(segments[i]).replaceAll("%3A", ":");
    }
    return out;
  };

  const fromFileUrlString = (url) => {
    if (!url.startsWith("file://")) return url;
    let raw = url.slice(7);
    const queryIdx = raw.indexOf("?");
    if (queryIdx !== -1) raw = raw.slice(0, queryIdx);
    const hashIdx = raw.indexOf("#");
    if (hashIdx !== -1) raw = raw.slice(0, hashIdx);
    try {
      raw = decodeURIComponent(raw);
    } catch {
      // Preserve raw path on malformed percent escapes.
    }
    if (/^\/[A-Za-z]:\//.test(raw)) {
      return raw.slice(1).replaceAll("/", "\\");
    }
    return raw;
  };

  const canonicalSourceKey = (pathOrUrl) => {
    if (typeof pathOrUrl !== "string" || pathOrUrl.length === 0) return "";
    if (pathOrUrl.startsWith("file://")) {
      const queryIdx = pathOrUrl.indexOf("?");
      const hashIdx = pathOrUrl.indexOf("#");
      let end = pathOrUrl.length;
      if (queryIdx !== -1 && queryIdx < end) end = queryIdx;
      if (hashIdx !== -1 && hashIdx < end) end = hashIdx;
      return fromFileUrlString(pathOrUrl.slice(0, end));
    }
    return pathOrUrl;
  };

  const hasUrlScheme = (value) => /^[A-Za-z][A-Za-z0-9+.-]*:/.test(value);

  const resolveRelativePath = (baseFilePath, relativeRef) => {
    if (hasUrlScheme(relativeRef)) {
      return relativeRef;
    }
    if (relativeRef.startsWith("/")) {
      return toFileUrlString(relativeRef);
    }
    const baseDir = dirname(fromFileUrlString(baseFilePath));
    const joined = baseDir.endsWith("/") || baseDir.endsWith("\\")
      ? baseDir + relativeRef
      : baseDir + "/" + relativeRef;
    if (joined.startsWith("/") || /^[A-Za-z]:[\\/]/.test(joined)) {
      return toFileUrlString(joined);
    }
    return joined;
  };

  const extractSourceMappingURL = (source) => {
    let searchFrom = source.length;
    while (searchFrom >= 0) {
      const idx = source.lastIndexOf("sourceMappingURL=", searchFrom);
      if (idx === -1) return null;
      let prefixEnd = idx;
      while (prefixEnd > 0) {
        const ch = source.charCodeAt(prefixEnd - 1);
        if (ch !== 32 && ch !== 9) break;
        prefixEnd -= 1;
      }
      let lineEnd = idx + 17;
      while (lineEnd < source.length) {
        const ch = source.charCodeAt(lineEnd);
        if (ch === 10 || ch === 13) break;
        lineEnd += 1;
      }
      if (prefixEnd >= 3) {
        const marker = source.slice(prefixEnd - 3, prefixEnd);
        if (marker === "//#" || marker === "//@") {
          const raw = source.slice(idx + 17, lineEnd).trim();
          if (raw.length > 0 && !/[\s'"]/.test(raw)) return raw;
        } else if (marker === "/*#" || marker === "/*@") {
          const rest = source.slice(idx + 17, lineEnd).trim();
          if (rest.endsWith("*/")) {
            const raw = rest.slice(0, -2).trim();
            if (raw.length > 0 && !/[\s*'"]/.test(raw)) return raw;
          }
        }
      }
      searchFrom = idx - 1;
    }
    return null;
  };

  const parseDataUrlJson = (dataUrl) => {
    const comma = dataUrl.indexOf(",");
    if (comma === -1) return null;
    const meta = dataUrl.slice(5, comma).toLowerCase();
    const payload = dataUrl.slice(comma + 1);
    if (meta !== "" && !meta.includes("json")) return null;
    let text;
    if (meta.includes(";base64")) {
      text = decodeBase64Utf8(payload);
      if (text === null) return null;
    } else {
      try {
        text = decodeURIComponent(payload);
      } catch {
        return null;
      }
    }
    try {
      return JSON.parse(text);
    } catch {
      return null;
    }
  };

  const normalizeSourceMapPayload = (raw, basePath) => {
    if (raw === null || typeof raw !== "object" || raw.version !== 3) return null;
    if (Array.isArray(raw.sections)) {
      const normalizedSections = [];
      for (let i = 0; i < raw.sections.length; i++) {
        const section = raw.sections[i];
        if (!section || typeof section !== "object" || !section.map) continue;
        const inner = normalizeSourceMapPayload(section.map, basePath);
        if (inner !== null) {
          normalizedSections.push({ offset: section.offset, map: inner });
        }
      }
      return { ...raw, sections: normalizedSections };
    }
    const sourceRoot = typeof raw.sourceRoot === "string" ? raw.sourceRoot : "";
    const rawSources = Array.isArray(raw.sources) ? raw.sources : [];
    const resolvedSources = new Array(rawSources.length);
    for (let i = 0; i < rawSources.length; i++) {
      const entry = rawSources[i];
      if (typeof entry !== "string") {
        resolvedSources[i] = entry;
        continue;
      }
      const combined = sourceRoot !== "" && !hasUrlScheme(entry) && !entry.startsWith("/")
        ? (sourceRoot.endsWith("/") ? sourceRoot + entry : sourceRoot + "/" + entry)
        : entry;
      resolvedSources[i] = resolveRelativePath(basePath, combined);
    }
    if (Array.isArray(raw.sourcesContent)) {
      for (let i = 0; i < raw.sourcesContent.length && i < resolvedSources.length; i++) {
        const content = raw.sourcesContent[i];
        const sourceUrl = resolvedSources[i];
        if (typeof content === "string" && typeof sourceUrl === "string") {
          const displayPath = sourceUrl.startsWith("file://")
            ? fromFileUrlString(sourceUrl)
            : sourceUrl;
          ops.op_loader_record_source_map_content(displayPath, content);
          if (displayPath !== sourceUrl) {
            ops.op_loader_record_source_map_content(sourceUrl, content);
          }
        }
      }
    }
    return {
      ...raw,
      sourceRoot: "",
      sources: resolvedSources,
    };
  };

  const normalizeLoadedSourceMap = (raw, basePath) => {
    const normalized = normalizeSourceMapPayload(raw, basePath);
    return normalized !== null ? new SourceMap(normalized) : null;
  };

  const findSourceMap = (pathOrUrl) => {
    const key = canonicalSourceKey(pathOrUrl);
    if (key === "" || key.startsWith("node:") || key.startsWith("thinpack:") ||
        (key.startsWith("<") && key.endsWith(">"))) {
      return undefined;
    }
    if (sourceMapCache.has(key)) {
      return sourceMapCache.get(key) ?? undefined;
    }
    const source = inMemorySources.get(key) ?? ops.op_loader_read_text_file(key);
    if (typeof source !== "string") {
      sourceMapCache.set(key, null);
      return undefined;
    }
    const mappingUrl = extractSourceMappingURL(source);
    if (mappingUrl === null) {
      sourceMapCache.set(key, null);
      return undefined;
    }
    let parsed = null;
    let mapBasePath = key;
    if (mappingUrl.startsWith("data:")) {
      parsed = parseDataUrlJson(mappingUrl);
    } else {
      let decodedRef = mappingUrl;
      if (!hasUrlScheme(mappingUrl)) {
        try {
          decodedRef = decodeURIComponent(mappingUrl);
        } catch {
          decodedRef = mappingUrl;
        }
      }
      const resolvedUrl = resolveRelativePath(key, decodedRef);
      const mapPath = resolvedUrl.startsWith("file://")
        ? fromFileUrlString(resolvedUrl)
        : resolvedUrl;
      mapBasePath = mapPath;
      const mapText = ops.op_loader_read_text_file(mapPath);
      if (typeof mapText === "string") {
        try {
          parsed = JSON.parse(mapText);
        } catch {
          parsed = null;
        }
      }
    }
    const sm = parsed !== null ? normalizeLoadedSourceMap(parsed, mapBasePath) : null;
    sourceMapCache.set(key, sm);
    return sm ?? undefined;
  };

  const getSourceMapsSupport = () => {
    const enabled = globalThis.process !== undefined
      ? globalThis.process.sourceMapsEnabled === true
      : supportFallbackEnabled;
    if (supportExplicit && enabled === supportFallbackEnabled) {
      return Object.assign(Object.create(null), {
        enabled,
        nodeModules: supportNodeModules,
        generatedCode: supportGeneratedCode,
      });
    }
    if (!enabled) {
      return Object.assign(Object.create(null), {
        enabled: false,
        nodeModules: false,
        generatedCode: false,
      });
    }
    return Object.assign(Object.create(null), {
      enabled: true,
      nodeModules: true,
      generatedCode: true,
    });
  };

  const setSourceMapsSupport = (enabled, options) => {
    supportFallbackEnabled = enabled;
    supportExplicit = true;
    const opts = options !== null && typeof options === "object" ? options : null;
    supportNodeModules = opts !== null && opts.nodeModules === true;
    supportGeneratedCode = opts !== null && opts.generatedCode === true;
  };

  const remapStackFrame = (file, line, col, funcName) => {
    const useExplicit = supportExplicit && (
      globalThis.process === undefined ||
      (globalThis.process.sourceMapsEnabled === true) === supportFallbackEnabled
    );
    if (useExplicit && !supportNodeModules &&
        (file.includes("/node_modules/") || file.includes("\\node_modules\\"))) {
      return null;
    }
    const sm = findSourceMap(file);
    if (sm === undefined) return null;
    const origin = sm.findOrigin(line, col);
    if (!origin || typeof origin.fileName !== "string") return null;
    const displayFile = origin.fileName.startsWith("file://")
      ? fromFileUrlString(origin.fileName)
      : origin.fileName;
    const mappedFuncName = typeof origin.name === "string" && origin.name.length > 0
      ? origin.name
      : funcName;
    return {
      file: displayFile,
      line: origin.lineNumber > 0 ? origin.lineNumber : 1,
      col: origin.columnNumber > 0 ? origin.columnNumber : 1,
      funcName: mappedFuncName,
    };
  };

  if (globalThis.__engineCore !== undefined &&
      typeof globalThis.__engineCore.setSourceMapHooks === "function") {
    globalThis.__engineCore.setSourceMapHooks(
      remapStackFrame,
      () => supportFallbackEnabled,
    );
  }

  const kModuleInternal = Symbol.for("thinpack.internal.module");
  Object.defineProperty(globalThis, kModuleInternal, {
    value: Object.freeze({
      extensions,
      runMainFile,
      cache,
      lookupPaths,
      moduleGlobalPaths: moduleGlobalPathsNow,
      initPaths: () => {
        moduleGlobalPaths = undefined;
        return moduleGlobalPathsNow();
      },
      compile: (module, source, filename) => compile(module, String(filename), source),
      SourceMap,
      findSourceMap,
      getSourceMapsSupport,
      setSourceMapsSupport,
    }),
    enumerable: false,
    writable: false,
    configurable: false,
  });

  const defineHiddenGlobal = (name, value, configurable = false) => {
    Object.defineProperty(globalThis, name, {
      value,
      enumerable: false,
      writable: false,
      configurable,
    });
  };

  defineHiddenGlobal("__thinpack_run_main", runMain);
  Object.defineProperty(globalThis, "__thinpack_builtin_modules", {
    enumerable: false,
    configurable: true,
    get() {
      const value = ops.op_builtin_modules().split("\0").filter(Boolean);
      defineHiddenGlobal("__thinpack_builtin_modules", value);
      return value;
    },
  });
  defineHiddenGlobal("__thinpack_create_require__", (filename) => makeRequire(String(filename), null));
  defineHiddenGlobal("__thinpack_require__", (specifier) => load(specifier, "", null));
  // The ESM facade needs the builtin's real named exports, the way Node reads
  // `Object.keys(module.exports)`; a static scan cannot follow the alias assignments
  // builtins use (`module.exports = Module; Module.createRequire = ...`). Getters are
  // left out because reading one can initialize an optional capability the app did not
  // select (`events` without `async_hooks`). A builtin names the getter-backed exports
  // Node has with `__thinpack_declare_builtin_exports__`.
  const declaredBuiltinExports = Object.create(null);
  defineHiddenGlobal("__thinpack_declare_builtin_exports__", (specifier, names) => {
    declaredBuiltinExports[specifier] = names;
  });
  defineHiddenGlobal("__thinpack_builtin_exports__", (specifier) => {
    const exports = load(specifier, "", null);
    const names = Object.keys(exports).filter(
      (name) => Object.getOwnPropertyDescriptor(exports, name)?.get === undefined,
    );
    return names.concat(declaredBuiltinExports[specifier] ?? []).join("\0");
  });
  const finishHooks = [];
  defineHiddenGlobal("__thinpack_on_finish", (hook) => finishHooks.push(hook));
  defineHiddenGlobal("__thinpack_finish", () => {
    for (const hook of finishHooks) hook();
  });
  defineHiddenGlobal("__thinpack_require_resolved__", (id, url) => loadTarget(
    { kind: id.endsWith(".node") ? "n" : "f", id, url },
    null,
    null,
    false,
  ));
  defineHiddenGlobal("__thinpack_require_source__", (id, url, source) => {
    const cached = cache[id];
    if (cached !== undefined) return cached.exports;
    return evaluate("v", id, url, source, { id, prev: null });
  });
  defineHiddenGlobal(
    "__thinpack_has_ts_strip__",
    () => typeof ops.op_module_strip_typescript_types === "function" ? "1" : "",
  );
  defineHiddenGlobal(
    "__thinpack_strip_typescript__",
    (source, filename) => ops.op_module_strip_typescript_types(source, filename),
  );
})();
