use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustc_hash::FxHashMap;
use thinpack_engine::OpState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::Mutex as AsyncMutex;

#[cfg(unix)]
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::ChildError;
use crate::spawn::{Exited, Spawned};

const PIPE_CHUNK: usize = 65536;

/// The parent end of an extra piped stdio slot.
#[cfg(unix)]
pub(crate) struct ExtraPipe {
    pub slot: u32,
    pub stream: tokio::net::UnixStream,
}

#[cfg(not(unix))]
pub(crate) struct ExtraPipe;

enum ReadPipe {
    Stdout(ChildStdout),
    Stderr(ChildStderr),
    #[cfg(unix)]
    Socket(OwnedReadHalf),
}

enum WritePipe {
    Stdin(ChildStdin),
    #[cfg(unix)]
    Socket(OwnedWriteHalf),
}

/// One stdio slot. Standard stdin is write-only, stdout/stderr read-only, and extra piped
/// slots are bidirectional Unix-domain streams like Node's extra stdio `Socket`s.
struct Slot {
    read: AsyncMutex<Option<ReadPipe>>,
    write: AsyncMutex<Option<WritePipe>>,
}

impl Slot {
    fn new(read: Option<ReadPipe>, write: Option<WritePipe>) -> Self {
        Self {
            read: AsyncMutex::new(read),
            write: AsyncMutex::new(write),
        }
    }
}

struct Entry {
    child: AsyncMutex<Child>,
    pid: u32,
    slots: FxHashMap<u32, Rc<Slot>>,
    /// Set once `wait` reaped the process. The entry is dropped once this is set and every
    /// readable stdio pipe is drained (see `reap_if_drained`), so a program that spawns per
    /// request does not accumulate a `Child` and its pipe handles for every finished process.
    exited: Cell<bool>,
    /// Signal passed to `kill()` on Windows, where `TerminateProcess` does not
    /// carry a Unix signal in `ExitStatus`.
    #[cfg(windows)]
    kill_signal: Cell<i32>,
}

#[derive(Default)]
pub(crate) struct ChildTable(RefCell<FxHashMap<u32, Rc<Entry>>>);

pub(crate) fn children(state: &OpState) -> &Rc<ChildTable> {
    state.borrow::<Rc<ChildTable>>()
}

static ENTRIES: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

pub(crate) fn register(
    table: &ChildTable,
    mut child: Child,
    extra: Vec<ExtraPipe>,
) -> Result<Spawned, ChildError> {
    let pid = child.id().ok_or_else(|| {
        ChildError::new("ESRCH", "the process exited before it could be registered")
    })?;
    let mut slots = FxHashMap::default();
    if let Some(stdin) = child.stdin.take() {
        slots.insert(0, Rc::new(Slot::new(None, Some(WritePipe::Stdin(stdin)))));
    }
    if let Some(stdout) = child.stdout.take() {
        slots.insert(1, Rc::new(Slot::new(Some(ReadPipe::Stdout(stdout)), None)));
    }
    if let Some(stderr) = child.stderr.take() {
        slots.insert(2, Rc::new(Slot::new(Some(ReadPipe::Stderr(stderr)), None)));
    }
    #[cfg(unix)]
    for ExtraPipe { slot, stream } in extra {
        let (read, write) = stream.into_split();
        slots.insert(
            slot,
            Rc::new(Slot::new(
                Some(ReadPipe::Socket(read)),
                Some(WritePipe::Socket(write)),
            )),
        );
    }
    #[cfg(not(unix))]
    let _ = extra;
    let entry = Entry {
        child: AsyncMutex::new(child),
        pid,
        slots,
        exited: Cell::new(false),
        #[cfg(windows)]
        kill_signal: Cell::new(0),
    };
    let id = ENTRIES.next();
    table.0.borrow_mut().insert(id, Rc::new(entry));
    Ok(Spawned { id, pid })
}

fn entry_of(table: &ChildTable, id: u32) -> Result<Rc<Entry>, ChildError> {
    table
        .0
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(|| ChildError::new("ESRCH", "child process not found"))
}

