use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, c_char, c_int, c_void};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use rquickjs::qjs;
use thinpack_analyze::{Analysis, PayloadFile, PayloadSource, PayloadSymlink};
use thinpack_caps::Module;
use thinpack_pack::{
    AssetRecord, BytecodeKind, BytecodeRecord, Compression, FileRecord, FormatRecord, Manifest,
    SymlinkRecord,
};
use thinpack_resolve::{FileSystem, HostFs, normalize};

use crate::link_kit::{Selection, WasmSupport};
use crate::options::{AssetInput, CompressionLevel, PackOptions};
use crate::templates::{ResolvedTemplate, TemplateInfo};
use thinpack_link::Target;

pub(crate) struct Runtime(ResolvedTemplate);

impl Runtime {
    pub(crate) fn resolve(
        options: &PackOptions,
        target: Target,
        required: &[&'static Module],
    ) -> Result<(Self, WasmSupport)> {
        let selected = Selection::open(
            target,
            options.link_kit.as_deref(),
            options.offline,
            required,
        )?;
        let wasm_support = selected.wasm_support();
        let cache = thinpack_secure_fs::cache_root()?;
        Ok((selected.resolve(&cache).map(Self)?, wasm_support))
    }

    pub(crate) const fn info(&self) -> &TemplateInfo {
        &self.0.info
    }
}

pub(crate) struct Bundle {
    pub manifest: Manifest,
    pub blob: Vec<u8>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal bundle builder keeps all pack inputs explicit without an extra wrapper struct"
)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "consumes Analysis so cached source bytes drop before compression"
)]
pub(crate) fn build(
    root: &Path,
    _entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    analysis: Analysis,
    assets: &[AssetInput],
    conditions: &[String],
    strict: bool,
    level: CompressionLevel,
    bytecode_cache: bool,
    precompile: bool,
) -> Result<Bundle> {
    let mut warnings = Vec::new();
    let layout = analysis.payload_layout(root, &HostFs, |message| warnings.push(message))?;
    for message in &warnings {
        crate::capabilities::report_warning(message, strict)?;
    }
    let (manifest, blob) = build_manifest(
        layout.entry,
        capabilities,
        info,
        layout.files,
        layout.symlinks,
        layout.formats,
        assets,
        conditions,
        level,
        bytecode_cache,
        precompile,
    )?;
    Ok(Bundle { manifest, blob })
}

fn check_blob_len_for_level(length: usize, level: CompressionLevel) -> Result<()> {
    match level {
        CompressionLevel::Fast | CompressionLevel::Balanced => {
            thinpack_pack::check_chunked_blob_len(length)?;
        }
        CompressionLevel::Max => {
            thinpack_pack::check_blob_len(length)?;
        }
    }
    Ok(())
}

pub(crate) fn write(
    runtime: &Runtime,
    manifest: &Manifest,
    blob: &[u8],
    level: CompressionLevel,
    output: &Path,
) -> Result<(u64, u64)> {
    check_blob_len_for_level(blob.len(), level)?;
    let report_progress = !crate::is_quiet() && blob.len() >= 1024 * 1024;
    if report_progress {
        let _ = writeln!(
            io::stderr(),
            "thinpack: compressing {} bytes...",
            blob.len()
        );
    }
    let started = Instant::now();
    let (compression, compressed) = match level {
        CompressionLevel::Fast => (
            Compression::ChunkedBrotli,
            thinpack_pack::try_compress_chunked(blob, 2)?,
        ),
        CompressionLevel::Balanced => (
            Compression::ChunkedBrotli,
            thinpack_pack::try_compress_chunked(blob, 10)?,
        ),
        CompressionLevel::Max => (
            Compression::Brotli,
            thinpack_pack::try_compress_brotli(blob, 11)?,
        ),
    };
    if report_progress {
        let _ = writeln!(
            io::stderr(),
            "thinpack: compressed {} bytes in {:.1}s",
            blob.len(),
            started.elapsed().as_secs_f64()
        );
    }

    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create output directory {}", parent.display()))?;
    }

    let written =
        thinpack_pack::write_artifact(&runtime.0.path, manifest, &compressed, compression, output)?;
    Ok((written.payload, written.total))
}

/// Validates the output path and its parent before analysis or linking begins,
/// rejecting directories and special files (such as `/dev/null`, FIFOs, and sockets)
/// immediately instead of failing after packing finishes.
pub(crate) fn check_output_path(output: &Path) -> Result<()> {
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        match fs::metadata(parent) {
            Ok(metadata) if !metadata.is_dir() => {
                bail!("output parent {} is not a directory", parent.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                check_not_broken_symlink(parent)?;
                check_existing_ancestors(parent)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                check_existing_ancestors(parent)?;
                bail!("output parent {} is not a directory", parent.display());
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot access output directory {}", parent.display())
                });
            }
        }
    }
    let normalized_output = normalize(&std::path::absolute(output)?);
    for candidate in [output, normalized_output.as_path()] {
        if let Ok(metadata) = fs::metadata(candidate) {
            if metadata.is_dir() {
                bail!("output {} is a directory", output.display());
            }
            if !metadata.is_file() {
                bail!(
                    "output {} is not a regular file (special files such as devices, FIFOs, and sockets cannot be packed targets)",
                    output.display()
                );
            }
        }
    }
    Ok(())
}

/// Rejects an output path that names any file pack reads: the entry, bundled
/// modules and data, package manifests, assets, trace files, or the config.
/// Comparing file handles also catches hard links and symbolic links.
pub(crate) fn check_output<'a>(
    inputs: impl IntoIterator<Item = &'a Path>,
    output: &Path,
) -> Result<()> {
    check_output_path(output)?;
    let normalized_output = normalize(&std::path::absolute(output)?);
    let output_handle = match same_file::Handle::from_path(output) {
        Ok(handle) => Some(handle),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match same_file::Handle::from_path(&normalized_output) {
                Ok(handle) => Some(handle),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("cannot open output {}", output.display()));
                }
            }
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot open output {}", output.display()));
        }
    };
    for input in inputs {
        let input = normalize(&std::path::absolute(input)?);
        if input == normalized_output
            || output_handle.as_ref().is_some_and(|handle| {
                same_file::Handle::from_path(&input).is_ok_and(|input_h| input_h == *handle)
            })
        {
            bail!(
                "output {} would overwrite the input {}; choose a different -o path",
                output.display(),
                input.display()
            );
        }
    }
    Ok(())
}

