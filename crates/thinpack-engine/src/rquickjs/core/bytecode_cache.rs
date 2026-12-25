//! On-disk and VM bytecode cache helpers for compiled `QuickJS` scripts and ES modules.

use std::ffi::{CStr, OsStr, c_int};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rquickjs::{Ctx, qjs};
#[cfg(unix)]
use thinpack_secure_fs::effective_uid;
use thinpack_secure_fs::prepare_private_directory;

const DEFAULT_MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const BYTES_PER_MIB: u64 = 1024 * 1024;
const PRUNE_WRITE_INTERVAL: u64 = 32;
const MTIME_REFRESH_INTERVAL: Duration = Duration::from_secs(3600);
const CACHE_KEY_DOMAIN: &[u8] = b"thinpack-qbc-v2";
const SIPHASH_KEY0: u64 = 0x5448_494e_5041_434b;
const SIPHASH_KEY1: u64 = 0x5142_435f_4341_4348;

static CACHE_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Distinguishes classic script bytecode (`JS_TAG_FUNCTION_BYTECODE`) from ES
/// module bytecode (`JS_TAG_MODULE`) in cache keys and tag validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum BytecodeKind {
    Script,
    Module,
}

impl BytecodeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Module => "module",
        }
    }

    const fn expected_tag(self) -> c_int {
        match self {
            Self::Script => qjs::JS_TAG_FUNCTION_BYTECODE,
            Self::Module => qjs::JS_TAG_MODULE,
        }
    }
}

/// Verified on-disk `.qbc` file contents paired with its open handle so mtime
/// can be refreshed only after `QuickJS` accepts the deserialized bytecode.
pub(in super::super) struct CachedBytecodeFile {
    file: std::fs::File,
    metadata: std::fs::Metadata,
    bytes: Vec<u8>,
}

impl CachedBytecodeFile {
    pub(in super::super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(in super::super) fn refresh_mtime(&self, path: &Path) {
        // Refresh mtime lazily (at most once per hour) so hot entries stay warm under LRU eviction.
        let now = SystemTime::now();
        if self
            .metadata
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= MTIME_REFRESH_INTERVAL)
        {
            refresh_cached_mtime(&self.file, path, now);
        }
    }
}

pub(super) fn random_suffix() -> Result<String, getrandom::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut suffix = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        suffix.push(char::from(HEX[usize::from(byte >> 4)]));
        suffix.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(suffix)
}

enum EnvBytecodeCache {
    Disabled,
    Unset,
    Dir(PathBuf),
}

struct BytecodeCacheState {
    override_dir: Option<PathBuf>,
    resolved_env: Option<EnvBytecodeCache>,
    max_bytes: Option<u64>,
}

static BYTECODE_CACHE_STATE: RwLock<BytecodeCacheState> = RwLock::new(BytecodeCacheState {
    override_dir: None,
    resolved_env: None,
    max_bytes: None,
});

fn read_state() -> RwLockReadGuard<'static, BytecodeCacheState> {
    BYTECODE_CACHE_STATE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

fn write_state() -> RwLockWriteGuard<'static, BytecodeCacheState> {
    BYTECODE_CACHE_STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Configures the directory used to cache compiled script bytecode (`.qbc`).
///
/// Pass `None` to clear an explicitly configured directory and fall back to the
/// `THINPACK_BC_CACHE_DIR` environment variable if set. Setting
/// `THINPACK_NO_BC_CACHE` disables bytecode caching regardless of this setting.
pub fn set_bytecode_cache_dir(dir: Option<PathBuf>) {
    let mut guard = write_state();
    guard.override_dir = dir;
    guard.resolved_env = None;
    guard.max_bytes = None;
}

fn parse_max_cache_bytes(value: Option<&OsStr>) -> u64 {
    value
        .and_then(OsStr::to_str)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(DEFAULT_MAX_CACHE_BYTES, |mb| {
            mb.saturating_mul(BYTES_PER_MIB)
        })
}

fn bytecode_cache_max_bytes() -> u64 {
    let cached = read_state().max_bytes;
    if let Some(max_bytes) = cached {
        return max_bytes;
    }
    *write_state().max_bytes.get_or_insert_with(|| {
        parse_max_cache_bytes(std::env::var_os("THINPACK_BC_CACHE_MAX_MB").as_deref())
    })
}

