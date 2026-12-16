(() => {
  const core = globalThis.__thinpack.core;
  const { codes } = require("node:thinpack/internal/errors");
  const {
    validateArray,
    validateInt32,
    validateObject,
    validateString,
    validateStringArray,
  } = require("node:thinpack/internal/validators");

  const contexts = new WeakMap();
  const sandboxes = new WeakMap();
  const contextFinalizer = new FinalizationRegistry((id) => core.realmDestroy(id));
  const DEFAULT_FILENAME = "evalmachine.<anonymous>";

  const optionsOf = (options) => {
    if (typeof options === "string") return { filename: options };
    return options ?? {};
  };

  const filenameOf = (options) => optionsOf(options).filename ?? DEFAULT_FILENAME;

  const specifierOf = (filename) => {
    if (filename.startsWith("file://")) return filename;
    const path = filename.startsWith("/") ? filename : `/${filename}`;
    return "file://" + path.split("/").map(encodeURIComponent).join("/");
  };

  const evaluate = (code, options) => {
    const filename = filenameOf(options);
    const specifier = specifierOf(filename);
    const [value, error] = core.evalContext(String(code), specifier);
    if (error) throw error.thrown;
    return value;
  };

  const invalidContext = (context) =>
    new codes.ERR_INVALID_ARG_TYPE("contextifiedObject", "vm.Context", context);

  const contextId = (context) => {
    const id = contexts.get(context);
    if (id === undefined) throw invalidContext(context);
    return id;
  };

  const ownDescriptors = (value) => {
    const descriptors = new Map();
    for (const key of Reflect.ownKeys(value)) {
      descriptors.set(key, Object.getOwnPropertyDescriptor(value, key));
    }
    return descriptors;
  };

  const sameDescriptor = (left, right) =>
    left !== undefined &&
    right !== undefined &&
    left.configurable === right.configurable &&
    left.enumerable === right.enumerable &&
    left.writable === right.writable &&
    Object.is(left.value, right.value) &&
    Object.is(left.get, right.get) &&
    Object.is(left.set, right.set);

  const syncSandboxToGlobal = (sandbox, state) => {
    const { global, copied } = state;
    const keys = Reflect.ownKeys(sandbox);
    const present = new Set(keys);
    for (const key of keys) {
      const descriptor = Object.getOwnPropertyDescriptor(sandbox, key);
      if (descriptor === undefined) continue;
      Object.defineProperty(global, key, descriptor);
      copied.add(key);
    }
    for (const key of [...copied]) {
      if (present.has(key)) continue;
      copied.delete(key);
      try {
        delete global[key];
      } catch {}
    }
  };

  const syncGlobalToSandbox = (sandbox, state, before) => {
    const { global } = state;
    const after = ownDescriptors(global);
    for (const [key, descriptor] of after) {
      const previous = before.get(key);
      if (sameDescriptor(previous, descriptor)) continue;
      try {
        Object.defineProperty(sandbox, key, descriptor);
      } catch {}
    }
    for (const key of before.keys()) {
      if (after.has(key)) continue;
      try {
        delete sandbox[key];
      } catch {}
    }
  };

  const withSandboxSync = (context, callback) => {
    const state = sandboxes.get(context);
    if (state === undefined) {
      const id = contextId(context);
      return callback(id);
    }
    syncSandboxToGlobal(context, state);
    const before = ownDescriptors(state.global);
    try {
      return callback(state.id);
    } finally {
      syncGlobalToSandbox(context, state, before);
    }
  };

  const runInContext = (code, context, options) => {
    const {
      filename = DEFAULT_FILENAME,
      lineOffset = 0,
      columnOffset = 0,
    } = optionsOf(options);
    return withSandboxSync(context, (id) => {
      const [threw, result] = core.realmRun(
        id,
        String(code),
        String(filename),
        lineOffset | 0,
        columnOffset | 0,
      );
      if (threw) throw result;
      return result;
    });
  };

  const createContext = (object, options) => {
    if (object !== undefined && (object === null || typeof object !== "object")) {
      throw new codes.ERR_INVALID_ARG_TYPE("object", "object", object);
    }
    const codeGeneration = options?.codeGeneration;
    const [id, global] = core.realmCreate(codeGeneration?.strings !== false);
    if (object !== undefined) {
      const state = { id, global, copied: new Set() };
      sandboxes.set(object, state);
      contexts.set(object, id);
      contextFinalizer.register(object, id);
      syncSandboxToGlobal(object, state);
      return object;
    }
    // The native realm keeps its global alive. Use the proxy handler as the
    // lifetime token so the registry entry follows the caller's context object.
    const token = Object.create(null);
    const context = new Proxy(global, token);
    contexts.set(context, id);
    contextFinalizer.register(token, id);
    return context;
  };

  const runInNewContext = (code, contextObject, options) => {
    const context = createContext(contextObject, options);
    return runInContext(code, context, options);
  };

  class Script {
    #code;
    #filename;
    #lineOffset;
    #columnOffset;

    constructor(code, options) {
      this.#code = String(code);
      const {
        filename = DEFAULT_FILENAME,
        lineOffset = 0,
        columnOffset = 0,
      } = optionsOf(options);
      this.#filename = filename;
      this.#lineOffset = lineOffset;
      this.#columnOffset = columnOffset;
    }

    runInThisContext(options) {
      return evaluate(this.#code, options ?? this.#runOptions());
    }

    runInContext(context, options) {
      return runInContext(this.#code, context, options ?? this.#runOptions());
    }

    runInNewContext(contextObject, options) {
      return runInNewContext(
        this.#code,
        contextObject,
        options ?? this.#runOptions(),
      );
    }

    #runOptions() {
      return {
        filename: this.#filename,
        lineOffset: this.#lineOffset,
        columnOffset: this.#columnOffset,
      };
    }

    get [Symbol.toStringTag]() {
      return "Script";
    }

    createCachedData() {
      return Buffer.alloc(0);
    }
  }

  class Module {
    constructor() {
      throw new codes.ERR_NOT_IMPLEMENTED("vm.Module");
    }
  }

  // Compiles the body in `parsingContext`'s realm, where its globals, built-ins
  // and thrown syntax errors belong; without one, the caller's realm is used.
  const compileFunction = (code, params = [], options = {}) => {
    validateString(code, "code");
    validateStringArray(params, "params");
    validateObject(options, "options");
    const {
      filename = "",
      lineOffset = 0,
      columnOffset = 0,
      parsingContext,
      contextExtensions = [],
    } = options;
    validateString(filename, "options.filename");
    validateInt32(lineOffset, "options.lineOffset");
    validateInt32(columnOffset, "options.columnOffset");
    validateArray(contextExtensions, "options.contextExtensions");
    for (let index = 0; index < contextExtensions.length; index++) {
      validateObject(
        contextExtensions[index],
        `options.contextExtensions[${index}]`,
      );
    }

    let id = 0;
    if (parsingContext !== undefined) {
      const state = sandboxes.get(parsingContext);
      if (state !== undefined) syncSandboxToGlobal(parsingContext, state);
      id = contexts.get(parsingContext);
      if (id === undefined) {
        throw new codes.ERR_INVALID_ARG_TYPE(
          "options.parsingContext",
          "Context",
          parsingContext,
        );
      }
    }
    const [threw, result] = core.realmCompileFunction(
      id,
      code,
      params,
      contextExtensions,
      filename,
      [lineOffset | 0, columnOffset | 0],
    );
    if (threw) throw result;
    return result;
  };

  const constants = Object.freeze({
    USE_MAIN_CONTEXT_DEFAULT_LOADER: Symbol("vm_dynamic_import_main_context_default"),
    DONT_CONTEXTIFY: Symbol("vm_context_no_contextify"),
  });

  module.exports = {
    constants,
    Script,
    Module,
    createContext,
    runInContext,
    runInNewContext,
    runInThisContext: (code, options) => evaluate(code, options),
    isContext: (object) => contexts.has(object),
    compileFunction,
    SourceTextModule: Module,
    SyntheticModule: Module,
  };
})();
