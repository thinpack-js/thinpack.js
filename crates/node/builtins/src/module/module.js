(() => {
  const specifiers = globalThis.__thinpack_builtin_modules ?? [];
  const builtins = specifiers
    .map((name) => name.replace(/^node:/, ""))
    .filter((name) => !name.startsWith("thinpack/"));

  class Module {
    constructor(id = "", parent = null) {
      this.id = id;
      this.filename = id;
      this.path = id;
      this.exports = {};
      this.loaded = false;
      this.parent = parent;
      this.children = [];
    }
  }

  const { ops } = globalThis.__thinpack.core;
  const path = require("node:path");
  const { fileURLToPath, toPathIfFileURL } = require("node:thinpack/internal/url");
  const { codes } = require("node:thinpack/internal/errors");
  const { validateObject, validateOneOf, validateString } = require(
    "node:thinpack/internal/validators",
  );

  Module._nodeModulePaths = function _nodeModulePaths(from) {
    const paths = [];
    let directory = path.resolve(String(from));
    for (;;) {
      if (path.basename(directory) !== "node_modules") {
        paths.push(path.join(directory, "node_modules"));
      }
      const parent = path.dirname(directory);
      if (parent === directory) break;
      directory = parent;
    }
    return paths;
  };

  Module.globalPaths = globalThis.__thinpack_module_global_paths__().slice();
  Module._initPaths = function _initPaths() {
    Module.globalPaths = globalThis.__thinpack_module_init_paths__().slice();
  };

  const isBuiltin = (name) => {
    const bare = String(name).replace(/^node:/, "");
    return bare === "module" || builtins.includes(bare);
  };

  const filenameOf = (value) => {
    const resolved = String(toPathIfFileURL(value));
    return resolved.startsWith("file://") ? fileURLToPath(resolved) : resolved;
  };

  const createRequire = (filename) =>
    globalThis.__thinpack_create_require__(filenameOf(filename));
  Module.prototype.require = function require(specifier) {
    return createRequire(this.filename || this.id)(specifier);
  };
  // Node compiles the source under this instance's exports and the given filename
  // without adding the instance to the require cache. require-from-string relies on this.
  Module.prototype._compile = function _compile(content, filename) {
    return globalThis.__thinpack_module_compile__(this, content, filename);
  };
  Module._resolveFilename = function _resolveFilename(specifier, parent) {
    const filename = parent && (parent.filename || parent.id);
    if (!filename) throw new Error("module._resolveFilename needs a parent module");
    return createRequire(filename).resolve(specifier);
  };
  Module.runMain = function _runMain() {
    const script = globalThis.process.argv[1];
    if (!script) throw new codes.ERR_MISSING_ARGS("script");
    globalThis.__thinpack_run_main_file(String(script));
  };
  Module._preloadModules = function _preloadModules(requests) {
    if (!Array.isArray(requests)) return;
    const preload = createRequire(path.resolve("__thinpack_preload__.js"));
    for (const request of requests) {
      if (typeof request !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("id", "string", request);
      }
      preload(request);
    }
  };
  Module._cache = globalThis.__thinpack_require_cache ?? Object.create(null);
  Module._pathCache = Object.create(null);
  Module._extensions = globalThis.__thinpack_module_extensions ?? Object.create(null);

  const isRelativeRequest = (request) =>
    request === "." ||
    request === ".." ||
    request.startsWith("./") ||
    request.startsWith("../") ||
    request.startsWith(".\\") ||
    request.startsWith("..\\");

  Module._findPath = function _findPath(request, paths, isMain, conditions) {
    const specifier = String(request);
    let search = paths;
    if (path.isAbsolute(specifier)) {
      search = [""];
    } else if (!paths || paths.length === 0) {
      return false;
    }
    const cacheKey = specifier + "\0" + Array.prototype.join.call(search, "\0");
    const cached = Module._pathCache[cacheKey];
    if (cached) return cached;
    for (let index = 0; index < search.length; index++) {
      const entry = search[index];
      if (typeof entry !== "string") {
        throw new codes.ERR_INVALID_ARG_TYPE("paths", "array of strings", paths);
      }
      const found = ops.op_module_find_path(specifier, entry);
      if (found !== "") {
        Module._pathCache[cacheKey] = found;
        return found;
      }
    }
    return false;
  };

  Module._resolveLookupPaths = function _resolveLookupPaths(request, parent) {
    const specifier = String(request);
    if (isBuiltin(specifier)) return null;
    if (!isRelativeRequest(specifier)) {
      const parentPaths = parent && parent.paths;
      if (Array.isArray(parentPaths) && parentPaths.length > 0) {
        return [...parentPaths, ...Module.globalPaths];
      }
      if (!parent || (!parent.filename && !parent.id)) {
        return Module.globalPaths.length > 0 ? Module.globalPaths.slice() : null;
      }
      return globalThis.__thinpack_module_lookup_paths__(
        specifier,
        String(parent.filename || parent.id),
      );
    }
    if (!parent || !parent.id || !parent.filename) return ["."];
    return globalThis.__thinpack_module_lookup_paths__(specifier, String(parent.filename));
  };

  Module._load = function _load() {
    throw new codes.ERR_NOT_IMPLEMENTED("module._load");
  };

  const compileCacheStatus = Object.assign(Object.create(null), {
    FAILED: 0,
    ENABLED: 1,
    ALREADY_ENABLED: 2,
    DISABLED: 3,
  });
  Module.constants = Object.assign(Object.create(null), { compileCacheStatus });

  let stripTypeScriptTypesWarning = false;
  Module.stripTypeScriptTypes = function stripTypeScriptTypes(code, options = {}) {
    if (!stripTypeScriptTypesWarning) {
      stripTypeScriptTypesWarning = true;
      process.emitWarning(
        "stripTypeScriptTypes is an experimental feature and might change at any time",
        "ExperimentalWarning",
      );
    }
    validateString(code, "code");
    validateObject(options, "options");
    const { sourceMap = false, sourceUrl = "" } = options;
    let { mode = "strip" } = options;
    validateOneOf(mode, "options.mode", ["strip"]);
    validateString(sourceUrl, "options.sourceUrl");
    validateOneOf(sourceMap, "options.sourceMap", [false, undefined]);
    const strip = ops.op_module_strip_typescript_types;
    if (typeof strip !== "function") {
      const error = new Error(
        "module.stripTypeScriptTypes requires the ts_strip capability; re-pack with --with ts_strip",
      );
      error.code = "ERR_UNKNOWN_BUILTIN_MODULE";
      throw error;
    }
    const stripped = strip(code, sourceUrl);
    return sourceUrl === "" ? stripped : stripped + "\n\n//# sourceURL=" + sourceUrl;
  };

  module.exports = Module;
  Module.Module = Module;
  Module.registerHooks = (hooks) => globalThis.__thinpack_esm_hooks__.registerHooks(hooks);
  Module.createRequire = createRequire;
  Module.builtinModules = ["module", ...builtins.filter((name) => name !== "module")];
  Module.isBuiltin = isBuiltin;
  Module.syncBuiltinESMExports = () => {};
  Module.register = (specifier, parentURL, options) =>
    globalThis.__thinpack_esm_hooks__.register(specifier, parentURL, options);
  Module.enableCompileCache = () => ({ enabled: false, path: undefined });
  Module.flushCompileCache = () => {};
  Module.getCompileCacheDir = () => undefined;

  class SourceMap {
    constructor(payload = {}) {
      this.payload = payload;
    }

    findEntry() {
      return {};
    }

    findOrigin() {
      return {};
    }
  }

  let sourceMapsSupport = {
    enabled: false,
    nodeModules: false,
    generatedCode: false,
  };
  Module.SourceMap = SourceMap;
  Module.findSourceMap = () => undefined;
  Module.findPackageJSON = () => undefined;
  Module.getSourceMapsSupport = () =>
    Object.assign(Object.create(null), sourceMapsSupport);
  Module.setSourceMapsSupport = (enabled, options) => {
    if (typeof enabled !== "boolean") {
      throw new codes.ERR_INVALID_ARG_TYPE("enabled", "boolean", enabled);
    }
    sourceMapsSupport.enabled = enabled;
    if (options !== null && typeof options === "object") {
      if (options.nodeModules !== undefined) {
        sourceMapsSupport.nodeModules = Boolean(options.nodeModules);
      }
      if (options.generatedCode !== undefined) {
        sourceMapsSupport.generatedCode = Boolean(options.generatedCode);
      }
    }
  };
})();
