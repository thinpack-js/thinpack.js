(() => {
  const core = globalThis.__thinpack.core;
  globalThis.__thinpack_async_hooks_active ??= 0;
  let asyncHooks;
  const hooks = () =>
    asyncHooks ?? (asyncHooks = globalThis.__thinpack_require__(
      "node:thinpack/internal/async_hooks",
    ));

  const kScope = Symbol("thinpack.timerScope");
  const kTimeoutRefed = Symbol("thinpack.timeoutRefed");
  const fnCall = Function.prototype.call;
  const fnApply = Function.prototype.apply;
  const safeCallback = (callback) =>
    callback.call === fnCall && callback.apply === fnApply
      ? callback
      : function (...callbackArgs) {
        return Reflect.apply(callback, this, callbackArgs);
      };

  const invalidCallback = () => {
    const error = new TypeError('The "callback" argument must be of type function');
    error.code = "ERR_INVALID_ARG_TYPE";
    return error;
  };
  class Timeout {
    ref() {
      core.refTimer(this);
      this[kTimeoutRefed] = true;
      return this;
    }
    unref() {
      core.unrefTimer(this);
      this[kTimeoutRefed] = false;
      return this;
    }
    refresh() {
      core.refreshTimer(this);
      return this;
    }
    hasRef() {
      return this[kTimeoutRefed];
    }
    [Symbol.toPrimitive]() {
      return this._timerId;
    }
  }
  Timeout.prototype[kTimeoutRefed] = true;

  const create = (repeat) => function (callback, delay) {
    if (typeof callback !== "function") {
      throw invalidCallback();
    }
    let args;
    const argCount = arguments.length;
    if (argCount > 2) {
      args = new Array(argCount - 2);
      for (let i = 2; i < argCount; i++) args[i - 2] = arguments[i];
    }
    const ms = delay === undefined ? 1 : delay;
    if ((globalThis.__thinpack_async_hooks_active | 0) !== 0) {
      const ah = hooks();
      const scope = ah.createResourceScope("Timeout");
      if (scope !== undefined) {
        const timer = core.createTimer(
          function (...timerArgs) {
            globalThis.__thinpack_async_hooks_active =
              (globalThis.__thinpack_async_hooks_active | 0) + 1;
            try {
              ah.runInScope(scope, callback, this, timerArgs);
            } finally {
              globalThis.__thinpack_async_hooks_active =
                (globalThis.__thinpack_async_hooks_active | 0) - 1;
              if (!repeat) ah.destroyScope(scope);
            }
          },
          ms,
          args,
          repeat,
          true,
          false,
        );
        Object.setPrototypeOf(timer, Timeout.prototype);
        timer[kScope] = scope;
        ah.attachResource(scope, timer);
        return timer;
      }
    }
    const timer = core.createTimer(
      safeCallback(callback),
      ms,
      args,
      repeat,
      true,
      false,
    );
    Object.setPrototypeOf(timer, Timeout.prototype);
    return timer;
  };

  const setTimeout = create(false);
  const setInterval = create(true);
  const kImmediateScope = Symbol("thinpack.immediateScope");
  class Immediate {
    _idleNext = null;
    _idlePrev = null;
    _destroyed = false;
    [core.kRefed] = true;

    constructor(callback, args, scope) {
      this[kImmediateScope] = scope;
      this._argv = args;
      if (scope !== undefined) {
        this.asyncId = scope.asyncId;
        this.triggerAsyncId = scope.triggerAsyncId;
        this._onImmediate = function (...callbackArgs) {
          const ah = hooks();
          globalThis.__thinpack_async_hooks_active =
            (globalThis.__thinpack_async_hooks_active | 0) + 1;
          try {
            ah.runInScope(scope, callback, this, callbackArgs);
          } finally {
            globalThis.__thinpack_async_hooks_active =
              (globalThis.__thinpack_async_hooks_active | 0) - 1;
            ah.destroyScope(scope);
          }
        };
      } else {
        this.asyncId = undefined;
        this.triggerAsyncId = undefined;
        this._onImmediate = safeCallback(callback);
      }
    }

    ref() {
      if (!this._destroyed && !this[core.kRefed]) {
        this[core.kRefed] = true;
        core.immediateRefCount(true, this);
      }
      return this;
    }
    unref() {
      if (!this._destroyed && this[core.kRefed]) {
        this[core.kRefed] = false;
        core.immediateRefCount(false, this);
      }
      return this;
    }
    hasRef() {
      return this[core.kRefed] === true;
    }
  }

  function setImmediate(callback) {
    if (typeof callback !== "function") {
      throw invalidCallback();
    }
    let args = null;
    const argCount = arguments.length;
    if (argCount > 1) {
      args = new Array(argCount - 1);
      for (let i = 1; i < argCount; i++) args[i - 1] = arguments[i];
    }
    let scope;
    let ah;
    if ((globalThis.__thinpack_async_hooks_active | 0) !== 0) {
      ah = hooks();
      scope = ah.createResourceScope("Immediate");
    }
    const immediate = new Immediate(callback, args, scope);
    if (scope !== undefined) {
      ah.attachResource(scope, immediate);
    }
    core.immediateRefCount(true);
    core.queueImmediate(immediate);
    return immediate;
  }

  const clearTimer = (timer) => {
    if (timer instanceof Timeout) {
      const scope = timer[kScope];
      if (scope !== undefined) hooks().destroyScope(scope);
      core.cancelTimer(timer);
    } else if (timer !== null && typeof timer === "object") {
      core.cancelTimer(timer);
    }
  };

  const clearImmediate = (immediate) => {
    if (!(immediate instanceof Immediate) || immediate._destroyed) {
      return;
    }
    core.clearImmediate(immediate);
    const scope = immediate[kImmediateScope];
    if (scope !== undefined) hooks().destroyScope(scope);
  };

  const timers = {
    setTimeout,
    setInterval,
    setImmediate,
    clearTimeout: clearTimer,
    clearInterval: clearTimer,
    clearImmediate,
  };

  Object.assign(globalThis, timers);
  globalThis.__thinpack_timers = timers;
})();
