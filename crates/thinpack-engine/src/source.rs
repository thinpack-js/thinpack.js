//! Embedded JavaScript source files declared by an [`crate::Extension`].

use std::borrow::Cow;
use std::fmt;
use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use brotli_decompressor::BrotliDecompress;
use rustc_hash::FxHashMap;

/// Failure while loading an embedded extension source.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(#[from] std::io::Error);

/// How an [`ExtensionFileSource`] stores its JavaScript text.
#[derive(Clone)]
pub enum ExtensionFileSourceCode {
    /// Plain JavaScript text embedded in the binary.
    Static(&'static str),
    /// Brotli-compressed text produced by `thinpack_js::js!`.
    Compressed(&'static [u8]),
    /// Text computed at runtime.
    Computed(Arc<str>),
}

impl fmt::Debug for ExtensionFileSourceCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(_) => formatter.write_str("Static(..)"),
            Self::Compressed(_) => formatter.write_str("Compressed(..)"),
            Self::Computed(_) => formatter.write_str("Computed(..)"),
        }
    }
}

fn decode_compressed_once(compressed: &'static [u8]) -> Result<&'static str, SourceError> {
    type Cache = FxHashMap<(usize, usize), &'static str>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);
    let key = (compressed.as_ptr().addr(), compressed.len());
    if let Some(&cached) = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return Ok(cached);
    }
    let mut bytes = Vec::with_capacity(compressed.len().saturating_mul(4));
    BrotliDecompress(&mut Cursor::new(compressed), &mut bytes)?;
    let decoded = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(*cache
        .entry(key)
        .or_insert_with(|| Box::leak(decoded.into_boxed_str())))
}

impl ExtensionFileSourceCode {
    fn load(&self) -> Result<Cow<'static, str>, SourceError> {
        match self {
            Self::Static(source) => Ok(Cow::Borrowed(source)),
            Self::Computed(source) => Ok(Cow::Owned(source.to_string())),
            Self::Compressed(compressed) => decode_compressed_once(compressed).map(Cow::Borrowed),
        }
    }
}

/// One embedded JavaScript file declared by an extension.
#[derive(Clone)]
pub struct ExtensionFileSource {
    /// Specifier or script name used by the runtime and stack traces.
    pub specifier: &'static str,
    /// Where and how the source is stored.
    pub code: ExtensionFileSourceCode,
}

impl fmt::Debug for ExtensionFileSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExtensionFileSource")
            .field("specifier", &self.specifier)
            .field("code", &self.code)
            .finish()
    }
}

impl ExtensionFileSource {
    /// Creates a source from static JavaScript text.
    #[must_use]
    pub const fn new(specifier: &'static str, code: &'static str) -> Self {
        Self {
            specifier,
            code: ExtensionFileSourceCode::Static(code),
        }
    }

    /// Creates a source from Brotli-compressed bytes produced by `thinpack_js::js!`.
    #[must_use]
    pub const fn new_compressed(specifier: &'static str, compressed: &'static [u8]) -> Self {
        Self {
            specifier,
            code: ExtensionFileSourceCode::Compressed(compressed),
        }
    }

    /// Creates a source from computed JavaScript text.
    #[must_use]
    pub const fn new_computed(specifier: &'static str, code: Arc<str>) -> Self {
        Self {
            specifier,
            code: ExtensionFileSourceCode::Computed(code),
        }
    }

    /// Decodes the source text.
    ///
    /// # Errors
    ///
    /// Returns [`SourceError`] when compressed bytes are invalid or not UTF-8.
    pub fn load(&self) -> Result<Cow<'static, str>, SourceError> {
        self.code.load()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::ExtensionFileSource;

    #[test]
    fn static_sources_borrow_without_allocating() {
        let source = ExtensionFileSource::new("static", "module.exports = 1;");
        assert!(matches!(
            source.load().expect("valid static source"),
            Cow::Borrowed("module.exports = 1;")
        ));
    }

    #[test]
    fn decodes_compressed_sources() {
        // Brotli stream for `module.exports = 42;`.
        let source = ExtensionFileSource::new_compressed(
            "test",
            &[
                139, 9, 128, 109, 111, 100, 117, 108, 101, 46, 101, 120, 112, 111, 114, 116, 115,
                32, 61, 32, 52, 50, 59, 3,
            ],
        );
        assert_eq!(source.load().expect("valid source"), "module.exports = 42;");
    }

    #[test]
    fn rejects_invalid_compressed_sources() {
        let source = ExtensionFileSource::new_compressed("broken", &[0, 1, 2, 3]);
        assert!(source.load().is_err());
    }
}
