//! Authenticated parent-to-child startup intent channel and internal environment
//! variable hygiene for packed executables.
//!
//! Packed executables never trust caller-supplied `THINPACK_INTERNAL_*`
//! environment variables to hijack execution. Instead, when a packed process
//! legitimately spawns itself via `node:child_process` (`fork`, `spawn`, or
//! `spawnSync` targeting `process.execPath`), the parent sends a structured
//! [`StartupIntent`] over a kernel-authenticated inherited channel (an
//! `AF_UNIX` `SOCK_STREAM` socketpair on Unix, verified with `SO_PEERCRED` /
//! `LOCAL_PEERPID` and same-executable checks, or an anonymous pipe with
//! parent-image verification on Windows).

use std::io;

use serde::{Deserialize, Serialize};

/// Inherited descriptor/handle number carrying a serialized [`StartupIntent`].
pub const EXEC_FD: &str = "THINPACK_INTERNAL_EXEC_FD";
/// Legacy fork/self-exec variable names unconditionally scrubbed at startup.
pub const FORK_ENTRY: &str = "THINPACK_INTERNAL_FORK_ENTRY";
pub const FORK_ARGV0: &str = "THINPACK_INTERNAL_FORK_ARGV0";
pub const FORK_EXEC_ARGV: &str = "THINPACK_INTERNAL_FORK_EXEC_ARGV";
pub const NODE_QUERY: &str = "THINPACK_INTERNAL_NODE_QUERY";
pub const SELF_EXEC: &str = "THINPACK_INTERNAL_SELF_EXEC";
pub const SELF_SCRIPT: &str = "THINPACK_INTERNAL_SELF_SCRIPT";
/// Host-only internal variables that packed executables must never honor.
pub const WAMR_LIB: &str = "THINPACK_INTERNAL_WAMR_LIB";
pub const CONDITIONS: &str = "THINPACK_INTERNAL_CONDITIONS";
pub const TRACE: &str = "THINPACK_INTERNAL_TRACE";

/// All internal environment variable names scrubbed from packed child environments.
pub const ALL: &[&str] = &[
    EXEC_FD,
    FORK_ENTRY,
    FORK_ARGV0,
    FORK_EXEC_ARGV,
    NODE_QUERY,
    SELF_EXEC,
    SELF_SCRIPT,
    WAMR_LIB,
    CONDITIONS,
    TRACE,
];

/// Prefix for internal runtime environment variables stripped from untrusted input.
pub const INTERNAL_PREFIX: &str = "THINPACK_INTERNAL_";

/// Binary header framing a serialized [`StartupIntent`].
const INTENT_MAGIC: &[u8; 5] = b"TPIN\x01";
/// Upper bound on serialized intent size so parent writes fit inside kernel
/// socket/pipe buffers without blocking and malicious peers cannot exhaust memory.
const MAX_INTENT_BYTES: usize = 64 * 1024;

/// Structured intent passed from a packed parent process to a self-spawned child.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupIntent {
    #[serde(default)]
    pub fork_entry: Option<String>,
    #[serde(default)]
    pub fork_argv0: Option<String>,
    #[serde(default)]
    pub fork_exec_argv: Vec<String>,
    #[serde(default)]
    pub node_query: Option<String>,
    #[serde(default)]
    pub self_script: bool,
    #[serde(default)]
    pub self_exec_depth: u32,
}

impl StartupIntent {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.fork_entry.is_none()
            && self.fork_argv0.is_none()
            && self.fork_exec_argv.is_empty()
            && self.node_query.is_none()
            && !self.self_script
            && self.self_exec_depth == 0
    }

    /// Encodes the intent into a framed byte buffer.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if serialization fails or the
    /// payload exceeds [`MAX_INTENT_BYTES`].
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let json = serde_json::to_vec(self)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let total = INTENT_MAGIC
            .len()
            .checked_add(json.len())
            .filter(|len| *len <= MAX_INTENT_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "startup intent exceeds maximum size",
                )
            })?;
        let mut frame = Vec::with_capacity(total);
        frame.extend_from_slice(INTENT_MAGIC);
        frame.extend_from_slice(&json);
        Ok(frame)
    }

    /// Decodes a framed [`StartupIntent`], returning `None` if malformed.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_INTENT_BYTES {
            return None;
        }
        let body = bytes.strip_prefix(INTENT_MAGIC)?;
        serde_json::from_slice(body).ok()
    }
}

