(() => {
  const timers = globalThis.__thinpack_timers;

  const { AbortError } = require("node:thinpack/internal/errors");

  const validateSignal = (options) => {
    const signal = options && options.signal;
    if (
      signal !== undefined &&
      (signal === null || typeof signal !== "object" || !("aborted" in signal))
    ) {
      throw new TypeError("The \"options.signal\" argument must be an AbortSignal");
    }
    return signal;
  };

  const rejection = (signal) => Promise.reject(new AbortError(undefined, { cause: signal.reason }));

  const setTimeout = (delay, value, options) => {
    const signal = validateSignal(options);
    if (signal === undefined || !signal.aborted) {
      return new Promise((resolve, reject) => {
        const timer = timers.setTimeout(() => {
          signal?.removeEventListener("abort", onAbort);
          resolve(value);
        }, delay);
        const onAbort = () => {
          timers.clearTimeout(timer);
          reject(new AbortError(undefined, { cause: signal.reason }));
        };
        signal?.addEventListener("abort", onAbort, { once: true });
      });
    }
    return rejection(signal);
  };

  const setImmediate = (value, options) => {
    const signal = validateSignal(options);
    if (signal === undefined || !signal.aborted) {
      return new Promise((resolve, reject) => {
        const timer = timers.setImmediate(() => {
          signal?.removeEventListener("abort", onAbort);
          resolve(value);
        });
        const onAbort = () => {
          timers.clearImmediate(timer);
          reject(new AbortError(undefined, { cause: signal.reason }));
        };
        signal?.addEventListener("abort", onAbort, { once: true });
      });
    }
    return rejection(signal);
  };

  const setInterval = (delay, value, options) => {
    const signal = validateSignal(options);
    if (signal !== undefined && signal.aborted) {
      let done = false;
      return {
        [Symbol.asyncIterator]() {
          return this;
        },
        next() {
          if (done) return Promise.resolve({ value: undefined, done: true });
          done = true;
          return rejection(signal);
        },
        return() {
          done = true;
          return Promise.resolve({ value: undefined, done: true });
        },
      };
    }

    let pendingTicks = 0;
    let waiters = [];
    let waiterHead = 0;
    let closed = false;

    const takeWaiter = () => {
      if (waiterHead >= waiters.length) return undefined;
      const waiter = waiters[waiterHead];
      waiters[waiterHead] = undefined;
      waiterHead += 1;
      if (waiterHead === waiters.length) {
        waiters.length = 0;
        waiterHead = 0;
      } else if (waiterHead >= 64 && waiterHead * 2 >= waiters.length) {
        waiters = waiters.slice(waiterHead);
        waiterHead = 0;
      }
      return waiter;
    };

    const drainWaiters = (settle) => {
      if (waiterHead >= waiters.length) return;
      const pending = waiters;
      const start = waiterHead;
      waiters = [];
      waiterHead = 0;
      for (let i = start; i < pending.length; i += 1) {
        settle(pending[i]);
      }
    };

    const timer = timers.setInterval(() => {
      const waiter = takeWaiter();
      if (waiter !== undefined) {
        waiter.resolve({ value, done: false });
      } else {
        pendingTicks += 1;
      }
    }, delay);

    const onAbort = () => {
      timers.clearInterval(timer);
      const error = new AbortError(undefined, { cause: signal.reason });
      drainWaiters((waiter) => waiter.reject(error));
    };

    if (signal !== undefined) {
      signal.addEventListener("abort", onAbort, { once: true });
    }

    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next() {
        if (pendingTicks > 0) {
          pendingTicks -= 1;
          return Promise.resolve({ value, done: false });
        }
        if (closed) {
          return Promise.resolve({ value: undefined, done: true });
        }
        if (signal !== undefined && signal.aborted) {
          return rejection(signal);
        }
        return new Promise((resolve, reject) => {
          waiters.push({ resolve, reject });
        });
      },
      return() {
        if (!closed) {
          closed = true;
          pendingTicks = 0;
          timers.clearInterval(timer);
          signal?.removeEventListener("abort", onAbort);
          drainWaiters((waiter) => waiter.resolve({ value: undefined, done: true }));
        }
        return Promise.resolve({ value: undefined, done: true });
      },
      ref() {
        timer.ref();
        return this;
      },
      unref() {
        timer.unref();
        return this;
      },
    };
  };

  const scheduler = {
    async wait(delay, options) {
      if (typeof delay !== "number") {
        throw new TypeError(
          `The "delay" argument must be of type number. Received type ${typeof delay}`,
        );
      }
      await setTimeout(delay, undefined, options);
    },
    yield() {
      return new Promise((resolve) => {
        timers.setImmediate(resolve);
      });
    },
  };

  module.exports = { setTimeout, setImmediate, setInterval, scheduler };
})();
