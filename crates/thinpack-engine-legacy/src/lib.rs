//! Legacy `deno_core`/`v8x` compatibility adapter for the engine-agnostic core seam.
//!
//! This crate implements [`thinpack_engine::EngineBackend`] on top of `deno_core`
//! without changing the default Thinpack runtime. It exists so the shared engine-neutral
//! contract can run against a V8-shaped engine during migration; production capability
//! crates still use `deno_core`'s extension and `#[op2]` model until they migrate.
//!
//! The adapter creates a single `deno_core::JsRuntime`, installs engine-neutral ops under
//! the hidden non-enumerable `globalThis.__thinpack.ops` namespace, maps operation values
//! to V8 primitives/byte buffers, settles async ops through a hidden promise-stub bridge,
//! drains V8 microtasks, compiles and evaluates the registered static ES module graph with
//! V8 module APIs so evaluation status and top-level-await rejection map to the
//! engine-neutral `ModuleStatus`, tracks unhandled promise rejections, and schedules
//! Node-style `setTimeout`/`setInterval`/`setImmediate` callbacks through the same timer
//! hooks as the native rquickjs backend. No public `Deno` global or compatibility API
//! remains visible to scripts.
//!
//! This adapter is intentionally a contract/differential compatibility seam, not the
//! production runtime host. It does not bridge existing `deno_core` extensions or
//! `#[op2]` registrations, dynamic `import()`, Thinpack's loader/`ModuleMap`/`CommonJS`
//! integration, workers, shared-memory transfer or V8-only capability shapes; those
//! remain follow-up milestones described in `docs/engine-agnostic-core.md`.
#![deny(missing_docs)]

mod bigint;
mod error;
mod module;
mod runtime;
mod timer;
mod value;

#[cfg(test)]
mod tests;

pub use error::LegacyError;
pub use runtime::{LegacyBackend, LegacyRuntime};