fn check_not_broken_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        bail!("output parent {} is a broken symlink", path.display());
    }
    Ok(())
}

fn check_existing_ancestors(parent: &Path) -> Result<()> {
    for ancestor in parent.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::metadata(ancestor) {
            Ok(metadata) if !metadata.is_dir() => {
                bail!("output parent {} is not a directory", ancestor.display());
            }
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                check_not_broken_symlink(ancestor)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot access output directory {}", ancestor.display())
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn default_output(entry: &Path, target: Target) -> PathBuf {
    let stem = entry.file_stem().map_or_else(
        || "app".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    PathBuf::from(format!("{stem}{}", target.executable_suffix()))
}

fn record_length(len: usize) -> Result<u32> {
    u32::try_from(len).context("payload entry exceeds 4 GiB")
}

fn host_file_len(path: &Path) -> Result<usize> {
    let len = fs::metadata(path)
        .with_context(|| path.display().to_string())?
        .len();
    Ok(usize::try_from(len).unwrap_or(usize::MAX))
}

fn read_into_slot(path: &Path, slot: &mut [u8]) -> Result<()> {
    let mut file = fs::File::open(path).with_context(|| path.display().to_string())?;
    file.read_exact(slot)
        .with_context(|| path.display().to_string())?;
    let mut extra = [0u8; 1];
    loop {
        match file.read(&mut extra) {
            Ok(0) => return Ok(()),
            Ok(_) => bail!("{}: file grew while packing", path.display()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).with_context(|| path.display().to_string()),
        }
    }
}

const PRECOMPILE_SCOPE_THRESHOLD_BYTES: usize = 64 * 1024;
// Mirrors `thinpack_loader::source_transform::SCOPE_LIMIT` so huge generated
// functions near QuickJS's 16-bit lexical-scope limit stay on the runtime
// source-transform path instead of baking wrapped scope operands into bytecode.
const PRECOMPILE_SCOPE_LIMIT: u32 = 64_800;

/// Lightweight in-memory [`FileSystem`] view of the files being packed, used to
/// classify each module's format via [`thinpack_resolve::Resolver::format_of`]
/// with the exact same package-scope rules as runtime loading.
struct PackVirtualFs<'a> {
    files: HashMap<&'a str, &'a [u8]>,
    formats: HashMap<&'a str, thinpack_resolve::Format>,
}

impl<'a> PackVirtualFs<'a> {
    fn new(
        loaded: &'a [(String, LoadedFileBytes<'_>)],
        formats: &'a [(String, thinpack_resolve::Format)],
    ) -> Self {
        let files = loaded
            .iter()
            .filter(|(path, _)| path.ends_with("/package.json"))
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
            .collect();
        let formats = formats
            .iter()
            .map(|(path, format)| (path.as_str(), *format))
            .collect();
        Self { files, formats }
    }

    fn key(path: &Path) -> Option<Cow<'_, str>> {
        let text = path.to_str()?;
        #[cfg(windows)]
        if text.contains('\\') {
            return Some(Cow::Owned(text.replace('\\', "/")));
        }
        Some(Cow::Borrowed(text))
    }
}

impl FileSystem for PackVirtualFs<'_> {
    fn is_file(&self, path: &Path) -> bool {
        Self::key(path).is_some_and(|key| self.files.contains_key(key.as_ref()))
    }

    fn is_dir(&self, _path: &Path) -> bool {
        false
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.read_cow(path).map(Cow::into_owned)
    }

    fn read_cow(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        let Some(key) = Self::key(path) else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        self.files
            .get(key.as_ref())
            .copied()
            .map(Cow::Borrowed)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn format_override(&self, path: &Path) -> Option<thinpack_resolve::Format> {
        let key = Self::key(path)?;
        self.formats.get(key.as_ref()).copied()
    }
}

enum LoadedFileBytes<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl LoadedFileBytes<'_> {
    const fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(bytes) => bytes,
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }
}

const unsafe extern "C" fn stub_module_init(
    _ctx: *mut qjs::JSContext,
    _module: *mut qjs::JSModuleDef,
) -> c_int {
    0
}

unsafe extern "C" fn stub_module_normalize(
    ctx: *mut qjs::JSContext,
    _base_name: *const c_char,
    _module_name: *const c_char,
    _opaque: *mut c_void,
) -> *mut c_char {
    // SAFETY: `ctx` is live during QuickJS's module resolution callback and
    // QuickJS frees the returned `js_strdup` buffer via `js_free(ctx, cname)`.
    unsafe { qjs::js_strdup(ctx, c"__thinpack_precompile_stub__".as_ptr()) }
}

unsafe extern "C" fn stub_module_loader(
    ctx: *mut qjs::JSContext,
    module_name: *const c_char,
    _opaque: *mut c_void,
) -> *mut qjs::JSModuleDef {
    // SAFETY: `ctx` and NUL-terminated `module_name` are valid for this
    // QuickJS module loader callback; the empty stub satisfies
    // `js_resolve_module` during `JS_EVAL_FLAG_COMPILE_ONLY` without altering
    // the raw import specifiers serialized by `JS_WriteModule`.
    unsafe { qjs::JS_NewCModule(ctx, module_name, Some(stub_module_init)) }
}

struct QuickJsPrecompiler {
    // Declare `context` before `_runtime` so the QuickJS context drops first.
    context: rquickjs::Context,
    _runtime: rquickjs::Runtime,
}

impl QuickJsPrecompiler {
    fn new() -> Option<Self> {
        let runtime = rquickjs::Runtime::new().ok()?;
        let context = rquickjs::Context::full(&runtime).ok()?;
        context.with(|ctx| {
            // SAFETY: `ctx` is live and belongs to `runtime`; the stateless
            // callbacks live for `'static` and take a null opaque pointer.
            // Pre-creating the stub module places it at the head of
            // `loaded_modules` so every import lookup hits in O(1).
            unsafe {
                let ctx_ptr = ctx.as_raw().as_ptr();
                let rt = qjs::JS_GetRuntime(ctx_ptr);
                qjs::JS_SetModuleLoaderFunc(
                    rt,
                    Some(stub_module_normalize),
                    Some(stub_module_loader),
                    std::ptr::null_mut(),
                );
                let _ = qjs::JS_NewCModule(
                    ctx_ptr,
                    c"__thinpack_precompile_stub__".as_ptr(),
                    Some(stub_module_init),
                );
            }
        });
        Some(Self {
            context,
            _runtime: runtime,
        })
    }

