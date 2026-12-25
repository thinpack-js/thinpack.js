use std::borrow::Cow;

use crate::error::JsError;

/// Format of a module source returned by a [`ModuleLoader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleFormat {
    /// ECMAScript module source.
    JavaScript,
    /// JSON document exposed as a default export by the backend.
    Json,
}

/// Source text and format for a module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSource {
    /// Module source text.
    pub code: String,
    /// How the backend must interpret [`code`](Self::code).
    pub format: ModuleFormat,
}

impl ModuleSource {
    /// Creates a module source with an explicit format.
    #[must_use]
    pub fn new(code: impl Into<String>, format: ModuleFormat) -> Self {
        Self {
            code: code.into(),
            format,
        }
    }

    /// Creates an ECMAScript module source.
    #[must_use]
    pub fn javascript(code: impl Into<String>) -> Self {
        Self::new(code, ModuleFormat::JavaScript)
    }

    /// Creates a JSON module source.
    #[must_use]
    pub fn json(code: impl Into<String>) -> Self {
        Self::new(code, ModuleFormat::Json)
    }
}

/// Result of resolving a module specifier.
///
/// A resolver may preload the module source through [`source`](Self::source); the
/// backend then declares that source during the subsequent load without calling
/// [`ModuleLoader::load`]. A source returned from `resolve` is stored once per
/// resolved specifier and takes effect only if no source is already registered or
/// preloaded for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModule {
    /// Canonical specifier used as the module's identity and cache key.
    pub specifier: String,
    /// Optional preloaded source, avoiding a separate load callback.
    pub source: Option<ModuleSource>,
}

impl ResolvedModule {
    /// Creates a resolution without preloaded source.
    #[must_use]
    pub fn new(specifier: impl Into<String>) -> Self {
        Self {
            specifier: specifier.into(),
            source: None,
        }
    }

    /// Creates a resolution carrying preloaded source.
    #[must_use]
    pub fn with_source(specifier: impl Into<String>, source: ModuleSource) -> Self {
        Self {
            specifier: specifier.into(),
            source: Some(source),
        }
    }
}

/// Same-realm JavaScript bridge used by a [`ModuleLoader`] while resolving or loading.
///
/// The host exposes production module-hook helpers such as
/// `__thinpack_esm_resolve__` and `__thinpack_builtin_exports__` as global
/// functions. Calls execute synchronously on the active engine context; re-entering
/// module resolution or loading from inside the call fails with a [`JsError`].
pub trait ModuleHost {
    /// Calls `globalThis[name](...string args)` and requires a string result.
    ///
    /// # Errors
    /// Returns a [`JsError`] when the global is missing, is not a function,
    /// throws, or returns a non-string value.
    fn call_global(&self, name: &str, args: &[&str]) -> Result<String, JsError>;
}

/// Synchronous host module resolver and loader.
///
/// Registered sources take precedence: the backend consults this loader only for
/// specifiers absent from its in-memory module store. Resolution and loading are
/// synchronous and must not return promises; the loader is installed before module
/// evaluation and replacing it affects only subsequent resolutions and loads.
pub trait ModuleLoader {
    /// Resolves `specifier` relative to `referrer`.
    ///
    /// # Errors
    /// Returns a [`JsError`] when resolution fails; it is thrown as a
    /// JavaScript exception during resolution.
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError>;

    /// Resolves `specifier` with import attributes such as `with { type: "json" }`.
    ///
    /// Loaders that do not inspect import attributes can keep implementing only
    /// [`resolve`](Self::resolve); this default forwards to it with the attributes
    /// ignored.
    ///
    /// # Errors
    /// Returns a [`JsError`] when resolution fails; it is thrown as a
    /// JavaScript exception during resolution.
    fn resolve_with_attributes(
        &self,
        specifier: &str,
        referrer: &str,
        _attributes: &[(String, String)],
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.resolve(specifier, referrer, host)
    }

    /// Loads the module source for an already resolved `specifier`.
    ///
    /// # Errors
    /// Returns a [`JsError`] when loading fails; it is thrown as a
    /// JavaScript exception during loading.
    fn load(&self, specifier: &str, host: &dyn ModuleHost) -> Result<ModuleSource, JsError>;

    /// Returns precompiled `QuickJS` ES module bytecode for an already resolved
    /// `specifier`, when available (for example from an in-memory packed payload).
    ///
    /// Loaders that do not supply precompiled bytecode keep the default `None`.
    fn load_bytecode(&self, _specifier: &str) -> Option<Cow<'_, [u8]>> {
        None
    }

    /// Notifies the loader that synchronous `require(esm)` evaluation is starting.
    ///
    /// Backends call this before resolving, loading and evaluating a module for
    /// `require(esm)` so loaders can bypass asynchronous loader hooks. Calls nest;
    /// each call is paired with [`end_sync_require`](Self::end_sync_require).
    fn begin_sync_require(&self) {}

    /// Notifies the loader that synchronous `require(esm)` evaluation ended.
    fn end_sync_require(&self) {}
}
