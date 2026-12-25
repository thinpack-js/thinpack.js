use std::io::{self, Write};

use thinpack_engine::Extension;
use thinpack_ops::op2;

fn write(is_err: bool, bytes: &[u8]) -> io::Result<()> {
    let result = if is_err {
        io::stderr().lock().write_all(bytes)
    } else {
        io::stdout().lock().write_all(bytes)
    };
    // A downstream pipeline (`cli | head`) closing stdout is normal; Node exits
    // quietly instead of reporting a broken pipe as an application error.
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        _ => result,
    }
}

#[op2]
pub(crate) fn op_thinpack_io_write(#[string] text: &str, is_err: bool) -> Result<(), io::Error> {
    write(is_err, text.as_bytes())
}

#[op2]
pub(crate) fn op_thinpack_io_write_bytes(
    #[buffer] bytes: &[u8],
    is_err: bool,
) -> Result<(), io::Error> {
    write(is_err, bytes)
}

#[op2(async(lazy))]
#[buffer]
pub(crate) async fn op_thinpack_io_read_stdin() -> Result<Vec<u8>, io::Error> {
    use tokio::io::AsyncReadExt;
    let mut buffer = Vec::with_capacity(8192);
    tokio::io::stdin().read_buf(&mut buffer).await?;
    if buffer.len() < buffer.capacity() / 2 {
        buffer.shrink_to_fit();
    }
    Ok(buffer)
}

#[cfg(unix)]
fn is_tty(fd: i32) -> bool {
    // SAFETY: `isatty` only inspects the descriptor and reports a bad one through its
    // return value instead of being undefined behaviour.
    unsafe { libc::isatty(fd) == 1 }
}

#[cfg(windows)]
fn is_tty(fd: i32) -> bool {
    use std::io::IsTerminal as _;
    // The standard handles have portable console detection; other CRT descriptors
    // have no portable Rust handle mapping.
    match fd {
        0 => std::io::stdin().is_terminal(),
        1 => std::io::stdout().is_terminal(),
        2 => std::io::stderr().is_terminal(),
        _ => false,
    }
}

#[cfg(not(any(unix, windows)))]
const fn is_tty(_fd: i32) -> bool {
    false
}

#[op2]
pub(crate) fn op_thinpack_io_isatty(#[smi] fd: i32) -> bool {
    is_tty(fd)
}

#[op2]
pub(crate) fn op_thinpack_monotonic_now_ms() -> f64 {
    crate::clock::monotonic_now_ms()
}

#[op2]
#[bigint]
pub(crate) fn op_thinpack_monotonic_now_ns() -> u64 {
    crate::clock::monotonic_now_ns()
}

#[op2]
pub(crate) fn op_thinpack_time_origin_ms() -> f64 {
    crate::clock::time_origin_ms()
}

#[must_use]
pub fn init() -> Extension {
    Extension::new("thinpack_io")
        .op(op_thinpack_io_write())
        .op(op_thinpack_io_write_bytes())
        .op(op_thinpack_io_read_stdin())
        .op(op_thinpack_io_isatty())
        .op(op_thinpack_monotonic_now_ms())
        .op(op_thinpack_monotonic_now_ns())
        .op(op_thinpack_time_origin_ms())
        .op(crate::internal_env::op_thinpack_internal_env())
}