    /// Compiles a user script or ES module to `QuickJS` bytecode while preserving
    /// function source text (`JS_WRITE_OBJ_BYTECODE`, without
    /// `JS_WRITE_OBJ_STRIP_SOURCE`) so `Function.prototype.toString()`,
    /// `Class.prototype.toString()`, and `thinpack pack --full` match
    /// `thinpack run` identically (chunked Brotli deduplicates the source text
    /// stored right beside each module's bytecode).
    fn compile(&self, filename: &str, source: &str, kind: BytecodeKind) -> Option<Vec<u8>> {
        let c_filename = CString::new(filename).ok()?;
        let eval_flags = match kind {
            BytecodeKind::Script => {
                c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY).ok()?
            }
            BytecodeKind::Module => c_int::try_from(
                qjs::JS_EVAL_TYPE_MODULE
                    | qjs::JS_EVAL_FLAG_STRICT
                    | qjs::JS_EVAL_FLAG_COMPILE_ONLY,
            )
            .ok()?,
        };
        let write_flags = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE).ok()?;
        let source_len = source.len().try_into().ok()?;
        let mut nul_source = Vec::with_capacity(source.len() + 1);
        nul_source.extend_from_slice(source.as_bytes());
        nul_source.push(0);

        self.context.with(|ctx| {
            let ctx_ptr = ctx.as_raw().as_ptr();
            // SAFETY: `ctx_ptr` is the live context owned by `self.context`,
            // `nul_source` is NUL-terminated with `source_len` payload bytes,
            // and `c_filename` is NUL-terminated for the call.
            let compiled = unsafe {
                qjs::JS_Eval(
                    ctx_ptr,
                    nul_source.as_ptr().cast::<c_char>(),
                    source_len,
                    c_filename.as_ptr(),
                    eval_flags,
                )
            };
            // SAFETY: `JS_VALUE_GET_NORM_TAG` only inspects the returned value tag.
            let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) };
            let expected_tag = match kind {
                BytecodeKind::Script => qjs::JS_TAG_FUNCTION_BYTECODE,
                BytecodeKind::Module => qjs::JS_TAG_MODULE,
            };
            if tag == qjs::JS_TAG_EXCEPTION {
                // SAFETY: `ctx_ptr` is live; clear the compile exception so
                // subsequent files compiled on this context start cleanly.
                unsafe {
                    let exc = qjs::JS_GetException(ctx_ptr);
                    qjs::JS_FreeValue(ctx_ptr, exc);
                }
                return None;
            }
            if tag != expected_tag {
                // SAFETY: `compiled` is an owned non-exception value in `ctx_ptr`.
                unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
                return None;
            }
            let mut size = 0_u64;
            // SAFETY: `ctx_ptr` is live and `compiled` is a valid compiled
            // script/module value; `JS_WriteObject` returns a `js_malloc` buffer
            // copied and freed immediately below.
            let data =
                unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, write_flags) };
            // SAFETY: `compiled` is uniquely owned here and released once.
            unsafe { qjs::JS_FreeValue(ctx_ptr, compiled) };
            if data.is_null() {
                // SAFETY: `ctx_ptr` is live; clear any serialization exception.
                unsafe {
                    if qjs::JS_HasException(ctx_ptr) {
                        let exc = qjs::JS_GetException(ctx_ptr);
                        qjs::JS_FreeValue(ctx_ptr, exc);
                    }
                }
                return None;
            }
            let bytes = usize::try_from(size)
                .ok()
                // SAFETY: `data` points to `size` initialized bytes written by
                // `JS_WriteObject` until `js_free` runs below.
                .map(|len| unsafe { std::slice::from_raw_parts(data, len) }.to_vec());
            // SAFETY: `data` was allocated by `JS_WriteObject` on `ctx_ptr`.
            unsafe { qjs::js_free(ctx_ptr, data.cast()) };
            bytes.filter(|buf| buf.len() >= 6 && buf[1..5] != [0xff, 0xff, 0xff, 0xff])
        })
    }
}

const fn is_js_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

fn may_exceed_scope_limit(source: &str) -> bool {
    if source.len() <= PRECOMPILE_SCOPE_THRESHOLD_BYTES {
        return false;
    }
    let bytes = source.as_bytes();
    let mut upper_bound = 2_u32;
    let mut saw_brace = false;
    let mut index = 0_usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'{' {
            saw_brace = true;
            upper_bound = upper_bound.saturating_add(1);
            if upper_bound > PRECOMPILE_SCOPE_LIMIT {
                return true;
            }
            index += 1;
            continue;
        }
        if is_js_word_byte(byte) {
            let start = index;
            index += 1;
            while index < bytes.len() && is_js_word_byte(bytes[index]) {
                index += 1;
            }
            if matches!(&bytes[start..index], b"if" | b"for" | b"switch" | b"catch") {
                upper_bound = upper_bound.saturating_add(1);
                if saw_brace && upper_bound > PRECOMPILE_SCOPE_LIMIT {
                    return true;
                }
            }
            continue;
        }
        index += 1;
    }
    false
}

