(() => {
  const sources = JSON.parse(globalThis.sources);
  const cache = Object.create(null);
  globalThis.require = function require(name) {
    if (cache[name]) return cache[name].exports;
    if (!Object.hasOwn(sources, name)) throw new Error("missing probe module " + name);
    const module = cache[name] = {exports:{}};
    try { Function("require", "module", "exports", sources[name])(require, module, module.exports); } catch (e) { e.message = name + ": " + e.message; throw e; }
    return module.exports;
  };
})();
