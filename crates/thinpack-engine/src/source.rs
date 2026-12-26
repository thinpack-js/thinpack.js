//! Embedded JavaScript source and precompiled bytecode files declared by an [`crate::Extension`].

use std::borrow::Cow;
use std::fmt;
use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use brotli_decompressor::BrotliDecompress;
use rustc_hash::FxHashMap;

const PRECOMPILED_MAGIC: &[u8; 8] = b"\0TPQBC01";
const PRECOMPILED_HEADER_LEN: usize = 16;
const FLAG_COMPRESSED: u8 = 0x01;
const FLAG_CJS_WRAPPER: u8 = 0x02;
const ALL_KNOWN_FLAGS: u8 = FLAG_COMPRESSED | FLAG_CJS_WRAPPER;

/// Failure while loading an embedded extension source or precompiled bytecode.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(#[from] std::io::Error);

/// Decoded embedded script payload ready for runtime evaluation.
pub(crate) enum LoadedExtensionCode {
    /// Plain JavaScript text.
    Source(Cow<'static, str>),
    /// `QuickJS-NG` classic script bytecode with its filename atom patched to
    /// the extension specifier.
    Bytecode(Vec<u8>),
}

/// How an [`ExtensionFileSource`] stores its JavaScript text or precompiled bytecode.
#[derive(Clone)]
pub enum ExtensionFileSourceCode {
    /// Plain JavaScript text embedded in the binary.
    Static(&'static str),
    /// Brotli-compressed text or precompiled bytecode produced by `thinpack_js::js!`.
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

const fn has_precompiled_magic(bytes: &[u8]) -> bool {
    bytes.len() >= PRECOMPILED_HEADER_LEN
        && bytes[0] == PRECOMPILED_MAGIC[0]
        && bytes[1] == PRECOMPILED_MAGIC[1]
        && bytes[2] == PRECOMPILED_MAGIC[2]
        && bytes[3] == PRECOMPILED_MAGIC[3]
        && bytes[4] == PRECOMPILED_MAGIC[4]
        && bytes[5] == PRECOMPILED_MAGIC[5]
        && bytes[6] == PRECOMPILED_MAGIC[6]
        && bytes[7] == PRECOMPILED_MAGIC[7]
}

fn invalid_data(message: &'static str) -> SourceError {
    SourceError(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        message,
    ))
}

/// Exact port of `QuickJS-NG`'s `bc_csum` (`quickjs.c`).
fn quickjs_bc_checksum(bytes: &[u8]) -> u32 {
    let mut h = 0_u32;
    let mut i = 0_usize;
    while i + 4 < bytes.len() {
        let word = u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        h = h.wrapping_add(word).wrapping_mul(0x9e37_0001);
        i += 4;
    }
    let tail = match bytes.len() - i {
        3 => u32::from(bytes[i]) | (u32::from(bytes[i + 1]) << 8) | (u32::from(bytes[i + 2]) << 16),
        2 => u32::from(bytes[i]) | (u32::from(bytes[i + 1]) << 8),
        1 => u32::from(bytes[i]),
        _ => 0,
    };
    h.wrapping_add(tail).wrapping_mul(0x9e37_0001)
}

fn put_leb128(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f).to_le_bytes()[0];
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn encode_js_string(text: &str, out: &mut Vec<u8>) -> Result<(), SourceError> {
    if text.is_ascii() {
        let len = u32::try_from(text.len()).map_err(|_| invalid_data("specifier too long"))?;
        put_leb128(len << 1, out);
        out.extend_from_slice(text.as_bytes());
    } else {
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = u32::try_from(units.len()).map_err(|_| invalid_data("specifier too long"))?;
        put_leb128((len << 1) | 1, out);
        for unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    Ok(())
}

fn decode_precompiled_bytecode(
    bytes: &[u8],
    specifier: &str,
    expect_cjs_wrapper: Option<bool>,
) -> Result<Vec<u8>, SourceError> {
    if !cfg!(target_endian = "little") {
        return Err(invalid_data(
            "precompiled QuickJS bytecode requires a little-endian target",
        ));
    }
    if !has_precompiled_magic(bytes) {
        return Err(invalid_data("invalid precompiled bytecode header"));
    }
    let flags = bytes[8];
    if flags & !ALL_KNOWN_FLAGS != 0 {
        return Err(invalid_data("unsupported precompiled bytecode flags"));
    }
    if let Some(expected) = expect_cjs_wrapper
        && ((flags & FLAG_CJS_WRAPPER) != 0) != expected
    {
        return Err(invalid_data("precompiled bytecode wrapper kind mismatch"));
    }
    let bc_version = bytes[9];
    let fn_offset = usize::try_from(u32::from_le_bytes([
        bytes[10], bytes[11], bytes[12], bytes[13],
    ]))
    .map_err(|_| invalid_data("invalid filename atom offset"))?;
    let fn_len = usize::from(u16::from_le_bytes([bytes[14], bytes[15]]));
    let payload = &bytes[PRECOMPILED_HEADER_LEN..];

    let raw = if flags & FLAG_COMPRESSED != 0 {
        let mut decoded = Vec::with_capacity(payload.len().saturating_mul(3));
        BrotliDecompress(&mut Cursor::new(payload), &mut decoded)?;
        decoded
    } else {
        payload.to_vec()
    };

    if raw.len() < 6 || raw[0] != bc_version {
        return Err(invalid_data("corrupt precompiled QuickJS bytecode payload"));
    }
    if fn_len == 0 {
        return Ok(raw);
    }
    let fn_end = fn_offset
        .checked_add(fn_len)
        .filter(|&end| fn_offset >= 5 && end <= raw.len())
        .ok_or_else(|| invalid_data("precompiled bytecode filename span out of range"))?;

    let mut encoded_spec = Vec::with_capacity(specifier.len() + 4);
    encode_js_string(specifier, &mut encoded_spec)?;

    let mut patched = Vec::with_capacity(raw.len() - fn_len + encoded_spec.len());
    patched.extend_from_slice(&raw[..fn_offset]);
    patched.extend_from_slice(&encoded_spec);
    patched.extend_from_slice(&raw[fn_end..]);
    let checksum = quickjs_bc_checksum(&patched[5..]);
    patched[1..5].copy_from_slice(&checksum.to_le_bytes());
    Ok(patched)
}

fn decode_compressed_once(compressed: &'static [u8]) -> Result<&'static str, SourceError> {
    type Cache = FxHashMap<(usize, usize), &'static str>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);
    if has_precompiled_magic(compressed) {
        return Err(invalid_data(
            "embedded script is precompiled bytecode, not JavaScript source",
        ));
    }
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
    const fn is_precompiled_bytecode(&self) -> bool {
        matches!(self, Self::Compressed(bytes) if has_precompiled_magic(bytes))
    }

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

    /// Creates a source from Brotli-compressed text or precompiled bytecode produced by `thinpack_js::js!`.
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

    /// Returns `true` when this embedded entry stores precompiled `QuickJS-NG`
    /// bytecode rather than JavaScript source text.
    #[must_use]
    pub const fn is_precompiled_bytecode(&self) -> bool {
        self.code.is_precompiled_bytecode()
    }

    /// Decodes the source text.
    ///
    /// # Errors
    ///
    /// Returns [`SourceError`] when compressed bytes are invalid, not UTF-8, or
    /// contain precompiled bytecode instead of source text.
    pub fn load(&self) -> Result<Cow<'static, str>, SourceError> {
        self.code.load()
    }

    /// Decodes precompiled `CommonJS`-wrapper `QuickJS-NG` bytecode for a built-in
    /// module, patching its filename atom to [`Self::specifier`].
    ///
    /// Returns `Ok(None)` when this entry stores JavaScript source text instead
    /// of precompiled bytecode.
    ///
    /// # Errors
    ///
    /// Returns [`SourceError`] when the precompiled container is malformed or
    /// was not compiled as a `CommonJS` module factory.
    pub fn load_builtin_bytecode(&self) -> Result<Option<Vec<u8>>, SourceError> {
        match self.code {
            ExtensionFileSourceCode::Compressed(bytes) if has_precompiled_magic(bytes) => {
                decode_precompiled_bytecode(bytes, self.specifier, Some(true)).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn load_script_code(&self) -> Result<LoadedExtensionCode, SourceError> {
        match self.code {
            ExtensionFileSourceCode::Compressed(bytes) if has_precompiled_magic(bytes) => {
                decode_precompiled_bytecode(bytes, self.specifier, Some(false))
                    .map(LoadedExtensionCode::Bytecode)
            }
            _ => self.load().map(LoadedExtensionCode::Source),
        }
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

    #[test]
    fn quickjs_checksum_matches_quickjs_write_object_across_all_remainders() {
        use std::ffi::{CString, c_char, c_int};

        use rquickjs::qjs;

        let rt = rquickjs::Runtime::new().expect("runtime");
        let ctx = rquickjs::Context::full(&rt).expect("context");
        let mut seen_remainders = [false; 4];
        ctx.with(|ctx| {
            let ctx_ptr = ctx.as_raw().as_ptr();
            let eval_flags =
                c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY).unwrap();
            let write_flags =
                c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE | qjs::JS_WRITE_OBJ_STRIP_SOURCE)
                    .unwrap();
            for pad in 0..32 {
                let name = CString::new(format!("test_{pad}")).unwrap();
                let source = format!("var v = \"{}\";\0", "a".repeat(pad));
                let source_len = u64::try_from(source.len() - 1).unwrap();
                // SAFETY: `ctx_ptr` is live and `source`/`name` are NUL-terminated.
                let compiled = unsafe {
                    qjs::JS_Eval(
                        ctx_ptr,
                        source.as_ptr().cast::<c_char>(),
                        source_len,
                        name.as_ptr(),
                        eval_flags,
                    )
                };
                let mut size = 0_u64;
                // SAFETY: `compiled` is an owned compiled script function in `ctx_ptr`.
                let data =
                    unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, write_flags) };
                // SAFETY: `compiled` is owned here and freed once.
                unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
                assert!(!data.is_null());
                let len = usize::try_from(size).unwrap();
                // SAFETY: `data` points to `len` initialized bytes until `js_free`.
                let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
                // SAFETY: `data` was allocated by `JS_WriteObject`.
                unsafe { qjs::js_free(ctx_ptr, data.cast()) };

                let expected = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
                let actual = super::quickjs_bc_checksum(&bytes[5..]);
                assert_eq!(
                    actual,
                    expected,
                    "checksum mismatch for payload len {} (mod 4 = {})",
                    bytes.len() - 5,
                    (bytes.len() - 5) % 4
                );
                seen_remainders[(bytes.len() - 5) % 4] = true;
            }
        });
        assert_eq!(seen_remainders, [true; 4]);
    }

    #[test]
    fn patches_precompiled_filename_atom_and_enforces_wrapper_kind() {
        let embedded = ExtensionFileSource::new_compressed(
            "thinpack:test/patched-specifier",
            thinpack_js::js_script!("rquickjs/core_facade.js"),
        );
        assert!(embedded.is_precompiled_bytecode());
        // `load()` rejects precompiled bytecode instead of passing it to Brotli.
        assert!(embedded.load().is_err());
        // Global script container rejects `load_builtin_bytecode()` (which requires CJS wrapper).
        assert!(embedded.load_builtin_bytecode().is_err());

        let super::LoadedExtensionCode::Bytecode(bytes) = embedded
            .load_script_code()
            .expect("decode precompiled script bytecode")
        else {
            panic!("expected precompiled bytecode");
        };
        assert!(
            bytes
                .windows(embedded.specifier.len())
                .any(|w| w == embedded.specifier.as_bytes()),
            "patched bytecode must embed the extension specifier"
        );
        let checksum = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        assert_eq!(checksum, super::quickjs_bc_checksum(&bytes[5..]));
    }
}