/// Conservatively returns `true` when an ES module may contain a top-level
/// static `with { ... }` import-attributes clause.
///
/// `QuickJS-NG`'s `JS_WriteModule` omits `rme->attributes` and `JS_ReadModule`
/// resets them to `undefined`, so modules using static import attributes must
/// skip precompilation and keep source fallback.
fn may_have_static_import_attributes(source: &str) -> bool {
    if !source.contains("with") {
        return false;
    }
    let bytes = source.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'w'
            && bytes[i..].starts_with(b"with")
            && (i == 0 || (!is_js_word_byte(bytes[i - 1]) && bytes[i - 1] != b'.'))
            && bytes.get(i + 4).is_none_or(|&next| !is_js_word_byte(next))
        {
            let mut j = i + 4;
            while j < bytes.len() {
                if bytes[j].is_ascii_whitespace() || bytes[j] == 0x0b {
                    j += 1;
                } else if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'/') {
                    j += 2;
                    while j < bytes.len() && bytes[j] != b'\n' && bytes[j] != b'\r' {
                        j += 1;
                    }
                } else if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'*') {
                    j += 2;
                    while j + 1 < bytes.len() && !(bytes[j] == b'*' && bytes[j + 1] == b'/') {
                        j += 1;
                    }
                    j = (j + 2).min(bytes.len());
                } else {
                    break;
                }
            }
            if bytes.get(j) == Some(&b'{') {
                return true;
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

/// Encodes a canonical POSIX virtual payload path (`/__thinpack__/...`) as the
/// exact `file:///__thinpack__/...` URL string used by `EsmLoader` at run time.
fn virtual_file_url(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity("file://".len() + path.len());
    out.push_str("file://");
    for segment in path.split('/').skip(1) {
        out.push('/');
        for &byte in segment.as_bytes() {
            let escape = byte <= 0x1F
                || byte >= 0x7F
                || matches!(
                    byte,
                    b' ' | b'"'
                        | b'#'
                        | b'%'
                        | b'<'
                        | b'>'
                        | b'?'
                        | b'\\'
                        | b'^'
                        | b'`'
                        | b'{'
                        | b'}'
                );
            if escape {
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 0x0f)]));
            } else {
                out.push(char::from(byte));
            }
        }
    }
    out
}

fn precompile_one(
    compiler: &QuickJsPrecompiler,
    path: &str,
    raw: &[u8],
    format: thinpack_resolve::Format,
) -> Option<(BytecodeKind, Vec<u8>)> {
    let source = std::str::from_utf8(raw).ok()?;
    if may_exceed_scope_limit(source) {
        return None;
    }
    match format {
        thinpack_resolve::Format::CommonJs => {
            let stripped = source.strip_prefix("#!").map_or_else(
                || Cow::Borrowed(source),
                |rest| Cow::Owned(format!("//{rest}")),
            );
            let wrapped = format!(
                "(function (exports, require, module, __filename, __dirname) {{{stripped}\n}})"
            );
            compiler
                .compile(path, &wrapped, BytecodeKind::Script)
                .map(|bytes| (BytecodeKind::Script, bytes))
        }
        thinpack_resolve::Format::Esm => {
            if may_have_static_import_attributes(source) {
                return None;
            }
            let specifier = virtual_file_url(path);
            compiler
                .compile(&specifier, source, BytecodeKind::Module)
                .map(|bytes| (BytecodeKind::Module, bytes))
        }
        thinpack_resolve::Format::Json | thinpack_resolve::Format::Native => None,
    }
}

