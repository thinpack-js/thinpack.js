(() => {
  const binding = require("node:thinpack/internal/binding/fs");

  const rimrafPromises = (path, options) =>
    binding.rm(path, options.recursive, binding.kUsePromises);

  const rimraf = (path, options, callback) => {
    rimrafPromises(path, options).then(() => callback(null), callback);
  };

  module.exports = { rimraf, rimrafPromises };
})();
