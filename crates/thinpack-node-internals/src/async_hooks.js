(() => {
  const core = globalThis.__thinpack.core;
  const ROOT_ASYNC_ID = 1;
  const ROOT_TRIGGER_ASYNC_ID = 0;
  const ROOT_ASYNC_RESOURCE = {};

  const HOOK_NAMES = ["init", "before", "after", "destroy", "promiseResolve"];

  const initHooks = [];
  const beforeHooks = [];
  const afterHooks = [];
  const destroyHooks = [];
  const promiseResolveHooks = [];

  const hookLists = {
    init: initHooks,
    before: beforeHooks,
    after: afterHooks,
    destroy: destroyHooks,
    promiseResolve: promiseResolveHooks,
  };

  let lastAsyncId = ROOT_ASYNC_ID;
  let lastStorageId = 0;
  let activeHookCount = 0;
  let activeAlsCount = 0;
  let promiseHooksInstalled = false;
  const bumpActive = (delta) => {
    globalThis.__thinpack_async_hooks_active =
      (globalThis.__thinpack_async_hooks_active | 0) + delta;
  };
  const promiseSettleCallbacks = new WeakMap();
  let executionId = ROOT_ASYNC_ID;
  let executionTriggerId = ROOT_TRIGGER_ASYNC_ID;
  let executionResource = ROOT_ASYNC_RESOURCE;
  const executionStack = [];

  const promiseScopes = new WeakMap();
  let promiseDepth = 0;
  const destroyQueue = [];
  let destroyHead = 0;
  let destroyScheduled = false;
  let drainingDestroyQueue = false;

  function scheduleDestroyDrain() {
    if (destroyScheduled || drainingDestroyQueue) return;
    destroyScheduled = true;
    // Use the engine's raw immediate so the drain itself does not create an
    // async-hooks resource (which would keep rescheduling itself). Match Node's
    // `AsyncWrap::EmitDestroy` by keeping the drain unrefed so it does not hold
    // the event loop open when no other refed handle is active; it still drains
    // when another handle runs a turn.
    if (typeof core.queueImmediate === "function" && core.kRefed !== undefined) {
      core.queueImmediate({
        [core.kRefed]: false,
        _destroyed: false,
        _onImmediate: drainDestroyQueue,
      });
    } else {
      queueMicrotask(drainDestroyQueue);
    }
  }

  function drainDestroyQueue() {
    drainingDestroyQueue = true;
    try {
      while (destroyHead < destroyQueue.length) {
        const asyncId = destroyQueue[destroyHead++];
        for (let i = 0; i < destroyHooks.length; i++) {
          destroyHooks[i].callback(asyncId);
        }
      }
    } finally {
      drainingDestroyQueue = false;
      if (destroyHead < destroyQueue.length) {
        destroyQueue.splice(0, destroyHead);
        destroyHead = 0;
        destroyScheduled = false;
        scheduleDestroyDrain();
      } else {
        destroyQueue.length = 0;
        destroyHead = 0;
        destroyScheduled = false;
      }
    }
  }

  function enqueueDestroy(asyncId) {
    if (destroyHooks.length === 0 || typeof asyncId !== "number" || asyncId <= 0) {
      return;
    }
    destroyQueue.push(asyncId);
    scheduleDestroyDrain();
  }

  // The destroy queue follows Node's `lib/internal/async_hooks.js`
  // `emitDestroyScript` and `src/async_wrap.cc` `AsyncWrap::EmitDestroy` /
  // `DestroyAsyncIdsCallback`: destroy hooks are drained on a later immediate
  // turn rather than synchronously when the resource is released.
  const promiseFinalizer = typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry((asyncId) => {
      enqueueDestroy(asyncId);
    })
    : undefined;

  const asyncCallbackError = (name) => {
    const error = new TypeError(
      'The "hook.' + name + '" argument must be of type function',
    );
    error.code = "ERR_ASYNC_CALLBACK";
    return error;
  };

  function enabledHooksExist() {
    return activeHookCount !== 0;
  }

  function hasActiveAsyncContext() {
    return activeAlsCount !== 0 || executionId !== ROOT_ASYNC_ID;
  }

  function newAsyncId() {
    return ++lastAsyncId;
  }

  function getDefaultTriggerAsyncId() {
    return executionId;
  }

  function executionAsyncId() {
    return executionId;
  }

  function triggerAsyncId() {
    return executionTriggerId;
  }

  function executionAsyncResource() {
    return executionResource;
  }

  function createHook(functions) {
    if (functions === null || typeof functions !== "object") {
      const error = new TypeError('The "hooks" argument must be of type object');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    const entries = [];
    for (let i = 0; i < HOOK_NAMES.length; i++) {
      const name = HOOK_NAMES[i];
      const callback = functions[name];
      if (callback === undefined) continue;
      if (typeof callback !== "function") throw asyncCallbackError(name);
      entries.push({ name, callback });
    }

    let enabled = false;
    const hook = {
      enable() {
        if (enabled) return hook;
        enabled = true;
        for (const entry of entries) hookLists[entry.name].push(entry);
        if (entries.length !== 0) {
          activeHookCount++;
          bumpActive(1);
          syncPromiseHooks();
        }
        return hook;
      },
      disable() {
        if (!enabled) return hook;
        enabled = false;
        for (const entry of entries) {
          const list = hookLists[entry.name];
          const index = list.indexOf(entry);
          if (index !== -1) list.splice(index, 1);
        }
        if (entries.length !== 0) {
          activeHookCount--;
          bumpActive(-1);
          syncPromiseHooks();
        }
        return hook;
      },
    };
    return hook;
  }

  function installPromiseHooks() {
    if (promiseHooksInstalled) return;
    promiseHooksInstalled = true;
    core.setPromiseHooks(promiseInit, promiseBefore, promiseAfter, promiseResolve);
  }

  function uninstallPromiseHooks() {
    if (!promiseHooksInstalled) return;
    promiseHooksInstalled = false;
    // The hidden core binding's setPromiseHooks accumulates callbacks. Its op
    // replaces them.
    core.setPromiseHooks(undefined, undefined, undefined, undefined);
  }

  function syncPromiseHooks() {
    if (promiseDepth !== 0) return;
    if (activeHookCount !== 0 || activeAlsCount !== 0) {
      installPromiseHooks();
    } else {
      uninstallPromiseHooks();
    }
  }

  // QuickJS has no V8-style continuation embedder data. AsyncLocalStorage and
  // domain keep their store visible across a returned thenable by restoring the
  // previous context when the promise settles; using the promiseResolve hook
  // avoids attaching a handler that would swallow an unhandled rejection.
  function whenPromiseSettles(promise, callback) {
    const details = core.getPromiseDetails(promise);
    if (details[0] !== 0) {
      queueMicrotask(callback);
      return;
    }
    const existing = promiseSettleCallbacks.get(promise);
    if (existing !== undefined) existing.push(callback);
    else promiseSettleCallbacks.set(promise, [callback]);
    syncPromiseHooks();
  }
  function promiseInit(promise, parent) {
    const parentScope = promiseScopes.get(parent);
    const scope = {
      type: "PROMISE",
      asyncId: newAsyncId(),
      triggerAsyncId: parentScope === undefined ? executionId : parentScope.asyncId,
      resource: promise,
    };
    promiseScopes.set(promise, scope);
    if (destroyHooks.length !== 0) {
      promiseFinalizer?.register(promise, scope.asyncId);
    }
    if (initHooks.length !== 0) {
      for (let i = 0; i < initHooks.length; i++) {
        initHooks[i].callback(scope.asyncId, "PROMISE", scope.triggerAsyncId, promise);
      }
    }
  }

  function promiseBefore(promise) {
    promiseDepth++;
    executionStack.push(executionId, executionTriggerId, executionResource);
    const scope = promiseScopes.get(promise);
    if (scope === undefined) return;
    executionId = scope.asyncId;
    executionTriggerId = scope.triggerAsyncId;
    executionResource = promise;
    bumpActive(1);
    for (let i = 0; i < beforeHooks.length; i++) {
      beforeHooks[i].callback(scope.asyncId);
    }
  }

  function promiseAfter(promise) {
    if (promiseDepth === 0) return;
    const scope = promiseScopes.get(promise);
    try {
      if (scope !== undefined) {
        for (let i = 0; i < afterHooks.length; i++) {
          afterHooks[i].callback(scope.asyncId);
        }
      }
    } finally {
      if (scope !== undefined) bumpActive(-1);
      executionResource = executionStack.pop();
      executionTriggerId = executionStack.pop();
      executionId = executionStack.pop();
      if (--promiseDepth === 0) syncPromiseHooks();
    }
  }

  function promiseResolve(promise) {
    const callbacks = promiseSettleCallbacks.get(promise);
    if (callbacks !== undefined) {
      promiseSettleCallbacks.delete(promise);
      for (let i = 0; i < callbacks.length; i++) callbacks[i]();
    }
    if (promiseResolveHooks.length === 0) return;
    const scope = promiseScopes.get(promise);
    if (scope === undefined) return;
    for (let i = 0; i < promiseResolveHooks.length; i++) {
      promiseResolveHooks[i].callback(scope.asyncId);
    }
  }
  function createResourceScope(type, force = false) {
    if (!force && activeHookCount === 0 && !hasActiveAsyncContext()) return undefined;
    return {
      type,
      asyncId: newAsyncId(),
      triggerAsyncId: executionId,
      context: core.getAsyncContext(),
      resource: undefined,
      destroyed: false,
    };
  }

  function attachResource(scope, resource) {
    if (scope === undefined) return;
    scope.resource = resource;
    for (let i = 0; i < initHooks.length; i++) {
      initHooks[i].callback(scope.asyncId, scope.type, scope.triggerAsyncId, resource);
    }
  }

  function runInScope(scope, callback, thisArg, args) {
    if (scope === undefined) return Reflect.apply(callback, thisArg, args);
    const previousContext = core.getAsyncContext();
    if (previousContext !== scope.context) core.setAsyncContext(scope.context);
    executionStack.push(executionId, executionTriggerId, executionResource);
    executionId = scope.asyncId;
    executionTriggerId = scope.triggerAsyncId;
    executionResource = scope.resource;
    bumpActive(1);
    try {
      for (let i = 0; i < beforeHooks.length; i++) {
        beforeHooks[i].callback(scope.asyncId);
      }
      try {
        return Reflect.apply(callback, thisArg, args);
      } catch (error) {
        const process = globalThis.process;
        const handler = process?._handleDomainError;
        if (typeof handler === "function" && handler(error) === true) {
          return undefined;
        }
        throw error;
      } finally {
        for (let i = 0; i < afterHooks.length; i++) {
          afterHooks[i].callback(scope.asyncId);
        }
      }
    } finally {
      bumpActive(-1);
      executionResource = executionStack.pop();
      executionTriggerId = executionStack.pop();
      executionId = executionStack.pop();
      if (previousContext !== scope.context) core.setAsyncContext(previousContext);
    }
  }

  function destroyScope(scope) {
    if (scope === undefined || scope.destroyed) return;
    scope.destroyed = true;
    enqueueDestroy(scope.asyncId);
  }

  class AsyncResource {
    #scope;

    constructor(type, options = {}) {
      if (typeof type !== "string") {
        const error = new TypeError(
          'The "type" argument must be of type string',
        );
        error.code = "ERR_INVALID_ARG_TYPE";
        throw error;
      }
      const scope = createResourceScope(type, true);
      if (options.triggerAsyncId !== undefined) {
        scope.triggerAsyncId = options.triggerAsyncId;
      }
      this.#scope = scope;
      attachResource(scope, this);
    }

    asyncId() {
      return this.#scope.asyncId;
    }

    triggerAsyncId() {
      return this.#scope.triggerAsyncId;
    }

    runInAsyncScope(callback, thisArg, ...args) {
      return runInScope(this.#scope, callback, thisArg, args);
    }

    emitDestroy() {
      destroyScope(this.#scope);
      return this;
    }

    bind(callback, thisArg) {
      const resource = this;
      const bound = thisArg === undefined
        ? function (...args) {
          return resource.runInAsyncScope(callback, this, ...args);
        }
        : function (...args) {
          return resource.runInAsyncScope(callback, thisArg, ...args);
        };
      Object.defineProperty(bound, "length", {
        value: callback.length,
        configurable: true,
      });
      return bound;
    }

    static bind(callback, type, thisArg) {
      const resourceType = type || callback.name || "bound-anonymous-fn";
      return new AsyncResource(resourceType).bind(callback, thisArg);
    }
  }
  const enterStore = (context, id, store) => ({
    __proto__: null,
    ...context,
    [id]: store,
  });

  class AsyncLocalStorage {
    #id;
    #defaultValue;

    constructor(options = {}) {
      this.#defaultValue = options.defaultValue;
    }

    #enable() {
      if (this.#id !== undefined) return;
      this.#id = lastStorageId++;
      activeAlsCount++;
      bumpActive(1);
      syncPromiseHooks();
    }

    run(store, callback, ...args) {
      if (Object.is(this.getStore(), store)) {
        return Reflect.apply(callback, undefined, args);
      }
      this.#enable();
      const previousContext = core.getAsyncContext();
      core.setAsyncContext(enterStore(previousContext, this.#id, store));
      let result;
      try {
        result = Reflect.apply(callback, undefined, args);
      } catch (error) {
        core.setAsyncContext(previousContext);
        throw error;
      }
      const isThenable = result !== null &&
        (typeof result === "object" || typeof result === "function") &&
        typeof result.then === "function";
      if (isThenable) {
        const restore = () => core.setAsyncContext(previousContext);
        whenPromiseSettles(Promise.resolve(result), restore);
      } else {
        core.setAsyncContext(previousContext);
      }
      return result;
    }

    exit(callback, ...args) {
      return this.run(undefined, callback, ...args);
    }

    enterWith(store) {
      this.#enable();
      core.setAsyncContext(enterStore(core.getAsyncContext(), this.#id, store));
    }

    getStore() {
      if (this.#id === undefined) return this.#defaultValue;
      const context = core.getAsyncContext();
      if (context === undefined || context === null || !(this.#id in context)) {
        return this.#defaultValue;
      }
      return context[this.#id];
    }

    disable() {
      if (this.#id === undefined) return;
      const id = this.#id;
      this.#id = undefined;
      activeAlsCount--;
      bumpActive(-1);
      const context = core.getAsyncContext();
      if (context != null && id in context) {
        const mapping = { __proto__: null, ...context };
        delete mapping[id];
        core.setAsyncContext(mapping);
      }
      syncPromiseHooks();
    }
  }

  module.exports = {
    AsyncLocalStorage,
    AsyncResource,
    attachResource,
    createHook,
    createResourceScope,
    destroyScope,
    enabledHooksExist,
    executionAsyncId,
    executionAsyncResource,
    getDefaultTriggerAsyncId,
    newAsyncId,
    runInScope,
    triggerAsyncId,
  };
})();
