// The ESM loader hook bridge (module.register, module.registerHooks, and the
// resolve/load bridges the loader calls). The node:module extension registers
// it in the app's isolate when that capability is selected.
(() => {
  const { ops } = globalThis.__thinpack.core;
  const importConditions = Object.freeze(["node", "import"]);
  const esmHookSets = [];
  const esmHookLoads = new Set();

  const hookFailure = (message, code) => {
    const error = new TypeError(message);
    if (code !== undefined) error.code = code;
    return error;
  };
  const asyncActive = () => ops.op_esm_async_active();
  const errorClasses = {
    Error,
    EvalError,
    RangeError,
    ReferenceError,
    SyntaxError,
    TypeError,
    URIError,
  };

  // `module.register` failures cross the isolate bridge as text; rebuild the thrown
  // error with the class, message, code and stack the hook isolate recorded.
  const throwHookError = (reply) => {
    let rest = reply.startsWith("err\0") ? reply.slice(4) : reply;
    const fields = [];
    for (let index = 0; index < 3; index++) {
      const end = rest.indexOf("\0");
      if (end === -1) {
        fields.push(rest);
        rest = "";
      } else {
        fields.push(rest.slice(0, end));
        rest = rest.slice(end + 1);
      }
    }
    fields.push(rest);
    const [className, message, code, stack] = fields;
    const ErrorClass = errorClasses[className];
    const error = ErrorClass === undefined ? new Error(message) : new ErrorClass(message);
    if (error.name !== className) {
      Object.defineProperty(error, "name", { value: className, configurable: true });
    }
    if (code !== "") error.code = code;
    if (stack !== "") error.stack = stack;
    throw error;
  };

  const okReply = (reply) => {
    if (reply.startsWith("err\0")) throwHookError(reply);
    return reply.startsWith("ok\0") ? reply.slice(3) : reply;
  };

  const encodeAttributes = (attributes) => {
    const parts = [];
    for (const key of Object.keys(attributes)) parts.push(key, attributes[key]);
    return parts.join("\0");
  };

  const parseAttributes = (raw) => {
    const attributes = {};
    if (raw === "") return attributes;
    const parts = String(raw).split("\0");
    for (let index = 0; index + 1 < parts.length; index += 2) {
      attributes[parts[index]] = parts[index + 1];
    }
    return attributes;
  };

  const defaultResolve = (specifier, parentURL) =>
    ops.op_esm_resolve_default(
      String(specifier),
      parentURL === undefined || parentURL === null ? "" : String(parentURL),
    );

  const formatOf = (url) => {
    const format = ops.op_esm_format(String(url));
    return format === "" ? undefined : format;
  };

  const defaultLoad = (url) => {
    const raw = ops.op_esm_load_default(String(url));
    const separator = raw.indexOf("\0");
    return { format: raw.slice(0, separator), source: raw.slice(separator + 1) };
  };

  const hasLoadHook = () => esmHookSets.some((hooks) => hooks.load !== undefined);
  const runResolveHooks = (index, specifier, context) => {
    if (index < 0) {
      if (asyncActive()) {
        return {
          url: okReply(ops.op_esm_async_resolve(
            String(specifier),
            context.parentURL ?? "",
            encodeAttributes(context.importAttributes),
            context.conditions.join("\0"),
          )),
        };
      }
      return { url: defaultResolve(specifier, context.parentURL) };
    }
    const hooks = esmHookSets[index];
    if (hooks.resolve === undefined) {
      return runResolveHooks(index - 1, specifier, context);
    }
    let nextResult;
    let nextCalled = false;
    const nextResolve = (nextSpecifier, nextContext) => {
      nextCalled = true;
      const parentURL =
        nextContext !== undefined && nextContext !== null && nextContext.parentURL !== undefined
          ? nextContext.parentURL
          : context.parentURL;
      nextResult = runResolveHooks(index - 1, String(nextSpecifier), { ...context, parentURL });
      return nextResult;
    };
    let result = hooks.resolve(specifier, { ...context, data: hooks.data }, nextResolve);
    if (result === undefined || result === null) {
      if (!nextCalled) {
        throw hookFailure("the resolve hook must return a value or call nextResolve");
      }
      result = nextResult;
    }
    if (result === null || typeof result !== "object") {
      throw hookFailure("the resolve hook must return an object with a url");
    }
    return result;
  };

  const runLoadHooks = (index, url, format, attributes) => {
    if (index < 0) {
      if (asyncActive()) {
        const raw = okReply(ops.op_esm_async_load(
          String(url),
          format ?? "",
          encodeAttributes(attributes),
          importConditions.join("\0"),
        ));
        const separator = raw.indexOf("\0");
        return { format: raw.slice(0, separator), source: raw.slice(separator + 1) };
      }
      return defaultLoad(url);
    }
    const hooks = esmHookSets[index];
    if (hooks.load === undefined) return runLoadHooks(index - 1, url, format, attributes);
    let nextResult;
    const nextLoad = (nextUrl, nextContext) => {
      const nextFormat =
        nextContext !== undefined && nextContext !== null && nextContext.format !== undefined
          ? nextContext.format
          : format;
      nextResult = runLoadHooks(index - 1, String(nextUrl), nextFormat, attributes);
      return nextResult;
    };
    const result = hooks.load(
      url,
      { format, importAttributes: attributes, conditions: importConditions, data: hooks.data },
      nextLoad,
    );
    if (result === null || typeof result !== "object") {
      throw hookFailure("the load hook must return an object");
    }
    if (result.source === undefined) {
      if (nextResult === undefined) nextResult = runLoadHooks(index - 1, url, format, attributes);
      return {
        format: typeof result.format === "string" ? result.format : nextResult.format,
        source: nextResult.source,
      };
    }
    if (typeof result.source !== "string") {
      throw hookFailure("the load hook source must be a string");
    }
    if (typeof result.format !== "string") {
      throw hookFailure("the load hook must provide a format together with the source");
    }
    return { format: result.format, source: result.source };
  };

  const resolveBridge = (specifier, referrer, rawAttributes) => {
    const parentURL = referrer === "" || referrer === "." ? undefined : String(referrer);
    if (esmHookSets.length === 0) {
      if (!asyncActive()) return "";
      return okReply(ops.op_esm_async_resolve(
        String(specifier),
        parentURL ?? "",
        rawAttributes,
        importConditions.join("\0"),
      ));
    }
    const attributes = parseAttributes(rawAttributes);
    const result = runResolveHooks(esmHookSets.length - 1, String(specifier), {
      conditions: importConditions,
      parentURL,
      importAttributes: attributes,
    });
    if (typeof result.url !== "string" || result.url === "") {
      throw hookFailure("the resolve hook must return an object with a url");
    }
    if (!hasLoadHook() || esmHookLoads.has(result.url)) return result.url;
    esmHookLoads.add(result.url);
    const format = result.format ?? formatOf(result.url);
    const loaded = runLoadHooks(esmHookSets.length - 1, result.url, format, attributes);
    return result.url + "\0" + loaded.format + "\0" + loaded.source;
  };

  const registerHooks = (hooks) => {
    if (hooks === null || typeof hooks !== "object") {
      throw hookFailure('The "hooks" argument must be an object', "ERR_INVALID_ARG_TYPE");
    }
    if (hooks.resolve !== undefined && typeof hooks.resolve !== "function") {
      throw hookFailure('The "hooks.resolve" property must be of type function', "ERR_INVALID_ARG_TYPE");
    }
    if (hooks.load !== undefined && typeof hooks.load !== "function") {
      throw hookFailure('The "hooks.load" property must be of type function', "ERR_INVALID_ARG_TYPE");
    }
    esmHookSets.push({ resolve: hooks.resolve, load: hooks.load, data: hooks.data });
    ops.op_esm_set_sync_hooks_active();
  };
  const register = (specifier, parentURL, options) => {
    let parent;
    let opts;
    if (typeof parentURL === "string" || parentURL instanceof URL) {
      parent = String(parentURL);
      opts = options;
    } else if (parentURL !== undefined) {
      opts = parentURL;
    }
    if (opts !== undefined && opts !== null && opts.parentURL !== undefined) {
      parent = String(opts.parentURL);
    }
    const url = defaultResolve(String(specifier), parent);
    const data = globalThis.__thinpack.core.serialize(
      opts === undefined || opts === null ? undefined : opts.data,
      { transferredArrayBuffers: opts?.transferList },
    );
    const reply = ops.op_esm_register(url, data);
    if (reply !== "ok") throwHookError(reply);
  };

  Object.defineProperty(globalThis, "__thinpack_esm_hooks__", {
    value: { register, registerHooks },
  });
  Object.defineProperty(globalThis, "__thinpack_esm_resolve__", { value: resolveBridge });
})();