/// Reads one chunk from a child's readable stdio slot; an empty chunk is end of file.
///
/// # Errors
///
/// Returns `ESRCH` once the entry is reaped and `EIO` when the pipe fails.
pub(crate) async fn read(table: &ChildTable, id: u32, slot: u32) -> Result<Vec<u8>, ChildError> {
    let entry = entry_of(table, id)?;
    let buffer = if let Some(pipe) = entry.slots.get(&slot).cloned() {
        let mut buffer = Vec::with_capacity(PIPE_CHUNK);
        read_pipe(&pipe.read, &mut buffer).await?;
        if buffer.len() < buffer.capacity() / 2 {
            buffer.shrink_to_fit();
        }
        buffer
    } else {
        Vec::new()
    };
    reap_if_drained(table, id, &entry);
    Ok(buffer)
}

async fn read_pipe(
    pipe: &AsyncMutex<Option<ReadPipe>>,
    buffer: &mut Vec<u8>,
) -> Result<(), ChildError> {
    let mut guard = pipe.lock().await;
    let result = match guard.as_mut() {
        Some(pipe) => read_from(pipe, buffer).await,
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

async fn read_from(pipe: &mut ReadPipe, buffer: &mut Vec<u8>) -> std::io::Result<usize> {
    match pipe {
        ReadPipe::Stdout(pipe) => pipe.read_buf(buffer).await,
        ReadPipe::Stderr(pipe) => pipe.read_buf(buffer).await,
        #[cfg(unix)]
        ReadPipe::Socket(pipe) => pipe.read_buf(buffer).await,
    }
}

/// Writes data to a child's writable stdio slot.
///
/// # Errors
///
/// Returns `EPIPE` once the pipe is closed or the write fails.
pub(crate) async fn write(
    table: &ChildTable,
    id: u32,
    slot: u32,
    data: &[u8],
) -> Result<u32, ChildError> {
    let entry = entry_of(table, id)?;
    let Some(pipe) = entry.slots.get(&slot).cloned() else {
        return Err(ChildError::new("EPIPE", "pipe is closed"));
    };
    let mut guard = pipe.write.lock().await;
    let Some(pipe) = guard.as_mut() else {
        return Err(ChildError::new("EPIPE", "pipe is closed"));
    };
    write_to(pipe, data)
        .await
        .map_err(|error| ChildError::io("EPIPE", error))?;
    u32::try_from(data.len())
        .map_err(|_| ChildError::new("E2BIG", "the write is larger than 4 GiB"))
}

async fn write_to(pipe: &mut WritePipe, data: &[u8]) -> std::io::Result<()> {
    match pipe {
        WritePipe::Stdin(pipe) => pipe.write_all(data).await,
        #[cfg(unix)]
        WritePipe::Socket(pipe) => pipe.write_all(data).await,
    }
}

/// Closes the writable side of a stdio slot, giving the child end of file. Closing a pipe
/// whose process already exited is a no-op so stream teardown does not surface a spurious
/// error.
pub(crate) async fn close_write(table: &ChildTable, id: u32, slot: u32) -> Result<(), ChildError> {
    let Ok(entry) = entry_of(table, id) else {
        return Ok(());
    };
    if let Some(pipe) = entry.slots.get(&slot).cloned() {
        pipe.write.lock().await.take();
    }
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
    entry.exited.set(true);
    reap_if_drained(table, id, &entry);
    #[cfg(windows)]
    {
        let signal = entry.kill_signal.get();
        if signal != 0 {
            return Ok(Exited { code: None, signal });
        }
    }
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
    if entry.exited.get() {
        return Err(ChildError::new("ESRCH", "the process has exited"));
    }
    thinpack_core::kill_process(entry.pid.cast_signed(), signal).map_err(ChildError::signal)?;
    #[cfg(windows)]
    if signal != 0 {
        entry.kill_signal.set(signal);
    }
    Ok(())
}

/// Removes the table entry once `wait` has reaped the child and every readable stdio pipe is
/// drained. The JavaScript wrapper always pumps pipes to EOF, so the last event — the final
/// pipe read or the wait — reaps the entry and releases the `Child` and its descriptors.
fn reap_if_drained(table: &ChildTable, id: u32, entry: &Entry) {
    if !entry.exited.get() {
        return;
    }
    for slot in entry.slots.values() {
        let Ok(read) = slot.read.try_lock() else {
            return;
        };
        if read.is_some() {
            return;
        }
    }
    table.0.borrow_mut().remove(&id);
}
