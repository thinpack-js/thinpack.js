(() => {
  const { ops } = globalThis.__thinpack.core;
  const { TypedArrayPrototypeGetBuffer } = primordials;

  const keys = () => {
    const raw = ops.op_sea_asset_keys();
    return raw === "" ? [] : raw.split("\0");
  };

  module.exports = {
    isSea: () => ops.op_sea_is_sea(),
    getAsset(key) {
      const bytes = ops.op_sea_asset(key);
      return bytes === null ? undefined : TypedArrayPrototypeGetBuffer(bytes);
    },
    getAssetKeys: () => keys(),
  };
})();