/// Minimal zero-dependency SipHash-2-4-128 hasher for collision-resistant `.qbc`
/// cache keys without pulling cryptographic crates into `thinpack-engine`.
struct SipHash128 {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    tail: u64,
    tail_len: usize,
    total_len: u8,
}

impl SipHash128 {
    const fn new(k0: u64, k1: u64) -> Self {
        Self {
            v0: 0x736f_6d65_7073_6575 ^ k0,
            v1: 0x646f_7261_6e64_6f6d ^ k1 ^ 0xee,
            v2: 0x6c79_6765_6e65_7261 ^ k0,
            v3: 0x7465_6462_7974_6573 ^ k1,
            tail: 0,
            tail_len: 0,
            total_len: 0,
        }
    }

    #[inline]
    const fn sipround(&mut self) {
        self.v0 = self.v0.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(13);
        self.v1 ^= self.v0;
        self.v0 = self.v0.rotate_left(32);
        self.v2 = self.v2.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(16);
        self.v3 ^= self.v2;
        self.v0 = self.v0.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(21);
        self.v3 ^= self.v0;
        self.v2 = self.v2.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(17);
        self.v1 ^= self.v2;
        self.v2 = self.v2.rotate_left(32);
    }

    #[inline]
    const fn compress(&mut self, block: u64) {
        self.v3 ^= block;
        self.sipround();
        self.sipround();
        self.v0 ^= block;
    }

    fn write(&mut self, mut bytes: &[u8]) {
        self.total_len = self.total_len.wrapping_add(bytes.len().to_le_bytes()[0]);
        if self.tail_len > 0 {
            let need = 8 - self.tail_len;
            if bytes.len() < need {
                for &byte in bytes {
                    self.tail |= u64::from(byte) << (self.tail_len * 8);
                    self.tail_len += 1;
                }
                return;
            }
            for &byte in &bytes[..need] {
                self.tail |= u64::from(byte) << (self.tail_len * 8);
                self.tail_len += 1;
            }
            let block = self.tail;
            self.tail = 0;
            self.tail_len = 0;
            self.compress(block);
            bytes = &bytes[need..];
        }
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.compress(u64::from_le_bytes(*chunk));
        }
        for &byte in remainder {
            self.tail |= u64::from(byte) << (self.tail_len * 8);
            self.tail_len += 1;
        }
    }

    fn write_field(&mut self, bytes: &[u8]) {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.write(&len.to_le_bytes());
        self.write(bytes);
    }

    fn finish(mut self) -> (u64, u64) {
        let final_block = (u64::from(self.total_len) << 56) | self.tail;
        self.compress(final_block);
        self.v2 ^= 0xee;
        self.sipround();
        self.sipround();
        self.sipround();
        self.sipround();
        let lo = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;
        self.v1 ^= 0xdd;
        self.sipround();
        self.sipround();
        self.sipround();
        self.sipround();
        let hi = self.v0 ^ self.v1 ^ self.v2 ^ self.v3;
        (lo, hi)
    }
}

struct CacheKeyNamespace<'a> {
    pkg_version: &'a [u8],
    qjs_version: &'a [u8],
    bc_version: u8,
    os: &'a [u8],
    arch: &'a [u8],
}

fn quickjs_version_bytes() -> &'static [u8] {
    // SAFETY: `JS_GetVersion` returns a static NUL-terminated C string literal
    // compiled into QuickJS-NG with process lifetime.
    unsafe { CStr::from_ptr(qjs::JS_GetVersion()) }.to_bytes()
}

fn quickjs_bc_version(ctx: &Ctx<'_>) -> u8 {
    static BC_VERSION: OnceLock<u8> = OnceLock::new();
    *BC_VERSION.get_or_init(|| {
        serialize_bytecode_function(ctx.as_raw().as_ptr(), qjs::JS_UNDEFINED)
            .and_then(|bytes| bytes.first().copied())
            .unwrap_or(0)
    })
}

