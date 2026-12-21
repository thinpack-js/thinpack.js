use std::cell::RefCell;
#[cfg(unix)]
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::{File, Metadata};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::path::Path;
use std::rc::Rc;
#[cfg(windows)]
use std::time::{SystemTime, UNIX_EPOCH};

use thinpack_core::spawn_blocking;
#[cfg(unix)]
use thinpack_core::uv::UV_EINVAL;
use thinpack_core::uv::{UV_EIO, UV_ENOENT};
use thinpack_ops::{JsErrorBox, OpState, op2};

use crate::virtual_mount::{self, VirtualMount};

use super::fd::borrowed;
use super::{errno_error, fs_error, mount, payload_mount};

fn format_stats(fields: [u64; 10], times: [(i64, i64); 4]) -> String {
    let mut encoded = String::with_capacity(160);
    for field in fields {
        write!(encoded, "{field}\0").expect("writing into a String");
    }
    for (index, (seconds, nanos)) in times.into_iter().enumerate() {
        if index != 0 {
            encoded.push('\0');
        }
        write!(encoded, "{seconds}\0{nanos}").expect("writing into a String");
    }
    encoded
}

#[cfg(unix)]
fn encode_stats(metadata: &Metadata) -> String {
    let fields = [
        metadata.dev(),
        u64::from(metadata.mode()),
        metadata.nlink(),
        u64::from(metadata.uid()),
        u64::from(metadata.gid()),
        metadata.rdev(),
        metadata.blksize(),
        metadata.ino(),
        metadata.len(),
        metadata.blocks(),
    ];
    let changed = (metadata.ctime(), metadata.ctime_nsec());
    let times = [
        (metadata.atime(), metadata.atime_nsec()),
        (metadata.mtime(), metadata.mtime_nsec()),
        changed,
        changed,
    ];
    format_stats(fields, times)
}

#[cfg(windows)]
fn encode_stats(metadata: &Metadata) -> String {
    let len = metadata.len();
    let file_type = metadata.file_type();
    let mut mode: u64 = if file_type.is_dir() {
        0o040755
    } else if file_type.is_symlink() {
        0o120777
    } else {
        0o100644
    };
    if metadata.permissions().readonly() {
        mode &= !0o222;
    }
    let (atime, atime_nsec) = unix_time(metadata.accessed());
    let (mtime, mtime_nsec) = unix_time(metadata.modified());
    let (ctime, ctime_nsec) = unix_time(metadata.created());
    // The Windows metadata helpers that expose volume/file ids are unstable;
    // Node's stats tolerate zero for dev/ino and one link.
    let fields = [0, mode, 1, 0, 0, 0, 0, 0, len, len / 512];
    let times = [
        (atime, atime_nsec),
        (mtime, mtime_nsec),
        (ctime, ctime_nsec),
        (ctime, ctime_nsec),
    ];
    format_stats(fields, times)
}

#[cfg(windows)]
fn unix_time(time: io::Result<SystemTime>) -> (i64, i64) {
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or((0, 0), |elapsed| {
            (
                i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
                i64::from(elapsed.subsec_nanos()),
            )
        })
}

fn stat_virtual_fd(state: &OpState, fd: i32) -> Result<String, JsErrorBox> {
    let len = mount(state)
        .and_then(|mount| mount.len(fd))
        .ok_or_else(|| errno_error(UV_EIO))?;
    Ok(virtual_mount::encode_stat(&thinpack_core::VirtualStat {
        len,
        is_file: true,
        is_dir: false,
    }))
}

fn file_stats(file: &File) -> Result<String, JsErrorBox> {
    file.metadata()
        .map(|metadata| encode_stats(&metadata))
        .map_err(fs_error)
}

fn stat_path(path: &str, follow_links: bool) -> Result<String, JsErrorBox> {
    let metadata = if follow_links {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    metadata
        .map(|metadata| encode_stats(&metadata))
        .map_err(fs_error)
}

async fn stat_async(
    state: &Rc<RefCell<OpState>>,
    path: String,
    follow_links: bool,
) -> Result<String, JsErrorBox> {
    {
        let state = state.borrow();
        if let Some(mount) = payload_mount(&state, &path) {
            let stat = mount.stat(&path).ok_or_else(|| errno_error(UV_ENOENT))?;
            return Ok(virtual_mount::encode_stat(&stat));
        }
    }
    spawn_blocking(move || stat_path(&path, follow_links)).await?
}

#[op2]
#[string]
pub(super) fn op_fs_fstat(state: &OpState, fd: i32) -> Result<String, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return stat_virtual_fd(state, fd);
    }
    let file = borrowed(fd)?;
    file_stats(&file)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_fstat_async(
    state: Rc<RefCell<OpState>>,
    fd: i32,
) -> Result<String, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return stat_virtual_fd(&state.borrow(), fd);
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || file_stats(&file)).await?
}

