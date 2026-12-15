use std::fmt;

use crate::error::ExceptionInfo;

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

/// Structured failure raised by a host module resolver or loader.
///
/// Loader failures become thrown JavaScript exceptions during module resolution or
/// loading, and module evaluation records them as [`crate::ModuleStatus::Rejected`].
/// `name`, `message`, `code` and `stack` are preserved on the JavaScript exception
/// when the backend can construct one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleError {
    /// Exception class or constructor name, such as `TypeError`.
    pub name: String,
    /// Exception message without the class prefix.
    pub message: String,
    /// Optional machine-readable error code such as `ERR_MODULE_NOT_FOUND`.
    pub code: Option<String>,
    /// Optional pre-formatted stack trace.
    pub stack: Option<String>,
}

impl ModuleError {
    /// Creates a module failure with an explicit exception name and message.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            code: None,
            stack: None,
        }
    }

    /// Creates a generic `Error` module failure.
    #[must_use]
    pub fn generic(message: impl Into<String>) -> Self {
        Self::new("Error", message)
    }

    /// Attaches a machine-readable error code.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Attaches a stack trace.
    #[must_use]
    pub fn with_stack(mut self, stack: impl Into<String>) -> Self {
        self.stack = Some(stack.into());
        self
    }
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)?;
        if let Some(code) = &self.code {
            write!(f, " [{code}]")?;
        }
        if let Some(stack) = &self.stack {
            write!(f, "\n{stack}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ModuleError {}

impl From<ModuleError> for ExceptionInfo {
    fn from(error: ModuleError) -> Self {
        let info = Self::new(error.name, error.message, error.stack);
        match error.code {
            Some(code) => info.with_code(code),
            None => info,
        }
    }
}

/// Same-realm JavaScript bridge used by a [`ModuleLoader`] while resolving or loading.
///
/// The host exposes production module-hook helpers such as
/// `__thinpack_esm_resolve__` and `__thinpack_builtin_exports__` as global
/// functions. Calls execute synchronously on the active engine context; re-entering
/// module resolution or loading from inside the call fails with a [`ModuleError`].
pub trait ModuleHost {
    /// Calls `globalThis[name](...string args)` and requires a string result.
    ///
    /// # Errors
    /// Returns a [`ModuleError`] when the global is missing, is not a function,
    /// throws, or returns a non-string value.
    fn call_global(&self, name: &str, args: &[&str]) -> Result<String, ModuleError>;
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
    /// Returns a [`ModuleError`] when resolution fails; it is thrown as a
    /// JavaScript exception during resolution.
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError>;

    /// Loads the module source for an already resolved `specifier`.
    ///
    /// # Errors
    /// Returns a [`ModuleError`] when loading fails; it is thrown as a
    /// JavaScript exception during loading.
    fn load(&self, specifier: &str, host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError>;
}
