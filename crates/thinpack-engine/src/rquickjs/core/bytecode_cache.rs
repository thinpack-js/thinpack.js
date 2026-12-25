//! On-disk and VM bytecode cache helpers for compiled `QuickJS` scripts.

use std::ffi::c_int;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{PoisonError, RwLock};

use rquickjs::{Ctx, qjs};
#[cfg(unix)]
use thinpack_secure_fs::effective_uid;
use thinpack_secure_fs::prepare_private_directory;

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
}

impl BytecodeCacheState {
    const fn new() -> Self {
        Self {
            override_dir: None,
            resolved_env: None,
        }
    }
}

static BYTECODE_CACHE_STATE: RwLock<BytecodeCacheState> = RwLock::new(BytecodeCacheState::new());

/// Configures the directory used to cache compiled script bytecode (`.qbc`).
///
/// Pass `None` to clear an explicitly configured directory and fall back to the
/// `THINPACK_BC_CACHE_DIR` environment variable if set. Setting
/// `THINPACK_NO_BC_CACHE` disables bytecode caching regardless of this setting.
pub fn set_bytecode_cache_dir(dir: Option<PathBuf>) {
    let mut guard = BYTECODE_CACHE_STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    guard.override_dir = dir;
    guard.resolved_env = None;
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0100_0000_01b3;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

pub(super) fn bytecode_cache_hash(specifier: &str, source: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    let hash = fnv1a_update(OFFSET_BASIS, &[1]);
    let hash = fnv1a_update(hash, specifier.as_bytes());
    let hash = fnv1a_update(hash, &[0]);
    fnv1a_update(hash, source.as_bytes())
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

fn join_bytecode_cache_path(directory: &Path, specifier: &str, source: &str) -> PathBuf {
    directory.join(format!(
        "{:016x}.qbc",
        bytecode_cache_hash(specifier, source)
    ))
}

pub(super) fn is_env_flag_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    let Some(text) = raw.to_str() else {
        return true;
    };
    let trimmed = text.trim();
    !(trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("off"))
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

pub(super) fn bytecode_cache_path(specifier: &str, source: &str) -> Option<PathBuf> {
    if !is_cacheable_script_specifier(specifier) {
        return None;
    }
    let resolve_cached = |guard: &BytecodeCacheState| -> Option<Option<PathBuf>> {
        let env = guard.resolved_env.as_ref()?;
        Some(match env {
            EnvBytecodeCache::Disabled => None,
            EnvBytecodeCache::Dir(dir) => {
                let target = guard.override_dir.as_deref().unwrap_or(dir);
                Some(join_bytecode_cache_path(target, specifier, source))
            }
            EnvBytecodeCache::Unset => guard
                .override_dir
                .as_deref()
                .map(|dir| join_bytecode_cache_path(dir, specifier, source)),
        })
    };
    {
        let guard = BYTECODE_CACHE_STATE
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(resolved) = resolve_cached(&guard) {
            return resolved;
        }
    }
    let mut guard = BYTECODE_CACHE_STATE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(resolved) = resolve_cached(&guard) {
        return resolved;
    }
    let env = if is_env_flag_enabled(std::env::var_os("THINPACK_NO_BC_CACHE").as_deref()) {
        EnvBytecodeCache::Disabled
    } else if guard.override_dir.is_some() {
        EnvBytecodeCache::Unset
    } else if let Some(dir) = std::env::var_os("THINPACK_BC_CACHE_DIR").filter(|v| !v.is_empty()) {
        EnvBytecodeCache::Dir(PathBuf::from(dir))
    } else {
        EnvBytecodeCache::Unset
    };
    let result = match &env {
        EnvBytecodeCache::Disabled => None,
        EnvBytecodeCache::Dir(dir) => Some(join_bytecode_cache_path(dir, specifier, source)),
        EnvBytecodeCache::Unset => guard
            .override_dir
            .as_deref()
            .map(|dir| join_bytecode_cache_path(dir, specifier, source)),
    };
    guard.resolved_env = Some(env);
    result
}

pub(super) fn deserialize_bytecode_function(ctx: &Ctx<'_>, bytes: &[u8]) -> Option<qjs::JSValue> {
    if bytes.is_empty() {
        return None;
    }
    let flags = c_int::try_from(qjs::JS_READ_OBJ_BYTECODE).ok()?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context and `bytes` stays alive for the call;
    // `JS_ReadObject` copies and decodes the serialized bytecode before returning.
    let value = unsafe {
        qjs::JS_ReadObject(
            ctx_ptr,
            bytes.as_ptr(),
            u64::try_from(bytes.len()).ok()?,
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    if tag != qjs::JS_TAG_FUNCTION_BYTECODE {
        // SAFETY: the value is owned and not an exception; release it before falling
        // back to compiling the source.
        unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
        return None;
    }
    Some(value)
}

pub(super) fn serialize_bytecode_function(
    ctx_ptr: *mut qjs::JSContext,
    compiled: qjs::JSValue,
) -> Option<Vec<u8>> {
    let flags = c_int::try_from(qjs::JS_WRITE_OBJ_BYTECODE).ok()?;
    let mut size = 0_u64;
    // SAFETY: `ctx_ptr` is the live context and `compiled` is a valid compiled function;
    // `JS_WriteObject` returns a `js_malloc`-owned buffer that is copied and freed below.
    let data = unsafe { qjs::JS_WriteObject(ctx_ptr, &raw mut size, compiled, flags) };
    if data.is_null() {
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

pub(super) fn read_cached_bytecode(ctx: &Ctx<'_>, path: &Path) -> Option<qjs::JSValue> {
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
    file.take(MAX_CACHED_BYTECODE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || u64::try_from(bytes.len()).ok()? > MAX_CACHED_BYTECODE_BYTES {
        return None;
    }
    deserialize_bytecode_function(ctx, &bytes)
}

pub(super) fn write_cached_bytecode(
    ctx_ptr: *mut qjs::JSContext,
    path: &Path,
    compiled: qjs::JSValue,
) {
    let Some(bytes) = serialize_bytecode_function(ctx_ptr, compiled) else {
        return;
    };
    let Some(directory) = path.parent() else {
        return;
    };
    if prepare_private_directory(directory, true).is_err() {
        return;
    }
    let _ = write_private_cache_file(directory, path, &bytes);
}

#[cfg(unix)]
fn write_private_cache_file_contents(
    file: &mut std::fs::File,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private_cache_file_contents(
    file: &mut std::fs::File,
    bytes: &[u8],
) -> std::io::Result<()> {
    file.write_all(bytes)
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
        let result = write_private_cache_file_contents(&mut file, bytes);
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

    use super::is_env_flag_enabled;

    #[test]
    fn parses_no_bc_cache_env_flag_as_boolean() {
        assert!(!is_env_flag_enabled(None));
        for falsy in [
            "", "   ", "0", " 0 ", "false", " false ", "FALSE", "False", "no", "NO", "off", "OFF",
        ] {
            assert!(
                !is_env_flag_enabled(Some(OsStr::new(falsy))),
                "{falsy:?} must not disable bytecode cache"
            );
        }
        for truthy in ["1", " 1 ", "true", "TRUE", "True", "yes", "on", "custom"] {
            assert!(
                is_env_flag_enabled(Some(OsStr::new(truthy))),
                "{truthy:?} must disable bytecode cache"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            assert!(is_env_flag_enabled(Some(OsStr::from_bytes(b"\xff"))));
        }
    }
}
