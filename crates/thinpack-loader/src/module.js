(() => {
  const { ops } = Deno.core;
  const cache = Object.create(null);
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
  // `/app/...` payload paths when it runs from a packed binary.
  const dirname = (filename) => {
    const slash = filename[0] === "/"
      ? filename.lastIndexOf("/")
      : filename.lastIndexOf("\\");
    return slash <= 0 ? "/" : filename.slice(0, slash);
  };

  const fail = (code, message) => {
    const error = new Error(message);
    error.code = code;
    // Mark the property for deno_core's exception conversion, which carries only
    // the additional properties named by this symbol across a worker boundary.
    Object.defineProperty(error, Symbol.for("errorAdditionalPropertyKeys"), {
      value: ["code"],
    });
    return error;
  };

  const report = (stack) =>
    stack.length === 0 ? "" : "\nRequire stack:\n" + stack.map((entry) => "- " + entry).join("\n");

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

  // Compiles and runs one CommonJS source in an existing module record. Loading a
  // file and compiling caller-owned source share this half; callers own caching
  // and formats. Source arrives unwrapped; this adds the one wrapper.
  const execute = (module, id, url, source, stack) => {
    const code =
      "(function (exports, require, module, __filename, __dirname) {" + source + "\n})";
    const [factory, error] = Deno.core.evalContext(code, url);
    if (error) {
      throw error.isCompileError ? compileFailure(error.thrown, id) : error.thrown;
    }

    // Node runs the wrapper with the initial `module.exports` as `this`, even when
    // the module later replaces `exports`.
    const exports = module.exports;
    return factory.call(
      exports,
      exports,
      makeRequire(id, stack.concat(id)),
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
      ops.op_module_file_url(id),
      source,
      pending === undefined ? [] : pending.stack,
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
    const base = filename.slice(filename.lastIndexOf("/") + 1);
    for (let index = base.indexOf("."); index !== -1; index = base.indexOf(".", index + 1)) {
      const handler = extensions[base.slice(index)];
      if (handler !== undefined) return handler;
    }
    return defaultJs;
  };

  const evaluate = (id, url, source, json, stack, isMain = false, parent = null, file = false) => {
    const module = {
      __proto__: modulePrototype,
      id,
      filename: id,
      exports: {},
      loaded: false,
      // Node keeps the first requiring module; the entry module has no parent.
      parent: parent === null ? null : cache[parent] ?? null,
    };
    if (isMain) mainModule = module;
    cache[id] = module;

    try {
      const handler = file ? extensionHandler(id) : defaultJs;
      if (handler !== defaultJs && handler !== defaultJson && handler !== defaultNode) {
        // A wrapper only delegates during this call, so release the load however
        // the handler returns.
        handlerLoads.set(module, { source, stack });
        try {
          handler(module, id);
        } finally {
          handlerLoads.delete(module);
        }
      } else if (json || handler === defaultJson) {
        module.exports = JSON.parse(source);
      } else {
        execute(module, id, url, source, stack);
      }
    } catch (failure) {
      delete cache[id];
      throw failure;
    }
    module.loaded = true;
    return module.exports;
  };

  const load = (specifier, parent, stack, isMain = false) => {
    // Resolve every request against the live filesystem. Only a miss needs source.
    const raw = ops.op_require_target(String(specifier), parent);
    const kind = raw[0];
    const idEnd = raw.indexOf("\0", 2);
    const id = raw.slice(2, idEnd);
    if (kind !== "e") {
      const cached = cache[id];
      if (cached !== undefined) return cached.exports;
    }

    const urlStart = idEnd + 1;
    const url = raw.slice(urlStart, raw.indexOf("\0", urlStart));
    switch (kind) {
      case "e":
        if (id === "MODULE_NOT_FOUND") {
          throw fail(id, "Cannot find module '" + specifier + "'" + report(stack));
        }
        throw fail(id, url);
      case "b":
        return evaluate(id, url, ops.op_require_source(url, false), false, stack, isMain);
      case "f":
      case "j": {
        const json = kind === "j";
        return evaluate(id, url, ops.op_require_source(url, json), json, stack, isMain, parent, true);
      }
      case "m":
        return requireEsm(id, url, parent);
      default:
        throw fail("ERR_INTERNAL_LOADER", "unexpected loader reply: " + kind);
    }
  };
  const requireEsm = (filename, url, parent) => {
    let namespace;
    try {
      namespace = ops.op_require_esm(url);
    } catch (error) {
      // The op tags top-level await with the standard `code\0detail` prefix
      // (the engine exposes no error code of its own for it).
      const code = String(error.message).split("\0")[0];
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
      exports: namespace,
      loaded: true,
      parent: parent ? cache[parent] ?? null : null,
    };
    cache[filename] = module;
    return namespace;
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
    const require = function require(specifier) {
      return load(specifier, filename, stack);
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

  const runMain = () => {
    const [kind, id, url, source] = split(ops.op_entry());
    if (kind === "e") {
      throw fail(id, url);
    }
    if (kind === "v") {
      if (cache[id] === undefined) evaluate(id, url, source, false, []);
      const require = makeRequire(id, [id]);
      Object.defineProperty(globalThis, "require", {
        value: require,
        configurable: true,
        writable: true,
      });
      return;
    }
    try {
      load(id, "", [], true);
    } catch (error) {
      // Node reports a top-level throw from the CommonJS main module through the
      // process listeners before the runtime gives up on it.
      if (!process._fatalException(error, false)) throw error;
    }
  };

  Object.defineProperty(globalThis, "__thinpack_run_main", { value: runMain });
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
    value: (filename) => makeRequire(String(filename), []),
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
    value: (specifier) => load(specifier, "", []),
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
      const exports = load(specifier, "", []);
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
  Object.defineProperty(globalThis, "__thinpack_require_source__", {
    value: (id, url, source) => {
      const cached = cache[id];
      if (cached !== undefined) return cached.exports;
      return evaluate(id, url, source, false, [id]);
    },
  });
  // `Module.prototype._compile` compiles source the caller already has, under the
  // instance's own exports. Node leaves that instance out of the require cache.
  Object.defineProperty(globalThis, "__thinpack_module_compile__", {
    value: (module, source, filename) => compile(module, String(filename), source),
  });
})();