/// Returns `true` when the process is running in a privileged / secure-execution
/// context (setuid, setgid, Linux capabilities with `AT_SECURE`, or BSD `issetugid`).
pub use thinpack_secure_fs::is_secure_execution;

/// Creates a Unix-domain stream socketpair carrying `intent` for a self-spawned
/// child process.
///
/// Returns `(child_fd, parent_stream)`: the caller maps `child_fd` into the
/// child across `exec` and keeps `parent_stream` alive until `spawn` returns.
///
/// # Errors
///
/// Returns an I/O error if encoding fails, creating the socketpair fails, or
/// writing the intent into the kernel socket buffer fails.
#[cfg(unix)]
pub fn create_intent_channel(
    intent: &StartupIntent,
) -> io::Result<(std::os::fd::OwnedFd, std::os::unix::net::UnixStream)> {
    use std::io::Write as _;
    use std::net::Shutdown;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    let frame = intent.encode()?;
    let (mut parent, child) = UnixStream::pair()?;
    parent.write_all(&frame)?;
    parent.shutdown(Shutdown::Write)?;
    Ok((OwnedFd::from(child), parent))
}

/// Verifies and reads a [`StartupIntent`] from an inherited Unix-domain stream
/// socket descriptor passed in [`EXEC_FD`].
///
/// Fails closed (returns `None` without closing unrelated descriptors) if `raw_fd`
/// is out of range, is not an `AF_UNIX` `SOCK_STREAM` socket, does not belong to
/// our parent process with matching effective UID, or our parent is not executing
/// the exact same binary as this process.
#[cfg(unix)]
#[must_use]
pub fn read_intent_from_inherited_fd(raw_fd: i32) -> Option<StartupIntent> {
    use std::io::Read as _;
    use std::os::fd::{FromRawFd as _, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    if !(3..crate::FIRST_VIRTUAL_FD).contains(&raw_fd) {
        return None;
    }
    if !is_unix_stream_socket(raw_fd) {
        return None;
    }
    if !verify_parent_peer(raw_fd) {
        return None;
    }

    // SAFETY: `raw_fd` was verified to be an open inherited AF_UNIX socket from
    // our parent process carrying the startup intent, and we take sole ownership
    // here before any user code runs.
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let stream = UnixStream::from(owned);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut bytes = Vec::new();
    let limit = (MAX_INTENT_BYTES + 1) as u64;
    if stream.take(limit).read_to_end(&mut bytes).is_err() {
        return None;
    }
    StartupIntent::decode(&bytes)
}

#[cfg(unix)]
fn is_unix_stream_socket(fd: libc::c_int) -> bool {
    use std::os::fd::BorrowedFd;

    use rustix::net::{AddressFamily, SocketType, getsockname, sockopt};

    // SAFETY: `fd` is checked for `>= 3` by the caller; `getsockopt`/`getsockname`
    // return `EBADF` safely if `fd` is not open, and `BorrowedFd` does not close it.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    sockopt::socket_type(borrowed).is_ok_and(|ty| ty == SocketType::STREAM)
        && getsockname(borrowed).is_ok_and(|addr| addr.address_family() == AddressFamily::UNIX)
}

#[cfg(target_os = "linux")]
fn verify_parent_peer(fd: libc::c_int) -> bool {
    use std::os::fd::BorrowedFd;
    use std::os::unix::fs::MetadataExt as _;

    use rustix::net::sockopt;
    use rustix::process::{geteuid, getppid};

    // SAFETY: `fd` was just validated as an open `AF_UNIX` stream socket and is
    // borrowed only for this `SO_PEERCRED` query without taking ownership.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let Ok(cred) = sockopt::socket_peercred(borrowed) else {
        return false;
    };
    let Some(ppid) = getppid() else {
        return false;
    };
    let ppid_raw = ppid.as_raw_nonzero().get();
    if ppid_raw <= 1 || cred.pid != ppid || cred.uid != geteuid() {
        return false;
    }

    let Ok(self_meta) = std::fs::metadata("/proc/self/exe") else {
        return false;
    };
    let Ok(parent_meta) = std::fs::metadata(format!("/proc/{ppid_raw}/exe")) else {
        return false;
    };
    self_meta.dev() == parent_meta.dev() && self_meta.ino() == parent_meta.ino()
}

