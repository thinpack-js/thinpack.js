// Compatibility subset of Node.js' private `_http_common` builtin. Packages
// such as pixl-request require the header validation helpers it exposes.
(() => {
  const {
    checkIsHttpToken,
    checkInvalidHeaderChar,
  } = require("node:thinpack/internal/llhttp");

  module.exports = {
    _checkIsHttpToken: checkIsHttpToken,
    _checkInvalidHeaderChar: checkInvalidHeaderChar,
  };
})();
