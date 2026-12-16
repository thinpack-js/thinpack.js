(() => {
  const { ops } = globalThis.__thinpack.core;
  const { TypedArrayPrototypeGetBuffer } = primordials;

  module.exports = {
    isSea: () => ops.op_sea_is_sea(),
    getAsset(key) {
      const bytes = ops.op_sea_asset(key);
      return bytes === null ? undefined : TypedArrayPrototypeGetBuffer(bytes);
    },
    getAssetKeys: () => ops.op_sea_asset_keys(),
  };
})();
