(() => {
  const childOrPrimary = Object.hasOwn(process.env, "NODE_UNIQUE_ID") ? "child" : "primary";
  if (process.platform === "win32") console.error("DBG cluster module target", childOrPrimary);
  const loaded = require(`node:thinpack/internal/cluster/${childOrPrimary}`);
  if (process.platform === "win32") console.error("DBG cluster module loaded");
  module.exports = loaded;
})();