fn precompile_files(
    loaded: &[(String, LoadedFileBytes<'_>)],
    formats: &[(String, thinpack_resolve::Format)],
) -> Vec<Option<(BytecodeKind, Vec<u8>)>> {
    let pack_fs = PackVirtualFs::new(loaded, formats);
    let resolver = thinpack_resolve::Resolver::new(&pack_fs);
    let targets: Vec<Option<thinpack_resolve::Format>> = loaded
        .iter()
        .map(|(path, _)| {
            let file_path = Path::new(path);
            if !thinpack_resolve::is_javascript(file_path) {
                return None;
            }
            match resolver.format_of(file_path).ok()? {
                format @ (thinpack_resolve::Format::CommonJs | thinpack_resolve::Format::Esm) => {
                    Some(format)
                }
                thinpack_resolve::Format::Json | thinpack_resolve::Format::Native => None,
            }
        })
        .collect();
    let candidate_count = targets.iter().filter(|format| format.is_some()).count();
    if candidate_count == 0 {
        return vec![None; loaded.len()];
    }
    if candidate_count < 4 {
        let Some(compiler) = QuickJsPrecompiler::new() else {
            return vec![None; loaded.len()];
        };
        return loaded
            .iter()
            .zip(targets)
            .map(|((path, bytes), format)| {
                format.and_then(|fmt| precompile_one(&compiler, path, bytes.as_slice(), fmt))
            })
            .collect();
    }
    loaded
        .par_iter()
        .zip(targets.into_par_iter())
        .map_init(
            QuickJsPrecompiler::new,
            |compiler, ((path, bytes), format)| {
                let compiler = compiler.as_ref()?;
                format.and_then(|fmt| precompile_one(compiler, path, bytes.as_slice(), fmt))
            },
        )
        .collect()
}

type PackedBlob = (
    Vec<FileRecord>,
    Vec<AssetRecord>,
    Vec<BytecodeRecord>,
    Vec<u8>,
);

fn size_assets(assets: &[AssetInput]) -> Result<(Vec<(&AssetInput, usize)>, usize)> {
    let mut seen_assets = HashSet::with_capacity(assets.len());
    let mut sized_assets = Vec::with_capacity(assets.len());
    let mut total_len: usize = 0;
    for asset in assets {
        if !seen_assets.insert(asset.key.as_str()) {
            bail!("duplicate asset key `{}`", asset.key);
        }
        let len = host_file_len(&asset.path)?;
        total_len = total_len.saturating_add(len);
        sized_assets.push((asset, len));
    }
    Ok((sized_assets, total_len))
}

fn pack_blob(
    files: Vec<PayloadFile<'_>>,
    formats: &[(String, thinpack_resolve::Format)],
    assets: &[AssetInput],
    level: CompressionLevel,
    precompile: bool,
) -> Result<PackedBlob> {
    let (sized_assets, assets_len) = size_assets(assets)?;
    // Check after the asset loop and again after sizing files below, before
    // reading files or allocating the payload buffer.
    check_blob_len_for_level(assets_len, level)?;

    let mut total_len = assets_len;
    let mut sized_files = Vec::with_capacity(files.len());
    for file in files {
        let len = match &file.source {
            PayloadSource::Host(path) => host_file_len(path.as_ref())?,
            PayloadSource::JavaScript(source) => {
                record_length(source.len())?;
                source.len()
            }
            PayloadSource::Bytes(bytes) => {
                record_length(bytes.len())?;
                bytes.len()
            }
        };
        total_len = total_len.saturating_add(len);
        sized_files.push((file, len));
    }
    check_blob_len_for_level(total_len, level)?;

    if !precompile {
        return pack_blob_source_only(sized_files, sized_assets, total_len);
    }

    pack_blob_with_bytecode(sized_files, formats, sized_assets, total_len, level)
}

fn pack_blob_source_only(
    sized_files: Vec<(PayloadFile<'_>, usize)>,
    sized_assets: Vec<(&AssetInput, usize)>,
    total_len: usize,
) -> Result<PackedBlob> {
    let mut blob = vec![0u8; total_len];
    let mut rest = blob.as_mut_slice();
    let mut offset: u64 = 0;
    let mut records = Vec::with_capacity(sized_files.len());
    let mut host_reads: Vec<(Cow<'_, Path>, &mut [u8])> = Vec::new();

    for (file, len) in sized_files {
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        match file.source {
            PayloadSource::Host(path) => host_reads.push((path, slot)),
            PayloadSource::JavaScript(source) => slot.copy_from_slice(source.as_bytes()),
            PayloadSource::Bytes(bytes) => slot.copy_from_slice(bytes),
        }
        records.push(FileRecord {
            path: file.path,
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;
    }

    let mut asset_records = Vec::with_capacity(sized_assets.len());
    for (asset, len) in sized_assets {
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        host_reads.push((Cow::Borrowed(asset.path.as_path()), slot));
        asset_records.push(AssetRecord {
            key: asset.key.clone(),
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;
    }

    run_host_reads(host_reads)?;
    Ok((records, asset_records, Vec::new(), blob))
}

fn pack_blob_with_bytecode(
    sized_files: Vec<(PayloadFile<'_>, usize)>,
    formats: &[(String, thinpack_resolve::Format)],
    sized_assets: Vec<(&AssetInput, usize)>,
    base_len: usize,
    level: CompressionLevel,
) -> Result<PackedBlob> {
    let loaded_files: Vec<(String, LoadedFileBytes<'_>)> = if sized_files.len() < 4 {
        sized_files
            .into_iter()
            .map(|(file, len)| read_payload_file(file, len))
            .collect::<Result<Vec<_>>>()?
    } else {
        sized_files
            .into_par_iter()
            .map(|(file, len)| read_payload_file(file, len))
            .collect::<Result<Vec<_>>>()?
    };

    let compiled = precompile_files(&loaded_files, formats);
    let mut total_len = base_len;
    for entry in compiled.iter().flatten() {
        record_length(entry.1.len())?;
        total_len = total_len.saturating_add(entry.1.len());
    }
    check_blob_len_for_level(total_len, level)?;

    // Place each file's precompiled bytecode adjacent to its source so chunked
    // Brotli keeps each module's source and bytecode localized to the same chunks.
    let mut blob = vec![0u8; total_len];
    let mut rest = blob.as_mut_slice();
    let mut offset: u64 = 0;
    let mut records = Vec::with_capacity(loaded_files.len());
    let mut bytecode_records = Vec::new();

    for ((path, bytes), bytecode) in loaded_files.into_iter().zip(compiled) {
        let slice = bytes.as_slice();
        let len = slice.len();
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        slot.copy_from_slice(slice);
        records.push(FileRecord {
            path: path.clone(),
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;

        if let Some((kind, bc_bytes)) = bytecode {
            let bc_len = bc_bytes.len();
            let (bc_slot, bc_tail) = rest.split_at_mut(bc_len);
            rest = bc_tail;
            bc_slot.copy_from_slice(&bc_bytes);
            bytecode_records.push(BytecodeRecord {
                path,
                kind,
                offset,
                length: record_length(bc_len)?,
            });
            offset += bc_len as u64;
        }
    }

    let mut asset_records = Vec::with_capacity(sized_assets.len());
    let mut host_reads: Vec<(Cow<'_, Path>, &mut [u8])> = Vec::with_capacity(sized_assets.len());
    for (asset, len) in sized_assets {
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        host_reads.push((Cow::Borrowed(asset.path.as_path()), slot));
        asset_records.push(AssetRecord {
            key: asset.key.clone(),
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;
    }

    run_host_reads(host_reads)?;
    Ok((records, asset_records, bytecode_records, blob))
}

fn read_payload_file(file: PayloadFile<'_>, len: usize) -> Result<(String, LoadedFileBytes<'_>)> {
    let bytes = match file.source {
        PayloadSource::Host(path) => {
            let mut buf = vec![0u8; len];
            read_into_slot(&path, &mut buf)?;
            LoadedFileBytes::Owned(buf)
        }
        PayloadSource::JavaScript(source) => LoadedFileBytes::Borrowed(source.as_bytes()),
        PayloadSource::Bytes(bytes) => LoadedFileBytes::Borrowed(bytes),
    };
    Ok((file.path, bytes))
}

fn run_host_reads(host_reads: Vec<(Cow<'_, Path>, &mut [u8])>) -> Result<()> {
    if host_reads.len() < 4 {
        for (path, slot) in host_reads {
            read_into_slot(&path, slot)?;
        }
    } else {
        host_reads
            .into_par_iter()
            .try_for_each(|(path, slot)| read_into_slot(&path, slot))?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal manifest builder keeps all bundle inputs explicit without an extra wrapper struct"
)]
fn build_manifest(
    entry: String,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    files: Vec<PayloadFile<'_>>,
    symlinks: Vec<PayloadSymlink>,
    formats: Vec<(String, thinpack_resolve::Format)>,
    assets: &[AssetInput],
    conditions: &[String],
    level: CompressionLevel,
    bytecode_cache: bool,
    precompile: bool,
) -> Result<(Manifest, Vec<u8>)> {
    let (records, asset_records, bytecode_records, blob) =
        pack_blob(files, &formats, assets, level, precompile)?;
    let manifest = Manifest {
        entry,
        capabilities: capabilities
            .iter()
            .map(|module| module.name.to_owned())
            .collect(),
        conditions: conditions.to_vec(),
        template: thinpack_pack::Template {
            version: info.version.clone(),
            backend: info.backend,
            capabilities_hash: info.capabilities_hash,
        },
        files: records,
        formats: formats
            .into_iter()
            .map(|(path, format)| FormatRecord {
                path,
                format: match format {
                    thinpack_resolve::Format::CommonJs => thinpack_pack::Format::CommonJs,
                    thinpack_resolve::Format::Esm => thinpack_pack::Format::Esm,
                    thinpack_resolve::Format::Json => thinpack_pack::Format::Json,
                    thinpack_resolve::Format::Native => thinpack_pack::Format::Native,
                },
            })
            .collect(),
        assets: asset_records,
        symlinks: symlinks
            .into_iter()
            .map(|symlink| SymlinkRecord {
                path: symlink.path,
                target: symlink.target,
            })
            .collect(),
        bytecode: bytecode_records,
        bytecode_cache,
    };
    Ok((manifest, blob))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_info() -> TemplateInfo {
        TemplateInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn default_output_uses_stem_and_target_executable_suffix() {
        let unix = Target::parse("x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(
            default_output(Path::new("src/app.js"), unix),
            PathBuf::from("app")
        );
        assert_eq!(
            default_output(Path::new("app.exe"), unix),
            PathBuf::from("app")
        );
        let windows = Target::parse("x86_64-pc-windows-gnullvm").unwrap();
        assert_eq!(
            default_output(Path::new("src/app.js"), windows),
            PathBuf::from("app.exe")
        );
        assert_eq!(
            default_output(Path::new("app.exe"), windows),
            PathBuf::from("app.exe")
        );
    }

    #[test]
    fn parallel_host_reads_keep_manifest_order_and_offsets() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.cjs");
        fs::write(&entry, b"entry").unwrap();
        let mut files = vec![PayloadFile {
            path: "/__thinpack__/main.cjs".to_owned(),
            source: PayloadSource::Bytes(b"entry"),
        }];
        for name in ["four", "three", "two", "one"] {
            let path = root.join(name);
            fs::write(&path, name).unwrap();
            files.push(PayloadFile {
                path: format!("/__thinpack__/{name}"),
                source: PayloadSource::Host(Cow::Owned(path)),
            });
        }
        let info = test_info();
        let (manifest, blob) = build_manifest(
            "/__thinpack__/main.cjs".to_owned(),
            &[],
            &info,
            files,
            Vec::new(),
            Vec::new(),
            &[],
            &[],
            CompressionLevel::Balanced,
            true,
            false,
        )
        .unwrap();

        assert_eq!(blob, b"entryfourthreetwoone");
        assert!(manifest.bytecode_cache);
        assert_eq!(
            manifest
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.offset, file.length))
                .collect::<Vec<_>>(),
            [
                ("/__thinpack__/main.cjs", 0, 5),
                ("/__thinpack__/four", 5, 4),
                ("/__thinpack__/three", 9, 5),
                ("/__thinpack__/two", 14, 3),
                ("/__thinpack__/one", 17, 3)
            ]
        );
    }

    #[test]
    fn assets_are_presized_and_duplicates_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.cjs");
        fs::write(&entry, b"entry").unwrap();
        let asset_a = root.join("a.bin");
        let asset_b = root.join("b.bin");
        fs::write(&asset_a, b"alpha").unwrap();
        fs::write(&asset_b, b"beta-data").unwrap();
        let info = test_info();

        let files = vec![PayloadFile {
            path: "/__thinpack__/main.cjs".to_owned(),
            source: PayloadSource::Bytes(b"entry"),
        }];
        let assets = vec![
            AssetInput {
                key: "a".to_owned(),
                path: asset_a.clone(),
            },
            AssetInput {
                key: "b".to_owned(),
                path: asset_b,
            },
        ];
        let (manifest, blob) = build_manifest(
            "/__thinpack__/main.cjs".to_owned(),
            &[],
            &info,
            files,
            Vec::new(),
            Vec::new(),
            &assets,
            &[],
            CompressionLevel::Balanced,
            true,
            false,
        )
        .unwrap();

        assert_eq!(blob, b"entryalphabeta-data");
        assert_eq!(blob.capacity(), blob.len());
        assert_eq!(
            manifest
                .assets
                .iter()
                .map(|asset| (asset.key.as_str(), asset.offset, asset.length))
                .collect::<Vec<_>>(),
            [("a", 5, 5), ("b", 10, 9)]
        );

        let dup = vec![
            AssetInput {
                key: "same".to_owned(),
                path: asset_a.clone(),
            },
            AssetInput {
                key: "same".to_owned(),
                path: asset_a,
            },
        ];
        let err = build_manifest(
            "/__thinpack__/main.cjs".to_owned(),
            &[],
            &info,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            &dup,
            &[],
            CompressionLevel::Balanced,
            true,
            false,
        )
        .expect_err("duplicate asset key must fail");
        assert!(
            err.to_string().contains("duplicate asset key `same`"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn writing_over_existing_paths_preserves_artifact_bytes_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let write = |source: &Path, output: &Path| {
            let info = test_info();
            let manifest = Manifest {
                entry: "/__thinpack__/main.cjs".to_owned(),
                capabilities: Vec::new(),
                conditions: Vec::new(),
                template: thinpack_pack::Template {
                    version: info.version.clone(),
                    backend: info.backend,
                    capabilities_hash: info.capabilities_hash,
                },
                files: Vec::new(),
                formats: Vec::new(),
                assets: Vec::new(),
                symlinks: Vec::new(),
                bytecode: Vec::new(),
                bytecode_cache: false,
            };
            let runtime = Runtime(ResolvedTemplate {
                path: source.to_path_buf(),
                info,
            });
            super::write(
                &runtime,
                &manifest,
                b"payload",
                CompressionLevel::default(),
                output,
            )
            .unwrap();
            let probe = output.with_extension("umask-probe");
            let probe_mode = {
                use std::os::unix::fs::OpenOptionsExt as _;
                let file = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o777)
                    .open(&probe)
                    .unwrap();
                let mode = file.metadata().unwrap().permissions().mode() & 0o777;
                let _ = fs::remove_file(&probe);
                mode
            };
            assert_eq!(
                fs::metadata(output).unwrap().permissions().mode() & 0o777,
                probe_mode
            );
            fs::read(output).unwrap()
        };
        let runtime_bytes = b"runtime image";
        let runtime = root.join("runtime");
        fs::write(&runtime, runtime_bytes).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let expected = write(&runtime, &root.join("reference"));
        assert_eq!(
            fs::metadata(&runtime).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let existing = root.join("existing");
        fs::write(&existing, vec![0; expected.len() + 4096]).unwrap();
        assert_eq!(write(&runtime, &existing), expected);
        assert_eq!(fs::read(&runtime).unwrap(), runtime_bytes);

        // Overwriting the template path itself works atomically without corrupting reads.
        let self_copy = root.join("self-runtime");
        fs::write(&self_copy, runtime_bytes).unwrap();
        assert_eq!(write(&self_copy, &self_copy), expected);

        // Overwriting a hardlink or symlink to the template atomically replaces the
        // output path without mutating the source template inode (avoids ETXTBSY).
        let hard = root.join("hard");
        fs::hard_link(&runtime, &hard).unwrap();
        let symbolic = root.join("symbolic");
        symlink(&runtime, &symbolic).unwrap();
        for output in [&hard, &symbolic] {
            assert_eq!(write(&runtime, output), expected);
            assert_eq!(fs::read(&runtime).unwrap(), runtime_bytes);
            assert_eq!(
                fs::metadata(&runtime).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[test]
    fn check_output_allows_missing_parent_dirs_and_rejects_file_ancestors() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "console.log('hi');\n").unwrap();

        // Missing single and nested parent directories are allowed.
        check_output([entry.as_path()], &root.join("dist/app"))
            .expect("missing parent dir allowed");
        check_output([entry.as_path()], &root.join("dist/nested/deep/app"))
            .expect("missing nested parent dirs allowed");

        // Regular file as immediate parent or deeper ancestor is rejected.
        let file_parent = root.join("not-a-dir");
        fs::write(&file_parent, "file").unwrap();
        let err = check_output([entry.as_path()], &file_parent.join("app"))
            .expect_err("regular file parent must fail");
        assert!(err.to_string().contains("is not a directory"), "{err}");

        let nested_err = check_output([entry.as_path()], &file_parent.join("sub/app"))
            .expect_err("regular file ancestor must fail");
        assert!(
            nested_err.to_string().contains("is not a directory"),
            "{nested_err}"
        );

        // Overwriting entry is still rejected, even through a non-existent `..` parent.
        let overwrite =
            check_output([entry.as_path()], &entry).expect_err("overwrite entry must fail");
        assert!(
            overwrite.to_string().contains("would overwrite the input"),
            "{overwrite}"
        );
        let dotdot_overwrite =
            check_output([entry.as_path()], &root.join("nonexistent/../main.js"))
                .expect_err("overwrite via nonexistent/.. must fail");
        assert!(
            dotdot_overwrite
                .to_string()
                .contains("would overwrite the input"),
            "{dotdot_overwrite}"
        );

        let lib = root.join("lib.js");
        fs::write(&lib, "module.exports = 1;\n").unwrap();
        let inputs = [entry.as_path(), lib.as_path()];
        let lib_overwrite = check_output(inputs, &lib).expect_err("overwrite input must fail");
        assert!(
            lib_overwrite
                .to_string()
                .contains("would overwrite the input"),
            "{lib_overwrite}"
        );
        let hard_link = root.join("lib-hard-link");
        fs::hard_link(&lib, &hard_link).unwrap();
        check_output(inputs, &hard_link).expect_err("hard link to input must fail");
        assert_eq!(fs::read_to_string(&lib).unwrap(), "module.exports = 1;\n");

        // Existing directory reached via non-existent `..` parent is rejected.
        let existing_dir = root.join("existing-dir");
        fs::create_dir(&existing_dir).unwrap();
        let dir_overwrite =
            check_output([entry.as_path()], &root.join("nonexistent/../existing-dir"))
                .expect_err("existing directory via nonexistent/.. must fail");
        assert!(
            dir_overwrite.to_string().contains("is a directory"),
            "{dir_overwrite}"
        );

        // Broken symlink parent or ancestor is rejected up front.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let broken = root.join("broken-link");
            symlink(root.join("does-not-exist"), &broken).unwrap();
            let err = check_output([entry.as_path()], &broken.join("app"))
                .expect_err("broken symlink parent must fail");
            assert!(err.to_string().contains("broken symlink"), "{err}");

            let nested_err = check_output([entry.as_path()], &broken.join("sub/app"))
                .expect_err("broken symlink ancestor must fail");
            assert!(
                nested_err.to_string().contains("broken symlink"),
                "{nested_err}"
            );
        }
    }

    #[test]
    fn write_creates_missing_parent_directories_automatically() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let runtime_path = root.join("runtime");
        fs::write(&runtime_path, b"runtime image").unwrap();
        let info = test_info();
        let manifest = Manifest {
            entry: "/__thinpack__/main.cjs".to_owned(),
            capabilities: Vec::new(),
            conditions: Vec::new(),
            template: thinpack_pack::Template {
                version: info.version.clone(),
                backend: info.backend,
                capabilities_hash: info.capabilities_hash,
            },
            files: Vec::new(),
            formats: Vec::new(),
            assets: Vec::new(),
            symlinks: Vec::new(),
            bytecode: Vec::new(),
            bytecode_cache: false,
        };
        let runtime = Runtime(ResolvedTemplate {
            path: runtime_path,
            info,
        });
        let output = root.join("dist/nested/my-cli");
        super::write(
            &runtime,
            &manifest,
            b"payload",
            CompressionLevel::default(),
            &output,
        )
        .unwrap();
        assert!(output.is_file());
    }

    #[test]
    fn precompiles_cjs_and_esm_skipping_import_attributes_json_and_syntax_errors() {
        let info = test_info();
        let files = vec![
            PayloadFile {
                path: "/__thinpack__/app.cjs".to_owned(),
                source: PayloadSource::Bytes(
                    b"#!/usr/bin/env node\nfunction add(a, b) { return a + b; }\nmodule.exports = add;\n",
                ),
            },
            PayloadFile {
                path: "/__thinpack__/mod.mjs".to_owned(),
                source: PayloadSource::Bytes(b"export const answer = 42;\n"),
            },
            PayloadFile {
                path: "/__thinpack__/with_attr.mjs".to_owned(),
                source: PayloadSource::Bytes(
                    b"import cfg from './data.json' with { type: 'json' };\nexport default cfg;\n",
                ),
            },
            PayloadFile {
                path: "/__thinpack__/broken.cjs".to_owned(),
                source: PayloadSource::Bytes(b"const x = ???;\n"),
            },
            PayloadFile {
                path: "/__thinpack__/data.json".to_owned(),
                source: PayloadSource::Bytes(br#"{"ok":true}"#),
            },
            PayloadFile {
                path: "/__thinpack__/package.json".to_owned(),
                source: PayloadSource::Bytes(br#"{"type":"module"}"#),
            },
            PayloadFile {
                path: "/__thinpack__/scoped.js".to_owned(),
                source: PayloadSource::Bytes(
                    b"import { answer } from './mod.mjs';\nexport const fromPkg = answer + 1;\n",
                ),
            },
        ];

        let (manifest, blob) = build_manifest(
            "/__thinpack__/app.cjs".to_owned(),
            &[],
            &info,
            files,
            Vec::new(),
            Vec::new(),
            &[],
            &[],
            CompressionLevel::Balanced,
            false,
            true,
        )
        .unwrap();

        assert!(!manifest.bytecode_cache);
        let records: Vec<(&str, BytecodeKind)> = manifest
            .bytecode
            .iter()
            .map(|r| (r.path.as_str(), r.kind))
            .collect();
        assert_eq!(
            records,
            vec![
                ("/__thinpack__/app.cjs", BytecodeKind::Script),
                ("/__thinpack__/mod.mjs", BytecodeKind::Module),
                ("/__thinpack__/scoped.js", BytecodeKind::Module),
            ]
        );
        // Every precompiled bytecode slice sits immediately after its file source.
        for bc in &manifest.bytecode {
            let file = manifest
                .files
                .iter()
                .find(|f| f.path == bc.path)
                .expect("matching file record");
            assert_eq!(bc.offset, file.offset + u64::from(file.length));
            let start = usize::try_from(bc.offset).unwrap();
            let slice = &blob[start..start + bc.length as usize];
            assert!(slice.len() >= 6 && slice[1..5] != [0xff; 4]);
        }

        // Verify helpers directly.
        assert!(may_have_static_import_attributes(
            "import x from './a.json' with { type: 'json' };"
        ));
        assert!(may_have_static_import_attributes(
            "export { default } from './a.json' with /* c */ { type: 'json' };"
        ));
        assert!(may_have_static_import_attributes(
            "const u=\"https://example.com\";import c from\"./a.json\"with{type:\"json\"};"
        ));
        assert!(may_have_static_import_attributes(
            "const g=\"/*\";\nimport c from\"./a.json\"with{type:\"json\"};"
        ));
        assert!(!may_have_static_import_attributes(
            "export const startsWith = 1;\nobj.with({ a: 1 });\nwith (obj) { }"
        ));
        assert_eq!(
            virtual_file_url("/__thinpack__/dir/a^b \"#%<>?\\`{}.mjs"),
            "file:///__thinpack__/dir/a%5Eb%20%22%23%25%3C%3E%3F%5C%60%7B%7D.mjs"
        );
    }

    #[test]
    fn precompiled_bytecode_preserves_function_source_and_debug_locations() {
        use std::fmt::Write as _;

        let compiler = QuickJsPrecompiler::new().unwrap();
        let mut source = String::new();
        for i in 0..200 {
            writeln!(
                source,
                "function compute_{i}(a, b) {{ const c = a + b + {i}; return c * 2; }}"
            )
            .unwrap();
        }
        source.push_str("class Widget { render() { return 1; } }\n");
        source.push_str("function boom() {\n  throw new Error('line-check');\n}\n");
        source.push_str("module.exports = { compute_0, compute_199, Widget, boom };\n");
        let wrapped =
            format!("(function (exports, require, module, __filename, __dirname) {{{source}\n}})");

        let bytecode = compiler
            .compile("/__thinpack__/app.cjs", &wrapped, BytecodeKind::Script)
            .unwrap();

        // Verify both `Function.prototype.toString()` / `Class.prototype.toString()`
        // and exact stack line/column locations remain intact in precompiled bytecode.
        let rt = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let ctx_ptr = ctx.as_raw().as_ptr();
            let flags = c_int::try_from(qjs::JS_READ_OBJ_BYTECODE).unwrap();
            let bytecode_len = u64::try_from(bytecode.len()).unwrap();
            // SAFETY: `ctx_ptr` is live and `bytecode` is valid bytecode from `JS_WriteObject`.
            let obj = unsafe { qjs::JS_ReadObject(ctx_ptr, bytecode.as_ptr(), bytecode_len, flags) };
            // SAFETY: `obj` is an owned compiled script function in `ctx_ptr`.
            let factory = unsafe { qjs::JS_EvalFunction(ctx_ptr, obj) };
            // SAFETY: `factory` is a non-exception function value owned in `ctx`.
            let factory = unsafe { rquickjs::Value::from_raw(ctx.clone(), factory) };
            ctx.globals().set("__factory", factory).unwrap();
            let result: String = ctx
                .eval(
                    "(() => {\n\
                       const mod = { exports: {} };\n\
                       __factory(mod.exports, () => {}, mod, '/__thinpack__/app.cjs', '/__thinpack__');\n\
                       if (mod.exports.compute_199(1, 2) !== 404) throw new Error('bad result');\n\
                       const fnSrc = mod.exports.compute_0.toString();\n\
                       const clsSrc = mod.exports.Widget.toString();\n\
                       let stack = '';\n\
                       try { mod.exports.boom(); } catch (err) { stack = String(err.stack); }\n\
                       return JSON.stringify({ fnSrc, clsSrc, stack });\n\
                     })()",
                )
                .unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
            assert_eq!(
                parsed["fnSrc"].as_str(),
                Some("function compute_0(a, b) { const c = a + b + 0; return c * 2; }")
            );
            assert_eq!(
                parsed["clsSrc"].as_str(),
                Some("class Widget { render() { return 1; } }")
            );
            let stack = parsed["stack"].as_str().unwrap();
            assert!(
                stack.contains("/__thinpack__/app.cjs:203:"),
                "expected preserved file:line in precompiled bytecode stack, got:\n{stack}"
            );
        });
    }
}