#[cfg(target_os = "macos")]
fn verify_parent_peer(fd: libc::c_int) -> bool {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;

    const SOL_LOCAL: libc::c_int = 0;
    const LOCAL_PEERPID: libc::c_int = 2;

    unsafe extern "C" {
        fn proc_pidpath(
            pid: libc::c_int,
            buffer: *mut libc::c_void,
            buffersize: u32,
        ) -> libc::c_int;
    }

    let mut peer_pid: libc::pid_t = 0;
    let mut len =
        libc::socklen_t::try_from(size_of::<libc::pid_t>()).expect("pid_t size fits socklen_t");
    // SAFETY: `peer_pid` and `len` point to valid writable storage.
    let pid_ok = unsafe {
        libc::getsockopt(
            fd,
            SOL_LOCAL,
            LOCAL_PEERPID,
            (&raw mut peer_pid).cast(),
            &raw mut len,
        )
    };
    if pid_ok != 0 {
        return false;
    }
    let mut peer_euid: libc::uid_t = u32::MAX;
    let mut peer_egid: libc::gid_t = u32::MAX;
    // SAFETY: out pointers point to valid writable locals.
    if unsafe { libc::getpeereid(fd, &raw mut peer_euid, &raw mut peer_egid) } != 0 {
        return false;
    }
    // SAFETY: `getppid` and `geteuid` have no preconditions.
    let (ppid, euid) = unsafe { (libc::getppid(), libc::geteuid()) };
    if peer_pid <= 1 || peer_pid != ppid || peer_euid != euid {
        return false;
    }

    let mut buffer = [0u8; 4096];
    let cap = u32::try_from(buffer.len()).expect("buffer size fits u32");
    // SAFETY: `buffer` has length `cap` and `proc_pidpath` writes at most `cap` bytes.
    let path_len = unsafe { proc_pidpath(ppid, buffer.as_mut_ptr().cast(), cap) };
    let Ok(path_len) = usize::try_from(path_len) else {
        return false;
    };
    if path_len == 0 || path_len > buffer.len() {
        return false;
    }
    let parent_path = std::path::Path::new(OsStr::from_bytes(&buffer[..path_len]));
    let Ok(self_path) = std::env::current_exe() else {
        return false;
    };
    let (Ok(self_meta), Ok(parent_meta)) = (
        std::fs::metadata(&self_path),
        std::fs::metadata(parent_path),
    ) else {
        return false;
    };
    self_meta.dev() == parent_meta.dev() && self_meta.ino() == parent_meta.ino()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn verify_parent_peer(_fd: libc::c_int) -> bool {
    false
}

/// Creates an inheritable anonymous pipe carrying `intent` for a self-spawned
/// child process on Windows.
///
/// # Errors
///
/// Returns an I/O error if encoding, pipe creation, or writing fails.
#[cfg(windows)]
pub fn create_intent_channel(
    intent: &StartupIntent,
) -> io::Result<(std::os::windows::io::OwnedHandle, usize)> {
    use std::os::windows::io::{FromRawHandle as _, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::WriteFile;
    use windows_sys::Win32::System::Pipes::CreatePipe;

    let frame = intent.encode()?;
    let mut read_handle: HANDLE = INVALID_HANDLE_VALUE;
    let mut write_handle: HANDLE = INVALID_HANDLE_VALUE;
    let sa = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
            .expect("SECURITY_ATTRIBUTES size fits u32"),
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: out pointers and `SECURITY_ATTRIBUTES` are valid for `CreatePipe`.
    let created = unsafe {
        CreatePipe(
            &raw mut read_handle,
            &raw mut write_handle,
            &raw const sa,
            0,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreatePipe` returned two freshly owned handles.
    let read_owned = unsafe { OwnedHandle::from_raw_handle(read_handle) };
    // SAFETY: `CreatePipe` returned two freshly owned handles.
    let write_owned = unsafe { OwnedHandle::from_raw_handle(write_handle) };

    // Prevent the child from inheriting the write end so reading hits EOF immediately.
    // SAFETY: `write_handle` is a valid open pipe handle owned by `write_owned`.
    if unsafe { SetHandleInformation(write_handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut written = 0u32;
    let len = u32::try_from(frame.len()).expect("frame fits u32");
    // SAFETY: `write_handle` is valid and `frame` is readable for `len` bytes.
    if unsafe {
        WriteFile(
            write_handle,
            frame.as_ptr(),
            len,
            &raw mut written,
            std::ptr::null_mut(),
        )
    } == 0
        || written != len
    {
        return Err(io::Error::last_os_error());
    }
    drop(write_owned);
    Ok((read_owned, read_handle as usize))
}

/// Verifies and reads a [`StartupIntent`] from an inherited anonymous pipe
/// handle passed in [`EXEC_FD`] on Windows.
#[cfg(windows)]
#[must_use]
pub fn read_intent_from_inherited_handle(raw: usize) -> Option<StartupIntent> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::io::{FromRawHandle as _, OwnedHandle};
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType, ReadFile};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    let handle = raw as HANDLE;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: `GetFileType` queries handle metadata without taking ownership.
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return None;
    }

    // Verify parent process executable matches our own executable path.
    let current_pid = std::process::id();
    // SAFETY: `CreateToolhelp32Snapshot` returns a snapshot handle or `INVALID_HANDLE_VALUE`.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return None;
    }
    // SAFETY: `snapshot` is a valid handle returned by `CreateToolhelp32Snapshot`.
    let _snapshot_guard = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize =
        u32::try_from(size_of::<PROCESSENTRY32W>()).expect("PROCESSENTRY32W size fits u32");
    let mut parent_pid = None;
    // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snapshot, &raw mut entry) } != 0 {
        loop {
            if entry.th32ProcessID == current_pid {
                parent_pid = Some(entry.th32ParentProcessID);
                break;
            }
            // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
            if unsafe { Process32NextW(snapshot, &raw mut entry) } == 0 {
                break;
            }
        }
    }
    let parent_pid = parent_pid.filter(|pid| *pid != 0)?;
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` opens a query handle.
    let parent_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, parent_pid) };
    if parent_proc.is_null() {
        return None;
    }
    // SAFETY: `parent_proc` is a valid handle returned by `OpenProcess`.
    let _parent_guard = unsafe { OwnedHandle::from_raw_handle(parent_proc) };
    let mut buf = vec![0u16; 32768];
    let mut buf_len = u32::try_from(buf.len()).expect("buffer len fits u32");
    // SAFETY: `parent_proc` is valid and `buf` has space for `buf_len` UTF-16 units.
    if unsafe { QueryFullProcessImageNameW(parent_proc, 0, buf.as_mut_ptr(), &raw mut buf_len) }
        == 0
    {
        return None;
    }
    let parent_path = std::path::PathBuf::from(OsString::from_wide(&buf[..buf_len as usize]));
    let self_path = std::env::current_exe().ok()?;
    let (Ok(self_canon), Ok(parent_canon)) = (
        std::fs::canonicalize(self_path),
        std::fs::canonicalize(parent_path),
    ) else {
        return None;
    };
    if self_canon != parent_canon {
        return None;
    }

    // SAFETY: verified pipe handle inherited from our same-binary parent.
    let _read_guard = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut read = 0u32;
        // SAFETY: `handle` is valid and `chunk` is writable for its length.
        let ok = unsafe {
            ReadFile(
                handle,
                chunk.as_mut_ptr(),
                u32::try_from(chunk.len()).expect("chunk fits u32"),
                &raw mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
        if out.len() > MAX_INTENT_BYTES {
            return None;
        }
    }
    StartupIntent::decode(&out)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{ALL, StartupIntent};

    #[test]
    fn all_internal_env_constants_have_no_duplicates() {
        let unique: BTreeSet<&str> = ALL.iter().copied().collect();
        assert_eq!(unique.len(), ALL.len());
    }

    #[test]
    fn startup_intent_encodes_and_decodes_roundtrip() {
        let intent = StartupIntent {
            fork_entry: Some("/__thinpack__/worker.js".to_owned()),
            fork_argv0: Some("worker".to_owned()),
            fork_exec_argv: vec!["--env-file=app.env".to_owned()],
            node_query: None,
            self_script: false,
            self_exec_depth: 1,
        };
        let encoded = intent.encode().expect("encode startup intent");
        assert_eq!(StartupIntent::decode(&encoded), Some(intent));
        assert_eq!(StartupIntent::decode(b"garbage"), None);
    }
}
