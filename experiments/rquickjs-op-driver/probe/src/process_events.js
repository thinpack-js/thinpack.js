(() => {
  const process = globalThis.process;
  let exitCode;
  const processListeners = new Map();
  const addProcessListener = (event, listener, prepend = false) => {
    if (!processListeners.has(event)) processListeners.set(event, []);
    const entries = processListeners.get(event);
    if (prepend) entries.unshift(listener);
    else entries.push(listener);
    return process;
  };
  const removeProcessListener = (event, listener) => {
    const entries = processListeners.get(event);
    if (entries !== undefined) {
      processListeners.set(event, entries.filter((entry) => entry !== listener));
    }
    return process;
  };

  const addOnceListener = (event, listener, prepend) => {
    const wrapper = (...args) => {
      removeProcessListener(event, wrapper);
      listener(...args);
    };
    return addProcessListener(event, wrapper, prepend);
  };
  Object.assign(process, {
    on: (event, listener) => addProcessListener(event, listener),
    addListener: (event, listener) => addProcessListener(event, listener),
    prependListener: (event, listener) => addProcessListener(event, listener, true),
    once: (event, listener) => addOnceListener(event, listener, false),
    prependOnceListener: (event, listener) => addOnceListener(event, listener, true),
    off: (event, listener) => removeProcessListener(event, listener),
    removeListener: (event, listener) => removeProcessListener(event, listener),
    removeAllListeners: (event) => {
      if (event === undefined) processListeners.clear();
      else processListeners.delete(event);
      return process;
    },
    emit: (event, ...args) => {
      const entries = processListeners.get(event) ?? [];
      for (const listener of entries.slice()) listener(...args);
      return entries.length > 0;
    },
    listeners: (event) => (processListeners.get(event) ?? []).slice(),
    listenerCount: (event) => (processListeners.get(event) ?? []).length,
  });
  Object.defineProperty(process, "exitCode", {
    get: () => exitCode,
    set: (value) => {
      exitCode = value;
    },
  });

})();
