//! Embedded JavaScript source files declared by an [`crate::Extension`].

use std::fmt;
use std::io::Cursor;
use std::sync::Arc;

use brotli_decompressor::BrotliDecompress;

/// Failure while loading an embedded extension source.
#[derive(Debug)]
pub struct SourceError(std::io::Error);

impl fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for SourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl From<std::io::Error> for SourceError {
    fn from(error: std::io::Error) -> Self {
        Self(error)
    }
}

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

impl ExtensionFileSourceCode {
    fn load(&self) -> Result<String, SourceError> {
        match self {
            Self::Static(source) => Ok((*source).to_owned()),
            Self::Computed(source) => Ok(source.to_string()),
            Self::Compressed(compressed) => {
                let mut bytes = Vec::with_capacity(compressed.len() * 4);
                BrotliDecompress(&mut Cursor::new(compressed), &mut bytes)?;
                String::from_utf8(bytes).map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error).into()
                })
            }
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
    pub fn load(&self) -> Result<String, SourceError> {
        self.code.load()
    }
}

#[cfg(test)]
mod tests {
    use super::ExtensionFileSource;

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
