// Shared Node-style IP literal checks used by `node:net`, `node:dgram` and
// the internal block list (upstream `lib/internal/net.js`).
(() => {
  const { op_net_is_ip } = globalThis.__thinpack.core.ops;

  const isIP = (value) => (typeof value === "string" ? op_net_is_ip(value) : 0);
  const isIPv4 = (value) => typeof value === "string" && op_net_is_ip(value) === 4;
  const isIPv6 = (value) => typeof value === "string" && op_net_is_ip(value) === 6;

  module.exports = { isIP, isIPv4, isIPv6 };
})();
