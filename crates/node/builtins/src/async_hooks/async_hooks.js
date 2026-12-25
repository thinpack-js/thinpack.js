(() => {
  const {
    AsyncLocalStorage,
    AsyncResource,
    createHook: rawCreateHook,
    executionAsyncId,
    executionAsyncResource,
    triggerAsyncId,
  } = require("node:thinpack/internal/async_hooks");

  const bump = (delta) => {
    globalThis.__thinpack_async_hooks_active =
      (globalThis.__thinpack_async_hooks_active | 0) + delta;
  };

  const kScopeTracked = Symbol.for("thinpack.asyncResourceScopeTracked");
  if (!AsyncResource.prototype[kScopeTracked]) {
    const rawRunInAsyncScope = AsyncResource.prototype.runInAsyncScope;
    AsyncResource.prototype.runInAsyncScope = function runInAsyncScope() {
      bump(1);
      try {
        return rawRunInAsyncScope.apply(this, arguments);
      } finally {
        bump(-1);
      }
    };
    AsyncResource.prototype[kScopeTracked] = true;
  }

  const kAlsTracked = Symbol.for("thinpack.asyncLocalStorageTracked");
  if (!AsyncLocalStorage.prototype[kAlsTracked]) {
    const enabledAls = new WeakSet();
    const rawRun = AsyncLocalStorage.prototype.run;
    const rawEnterWith = AsyncLocalStorage.prototype.enterWith;
    const rawDisable = AsyncLocalStorage.prototype.disable;

    AsyncLocalStorage.prototype.run = function run(store) {
      if (!enabledAls.has(this) && !Object.is(this.getStore(), store)) {
        enabledAls.add(this);
        bump(1);
      }
      return rawRun.apply(this, arguments);
    };
    AsyncLocalStorage.prototype.enterWith = function enterWith() {
      if (!enabledAls.has(this)) {
        enabledAls.add(this);
        bump(1);
      }
      return rawEnterWith.apply(this, arguments);
    };
    AsyncLocalStorage.prototype.disable = function disable() {
      if (enabledAls.delete(this)) {
        bump(-1);
      }
      return rawDisable.apply(this, arguments);
    };
    AsyncLocalStorage.prototype[kAlsTracked] = true;
  }

  const createHook = (functions) => {
    const hook = rawCreateHook(functions);
    const hasCallbacks =
      functions.init !== undefined ||
      functions.before !== undefined ||
      functions.after !== undefined ||
      functions.destroy !== undefined ||
      functions.promiseResolve !== undefined;
    let enabled = false;
    const rawEnable = hook.enable;
    const rawDisable = hook.disable;
    hook.enable = function enable() {
      if (!enabled) {
        enabled = true;
        if (hasCallbacks) bump(1);
      }
      return rawEnable.call(this);
    };
    hook.disable = function disable() {
      if (enabled) {
        enabled = false;
        if (hasCallbacks) bump(-1);
      }
      return rawDisable.call(this);
    };
    return hook;
  };

  module.exports = {
    AsyncLocalStorage,
    AsyncResource,
    createHook,
    executionAsyncId,
    executionAsyncResource,
    triggerAsyncId,
  };
})();
