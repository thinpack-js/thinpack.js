#[cfg(unix)]
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::{File, Metadata};
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
#[cfg(windows)]
use std::time::{SystemTime, UNIX_EPOCH};

use thinpack_core::VirtualStat;
use thinpack_core::uv::{UV_EINVAL, UV_EIO, UV_ENOENT};
use thinpack_ops::rquickjs::{Ctx, qjs};
use thinpack_ops::{
    DirectOpFuture, FromQjs, JsError, JsErrorBox, OpDecl, OpState, OpValue, SharedOpState, op2,
    qjs_arg,
};

use crate::virtual_mount::VirtualMount;

use super::async_op::{FsOutput, FsStep, lazy_op};
use super::fd::{async_file, borrowed_checked};
use super::{FsPath, errno_error, fs_error, mount, path_from_op_value, payload_mount};

const STAT_FIELD_COUNT: usize = 18;
const STAT_BYTE_LEN: usize = STAT_FIELD_COUNT * 8;
const S_IFREG: u64 = 0o100_000;
const S_IFDIR: u64 = 0o040_000;
const S_IFLNK: u64 = 0o120_000;
const PAYLOAD_DIR_MODE: u64 = 0o755;
const PAYLOAD_EXEC_MODE: u64 = 0o755;
const PAYLOAD_FILE_MODE: u64 = 0o644;
const SYMLINK_MODE: u64 = 0o777;

#[expect(
    clippy::cast_precision_loss,
    reason = "JavaScript Stats stores IEEE-754 f64 values in Float64Array, matching Node's stat binding"
)]
const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "JavaScript Stats stores IEEE-754 f64 timestamps in Float64Array, matching Node's stat binding"
)]
const fn i64_to_f64(value: i64) -> f64 {
    value as f64
}

fn write_u64_slot(buf: &mut [u8; STAT_BYTE_LEN], index: usize, value: u64, bigint: bool) {
    let bytes = if bigint {
        value.to_ne_bytes()
    } else {
        u64_to_f64(value).to_ne_bytes()
    };
    buf[index * 8..index * 8 + 8].copy_from_slice(&bytes);
}

fn write_i64_slot(buf: &mut [u8; STAT_BYTE_LEN], index: usize, value: i64, bigint: bool) {
    let bytes = if bigint {
        value.to_ne_bytes()
    } else {
        i64_to_f64(value).to_ne_bytes()
    };
    buf[index * 8..index * 8 + 8].copy_from_slice(&bytes);
}

struct StatFields {
    ints: [u64; 10],
    times: [(i64, i64); 4],
}

impl StatFields {
    const fn from_virtual(stat: &VirtualStat, executable: bool) -> Self {
        let mode = if stat.is_symlink {
            S_IFLNK | SYMLINK_MODE
        } else if stat.is_dir {
            S_IFDIR | PAYLOAD_DIR_MODE
        } else if executable {
            S_IFREG | PAYLOAD_EXEC_MODE
        } else {
            S_IFREG | PAYLOAD_FILE_MODE
        };
        Self {
            ints: [
                0,
                mode,
                1,
                0,
                0,
                0,
                4096,
                stat.ino,
                stat.len,
                stat.len.div_ceil(512),
            ],
            times: [(0, 0); 4],
        }
    }

    #[cfg(unix)]
    fn from_metadata(metadata: &Metadata) -> Self {
        let changed = (metadata.ctime(), metadata.ctime_nsec());
        Self {
            ints: [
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
            ],
            times: [
                (metadata.atime(), metadata.atime_nsec()),
                (metadata.mtime(), metadata.mtime_nsec()),
                changed,
                changed,
            ],
        }
    }

    #[cfg(windows)]
    fn from_metadata(metadata: &Metadata, file_id: Option<(u64, u64, u64)>) -> Self {
        let len = metadata.len();
        let file_type = metadata.file_type();
        // Match libuv's Windows mode bits (`0o666` for regular files, `0o777`
        // for directories and symlinks, with write bits cleared when readonly).
        let mut mode: u64 = if file_type.is_dir() {
            0o040_777
        } else if file_type.is_symlink() {
            0o120_777
        } else {
            0o100_666
        };
        if metadata.permissions().readonly() {
            mode &= !0o222;
        }
        let (atime, atime_nsec) = unix_time(metadata.accessed());
        let (mtime, mtime_nsec) = unix_time(metadata.modified());
        let (ctime, ctime_nsec) = unix_time(metadata.created());
        let (dev, ino, nlink) = file_id.unwrap_or((0, 0, 1));
        Self {
            ints: [dev, mode, nlink, 0, 0, 0, 0, ino, len, len / 512],
            times: [
                (atime, atime_nsec),
                (mtime, mtime_nsec),
                (ctime, ctime_nsec),
                (ctime, ctime_nsec),
            ],
        }
    }

