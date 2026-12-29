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
  Object.defineProperty(globalThis, "__thinpack_async_hooks_active", {
    value: globalThis.__thinpack_async_hooks_active | 0,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  const bumpActive = (delta) => {
    globalThis.__thinpack_async_hooks_active =
      (globalThis.__thinpack_async_hooks_active | 0) + delta;
  };
  let executionId = ROOT_ASYNC_ID;
  let executionTriggerId = ROOT_TRIGGER_ASYNC_ID;
  let executionResource = ROOT_ASYNC_RESOURCE;
  const executionStack = [];
  const contextStack = [];
  const thenableScopeStack = [];
  let activeThenableScope;

  const IntrinsicPromise = Promise;
  let promisePatched = false;
  let userPromiseDepth = 0;
  const bracketSavedContexts = [];
  let openSyncBracket = false;
  let openSyncBracketContext;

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

  function openSyncAwaitBracket(context) {
    if (openSyncBracket) {
      if (openSyncBracketContext === context) return false;
      flushSyncAwaitBracket();
    }
    openSyncBracket = true;
    openSyncBracketContext = context;
    core.rawQueueMicrotask(() => {
      bracketSavedContexts.push(core.getAsyncContext());
      core.setAsyncContext(context);
    });
    return true;
  }

  function flushSyncAwaitBracket() {
    if (!openSyncBracket) return;
    openSyncBracket = false;
    openSyncBracketContext = undefined;
    core.rawQueueMicrotask(() => {
      core.setAsyncContext(bracketSavedContexts.pop());
    });
  }

  // QuickJS-NG implements `await` by calling intrinsic `js_promise_resolve`
  // with `ctx->promise_ctor` and attaching async-function resumptions directly
  // via C `perform_promise_then` (bypassing `Promise.prototype.then` and
  // emitting no BEFORE/AFTER promise hooks on reaction jobs). Installing a
  // spec-preserving `Promise` wrapper once an AsyncLocalStorage is enabled
  // makes `await <promise>` route through `js_promise_resolve_thenable_job`
  // (which fires BEFORE/AFTER and invokes `Promise.prototype.then`), allowing
  // us to bracket each `async` resumption with its captured ALS context while
  // keeping `p instanceof Promise`, `p.constructor === Promise`, and
  // `Promise.resolve(p) === p` intact and keeping zero overhead when ALS is
  // unused.
  function installAlsPromiseSupport() {
    if (promisePatched) return;
    promisePatched = true;

    const wrapThenHandler = (handler, context) => function () {
      const previous = core.getAsyncContext();
      flushSyncAwaitBracket();
      core.setAsyncContext(context);
      try {
        return Reflect.apply(handler, this, arguments);
      } finally {
        flushSyncAwaitBracket();
        core.setAsyncContext(previous);
      }
    };

    const wrapAwaitSettle = (settleFn, capturedCtx) => function (arg) {
      let saved;
      core.rawQueueMicrotask(() => {
        saved = core.getAsyncContext();
        core.setAsyncContext(capturedCtx);
      });
      try {
        return settleFn(arg);
      } finally {
        core.rawQueueMicrotask(() => {
          core.setAsyncContext(saved);
        });
      }
    };

    const alsPromiseThen = function then(onFulfilled, onRejected) {
      if (activeThenableScope !== undefined) {
        const scope = activeThenableScope;
        activeThenableScope = undefined;
        if (scope.isInternal) {
          scope.handledByThenable = true;
          const capturedCtx = scope.context;
          const resolve = typeof onFulfilled === "function"
            ? wrapAwaitSettle(onFulfilled, capturedCtx)
            : onFulfilled;
          const reject = typeof onRejected === "function"
            ? wrapAwaitSettle(onRejected, capturedCtx)
            : onRejected;
          userPromiseDepth++;
          try {
            return core.rawPromiseThen(this, resolve, reject);
          } finally {
            userPromiseDepth--;
          }
        }
      }
      const context = core.getAsyncContext();
      if (context === undefined && activeAlsCount === 0) {
        userPromiseDepth++;
        try {
          return core.rawPromiseThen(this, onFulfilled, onRejected);
        } finally {
          userPromiseDepth--;
        }
      }
      const wrappedFulfilled = typeof onFulfilled === "function"
        ? wrapThenHandler(onFulfilled, context)
        : onFulfilled;
      const wrappedRejected = typeof onRejected === "function"
        ? wrapThenHandler(onRejected, context)
        : onRejected;
      userPromiseDepth++;
      try {
        return core.rawPromiseThen(this, wrappedFulfilled, wrappedRejected);
      } finally {
        userPromiseDepth--;
      }
    };

    function ThinpackPromise(executor) {
      if (new.target === undefined) {
        throw new TypeError("Promise constructor cannot be invoked without 'new'");
      }
      if (typeof executor !== "function") {
        return new IntrinsicPromise(executor);
      }
      const wrappedExecutor = (resolve, reject) => {
        userPromiseDepth--;
        try {
          return executor(resolve, reject);
        } finally {
          userPromiseDepth++;
        }
      };
      userPromiseDepth++;
      try {
        return new.target === ThinpackPromise
          ? new IntrinsicPromise(wrappedExecutor)
          : Reflect.construct(IntrinsicPromise, [wrappedExecutor], new.target);
      } finally {
        userPromiseDepth--;
      }
    }
    Object.defineProperty(ThinpackPromise, "name", {
      value: "Promise",
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(ThinpackPromise, "prototype", {
      value: IntrinsicPromise.prototype,
      writable: false,
      enumerable: false,
      configurable: false,
    });
    for (const key of Reflect.ownKeys(IntrinsicPromise)) {
      if (key === "length" || key === "name" || key === "prototype") continue;
      const desc = Object.getOwnPropertyDescriptor(IntrinsicPromise, key);
      if (desc !== undefined) {
        Object.defineProperty(ThinpackPromise, key, desc);
      }
    }
    Object.defineProperty(IntrinsicPromise.prototype, "constructor", {
      value: ThinpackPromise,
      writable: true,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(IntrinsicPromise.prototype, "then", {
      value: alsPromiseThen,
      writable: true,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(globalThis, "Promise", {
      value: ThinpackPromise,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  function installPromiseHooks() {
    if (promiseHooksInstalled) return;
    promiseHooksInstalled = true;
    core.setPromiseHooks(
      promiseInit,
      promiseBefore,
      promiseAfter,
      promiseResolve,
      flushSyncAwaitBracket,
    );
  }

  function uninstallPromiseHooks() {
    if (!promiseHooksInstalled) return;
    promiseHooksInstalled = false;
    flushSyncAwaitBracket();
    core.setPromiseHooks(undefined, undefined, undefined, undefined, undefined);
  }

  function syncPromiseHooks() {
    if (promiseDepth !== 0) return;
    if (activeHookCount !== 0 || activeAlsCount !== 0) {
      installPromiseHooks();
    } else {
      uninstallPromiseHooks();
    }
  }

  function promiseInit(promise, parent) {
    const parentScope = promiseScopes.get(parent);
    const scope = {
      type: "PROMISE",
      asyncId: newAsyncId(),
      triggerAsyncId: parentScope === undefined ? executionId : parentScope.asyncId,
      context: core.getAsyncContext(),
      resource: promise,
      isInternal: userPromiseDepth === 0,
      handledByThenable: false,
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
    const previousContext = core.getAsyncContext();
    flushSyncAwaitBracket();
    executionStack.push(executionId, executionTriggerId, executionResource);
    contextStack.push(previousContext);
    thenableScopeStack.push(activeThenableScope);
    const scope = promiseScopes.get(promise);
    activeThenableScope = scope;
    if (scope === undefined) return;
    if (scope.context !== previousContext) {
      core.setAsyncContext(scope.context);
    }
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
      flushSyncAwaitBracket();
      if (scope !== undefined) bumpActive(-1);
      activeThenableScope = thenableScopeStack.pop();
      const previousContext = contextStack.pop();
      if (core.getAsyncContext() !== previousContext) {
        core.setAsyncContext(previousContext);
      }
      executionResource = executionStack.pop();
      executionTriggerId = executionStack.pop();
      executionId = executionStack.pop();
      if (--promiseDepth === 0) syncPromiseHooks();
    }
  }

  function promiseResolve(promise) {
    const scope = promiseScopes.get(promise);
    let openedBracket = false;
    if (activeAlsCount !== 0) {
      if (scope !== undefined && scope.isInternal && !scope.handledByThenable) {
        if (scope.context !== undefined || openSyncBracket) {
          openedBracket = openSyncAwaitBracket(scope.context);
        }
      } else if (openSyncBracket) {
        flushSyncAwaitBracket();
      }
    }
    if (promiseResolveHooks.length !== 0 && scope !== undefined) {
      for (let i = 0; i < promiseResolveHooks.length; i++) {
        promiseResolveHooks[i].callback(scope.asyncId);
      }
    }
    return openedBracket;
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
    if (scope === undefined) {
      return thisArg === undefined && args.length === 0
        ? callback()
        : thisArg === undefined && args.length === 1
          ? callback(args[0])
          : Reflect.apply(callback, thisArg, args);
    }
    const previousContext = core.getAsyncContext();
    flushSyncAwaitBracket();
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
        return thisArg === undefined && args.length === 0
          ? callback()
          : thisArg === undefined && args.length === 1
            ? callback(args[0])
            : Reflect.apply(callback, thisArg, args);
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
      flushSyncAwaitBracket();
      bumpActive(-1);
      executionResource = executionStack.pop();
      executionTriggerId = executionStack.pop();
      executionId = executionStack.pop();
      if (core.getAsyncContext() !== previousContext) {
        core.setAsyncContext(previousContext);
      }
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
      installAlsPromiseSupport();
      syncPromiseHooks();
    }

    run(store, callback, ...args) {
      this.#enable();
      const previousContext = core.getAsyncContext();
      flushSyncAwaitBracket();
      core.setAsyncContext(enterStore(previousContext, this.#id, store));
      try {
        return args.length === 0
          ? callback()
          : args.length === 1
            ? callback(args[0])
            : Reflect.apply(callback, undefined, args);
      } finally {
        flushSyncAwaitBracket();
        core.setAsyncContext(previousContext);
      }
    }

    exit(callback, ...args) {
      return this.run(undefined, callback, ...args);
    }

    enterWith(store) {
      this.#enable();
      flushSyncAwaitBracket();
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
      flushSyncAwaitBracket();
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
