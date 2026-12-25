//! On-disk and VM bytecode cache helpers for compiled `QuickJS` scripts.

use std::ffi::{OsStr, c_int};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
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

static CACHE_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    env: &EnvBytecodeCache,
    override_dir: Option<&Path>,
    specifier: &str,
    source: &str,
) -> Option<PathBuf> {
    let dir = match env {
        EnvBytecodeCache::Disabled => return None,
        EnvBytecodeCache::Dir(dir) => override_dir.or(Some(dir.as_path())),
        EnvBytecodeCache::Unset => override_dir,
    };
    dir.map(|d| join_bytecode_cache_path(d, specifier, source))
}

pub(super) fn bytecode_cache_path(specifier: &str, source: &str) -> Option<PathBuf> {
    if !is_cacheable_script_specifier(specifier) {
        return None;
    }
    {
        let guard = read_state();
        if let Some(env) = guard.resolved_env.as_ref() {
            return resolve_env_path(env, guard.override_dir.as_deref(), specifier, source);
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
        guard.resolved_env.as_ref()?,
        guard.override_dir.as_deref(),
        specifier,
        source,
    )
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
    (&file)
        .take(MAX_CACHED_BYTECODE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || u64::try_from(bytes.len()).ok()? > MAX_CACHED_BYTECODE_BYTES {
        return None;
    }
    let value = deserialize_bytecode_function(ctx, &bytes)?;
    // Refresh mtime lazily (at most once per hour) so hot entries stay warm under LRU eviction.
    let now = SystemTime::now();
    if metadata
        .modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .is_some_and(|age| age >= MTIME_REFRESH_INTERVAL)
    {
        refresh_cached_mtime(&file, path, now);
    }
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

pub(super) fn write_cached_bytecode(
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
        BYTES_PER_MIB, DEFAULT_MAX_CACHE_BYTES, is_env_flag_enabled, parse_max_cache_bytes,
        prune_bytecode_cache, random_suffix, sort_cache_entries,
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
}