    fn write_array(&self, target: &mut [u8; STAT_BYTE_LEN], bigint: bool) {
        for (index, field) in self.ints.into_iter().enumerate() {
            write_u64_slot(target, index, field, bigint);
        }
        for (index, (seconds, nanos)) in self.times.into_iter().enumerate() {
            let slot = 10 + index * 2;
            write_i64_slot(target, slot, seconds, bigint);
            write_i64_slot(target, slot + 1, nanos, bigint);
        }
    }

    fn write_into(&self, out: &mut [u8], bigint: bool) -> Result<(), JsErrorBox> {
        let target = out
            .first_chunk_mut::<STAT_BYTE_LEN>()
            .ok_or_else(|| errno_error(UV_EINVAL))?;
        self.write_array(target, bigint);
        Ok(())
    }

    fn to_bytes(&self, bigint: bool) -> Vec<u8> {
        let mut out = [0_u8; STAT_BYTE_LEN];
        self.write_array(&mut out, bigint);
        out.to_vec()
    }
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

fn stat_virtual_fd(state: &OpState, fd: i32) -> Result<StatFields, JsErrorBox> {
    let (stat, executable) = mount(state)
        .and_then(|mount| mount.fd_stat(fd))
        .ok_or_else(|| errno_error(UV_EIO))?;
    Ok(StatFields::from_virtual(&stat, executable))
}

#[cfg(windows)]
fn handle_file_id(file: &File) -> Option<(u64, u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file.as_raw_handle()` is a live OS handle for this call and `info`
    // is a properly aligned writable struct.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
        return None;
    }
    let dev = u64::from(info.dwVolumeSerialNumber);
    let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let nlink = u64::from(info.nNumberOfLinks);
    Some((dev, ino, nlink))
}

#[cfg(windows)]
fn path_file_id(path: &Path, follow_links: bool) -> Option<(u64, u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let flags = if follow_links {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    handle_file_id(&file)
}

fn file_stats(file: &File) -> Result<StatFields, JsErrorBox> {
    let metadata = file.metadata().map_err(fs_error)?;
    #[cfg(windows)]
    {
        Ok(StatFields::from_metadata(&metadata, handle_file_id(file)))
    }
    #[cfg(not(windows))]
    {
        Ok(StatFields::from_metadata(&metadata))
    }
}

fn stat_path(path: &Path, follow_links: bool) -> Result<StatFields, JsErrorBox> {
    let metadata = if follow_links {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    }
    .map_err(fs_error)?;
    if thinpack_core::trace::is_enabled() && metadata.is_file() {
        thinpack_core::trace::record_asset(path);
    }
    #[cfg(windows)]
    {
        Ok(StatFields::from_metadata(
            &metadata,
            path_file_id(path, follow_links),
        ))
    }
    #[cfg(not(windows))]
    {
        Ok(StatFields::from_metadata(&metadata))
    }
}

fn stat_path_sync(
    state: &OpState,
    path: &Path,
    follow_links: bool,
    bigint: bool,
    out: &mut [u8],
) -> Result<(), JsErrorBox> {
    let fields = if let Some((mount, virtual_path)) = payload_mount(state, path) {
        let stat = if follow_links {
            mount.stat(&virtual_path)
        } else {
            mount.lstat(&virtual_path)
        }
        .ok_or_else(|| errno_error(UV_ENOENT))?;
        let executable = stat.is_file && mount.is_executable(&virtual_path);
        StatFields::from_virtual(&stat, executable)
    } else {
        stat_path(path, follow_links)?
    };
    fields.write_into(out, bigint)
}

fn stat_path_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    follow_links: bool,
) -> Result<DirectOpFuture, JsError> {
    let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    let bigint = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    Ok(lazy_op(state, move |state| {
        if let Some((mount, virtual_path)) = payload_mount(state, &path) {
            let stat = if follow_links {
                mount.stat(&virtual_path)
            } else {
                mount.lstat(&virtual_path)
            }
            .ok_or_else(|| errno_error(UV_ENOENT))?;
            let executable = stat.is_file && mount.is_executable(&virtual_path);
            return Ok(FsStep::ready_ok(FsOutput::Bytes(
                StatFields::from_virtual(&stat, executable).to_bytes(bigint),
            )));
        }
        Ok(FsStep::blocking_bytes(move || {
            stat_path(&path, follow_links).map(|fields| fields.to_bytes(bigint))
        }))
    }))
}

#[op2]
pub(super) fn op_fs_fstat(
    state: &OpState,
    fd: i32,
    bigint: bool,
    #[buffer] out: &mut [u8],
) -> Result<(), JsErrorBox> {
    let fields = if VirtualMount::is_virtual_fd(fd) {
        stat_virtual_fd(state, fd)?
    } else {
        let file = borrowed_checked(state, fd)?;
        file_stats(&file)?
    };
    fields.write_into(out, bigint)
}

pub(super) const fn op_fs_fstat_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fstat_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let bigint = bool::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(lazy_op(state, move |state| {
                if VirtualMount::is_virtual_fd(fd) {
                    return Ok(FsStep::ready_ok(FsOutput::Bytes(
                        stat_virtual_fd(state, fd)?.to_bytes(bigint),
                    )));
                }
                let file = async_file(state, fd)?;
                Ok(FsStep::blocking_bytes(move || {
                    file_stats(&file).map(|fields| fields.to_bytes(bigint))
                }))
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_stat(
    state: &OpState,
    path: OpValue,
    bigint: bool,
    #[buffer] out: &mut [u8],
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    stat_path_sync(state, &path, true, bigint, out)
}

#[op2]
pub(super) fn op_fs_lstat(
    state: &OpState,
    path: OpValue,
    bigint: bool,
    #[buffer] out: &mut [u8],
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    stat_path_sync(state, &path, false, bigint, out)
}

pub(super) const fn op_fs_stat_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_stat_async",
        |ctx, state, args| stat_path_async(ctx, state, args, true),
        true,
    )
}

pub(super) const fn op_fs_lstat_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_lstat_async",
        |ctx, state, args| stat_path_async(ctx, state, args, false),
        true,
    )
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
fn statfs_host(path: &Path) -> Result<String, JsErrorBox> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| errno_error(UV_EINVAL))?;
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
fn statfs_host(path: &Path) -> Result<String, JsErrorBox> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceW;

    // Query the filesystem root with GetDiskFreeSpaceW and retry once because
    // filters can transiently fail (libuv does the same).
    let root = path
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

#[op2]
#[string]
pub(super) fn op_fs_statfs(state: &OpState, path: OpValue) -> Result<String, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some((mount, virtual_path)) = payload_mount(state, &path) {
        mount
            .stat(&virtual_path)
            .ok_or_else(|| errno_error(UV_ENOENT))?;
        return Ok(virtual_statfs());
    }
    statfs_host(&path)
}

pub(super) const fn op_fs_statfs_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_statfs_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            Ok(lazy_op(state, move |state| {
                if let Some((mount, virtual_path)) = payload_mount(state, &path) {
                    mount
                        .stat(&virtual_path)
                        .ok_or_else(|| errno_error(UV_ENOENT))?;
                    return Ok(FsStep::ready_ok(FsOutput::String(virtual_statfs())));
                }
                Ok(FsStep::blocking_string(move || statfs_host(&path)))
            }))
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::{STAT_BYTE_LEN, StatFields};

    #[test]
    fn stat_fields_encode_eighteen_float_and_bigint_slots() {
        let fields = StatFields {
            ints: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            times: [(11, 12), (13, 14), (15, 16), (-17, 18)],
        };

        let floats = fields.to_bytes(false);
        assert_eq!(floats.len(), STAT_BYTE_LEN);
        let decoded_floats: Vec<u64> = floats
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&chunk| u64::from_ne_bytes(chunk))
            .collect();
        let expected_floats: [u64; 18] = [
            1.0_f64, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0, -17.0, 18.0,
        ]
        .map(f64::to_bits);
        assert_eq!(decoded_floats, expected_floats);

        let bigints = fields.to_bytes(true);
        assert_eq!(bigints.len(), STAT_BYTE_LEN);
        let decoded_bigints: Vec<i64> = bigints
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&chunk| i64::from_ne_bytes(chunk))
            .collect();
        assert_eq!(
            decoded_bigints,
            [
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, -17, 18,
            ]
        );
    }

    #[test]
    fn stat_fields_reject_short_buffer() {
        let fields = StatFields {
            ints: [0; 10],
            times: [(0, 0); 4],
        };
        let mut short = [0_u8; STAT_BYTE_LEN - 1];
        assert!(fields.write_into(&mut short, false).is_err());
    }

    #[test]
    fn virtual_stat_fields_encode_symlink_file_and_dir_modes_and_ino() {
        use thinpack_core::VirtualStat;

        let link = StatFields::from_virtual(
            &VirtualStat {
                len: 24,
                is_file: false,
                is_dir: false,
                is_symlink: true,
                ino: 42,
            },
            false,
        );
        assert_eq!(link.ints[1], 0o120_777);
        assert_eq!(link.ints[7], 42);
        assert_eq!(link.ints[8], 24);

        let file = StatFields::from_virtual(
            &VirtualStat {
                len: 10,
                is_file: true,
                is_dir: false,
                is_symlink: false,
                ino: 7,
            },
            false,
        );
        assert_eq!(file.ints[1], 0o100_644);
        assert_eq!(file.ints[7], 7);

        let exec_file = StatFields::from_virtual(
            &VirtualStat {
                len: 10,
                is_file: true,
                is_dir: false,
                is_symlink: false,
                ino: 8,
            },
            true,
        );
        assert_eq!(exec_file.ints[1], 0o100_755);
        assert_eq!(exec_file.ints[7], 8);

        let dir = StatFields::from_virtual(
            &VirtualStat {
                len: 0,
                is_file: false,
                is_dir: true,
                is_symlink: false,
                ino: 99,
            },
            false,
        );
        assert_eq!(dir.ints[1], 0o040_755);
        assert_eq!(dir.ints[7], 99);
    }
}