fn bytecode_cache_digest_with_namespace(
    ns: &CacheKeyNamespace<'_>,
    kind: BytecodeKind,
    specifier: &str,
    source: &str,
) -> (u64, u64) {
    let mut hasher = SipHash128::new(SIPHASH_KEY0, SIPHASH_KEY1);
    hasher.write_field(CACHE_KEY_DOMAIN);
    hasher.write_field(ns.pkg_version);
    hasher.write_field(ns.qjs_version);
    hasher.write_field(&[ns.bc_version]);
    hasher.write_field(ns.os);
    hasher.write_field(ns.arch);
    hasher.write_field(&usize::BITS.to_le_bytes());
    hasher.write_field(if cfg!(target_endian = "little") {
        b"le"
    } else {
        b"be"
    });
    hasher.write_field(kind.as_str().as_bytes());
    hasher.write_field(specifier.as_bytes());
    hasher.write_field(source.as_bytes());
    hasher.finish()
}

pub(super) fn bytecode_cache_hash(specifier: &str, source: &str) -> u64 {
    let ns = CacheKeyNamespace {
        pkg_version: env!("CARGO_PKG_VERSION").as_bytes(),
        qjs_version: quickjs_version_bytes(),
        bc_version: 0,
        os: std::env::consts::OS.as_bytes(),
        arch: std::env::consts::ARCH.as_bytes(),
    };
    bytecode_cache_digest_with_namespace(&ns, BytecodeKind::Script, specifier, source).0
}

// V8's `ScriptCompiler::CachedData` validates source identity itself. QuickJS
// bytecode carries its own format version and checksum but no source metadata,
// so prefix the existing repository bytecode cache hash (`bytecode_cache_hash`)
// to reject compilation-input mismatches before deserializing.
pub(super) const VM_CACHE_HASH_LEN: usize = std::mem::size_of::<u64>();

pub(super) fn encode_vm_cached_data(hash: u64, payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() {
        return None;
    }
    let mut data = Vec::with_capacity(VM_CACHE_HASH_LEN + payload.len());
    data.extend_from_slice(&hash.to_le_bytes());
    data.extend_from_slice(payload);
    Some(data)
}

pub(super) fn decode_vm_cached_data(data: &[u8], hash: u64) -> Option<&[u8]> {
    if data.len() <= VM_CACHE_HASH_LEN {
        return None;
    }
    let stored_hash = u64::from_le_bytes(data[..VM_CACHE_HASH_LEN].try_into().ok()?);
    (stored_hash == hash).then_some(&data[VM_CACHE_HASH_LEN..])
}

fn join_bytecode_cache_path(
    directory: &Path,
    bc_version: u8,
    kind: BytecodeKind,
    specifier: &str,
    source: &str,
) -> PathBuf {
    let ns = CacheKeyNamespace {
        pkg_version: env!("CARGO_PKG_VERSION").as_bytes(),
        qjs_version: quickjs_version_bytes(),
        bc_version,
        os: std::env::consts::OS.as_bytes(),
        arch: std::env::consts::ARCH.as_bytes(),
    };
    let (lo, hi) = bytecode_cache_digest_with_namespace(&ns, kind, specifier, source);
    directory.join(format!("{lo:016x}{hi:016x}.qbc"))
}

fn is_env_flag_enabled(value: Option<&OsStr>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    let Some(text) = raw.to_str() else {
        return true;
    };
    let trimmed = text.trim();
    !(trimmed.is_empty()
        || ["0", "false", "no", "off"]
            .iter()
            .any(|f| trimmed.eq_ignore_ascii_case(f)))
}

pub(super) fn is_cacheable_script_specifier(specifier: &str) -> bool {
    // Script names are filesystem paths for CommonJS modules (host absolute
    // paths and the portable `/__thinpack__` payload root), file URLs for
    // ESM/scripts, and `node:`/`thinpack:` specifiers for embedded runtime/builtin
    // scripts.
    specifier.starts_with("file://")
        || specifier.starts_with('/')
        || specifier.starts_with("node:")
        || specifier.starts_with("thinpack:")
        || Path::new(specifier).is_absolute()
}

fn resolve_env_path(
    ctx: &Ctx<'_>,
    env: &EnvBytecodeCache,
    override_dir: Option<&Path>,
    kind: BytecodeKind,
    specifier: &str,
    source: &str,
) -> Option<PathBuf> {
    let dir = match env {
        EnvBytecodeCache::Disabled => return None,
        EnvBytecodeCache::Dir(dir) => override_dir.or(Some(dir.as_path())),
        EnvBytecodeCache::Unset => override_dir,
    };
    dir.map(|d| join_bytecode_cache_path(d, quickjs_bc_version(ctx), kind, specifier, source))
}

