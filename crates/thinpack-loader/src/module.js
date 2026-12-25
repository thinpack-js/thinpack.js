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
    failure.message = `${failure.message} (${id}, loaded as CommonJS)`;
    failure.stack = [
      `${failure.name}: ${failure.message}`,
      `${id} is loaded as CommonJS; if it is an ES module, rename it to .mjs ` +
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
    const code =
      "(function (exports, require, module, __filename, __dirname) {" +
      (rewritten || source) +
      "\n})";
    const [factory, error] = globalThis.__thinpack.core.evalContext(code, id);
    if (error) {
      throw error.isCompileError ? compileFailure(error.thrown, id) : error.thrown;
    }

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
  Object.defineProperty(globalThis, "__thinpack_module_extensions", {
    value: extensions,
  });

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

  const loadTarget = ({ kind, id, url }, parent, stack, isMain) => {
    const cached = (kind === "b" ? builtinRecords : cache)[id];
    if (cached !== undefined) return cached.exports;
    switch (kind) {
      case "b":
      case "f":
      case "j":
        return evaluate(
          kind,
          id,
          url,
          ops.op_require_source(url, kind === "j"),
          stack,
          kind === "b" ? null : parent,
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

  // In a packed payload the native unrs-resolver binding only sees the host
  // file system, not the virtual `/__thinpack__` tree. Jest's packed
  // configuration resolution must continue to work through the runtime's own
  // resolver; an unpacked runtime loads the real N-API addon above instead.
  let unrsResolverFallback;
  const loadUnrsResolverFallback = () => {
    if (unrsResolverFallback !== undefined) return unrsResolverFallback;
    const path = load("node:path", "", null);
    const { createRequire } = load("node:module", "", null);
    const resolveFrom = (directory, request) => {
      const base = path.join(directory, "__thinpack_resolve__.js");
      return createRequire(base).resolve(request);
    };
    const resolverOptions = (options) =>
      options !== null && typeof options === "object" ? options : {};
    const resolveSync = (options, directory, request) => {
      const tried = [];
      const errors = [];
      const attempt = (base) => {
        if (tried.includes(base)) return null;
        tried.push(base);
        try {
          return { path: resolveFrom(base, request) };
        } catch (error) {
          errors.push(error);
          return null;
        }
      };
      const direct = attempt(directory);
      if (direct !== null) return direct;
      const roots = [];
      const modules = options.modules ?? options.moduleDirectory;
      if (Array.isArray(modules)) {
        for (const entry of modules) {
          if (typeof entry === "string" && path.isAbsolute(entry)) roots.push(entry);
        }
      } else if (typeof modules === "string" && path.isAbsolute(modules)) {
        roots.push(modules);
      }
      if (Array.isArray(options.roots)) {
        for (const root of options.roots) {
          if (typeof root === "string") roots.push(root);
        }
      }
      if (Array.isArray(options.paths)) {
        for (const entry of options.paths) {
          if (typeof entry === "string") roots.push(entry);
        }
      }
      for (const root of roots) {
        const result = attempt(root);
        if (result !== null) return result;
      }
      return { error: String(errors.at(-1)?.message ?? errors.at(-1)) };
    };
    class ResolverFactory {
      constructor(options) {
        this.options = resolverOptions(options);
      }
      static default() {
        return new ResolverFactory();
      }
      cloneWithOptions(options) {
        return new ResolverFactory({ ...this.options, ...resolverOptions(options) });
      }
      clearCache() {}
      sync(directory, request) {
        return resolveSync(this.options, String(directory), String(request));
      }
      async async(directory, request) {
        return this.sync(directory, request);
      }
      resolveFileSync(file, request) {
        return this.sync(path.dirname(String(file)), request);
      }
      async resolveFileAsync(file, request) {
        return this.resolveFileSync(file, request);
      }
      resolveDtsSync(file, request) {
        return this.sync(path.dirname(String(file)), request);
      }
      async resolveDtsAsync(file, request) {
        return this.resolveDtsSync(file, request);
      }
    }
    unrsResolverFallback = {
      ResolverFactory,
      sync: (directory, request) => resolveSync({}, String(directory), String(request)),
      EnforceExtension: { Auto: 0, Enabled: 1, Disabled: 2 },
      ModuleType: {
        Module: "module",
        CommonJs: "commonjs",
        Json: "json",
        Wasm: "wasm",
        Addon: "addon",
      },
      __napiBindingTarget: "native",
    };
    return unrsResolverFallback;
  };

  const cacheLocal = (localCache, request, kind, id) => {
    if (localCache === null || kind !== "f" || localCache.size >= 16384) return;
    const record = cache[id];
    if (record !== undefined) localCache.set(request, { id, record });
  };

  const load = (specifier, parent, stack, isMain = false, localCache = null) => {
    const request = typeof specifier === "string" ? specifier : String(specifier);
    if (isPacked && request === "unrs-resolver") {
      return loadUnrsResolverFallback();
    }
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

  Object.defineProperty(globalThis, "__thinpack_run_main", { value: runMain });
  Object.defineProperty(globalThis, "__thinpack_run_main_file", { value: runMainFile });
  Object.defineProperty(globalThis, "__thinpack_builtin_modules", {
    configurable: true,
    get() {
      const value = ops.op_builtin_modules().split("\0").filter(Boolean);
      Object.defineProperty(globalThis, "__thinpack_builtin_modules", { value });
      return value;
    },
  });
  Object.defineProperty(globalThis, "__thinpack_require_cache", {
    value: cache,
    configurable: true,
  });
  Object.defineProperty(globalThis, "__thinpack_create_require__", {
    value: (filename) => makeRequire(String(filename), null),
  });
  Object.defineProperty(globalThis, "__thinpack_module_lookup_paths__", {
    value: lookupPaths,
  });
  Object.defineProperty(globalThis, "__thinpack_module_global_paths__", {
    value: moduleGlobalPathsNow,
  });
  Object.defineProperty(globalThis, "__thinpack_module_init_paths__", {
    value: () => {
      moduleGlobalPaths = undefined;
      return moduleGlobalPathsNow();
    },
  });
  Object.defineProperty(globalThis, "__thinpack_require__", {
    value: (specifier) => load(specifier, "", null),
  });
  // The ESM facade needs the builtin's real named exports, the way Node reads
  // `Object.keys(module.exports)`; a static scan cannot follow the alias assignments
  // builtins use (`module.exports = Module; Module.createRequire = ...`). Getters are
  // left out because reading one can initialize an optional capability the app did not
  // select (`events` without `async_hooks`). A builtin names the getter-backed exports
  // Node has with `__thinpack_declare_builtin_exports__`.
  const declaredBuiltinExports = Object.create(null);
  Object.defineProperty(globalThis, "__thinpack_declare_builtin_exports__", {
    value: (specifier, names) => {
      declaredBuiltinExports[specifier] = names;
    },
  });
  Object.defineProperty(globalThis, "__thinpack_builtin_exports__", {
    value: (specifier) => {
      const exports = load(specifier, "", null);
      const names = Object.keys(exports).filter(
        (name) => Object.getOwnPropertyDescriptor(exports, name)?.get === undefined,
      );
      return names.concat(declaredBuiltinExports[specifier] ?? []).join("\0");
    },
  });
  const finishHooks = [];
  Object.defineProperty(globalThis, "__thinpack_on_finish", {
    value: (hook) => finishHooks.push(hook),
  });
  Object.defineProperty(globalThis, "__thinpack_finish", {
    value: () => {
      for (const hook of finishHooks) hook();
    },
  });
  Object.defineProperty(globalThis, "__thinpack_require_resolved__", {
    value: (id, url) => loadTarget(
      { kind: id.endsWith(".node") ? "n" : "f", id, url },
      null,
      null,
      false,
    ),
  });
  Object.defineProperty(globalThis, "__thinpack_require_source__", {
    value: (id, url, source) => {
      const cached = cache[id];
      if (cached !== undefined) return cached.exports;
      return evaluate("v", id, url, source, { id, prev: null });
    },
  });
  // `Module.prototype._compile` compiles source the caller already has, under the
  // instance's own exports. Node leaves that instance out of the require cache.
  Object.defineProperty(globalThis, "__thinpack_module_compile__", {
    value: (module, source, filename) => compile(module, String(filename), source),
  });
  Object.defineProperty(globalThis, "__thinpack_has_ts_strip__", {
    value: () => typeof ops.op_module_strip_typescript_types === "function" ? "1" : "",
  });
  Object.defineProperty(globalThis, "__thinpack_strip_typescript__", {
    value: (source, filename) => ops.op_module_strip_typescript_types(source, filename),
  });
})();
