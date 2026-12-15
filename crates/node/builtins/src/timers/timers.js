(() => {
  const core = globalThis.__thinpack.core;
  let asyncHooks;
  const hooks = () =>
    asyncHooks ?? (asyncHooks = globalThis.__thinpack_require__(
      "node:thinpack/internal/async_hooks",
    ));

  const kScope = Symbol("thinpack.timerScope");
  const kTimeoutRefed = Symbol("thinpack.timeoutRefed");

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
      return this[kTimeoutRefed] !== false;
    }
    [Symbol.toPrimitive]() {
      return this._timerId;
    }
  }

  const create = (repeat) => (callback, delay, ...args) => {
    if (typeof callback !== "function") {
      throw invalidCallback();
    }
    const asyncHooks = hooks();
    const scope = asyncHooks.createResourceScope("Timeout");
    const timer = core.createTimer(
      (...timerArgs) => {
        try {
          asyncHooks.runInScope(scope, callback, undefined, timerArgs);
        } finally {
          if (!repeat) asyncHooks.destroyScope(scope);
        }
      },
      delay === undefined ? 1 : delay,
      args,
      repeat,
      true,
      false,
    );
    timer[kScope] = scope;
    Object.setPrototypeOf(timer, Timeout.prototype);
    asyncHooks.attachResource(scope, timer);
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
      this._argv = args.length === 0 ? null : args;
      this.asyncId = scope?.asyncId;
      this.triggerAsyncId = scope?.triggerAsyncId;
      this._onImmediate = function (...callbackArgs) {
        const asyncHooks = hooks();
        try {
          asyncHooks.runInScope(scope, callback, this, callbackArgs);
        } finally {
          asyncHooks.destroyScope(scope);
        }
      };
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

  const setImmediate = (callback, ...args) => {
    if (typeof callback !== "function") {
      throw invalidCallback();
    }
    const asyncHooks = hooks();
    const scope = asyncHooks.createResourceScope("Immediate");
    const immediate = new Immediate(callback, args, scope);
    asyncHooks.attachResource(scope, immediate);
    core.immediateRefCount(true);
    core.queueImmediate(immediate);
    return immediate;
  };

  const clearTimer = (timer) => {
    if (timer !== null && typeof timer === "object") {
      const scope = timer[kScope];
      if (scope !== undefined) hooks().destroyScope(scope);
      core.cancelTimer(timer);
    }
  };

  const clearImmediate = (immediate) => {
    if (!(immediate instanceof Immediate) || immediate._destroyed) {
      return;
    }
    core.clearImmediate(immediate);
    hooks().destroyScope(immediate[kImmediateScope]);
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