pub(in super::super) fn bytecode_cache_path(
    ctx: &Ctx<'_>,
    kind: BytecodeKind,
    specifier: &str,
    source: &str,
) -> Option<PathBuf> {
    if !is_cacheable_script_specifier(specifier) {
        return None;
    }
    {
        let guard = read_state();
        if let Some(env) = guard.resolved_env.as_ref() {
            return resolve_env_path(
                ctx,
                env,
                guard.override_dir.as_deref(),
                kind,
                specifier,
                source,
            );
        }
    }
    let mut guard = write_state();
    if guard.resolved_env.is_none() {
        guard.resolved_env = Some(
            if is_env_flag_enabled(std::env::var_os("THINPACK_NO_BC_CACHE").as_deref()) {
                EnvBytecodeCache::Disabled
            } else if guard.override_dir.is_some() {
                EnvBytecodeCache::Unset
            } else if let Some(dir) =
                std::env::var_os("THINPACK_BC_CACHE_DIR").filter(|v| !v.is_empty())
            {
                EnvBytecodeCache::Dir(PathBuf::from(dir))
            } else {
                EnvBytecodeCache::Unset
            },
        );
    }
    resolve_env_path(
        ctx,
        guard.resolved_env.as_ref()?,
        guard.override_dir.as_deref(),
        kind,
        specifier,
        source,
    )
}

/// Rejects truncated buffers and `QuickJS-NG`'s `UINT32_MAX` checksum-bypass
/// escape hatch (bytes `1..5 == [0xff; 4]`) before calling `JS_ReadObject`.
fn has_valid_quickjs_bytecode_header(bytes: &[u8]) -> bool {
    bytes.len() >= 6 && bytes[1..5] != [0xff, 0xff, 0xff, 0xff]
}

/// Deserializes compiled `QuickJS` bytecode of `kind`.
///
/// Returns `Ok(Some(value))` on success, `Ok(None)` if the buffer header or
/// decoded value tag does not match `kind` (leaving no pending exception), and
/// `Err(())` when `JS_ReadObject` threw an exception (which remains pending on
/// `ctx` for the caller to inspect or discard).
pub(in super::super) fn deserialize_bytecode_raw(
    ctx: &Ctx<'_>,
    bytes: &[u8],
    kind: BytecodeKind,
) -> Result<Option<qjs::JSValue>, ()> {
    if !has_valid_quickjs_bytecode_header(bytes) || bytes[0] != quickjs_bc_version(ctx) {
        return Ok(None);
    }
    let Ok(flags) = c_int::try_from(qjs::JS_READ_OBJ_BYTECODE) else {
        return Ok(None);
    };
    let Ok(byte_len) = u64::try_from(bytes.len()) else {
        return Ok(None);
    };
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context and `bytes` stays alive for the call;
    // `JS_ReadObject` copies and decodes the serialized bytecode before returning.
    let value = unsafe { qjs::JS_ReadObject(ctx_ptr, bytes.as_ptr(), byte_len, flags) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        return Err(());
    }
    if tag != kind.expected_tag() {
        // SAFETY: the value is owned and not an exception; release it before falling
        // back to compiling the source.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return Ok(None);
    }
    Ok(Some(value))
}

pub(super) fn deserialize_bytecode_function(ctx: &Ctx<'_>, bytes: &[u8]) -> Option<qjs::JSValue> {
    deserialize_bytecode_raw(ctx, bytes, BytecodeKind::Script).unwrap_or_else(|()| {
        let _ = ctx.catch();
        None
    })
}

pub(super) fn serialize_bytecode_function(
    ctx_ptr: *mut qjs::JSContext,
    compiled: qjs::JSValue,
) -> Option<Vec<u8>> {
    let flags = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE).ok()?;
    let mut size = 0_u64;
    // SAFETY: `ctx_ptr` is the live context and `compiled` is a valid compiled function
    // or module; `JS_WriteObject` returns a `js_malloc`-owned buffer that is copied and
    // freed below.
    let data = unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, flags) };
    if data.is_null() {
        // SAFETY: `ctx_ptr` is live; clear any exception set by a failed `JS_WriteObject`
        // so caching failures never poison the caller's execution state.
        unsafe {
            if qjs::JS_HasException(ctx_ptr) {
                let exc = qjs::JS_GetException(ctx_ptr);
                qjs::JS_FreeValue(ctx_ptr, exc);
            }
        }
        return None;
    }
    let size = usize::try_from(size).ok();
    // SAFETY: `data` points to `size` initialized bytes written by `JS_WriteObject`
    // when the conversion succeeds.
    let bytes = size.map(|size| unsafe { std::slice::from_raw_parts(data, size) }.to_vec());
    // SAFETY: `data` was allocated by `JS_WriteObject` and is freed exactly once here.
    unsafe { qjs::js_free(ctx_ptr, data.cast()) };
    bytes
}

