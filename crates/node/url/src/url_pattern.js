(() => {
  const url = globalThis.__thinpack_url ?? require("node:thinpack/internal/url_impl");
  module.exports = { URLPattern: url.URLPattern };
})();
