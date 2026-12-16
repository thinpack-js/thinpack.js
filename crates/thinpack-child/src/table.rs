use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;
use thinpack_engine::OpState;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::Mutex as AsyncMutex;

use crate::ChildError;
use crate::spawn::{Exited, Spawned};

const PIPE_CHUNK: usize = 65536;

/// Which output pipe an op reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

struct Entry {
    child: AsyncMutex<Child>,
    pid: u32,
    stdin: AsyncMutex<Option<ChildStdin>>,
    stdout: AsyncMutex<Option<ChildStdout>>,
    stderr: AsyncMutex<Option<ChildStderr>>,
    /// Set once `wait` reaped the process. The entry is dropped once this is set and both
    /// output pipes are drained (see `reap_if_drained`), so a program that spawns per request
    /// does not accumulate a `Child` and its pipe handles for every finished process.
    exited: AtomicBool,
}

#[derive(Default)]
pub(crate) struct ChildTable(Mutex<FxHashMap<u32, Arc<Entry>>>);

pub(crate) fn children(state: &OpState) -> &Arc<ChildTable> {
    state.borrow::<Arc<ChildTable>>()
}

static ENTRIES: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

pub(crate) fn register(table: &ChildTable, child: Child) -> Result<Spawned, ChildError> {
    let pid = child.id().ok_or_else(|| {
        ChildError::new("ESRCH", "the process exited before it could be registered")
    })?;
    let mut child = child;
    let entry = Entry {
        stdin: AsyncMutex::new(child.stdin.take()),
        stdout: AsyncMutex::new(child.stdout.take()),
        stderr: AsyncMutex::new(child.stderr.take()),
        child: AsyncMutex::new(child),
        pid,
        exited: AtomicBool::new(false),
    };
    let id = ENTRIES.next();
    table
        .0
        .lock()
        .expect("child table")
        .insert(id, Arc::new(entry));
    Ok(Spawned { id, pid })
}

fn entry_of(table: &ChildTable, id: u32) -> Result<Arc<Entry>, ChildError> {
    table
        .0
        .lock()
        .expect("child table")
        .get(&id)
        .map(Arc::clone)
        .ok_or_else(|| ChildError::new("ESRCH", "child process not found"))
}

/// Reads one chunk from the child's stdout or stderr; an empty chunk is end of file.
///
/// # Errors
///
/// Returns `ESRCH` once the entry is reaped and `EIO` when the pipe fails.
pub(crate) async fn read(
    table: &ChildTable,
    id: u32,
    stream: Stream,
) -> Result<Vec<u8>, ChildError> {
    let entry = entry_of(table, id)?;
    let mut buffer = Vec::with_capacity(PIPE_CHUNK);
    match stream {
        Stream::Stdout => read_pipe(&entry.stdout, &mut buffer).await?,
        Stream::Stderr => read_pipe(&entry.stderr, &mut buffer).await?,
    }
    reap_if_drained(table, id, &entry);
    Ok(buffer)
}

async fn read_pipe<T: AsyncRead + Unpin>(
    pipe: &AsyncMutex<Option<T>>,
    buffer: &mut Vec<u8>,
) -> Result<(), ChildError> {
    let mut guard = pipe.lock().await;
    let result = match guard.as_mut() {
        Some(pipe) => pipe.read_buf(buffer).await,
        None => Ok(0),
    };
    // EOF and a failed read both mean the pipe can never produce more data, so dropping it
    // here advances the entry toward being reaped (see `reap_if_drained`).
    if matches!(result, Ok(0) | Err(_)) {
        guard.take();
    }
    result
        .map(|_| ())
        .map_err(|error| ChildError::io("EIO", error))
}

/// Writes data to the child's stdin.
///
/// # Errors
///
/// Returns `EPIPE` once stdin is closed or the pipe fails.
pub(crate) async fn write(table: &ChildTable, id: u32, data: &[u8]) -> Result<u32, ChildError> {
    let entry = entry_of(table, id)?;
    let mut pipe = entry.stdin.lock().await;
    let Some(stdin) = pipe.as_mut() else {
        return Err(ChildError::new("EPIPE", "stdin is closed"));
    };
    stdin
        .write_all(data)
        .await
        .map_err(|error| ChildError::io("EPIPE", error))?;
    u32::try_from(data.len())
        .map_err(|_| ChildError::new("E2BIG", "the write is larger than 4 GiB"))
}

/// Closes the child's stdin, which gives it end of file.
///
/// # Errors
///
/// Returns `ESRCH` once the entry is reaped.
pub(crate) async fn close_stdin(table: &ChildTable, id: u32) -> Result<(), ChildError> {
    entry_of(table, id)?.stdin.lock().await.take();
    Ok(())
}

/// Waits for the child and reaps its table entry once the output pipes are drained.
///
/// # Errors
///
/// Returns `ESRCH` for an unknown entry and `ECHILD` when the wait itself fails.
pub(crate) async fn wait(table: &ChildTable, id: u32) -> Result<Exited, ChildError> {
    let entry = entry_of(table, id)?;
    let status = entry
        .child
        .lock()
        .await
        .wait()
        .await
        .map_err(|error| ChildError::io("ECHILD", error))?;
    entry.exited.store(true, Ordering::Release);
    reap_if_drained(table, id, &entry);
    Ok(Exited::new(status))
}

/// Signals the child.
///
/// # Errors
///
/// Returns `ESRCH` once the process is gone, `EPERM` when the signal is not permitted, and
/// `EIO` for any other OS failure.
pub(crate) fn kill(state: &OpState, id: u32, signal: i32) -> Result<(), ChildError> {
    kill_in_table(children(state), id, signal)
}

pub(crate) fn kill_in_table(table: &ChildTable, id: u32, signal: i32) -> Result<(), ChildError> {
    let entry = entry_of(table, id)?;
    // A process that was reaped, or one whose `wait` has already returned, is gone: report
    // the same `ESRCH` a vanished entry does, which both surfaces turn into `kill()`
    // returning false.
    if entry.exited.load(Ordering::Acquire) {
        return Err(ChildError::new("ESRCH", "the process has exited"));
    }
    thinpack_core::kill_process(entry.pid.cast_signed(), signal).map_err(ChildError::signal)
}

/// Removes the table entry once `wait` has reaped the child and both output pipes are
/// drained. The JavaScript wrapper always pumps both pipes to EOF, so the last event — the
/// final pipe read or the wait — reaps the entry and releases the `Child` and its
/// descriptors.
fn reap_if_drained(table: &ChildTable, id: u32, entry: &Entry) {
    if !entry.exited.load(Ordering::Acquire) {
        return;
    }
    let Ok(stdout) = entry.stdout.try_lock() else {
        return;
    };
    if stdout.is_some() {
        return;
    }
    let Ok(stderr) = entry.stderr.try_lock() else {
        return;
    };
    if stderr.is_some() {
        return;
    }
    table.0.lock().expect("child table").remove(&id);
}