pub(in super::super) fn open_cached_bytecode(path: &Path) -> Option<CachedBytecodeFile> {
    const MAX_CACHED_BYTECODE_BYTES: u64 = 64 * 1024 * 1024;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        if metadata.uid() != effective_uid() || metadata.mode() & 0o777 != 0o600 {
            return None;
        }
    }
    let len = metadata.len();
    if len == 0 || len > MAX_CACHED_BYTECODE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(len).ok()?).ok()?;
    (&file)
        .take(MAX_CACHED_BYTECODE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if !has_valid_quickjs_bytecode_header(&bytes)
        || u64::try_from(bytes.len()).ok()? > MAX_CACHED_BYTECODE_BYTES
    {
        return None;
    }
    Some(CachedBytecodeFile {
        file,
        metadata,
        bytes,
    })
}

pub(super) fn read_cached_bytecode(ctx: &Ctx<'_>, path: &Path) -> Option<qjs::JSValue> {
    let cached = open_cached_bytecode(path)?;
    let value = deserialize_bytecode_function(ctx, cached.bytes())?;
    cached.refresh_mtime(path);
    Some(value)
}

#[cfg(not(windows))]
fn refresh_cached_mtime(file: &std::fs::File, _path: &Path, now: SystemTime) {
    let _ = file.set_modified(now);
}

#[cfg(windows)]
fn refresh_cached_mtime(_file: &std::fs::File, path: &Path, now: SystemTime) {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if let Ok(attr_file) = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        && attr_file
            .metadata()
            .is_ok_and(|meta| is_owned_regular_cache_file(&meta))
    {
        let _ = attr_file.set_modified(now);
    }
}

pub(in super::super) fn write_cached_bytecode(
    ctx_ptr: *mut qjs::JSContext,
    path: &Path,
    compiled: qjs::JSValue,
) {
    let max_bytes = bytecode_cache_max_bytes();
    let Some(directory) = path.parent().filter(|_| max_bytes > 0) else {
        return;
    };
    let Some(bytes) = serialize_bytecode_function(ctx_ptr, compiled) else {
        return;
    };
    if !has_valid_quickjs_bytecode_header(&bytes) {
        return;
    }
    let Ok(byte_len) = u64::try_from(bytes.len()) else {
        return;
    };
    if byte_len > max_bytes || prepare_private_directory(directory, true).is_err() {
        return;
    }
    if write_private_cache_file(directory, path, &bytes).is_ok() {
        let count = CACHE_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        if count.is_multiple_of(PRUNE_WRITE_INTERVAL) || byte_len >= max_bytes / 4 {
            let _ = prune_bytecode_cache(directory, max_bytes, Some(path));
        }
    }
}

#[cfg(unix)]
fn is_private_cache_directory(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::symlink_metadata(directory).is_ok_and(|m| {
        m.file_type().is_dir() && m.uid() == effective_uid() && m.mode() & 0o777 == 0o700
    })
}

#[cfg(unix)]
fn is_owned_regular_cache_file(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    metadata.file_type().is_file() && metadata.uid() == effective_uid()
}

