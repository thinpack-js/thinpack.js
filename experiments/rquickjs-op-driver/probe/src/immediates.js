(() => {
  const op_immediate_check = () => {};
  const emitBefore = () => {};
  const emitAfter = () => {};
  const emitDestroy = () => {};
  const runNextTicks = checkpoint;

  class ImmediateList {
    constructor() {
      this.head = null;
      this.tail = null;
    }
    append(item) {
      if (this.tail !== null) {
        this.tail._idleNext = item;
        item._idlePrev = this.tail;
      } else {
        this.head = item;
      }
      this.tail = item;
    }
    remove(item) {
      if (item._idleNext) {
        item._idleNext._idlePrev = item._idlePrev;
      }
      if (item._idlePrev) {
        item._idlePrev._idleNext = item._idleNext;
      }
      if (item === this.head) {
        this.head = item._idleNext;
      }
      if (item === this.tail) {
        this.tail = item._idlePrev;
      }
      item._idleNext = null;
      item._idlePrev = null;
    }
  }

  const immediateQueue = new ImmediateList();
  const outstandingQueue = new ImmediateList();

  // Shared buffer with Rust - avoids JS-to-Rust op calls for immediate info.
  // Indices: 0 = count, 1 = ref_count, 2 = has_outstanding
  const kImmCount = 0;
  const kImmRefCount = 1;
  const kImmHasOutstanding = 2;
  const kRefed = Symbol("refed");
  let immediateInfo;

  function queueImmediate(immediate) {
    immediateInfo[kImmCount]++;
    immediateQueue.append(immediate);
  }

  function clearImmediate(immediate) {
    if (!immediate || immediate._destroyed) {
      return;
    }
    immediateInfo[kImmCount]--;
    immediate._destroyed = true;
    if (immediate[kRefed]) {
      immediateInfo[kImmRefCount]--;
      if (immediateInfo[kImmRefCount] === 0) {
        op_immediate_check(false);
      }
    }
    immediate[kRefed] = null;
    emitDestroy(immediate.asyncId);
    immediate._onImmediate = null;
    immediateQueue.remove(immediate);
  }

  function runImmediates() {
    const queue = outstandingQueue.head !== null
      ? outstandingQueue
      : immediateQueue;
    let immediate = queue.head;
    if (queue !== outstandingQueue) {
      queue.head = queue.tail = null;
      immediateInfo[kImmHasOutstanding] = 1;
    }

    let prevImmediate;
    let ranAtLeastOneImmediate = false;
    while (immediate !== null) {
      if (ranAtLeastOneImmediate) {
        runNextTicks();
      } else {
        ranAtLeastOneImmediate = true;
      }

      if (immediate._destroyed) {
        outstandingQueue.head = immediate = prevImmediate._idleNext;
        continue;
      }

      immediate._destroyed = true;

      immediateInfo[kImmCount]--;
      if (immediate[kRefed]) {
        immediateInfo[kImmRefCount]--;
        if (immediateInfo[kImmRefCount] === 0) {
          op_immediate_check(false);
        }
      }
      immediate[kRefed] = null;

      prevImmediate = immediate;

      const asyncId = immediate.asyncId;
      emitBefore(asyncId, immediate.triggerAsyncId, immediate);

      try {
        const argv = immediate._argv;
        if (!argv) {
          immediate._onImmediate();
        } else {
          immediate._onImmediate(...argv);
        }
      } finally {
        immediate._onImmediate = null;
        emitDestroy(asyncId);
        outstandingQueue.head = immediate = immediate._idleNext;
      }

      emitAfter(asyncId);
    }

    if (queue === outstandingQueue) {
      outstandingQueue.head = null;
    }

    immediateInfo[kImmHasOutstanding] = 0;
  }

  globalThis.immediateInfo = immediateInfo = new Uint32Array(3);
  Object.assign(__thinpack, {
    queueImmediate, clearImmediate, kRefed,
    immediateRefCount(increase) {
      if (increase) {
        if (immediateInfo[kImmRefCount] === 0) {
          op_immediate_check(true);
        }
        immediateInfo[kImmRefCount]++;
      } else {
        immediateInfo[kImmRefCount]--;
        if (immediateInfo[kImmRefCount] === 0) {
          op_immediate_check(false);
        }
      }
    },
  });
  globalThis.runImmediateBatch = () => {
    do {
      try {
        runImmediates();
      } catch (error) {
        if (!process.emit("uncaughtException", error, "uncaughtException")) throw error;
      }
    } while (immediateInfo[kImmHasOutstanding]);
    checkpoint();
  };
})();
