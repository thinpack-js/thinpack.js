//! Tier-A standard npm/Node packaging adapters: package manifest metadata
//! (`package.json#thinpack`, legacy `pkg.assets`, platform constraints,
//! `node-pre-gyp` binary templates) and standard native addon loaders.

pub(crate) mod manifest;
pub(crate) mod native_addons;
pub(crate) mod prebuild;
