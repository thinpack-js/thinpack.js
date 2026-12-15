(() => {
  module.exports = {
    current: () => globalThis.__thinpack.core.getAsyncContext(),
  };
})();
