(() => {
  const core = globalThis.__thinpack.core;
  const { codes } = require("node:thinpack/internal/errors");
  const {
    validateArray,
    validateBoolean,
    validateBuffer,
    validateFunction,
    validateInt32,
    validateObject,
    validateString,
    validateStringArray,
    validateUint32,
  } = require("node:thinpack/internal/validators");

  const contexts = new WeakMap();
  const sandboxes = new WeakMap();
  const contextFinalizer = new FinalizationRegistry((id) => core.realmDestroy(id));
  const DEFAULT_FILENAME = "evalmachine.<anonymous>";

  const optionsOf = (options) => {
    if (typeof options === "string") return { filename: options };
    return options ?? {};
  };

  const runInRealm = (id, code, options) => {
    const {
      filename = DEFAULT_FILENAME,
      lineOffset = 0,
      columnOffset = 0,
      timeout,
    } = optionsOf(options);
    if (timeout !== undefined) {
      validateUint32(timeout, "options.timeout", true);
    }
    const [threw, result] = core.realmRun(
      id,
      String(code),
      String(filename),
      lineOffset | 0,
      columnOffset | 0,
      timeout ?? 0,
    );
    if (threw) throw result;
    return result;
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
    const { global, copied, descriptors } = state;
    const keys = Reflect.ownKeys(sandbox);
    const present = copied.size > 0 ? new Set(keys) : null;
    for (const key of keys) {
      const descriptor = Object.getOwnPropertyDescriptor(sandbox, key);
      if (descriptor === undefined) continue;
      copied.add(key);
      if (sameDescriptor(descriptors.get(key), descriptor)) continue;
      Object.defineProperty(global, key, descriptor);
      descriptors.set(key, descriptor);
    }
    if (present !== null) {
      for (const key of copied) {
        if (present.has(key)) continue;
        copied.delete(key);
        try {
          if (delete global[key]) {
            descriptors.delete(key);
          } else {
            descriptors.set(key, Object.getOwnPropertyDescriptor(global, key));
          }
        } catch {}
      }
    }
  };

  const syncGlobalToSandbox = (sandbox, state) => {
    const { global, descriptors, copied } = state;
    const keys = Reflect.ownKeys(global);
    for (const key of keys) {
      const descriptor = Object.getOwnPropertyDescriptor(global, key);
      const previous = descriptors.get(key);
      if (sameDescriptor(previous, descriptor)) continue;
      descriptors.set(key, descriptor);
      try {
        Object.defineProperty(sandbox, key, descriptor);
        copied.add(key);
      } catch {}
    }
    if (keys.length !== descriptors.size) {
      const present = new Set(keys);
      for (const key of descriptors.keys()) {
        if (present.has(key)) continue;
        descriptors.delete(key);
        copied.delete(key);
        try {
          delete sandbox[key];
        } catch {}
      }
    }
  };

  const withSandboxSync = (context, callback) => {
    const state = sandboxes.get(context);
    if (state === undefined) {
      const id = contextId(context);
      return callback(id);
    }
    syncSandboxToGlobal(context, state);
    try {
      return callback(state.id);
    } finally {
      syncGlobalToSandbox(context, state);
    }
  };

  const runInContext = (code, context, options) =>
    withSandboxSync(context, (id) => runInRealm(id, code, options));

  const createContextInternal = (object, options, sync) => {
    if (object !== undefined && (object === null || typeof object !== "object")) {
      throw new codes.ERR_INVALID_ARG_TYPE("object", "object", object);
    }
    const codeGeneration = options?.codeGeneration;
    const [id, global] = core.realmCreate(codeGeneration?.strings !== false);
    if (object !== undefined) {
      const state = {
        id,
        global,
        copied: new Set(),
        descriptors: ownDescriptors(global),
      };
      sandboxes.set(object, state);
      contexts.set(object, id);
      contextFinalizer.register(object, id);
      if (sync) syncSandboxToGlobal(object, state);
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

  const createContext = (object, options) =>
    createContextInternal(object, options, true);

  const runInNewContext = (code, contextObject, options) => {
    const context = createContextInternal(contextObject, options, false);
    return runInContext(code, context, options);
  };

  const scriptFinalizer = new FinalizationRegistry((id) => core.realmDestroyScript(id));

  const toUint8Array = (buffer) =>
    buffer === undefined
      ? null
      : new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);

  const runScriptInRealm = (realmId, scriptId, importId, importCallback, options) => {
    const { timeout } = optionsOf(options);
    if (timeout !== undefined) {
      validateUint32(timeout, "options.timeout", true);
    }
    const [threw, result] = core.realmRunScript(
      realmId,
      scriptId,
      timeout ?? 0,
      importId,
      importCallback,
    );
    if (threw) throw result;
    return result;
  };

  class Script {
    #scriptId;
    #importId;
    #importCallback;

    constructor(code, options) {
      const source = String(code);
      const {
        filename = DEFAULT_FILENAME,
        lineOffset = 0,
        columnOffset = 0,
        cachedData,
        produceCachedData = false,
        importModuleDynamically,
      } = optionsOf(options);
      validateString(filename, "options.filename");
      validateInt32(lineOffset, "options.lineOffset");
      validateInt32(columnOffset, "options.columnOffset");
      if (cachedData !== undefined) {
        validateBuffer(cachedData, "options.cachedData");
      }
      validateBoolean(produceCachedData, "options.produceCachedData");
      const importModuleDynamicallyId = getImportModuleDynamicallyId(
        importModuleDynamically,
        "options.importModuleDynamically",
      );
      const importCallback = importModuleDynamicallyId > 0
        ? (
          (wrapped) => (specifier, _referrer, attributes) =>
            wrapped(specifier, this, attributes)
        )(importModuleDynamicallyWrap(importModuleDynamically))
        : null;

      const [threw, scriptIdOrError, produced, rejected] = core.realmCompileScript(
        source,
        filename,
        {
          lineOffset: lineOffset | 0,
          columnOffset: columnOffset | 0,
          cachedData: toUint8Array(cachedData),
          produceCachedData,
          importModuleDynamicallyId: 0,
          importModuleDynamically: null,
        },
      );
      if (threw) throw scriptIdOrError;
      this.#scriptId = scriptIdOrError;
      this.#importId = importModuleDynamicallyId;
      this.#importCallback = importCallback;
      scriptFinalizer.register(this, scriptIdOrError);
      if (produced !== null && produced !== undefined) {
        this.cachedDataProduced = true;
        this.cachedData = Buffer.from(
          produced.buffer,
          produced.byteOffset,
          produced.byteLength,
        );
      }
      if (typeof rejected === "boolean") {
        this.cachedDataRejected = rejected;
      }
    }

    runInThisContext(options) {
      return runScriptInRealm(
        0,
        this.#scriptId,
        this.#importId,
        this.#importCallback,
        options,
      );
    }

    runInContext(context, options) {
      return withSandboxSync(
        context,
        (id) =>
          runScriptInRealm(
            id,
            this.#scriptId,
            this.#importId,
            this.#importCallback,
            options,
          ),
      );
    }

    runInNewContext(contextObject, options) {
      const context = createContextInternal(contextObject, options, false);
      return this.runInContext(context, options);
    }

    get [Symbol.toStringTag]() {
      return "Script";
    }

    createCachedData() {
      const bytes = core.realmScriptCachedData(this.#scriptId);
      return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }
  }

  class Module {
    constructor() {
      throw new codes.ERR_NOT_IMPLEMENTED("vm.Module");
    }
  }

  const constants = Object.freeze({
    USE_MAIN_CONTEXT_DEFAULT_LOADER: Symbol("vm_dynamic_import_main_context_default"),
    DONT_CONTEXTIFY: Symbol("vm_context_no_contextify"),
  });

  // Mirrors Node's `getHostDefinedOptionId`/`importModuleDynamicallyWrap`
  // (`lib/internal/vm.js`, `lib/internal/vm/module.js`) and Deno's
  // `getImportModuleDynamicallyId` (`ext/node/polyfills/vm.js`).
  const validateImportModuleDynamically = (value, name) => {
    if (
      value !== undefined &&
      value !== constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
    ) {
      validateFunction(value, name);
    }
  };

  const getImportModuleDynamicallyId = (value, name) => {
    validateImportModuleDynamically(value, name);
    if (value === constants.USE_MAIN_CONTEXT_DEFAULT_LOADER) return -1;
    if (value === undefined) return 0;
    return 1;
  };

  const importModuleDynamicallyWrap = (importModuleDynamically) =>
    async (specifier, referrer, attributes) => {
      const namespace = await importModuleDynamically(
        specifier,
        referrer,
        attributes,
      );
      // `vm.Module` is unimplemented, so accept a namespace-like object or
      // function instead of requiring Node's `isModuleNamespaceObject`/Module.
      if (
        namespace === null ||
        (typeof namespace !== "object" && typeof namespace !== "function")
      ) {
        throw new codes.ERR_VM_MODULE_NOT_MODULE();
      }
      return namespace;
    };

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
      cachedData,
      produceCachedData = false,
      parsingContext,
      contextExtensions = [],
      importModuleDynamically,
    } = options;
    validateString(filename, "options.filename");
    validateInt32(columnOffset, "options.columnOffset");
    validateInt32(lineOffset, "options.lineOffset");
    if (cachedData !== undefined) {
      validateBuffer(cachedData, "options.cachedData");
    }
    validateBoolean(produceCachedData, "options.produceCachedData");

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
    validateArray(contextExtensions, "options.contextExtensions");
    for (let index = 0; index < contextExtensions.length; index++) {
      validateObject(
        contextExtensions[index],
        `options.contextExtensions[${index}]`,
      );
    }

    const importModuleDynamicallyId = getImportModuleDynamicallyId(
      importModuleDynamically,
      "options.importModuleDynamically",
    );
    const importCallback = importModuleDynamicallyId > 0
      ? importModuleDynamicallyWrap(importModuleDynamically)
      : null;
    const [threw, result, produced, rejected] = core.realmCompileFunction(
      id,
      code,
      params,
      contextExtensions,
      filename,
      {
        lineOffset: lineOffset | 0,
        columnOffset: columnOffset | 0,
        cachedData: toUint8Array(cachedData),
        produceCachedData,
        importModuleDynamicallyId,
        importModuleDynamically: importCallback,
      },
    );
    if (threw) throw result;
    if (produced !== null && produced !== undefined) {
      result.cachedDataProduced = true;
      result.cachedData = Buffer.from(
        produced.buffer,
        produced.byteOffset,
        produced.byteLength,
      );
    }
    if (typeof rejected === "boolean") {
      result.cachedDataRejected = rejected;
    }
    return result;
  };

  module.exports = {
    constants,
    Script,
    Module,
    createContext,
    runInContext,
    runInNewContext,
    runInThisContext: (code, options) => runInRealm(0, code, options),
    isContext: (object) => contexts.has(object),
    compileFunction,
    SourceTextModule: Module,
    SyntheticModule: Module,
  };
})();