#[op2]
#[string]
pub(super) fn op_fs_stat(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        let stat = mount.stat(path).ok_or_else(|| errno_error(UV_ENOENT))?;
        return Ok(virtual_mount::encode_stat(&stat));
    }
    stat_path(path, true)
}

#[op2]
#[string]
pub(super) fn op_fs_lstat(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        let stat = mount.stat(path).ok_or_else(|| errno_error(UV_ENOENT))?;
        return Ok(virtual_mount::encode_stat(&stat));
    }
    stat_path(path, false)
}

#[op2(async(lazy), fast)]
#[string]
pub(super) async fn op_fs_stat_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    stat_async(&state, path, true).await
}

#[op2(async(lazy), fast)]
#[string]
pub(super) async fn op_fs_lstat_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    stat_async(&state, path, false).await
}

fn virtual_statfs() -> String {
    let mut encoded = String::with_capacity(64);
    for (index, field) in [0, 4096, 4096, 0, 0, 0, 0, 0].into_iter().enumerate() {
        if index != 0 {
            encoded.push('\0');
        }
        write!(encoded, "{field}").expect("writing into a String");
    }
    encoded
}

#[cfg(unix)]
#[op2]
#[string]
pub(super) fn op_fs_statfs(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        mount.stat(path).ok_or_else(|| errno_error(UV_ENOENT))?;
        return Ok(virtual_statfs());
    }
    let path = CString::new(path).map_err(|_| errno_error(UV_EINVAL))?;
    // SAFETY: libc::statvfs is a plain C struct of integers, so all-zero is a valid value.
    let mut filesystem: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `filesystem` is a writable, correctly sized statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut filesystem) } == -1 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    // Linux reports a filesystem magic here; the BSDs, including macOS, have no equivalent.
    // musl's `statvfs` has no `f_type`, and glibc's is a later addition, so the magic comes
    // from `statfs`, which is where Node reads it too (`uv_fs_statfs`).
    #[cfg(target_os = "linux")]
    let type_number = {
        // SAFETY: libc::statfs is a plain C struct of integers, so all-zero is a valid value.
        let mut fs_stats: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` is NUL-terminated and `fs_stats` is a writable, correctly sized statfs.
        if unsafe { libc::statfs(path.as_ptr(), &raw mut fs_stats) } == -1 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        fs_stats.f_type
    };
    #[cfg(not(target_os = "linux"))]
    let type_number = 0;
    let mut encoded = String::with_capacity(96);
    write!(
        encoded,
        "{type_number}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
        filesystem.f_bsize,
        filesystem.f_frsize,
        filesystem.f_blocks,
        filesystem.f_bfree,
        filesystem.f_bavail,
        filesystem.f_files,
        filesystem.f_ffree,
    )
    .expect("writing into a String");
    Ok(encoded)
}

#[cfg(windows)]
#[op2]
#[string]
pub(super) fn op_fs_statfs(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceW;

    if let Some(mount) = payload_mount(state, path) {
        mount.stat(path).ok_or_else(|| errno_error(UV_ENOENT))?;
        return Ok(virtual_statfs());
    }

    // Query the filesystem root with GetDiskFreeSpaceW and retry once because
    // filters can transiently fail (libuv does the same).
    let root = Path::new(path)
        .canonicalize()
        .map_err(fs_error)?
        .ancestors()
        .last()
        .ok_or_else(|| errno_error(UV_ENOENT))?
        .to_path_buf();
    let mut root: Vec<u16> = root.as_os_str().encode_wide().collect();
    root.push(0);
    let mut sectors_per_cluster = 0u32;
    let mut bytes_per_sector = 0u32;
    let mut available_clusters = 0u32;
    let mut total_clusters = 0u32;
    let mut code = 0i32;
    let mut retries = 0;
    while code == 0 && retries < 2 {
        // SAFETY: root is NUL-terminated and every out-pointer is valid.
        code = unsafe {
            GetDiskFreeSpaceW(
                root.as_ptr(),
                &mut sectors_per_cluster,
                &mut bytes_per_sector,
                &mut available_clusters,
                &mut total_clusters,
            )
        };
        retries += 1;
    }
    if code == 0 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    let block_size = u64::from(bytes_per_sector) * u64::from(sectors_per_cluster);
    let zero = 0u8;
    let mut encoded = String::with_capacity(96);
    write!(
        encoded,
        "{zero}\0{block_size}\0{block_size}\0{total_clusters}\0{available_clusters}\0{available_clusters}\0{zero}\0{zero}"
    )
    .expect("writing into a String");
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::format_stats;

    #[test]
    fn format_stats_encodes_eighteen_nul_separated_fields() {
        let encoded = format_stats(
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            [(11, 12), (13, 14), (15, 16), (-17, 18)],
        );
        let fields: Vec<&str> = encoded.split('\0').collect();
        assert_eq!(
            fields,
            [
                "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
                "16", "-17", "18",
            ]
        );
    }
}
