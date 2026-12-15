(() => {
  const { FixedQueue } = __infra;
  const { op_run_microtasks } = __thinpack.ops;
  const getAsyncContext = () => undefined;
  const setAsyncContext = () => {};
  const reportExceptionCallback = err => { throw err; };
  const init = () => { tickInfo = new Uint8Array(2); };

  const queue = new FixedQueue();

  // Async hook emit functions. Default to no-ops; ext/node/ replaces them
  // at bootstrap via setAsyncHooksEmit() with the real implementations
  // from async_hooks.ts (emitBefore, emitAfter, emitDestroy).
  let emitBefore = (_asyncId, _triggerAsyncId, _resource) => {};
  let emitAfter = (_asyncId) => {};
  let emitDestroy = (_asyncId) => {};

  function setAsyncHooksEmit(before, after, destroy) {
    emitBefore = before;
    emitAfter = after;
    emitDestroy = destroy;
  }

  // Shared buffer with Rust - avoids JS-to-Rust op calls for tick scheduling.
  // Index 0: hasTickScheduled
  // Index 1: hasRejectionToWarn (set by Rust in promise_reject_callback)
  // Set by Rust during store_js_callbacks via __thinpack.__tickInfo.
  const kHasTickScheduled = 0;
  const kHasRejectionToWarn = 1;
  let tickInfo;

  function hasTickScheduled() {
    return tickInfo[kHasTickScheduled] === 1;
  }

  function hasRejectionToWarn() {
    return tickInfo[kHasRejectionToWarn] === 1;
  }

  function setHasRejectionToWarn(value) {
    tickInfo[kHasRejectionToWarn] = value ? 1 : 0;
  }

  function setHasTickScheduled(value) {
    tickInfo[kHasTickScheduled] = value ? 1 : 0;
  }

  // Enqueue a tick object. The object must have { callback, args } and
  // an async context snapshot. It may contain additional fields for
  // async hooks (asyncId, triggerAsyncId).
  function queueNextTick(tickObject) {
    if (queue.isEmpty()) {
      setHasTickScheduled(true);
    }
    queue.push(tickObject);
  }

  let pendingRejections = new Map();
  globalThis.trackRejection = (promise, reason, handled) => {
    if (handled) pendingRejections.delete(promise);
    else pendingRejections.set(promise, reason);
    setHasRejectionToWarn(pendingRejections.size !== 0);
  };

  function processPromiseRejections() {
    if (pendingRejections.size === 0) return false;
    const pending = pendingRejections;
    pendingRejections = new Map();
    for (const [promise, reason] of pending) {
      if (!process.emit("unhandledRejection", reason, promise)) {
        globalThis.fatalRejection = { reason };
        break;
      }
    }
    return true;
  }

  // Matches Node.js processTicksAndRejections() from
  // lib/internal/process/task_queues.js
  function processTicksAndRejections() {
    let tock;
    do {
      // deno-lint-ignore no-cond-assign
      while ((tock = queue.shift()) !== null) {
        const oldContext = getAsyncContext();
        setAsyncContext(tock.snapshot);

        const asyncId = tock.asyncId;
        emitBefore(asyncId, tock.triggerAsyncId, tock);

        try {
          const callback = tock.callback;
          if (tock.args === undefined) {
            callback();
          } else {
            const args = tock.args;
            switch (args.length) {
              case 1:
                callback(args[0]);
                break;
              case 2:
                callback(args[0], args[1]);
                break;
              case 3:
                callback(args[0], args[1], args[2]);
                break;
              case 4:
                callback(args[0], args[1], args[2], args[3]);
                break;
              default:
                callback(...args);
            }
          }
          emitAfter(asyncId);
        } catch (e) {
          // In Node.js, errors propagate from JS to C++ (TryCatch in
          // node_task_queue.cc InternalCallbackScope::Close), which calls
          // TriggerUncaughtException and then re-enters the drain loop.
          // We approximate this by catching here and routing through
          // reportExceptionCallback (which triggers uncaughtException),
          // then continuing the drain loop.
          reportExceptionCallback(e);
        } finally {
          emitDestroy(asyncId);
        }

        setAsyncContext(oldContext);
      }
      op_run_microtasks();
    } while (!globalThis.fatalRejection && (!queue.isEmpty() || processPromiseRejections()));
    setHasTickScheduled(false);
    setHasRejectionToWarn(pendingRejections.size !== 0);
  }

  // Flush microtasks and drain the nextTick queue if work is pending.
  // Under Explicit microtask policy, microtasks (promise continuations)
  // don't run automatically. We flush them here so that any ticks they
  // schedule are discovered and drained in the same iteration.
  //
  // IMPORTANT: When ticks are already scheduled, we skip the microtask
  // flush and go straight to processTicksAndRejections, which drains
  // ticks BEFORE running microtasks. This preserves the Node.js
  // invariant that nextTick callbacks fire before Promise.then
  // continuations in the same event loop phase.
  //
  // This is the single drain function used by: __eventLoopTick (from
  // Rust), __drainNextTickAndMacrotasks (I/O tight loop), runNextTicks
  // (interleaved between timer/immediate callbacks), and runImmediates.
  function drainTicks() {
    if (globalThis.fatalRejection) return;
    if (!hasTickScheduled() && !hasRejectionToWarn()) {
      op_run_microtasks();
      if (!hasTickScheduled() && !hasRejectionToWarn()) {
        return;
      }
    }
    processTicksAndRejections();
  }

  // Alias for timer/immediate interleaving (matches Node.js name).
  const runNextTicks = drainTicks;


  init();
  process.nextTick = (callback, ...args) => queueNextTick({ callback, args });
  globalThis.checkpoint = runNextTicks;
  globalThis.queueMicrotask = callback => { Promise.resolve().then(callback); };
})();