#[cfg(not(unix))]
fn is_reparse_or_symlink(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[cfg(not(unix))]
fn is_private_cache_directory(directory: &Path) -> bool {
    std::fs::symlink_metadata(directory).is_ok_and(|m| !is_reparse_or_symlink(&m) && m.is_dir())
}

#[cfg(not(unix))]
fn is_owned_regular_cache_file(metadata: &std::fs::Metadata) -> bool {
    !is_reparse_or_symlink(metadata) && metadata.is_file()
}

/// In-place shellsort (Knuth gaps) by `(mtime, path)` ascending to avoid
/// monomorphizing `core::slice::sort::stable::driftsort` for this cold pruning path.
/// Entries are siblings in one directory, so raw `OsStr` ordering matches `Path`
/// ordering without pulling in `std::path::compare_components`.
fn sort_cache_entries(entries: &mut [(PathBuf, u64, SystemTime)]) {
    let mut gap = 1;
    while gap < entries.len() / 3 {
        gap = gap * 3 + 1;
    }
    while gap > 0 {
        for i in gap..entries.len() {
            let mut j = i;
            while j >= gap
                && (entries[j].2, entries[j].0.as_os_str())
                    < (entries[j - gap].2, entries[j - gap].0.as_os_str())
            {
                entries.swap(j, j - gap);
                j -= gap;
            }
        }
        gap /= 3;
    }
}

/// Evicts the oldest `.qbc` files (by mtime) in `directory` until total `.qbc`
/// size is at or below `max_bytes`, respecting private-directory and symlink checks.
fn prune_bytecode_cache(directory: &Path, max_bytes: u64, preserve: Option<&Path>) -> usize {
    if !is_private_cache_directory(directory) {
        return 0;
    }
    let Ok(read_dir) = std::fs::read_dir(directory) else {
        return 0;
    };
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    for entry in read_dir {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension() == Some(OsStr::new("qbc"))
            && let Ok(meta) = std::fs::symlink_metadata(&path)
            && is_owned_regular_cache_file(&meta)
        {
            total_bytes = total_bytes.saturating_add(meta.len());
            entries.push((path, meta.len(), meta.modified().unwrap_or(UNIX_EPOCH)));
        }
    }
    if total_bytes <= max_bytes {
        return 0;
    }
    sort_cache_entries(&mut entries);
    let preserve_os = preserve.map(Path::as_os_str);
    let mut removed = 0usize;
    for (path, len, _) in entries {
        if total_bytes <= max_bytes {
            break;
        }
        if preserve_os == Some(path.as_os_str()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                total_bytes = total_bytes.saturating_sub(len);
                removed += 1;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(_) => {}
        }
    }
    removed
}

pub(super) fn write_private_cache_file(
    directory: &Path,
    path: &Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    for _ in 0..16 {
        let suffix = random_suffix().map_err(std::io::Error::other)?;
        let temporary = directory.join(format!(".bytecode-{suffix}.tmp"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            options.mode(0o600);
        }
        let mut file = match options.open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::PermissionsExt as _;

            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .and_then(|()| file.write_all(bytes))
        };
        #[cfg(not(unix))]
        let result = file.write_all(bytes);
        drop(file);
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(path);
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "cannot allocate a bytecode cache file",
    ))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use thinpack_secure_fs::prepare_private_directory;

    use super::{
        BYTES_PER_MIB, BytecodeKind, CacheKeyNamespace, DEFAULT_MAX_CACHE_BYTES, SipHash128,
        bytecode_cache_digest_with_namespace, deserialize_bytecode_raw, is_env_flag_enabled,
        join_bytecode_cache_path, parse_max_cache_bytes, prune_bytecode_cache, quickjs_bc_version,
        random_suffix, serialize_bytecode_function, sort_cache_entries,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "thinpack-bc-cache-{label}-{}",
                random_suffix().unwrap()
            ));
            prepare_private_directory(&path, true).expect("private temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_no_bc_cache_env_flag_as_boolean() {
        assert!(!is_env_flag_enabled(None));
        for s in [
            "", "   ", "0", " 0 ", "false", " false ", "FALSE", "False", "no", "NO", "off", "OFF",
        ] {
            assert!(!is_env_flag_enabled(Some(OsStr::new(s))), "{s:?}");
        }
        for s in ["1", " 1 ", "true", "TRUE", "True", "yes", "on", "custom"] {
            assert!(is_env_flag_enabled(Some(OsStr::new(s))), "{s:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            assert!(is_env_flag_enabled(Some(OsStr::from_bytes(b"\xff"))));
        }
    }

    #[test]
    fn parses_max_cache_mb_env_with_default_and_validation() {
        assert_eq!(parse_max_cache_bytes(None), DEFAULT_MAX_CACHE_BYTES);
        for (raw, want) in [
            ("", DEFAULT_MAX_CACHE_BYTES),
            ("  ", DEFAULT_MAX_CACHE_BYTES),
            ("not-a-number", DEFAULT_MAX_CACHE_BYTES),
            ("-5", DEFAULT_MAX_CACHE_BYTES),
            ("0", 0),
            ("16", 16 * BYTES_PER_MIB),
            (" 128 ", 128 * BYTES_PER_MIB),
        ] {
            assert_eq!(
                parse_max_cache_bytes(Some(OsStr::new(raw))),
                want,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn prune_bytecode_cache_evicts_oldest_qbc_files_and_preserves_target_and_non_qbc() {
        let dir = TempDir::new("lru");
        let r = &dir.0;
        let (oldest, middle, newest, other) = (
            r.join("0001.qbc"),
            r.join("0002.qbc"),
            r.join("0003.qbc"),
            r.join("notes.txt"),
        );
        let now = SystemTime::now();
        for (p, age) in [(&oldest, 300), (&middle, 150), (&newest, 10)] {
            fs::write(p, vec![0xab; 400]).unwrap();
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        }
        fs::write(&other, b"non-qbc file").unwrap();

        assert_eq!(prune_bytecode_cache(r, 850, Some(&newest)), 1);
        assert!(!oldest.exists() && middle.exists() && newest.exists() && other.exists());
        assert_eq!(prune_bytecode_cache(r, 100, Some(&newest)), 1);
        assert!(!middle.exists() && newest.exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_bytecode_cache_respects_private_dir_and_ignores_symlinks() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let (dir, outside) = (TempDir::new("security"), TempDir::new("outside"));
        let target = outside.0.join("secret.qbc");
        let (link, regular) = (dir.0.join("link.qbc"), dir.0.join("real.qbc"));
        fs::write(&target, vec![1; 1000]).unwrap();
        symlink(&target, &link).unwrap();
        fs::write(&regular, vec![2; 400]).unwrap();

        assert_eq!(prune_bytecode_cache(&dir.0, 100, None), 1);
        assert!(!regular.exists() && link.symlink_metadata().is_ok() && target.exists());

        let loose = dir.0.join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();
        let loose_file = loose.join("entry.qbc");
        fs::write(&loose_file, vec![3; 500]).unwrap();
        assert_eq!(prune_bytecode_cache(&loose, 100, None), 0);
        assert!(loose_file.exists());
    }

    #[test]
    fn sort_cache_entries_orders_by_mtime_then_path() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut entries = vec![
            (PathBuf::from("c.qbc"), 1, base + Duration::from_secs(20)),
            (PathBuf::from("b.qbc"), 2, base + Duration::from_secs(10)),
            (PathBuf::from("a.qbc"), 3, base + Duration::from_secs(10)),
            (PathBuf::from("d.qbc"), 4, base),
            (PathBuf::from("e.qbc"), 5, base + Duration::from_secs(10)),
            (PathBuf::from("0.qbc"), 6, base + Duration::from_secs(20)),
        ];
        sort_cache_entries(&mut entries);
        let names: Vec<_> = entries
            .iter()
            .map(|(p, _, _)| p.to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["d.qbc", "a.qbc", "b.qbc", "e.qbc", "0.qbc", "c.qbc"]
        );
    }

    #[test]
    fn siphash128_matches_reference_vector() {
        // Official Aumasson & Bernstein SipHash-2-4-128 test vector for
        // k = [0x00..=0x0f] and empty message.
        let k0 = u64::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7]);
        let k1 = u64::from_le_bytes([8, 9, 10, 11, 12, 13, 14, 15]);
        let (lo, hi) = SipHash128::new(k0, k1).finish();
        let mut out = [0_u8; 16];
        out[..8].copy_from_slice(&lo.to_le_bytes());
        out[8..].copy_from_slice(&hi.to_le_bytes());
        assert_eq!(
            out,
            [
                0xa3, 0x81, 0x7f, 0x04, 0xba, 0x25, 0xa8, 0xe6, 0x6d, 0xf6, 0x72, 0x14, 0xc7, 0x55,
                0x02, 0x93,
            ]
        );
    }

    #[test]
    fn cache_key_separates_version_engine_target_kind_and_fields() {
        let base = CacheKeyNamespace {
            pkg_version: b"0.8.12",
            qjs_version: b"0.12.1",
            bc_version: 29,
            os: b"linux",
            arch: b"x86_64",
        };
        let d_base =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Script, "file:///a.js", "1");

        // Package version, QuickJS version, BC_VERSION, OS, ARCH, and kind all partition keys.
        let d_pkg = bytecode_cache_digest_with_namespace(
            &CacheKeyNamespace {
                pkg_version: b"0.8.13",
                ..base
            },
            BytecodeKind::Script,
            "file:///a.js",
            "1",
        );
        let d_qjs = bytecode_cache_digest_with_namespace(
            &CacheKeyNamespace {
                qjs_version: b"0.13.0",
                ..base
            },
            BytecodeKind::Script,
            "file:///a.js",
            "1",
        );
        let d_bc = bytecode_cache_digest_with_namespace(
            &CacheKeyNamespace {
                bc_version: 30,
                ..base
            },
            BytecodeKind::Script,
            "file:///a.js",
            "1",
        );
        let d_os = bytecode_cache_digest_with_namespace(
            &CacheKeyNamespace {
                os: b"macos",
                ..base
            },
            BytecodeKind::Script,
            "file:///a.js",
            "1",
        );
        let d_arch = bytecode_cache_digest_with_namespace(
            &CacheKeyNamespace {
                arch: b"aarch64",
                ..base
            },
            BytecodeKind::Script,
            "file:///a.js",
            "1",
        );
        let d_mod =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Module, "file:///a.js", "1");
        let d_shift_a =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Script, "a", "bc");
        let d_shift_b =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Script, "ab", "c");
        let d_nul_a =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Script, "a\0b", "c");
        let d_nul_b =
            bytecode_cache_digest_with_namespace(&base, BytecodeKind::Script, "a", "b\0c");

        let all = [
            d_base, d_pkg, d_qjs, d_bc, d_os, d_arch, d_mod, d_shift_a, d_shift_b, d_nul_a, d_nul_b,
        ];
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                assert_ne!(all[i], all[j], "collision between variants {i} and {j}");
            }
        }

        let path = join_bytecode_cache_path(
            std::path::Path::new("/cache"),
            29,
            BytecodeKind::Module,
            "file:///a.mjs",
            "export default 1;",
        );
        let file_name = path.file_name().and_then(OsStr::to_str).expect("filename");
        assert_eq!(file_name.len(), 32 + 4);
        assert_eq!(path.extension(), Some(OsStr::new("qbc")));
    }

    #[test]
    fn quickjs_bc_version_and_checksum_bypass_and_tag_checks_work() {
        let runtime = rquickjs::Runtime::new().expect("runtime");
        let context = rquickjs::Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let bc_ver = quickjs_bc_version(&ctx);
            assert_ne!(bc_ver, 0);

            let script_name = std::ffi::CString::new("file:///unit.js").expect("cstr");
            let script_val =
                super::super::compile_global_source_owned(&ctx, "40 + 2".to_owned(), &script_name)
                    .expect("compile script");
            let mut script_bytes =
                serialize_bytecode_function(ctx.as_raw().as_ptr(), script_val).expect("serialize");
            // SAFETY: `script_val` is an owned compiled function value in `ctx`.
            unsafe { rquickjs::qjs::JS_FreeValue(ctx.as_raw().as_ptr(), script_val) };
            assert_eq!(script_bytes[0], bc_ver);

            // Script bytecode must be rejected when deserialized as a module.
            assert!(
                deserialize_bytecode_raw(&ctx, &script_bytes, BytecodeKind::Module)
                    .expect("wrong tag returns Ok(None)")
                    .is_none()
            );

            // Mismatched BC_VERSION must be rejected before JS_ReadObject.
            let mut bad_version = script_bytes.clone();
            bad_version[0] ^= 1;
            assert!(
                deserialize_bytecode_raw(&ctx, &bad_version, BytecodeKind::Script)
                    .expect("version mismatch rejected before JS_ReadObject")
                    .is_none()
            );

            // QuickJS's `UINT32_MAX` checksum escape hatch must be rejected up front.
            script_bytes[1..5].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
            if let Some(last) = script_bytes.last_mut() {
                *last ^= 0x55;
            }
            assert!(
                deserialize_bytecode_raw(&ctx, &script_bytes, BytecodeKind::Script)
                    .expect("bypass header rejected before JS_ReadObject")
                    .is_none()
            );
        });
    }
}
