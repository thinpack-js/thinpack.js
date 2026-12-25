use std::collections::VecDeque;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

use rustc_hash::FxHashMap;
use serde::Serialize;
use tokio::sync::{Notify, watch};

use crate::Error;

/// Identifier of one end of a worker message channel.
pub type PortId = u32;

/// Identifier of a spawned worker thread.
pub type WorkerId = u32;

enum InboxMessage {
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl InboxMessage {
    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Shared(bytes) => bytes.to_vec(),
        }
    }
}

#[derive(Default)]
struct InboxState {
    messages: VecDeque<InboxMessage>,
    closed: bool,
}

#[derive(Default)]
struct Inbox {
    state: Mutex<InboxState>,
    notify: Notify,
}

impl Inbox {
    fn push(&self, message: InboxMessage) {
        {
            let mut state = self.state.lock().expect("port inbox");
            if state.closed {
                return;
            }
            state.messages.push_back(message);
        }
        self.notify.notify_one();
    }

    fn take(&self) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("port inbox")
            .messages
            .pop_front()
            .map(InboxMessage::into_vec)
    }

    /// Closes the inbox and discards messages that were not yet delivered.
    fn close(&self) {
        {
            let mut state = self.state.lock().expect("port inbox");
            state.closed = true;
            state.messages.clear();
        }
        self.notify.notify_waiters();
    }

    /// Closes the inbox for new sends while keeping messages already queued for delivery.
    fn seal(&self) {
        self.state.lock().expect("port inbox").closed = true;
        self.notify.notify_waiters();
    }

    async fn next(&self) -> Option<Vec<u8>> {
        loop {
            let mut notified = pin!(self.notify.notified());
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().expect("port inbox");
                if let Some(message) = state.messages.pop_front() {
                    return Some(message.into_vec());
                }
                if state.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

struct Port {
    /// Connected peer port id, or `0` when disconnected (`IdCounter` starts at `1`).
    peer: AtomicU32,
    inbox: Inbox,
}

impl Port {
    fn new(peer: Option<PortId>) -> Self {
        Self {
            peer: AtomicU32::new(peer.unwrap_or(0)),
            inbox: Inbox::default(),
        }
    }

    fn peer(&self) -> Option<PortId> {
        let id = self.peer.load(Ordering::Acquire);
        (id != 0).then_some(id)
    }

    fn take_peer(&self) -> Option<PortId> {
        let id = self.peer.swap(0, Ordering::AcqRel);
        (id != 0).then_some(id)
    }

    fn clear_peer(&self) {
        self.peer.store(0, Ordering::Release);
    }
}

fn ports() -> MutexGuard<'static, FxHashMap<PortId, Arc<Port>>> {
    static PORTS: LazyLock<Mutex<FxHashMap<PortId, Arc<Port>>>> = LazyLock::new(Mutex::default);
    PORTS.lock().expect("port table")
}

fn next_port_id() -> PortId {
    static PORTS: crate::IdCounter = crate::IdCounter::new();
    PORTS.next()
}

#[must_use]
pub fn channel() -> (PortId, PortId) {
    let a = next_port_id();
    let b = next_port_id();
    let mut table = ports();
    table.insert(a, Arc::new(Port::new(Some(b))));
    table.insert(b, Arc::new(Port::new(Some(a))));
    (a, b)
}

#[must_use]
pub fn peer(id: PortId) -> Option<PortId> {
    ports().get(&id).and_then(|port| port.peer())
}

fn lookup(id: PortId) -> Option<Arc<Port>> {
    ports().get(&id).cloned()
}

pub fn send(id: PortId, message: Vec<u8>) {
    if let Some(port) = lookup(id) {
        port.inbox.push(InboxMessage::Owned(message));
    }
}

#[must_use]
pub fn try_take(id: PortId) -> Option<Vec<u8>> {
    lookup(id)?.inbox.take()
}

pub async fn wait(id: PortId) -> Option<Vec<u8>> {
    match lookup(id) {
        Some(port) => port.inbox.next().await,
        None => None,
    }
}

/// Closes one end of a port's channel. Messages already queued for the peer
/// stay readable so it can drain them before observing the close, like Node.
pub fn close(id: PortId) {
    let Some(port) = ports().remove(&id) else {
        return;
    };
    port.inbox.close();
    let Some(peer_id) = port.take_peer() else {
        return;
    };
    let Some(peer) = lookup(peer_id) else {
        return;
    };
    peer.clear_peer();
    peer.inbox.seal();
}

/// Closes the sender side after a worker exits, leaving queued messages readable so the
/// receiver delivers messages posted before exit before observing the close.
pub fn finish(id: PortId) {
    let Some(port) = lookup(id) else {
        return;
    };
    port.inbox.seal();
    let Some(peer_id) = port.take_peer() else {
        return;
    };
    let peer = ports().remove(&peer_id);
    if let Some(peer) = peer {
        peer.inbox.close();
    }
}

fn broadcast_channels() -> MutexGuard<'static, FxHashMap<String, Vec<PortId>>> {
    static CHANNELS: LazyLock<Mutex<FxHashMap<String, Vec<PortId>>>> =
        LazyLock::new(Mutex::default);
    CHANNELS.lock().expect("broadcast channel table")
}

/// Opens a broadcast-channel inbox registered under `name` across all worker
/// isolates in the process.
#[must_use]
pub fn broadcast_open(name: &str) -> PortId {
    let id = next_port_id();
    ports().insert(id, Arc::new(Port::new(None)));
    broadcast_channels()
        .entry(name.to_owned())
        .or_default()
        .push(id);
    id
}

/// Delivers a serialized message to every other subscriber of `name`.
pub fn broadcast_post(source: PortId, name: &str, message: &[u8]) {
    let targets: Vec<PortId> = {
        let channels = broadcast_channels();
        let Some(ids) = channels.get(name) else {
            return;
        };
        ids.iter().copied().filter(|&id| id != source).collect()
    };
    if targets.is_empty() {
        return;
    }
    let shared: Arc<[u8]> = Arc::from(message);
    for target in targets {
        if let Some(port) = lookup(target) {
            port.inbox.push(InboxMessage::Shared(Arc::clone(&shared)));
        }
    }
}

/// Removes a broadcast subscriber and closes its pending wait.
pub fn broadcast_close(id: PortId, name: &str) {
    {
        let mut channels = broadcast_channels();
        if let Some(ids) = channels.get_mut(name) {
            if let Some(index) = ids.iter().position(|&candidate| candidate == id) {
                ids.remove(index);
            }
            if ids.is_empty() {
                channels.remove(name);
            }
        }
    }
    close(id);
}

#[derive(Debug)]
pub enum WorkerEntry {
    File(PathBuf),
    Eval(String),
    ModuleEval(String),
    AutoEval(String),
}

#[derive(Debug)]
pub struct WorkerSpec {
    pub entry: WorkerEntry,
    pub argv: Vec<String>,
    pub data: Vec<u8>,
    pub environment_data: Vec<u8>,
    pub env: String,
    pub parent_port: PortId,
    pub parent_peer: PortId,
    pub thread_id: WorkerId,
}

#[derive(Clone, Debug)]
pub struct WorkerContext {
    pub thread_id: WorkerId,
    pub port: PortId,
    pub peer: PortId,
    pub argv: Vec<String>,
    pub data: Vec<u8>,
    pub environment_data: Vec<u8>,
    pub env: String,
}

impl WorkerSpec {
    #[must_use]
    pub fn into_parts(self) -> (WorkerEntry, WorkerContext) {
        let context = WorkerContext {
            thread_id: self.thread_id,
            port: self.parent_port,
            peer: self.parent_peer,
            argv: self.argv,
            data: self.data,
            environment_data: self.environment_data,
            env: self.env,
        };
        (self.entry, context)
    }
}

type Boot = dyn Fn(WorkerSpec) -> Result<(), Error> + Send + Sync + 'static;

static BOOT: OnceLock<Box<Boot>> = OnceLock::new();

/// # Panics
///
/// Panics when a boot function was already installed.
pub fn install_boot(boot: impl Fn(WorkerSpec) -> Result<(), Error> + Send + Sync + 'static) {
    assert!(
        BOOT.set(Box::new(boot)).is_ok(),
        "worker boot is installed twice"
    );
}

struct WorkerState {
    parent_port: PortId,
    outcome: watch::Receiver<Option<Result<(), WorkerError>>>,
}

/// A worker failure, as the parent's `error` event observes it.
#[derive(Clone, Debug, Serialize)]
pub struct WorkerError {
    pub name: String,
    pub message: String,
    pub code: Option<String>,
}

impl WorkerError {
    fn new(error: &Error) -> Self {
        Self {
            name: error.name().unwrap_or_else(|| "Error".to_owned()),
            message: error.to_string(),
            code: error.code(),
        }
    }
}

impl WorkerState {
    const fn new(
        parent_port: PortId,
        outcome: watch::Receiver<Option<Result<(), WorkerError>>>,
    ) -> Self {
        Self {
            parent_port,
            outcome,
        }
    }

    async fn wait(&self) -> Option<Result<(), WorkerError>> {
        let mut rx = self.outcome.clone();
        rx.wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|outcome| outcome.clone())
    }
}

fn workers() -> MutexGuard<'static, FxHashMap<WorkerId, Arc<WorkerState>>> {
    static WORKERS: LazyLock<Mutex<FxHashMap<WorkerId, Arc<WorkerState>>>> =
        LazyLock::new(Mutex::default);
    WORKERS.lock().expect("workers")
}

pub fn next_thread_id() -> WorkerId {
    static THREADS: crate::IdCounter = crate::IdCounter::new();
    THREADS.next()
}

/// # Errors
///
/// Returns an error when worker support is not installed or the thread cannot be
/// started.
pub fn spawn(spec: WorkerSpec) -> Result<WorkerId, Error> {
    let boot = BOOT
        .get()
        .ok_or_else(|| Error::new("worker support is not installed"))?;
    let id = spec.thread_id;
    let (done, outcome) = watch::channel(None);
    let state = Arc::new(WorkerState::new(spec.parent_port, outcome));

    std::thread::Builder::new()
        .name(format!("thinpack-worker-{id}"))
        .spawn(move || {
            let outcome = match boot(spec) {
                Ok(()) => Ok(()),
                Err(error) => Err(WorkerError::new(&error)),
            };
            let _ = done.send(Some(outcome));
        })
        .map_err(|error| Error::new(format!("cannot start worker thread: {error}")))?;

    workers().insert(id, state);
    Ok(id)
}

/// Waits for a worker to finish, returns its outcome, and releases its record.
///
/// Returns `None` when the id is unknown or the worker exited without reporting
/// an outcome.
pub async fn wait_outcome(id: WorkerId) -> Option<Result<(), WorkerError>> {
    let state = workers().get(&id).cloned()?;
    let outcome = state.wait().await;
    workers().remove(&id);
    outcome
}

pub fn terminate(id: WorkerId) {
    let state = workers().get(&id).cloned();
    if let Some(state) = state {
        close(state.parent_port);
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::Arc;

    use tokio::sync::watch;

    use super::{
        WorkerEntry, WorkerError, WorkerSpec, WorkerState, broadcast_close, broadcast_open,
        broadcast_post, channel, close, finish, next_thread_id, peer, send, try_take, wait,
        wait_outcome, workers,
    };

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime")
            .block_on(future)
    }

    #[test]
    fn channel_delivers_messages_and_close_wakes_both_ends() {
        let (a, b) = channel();
        assert_eq!(peer(a), Some(b));
        assert_eq!(peer(b), Some(a));

        send(a, b"first".to_vec());
        send(a, b"second".to_vec());
        assert_eq!(try_take(a), Some(b"first".to_vec()));
        assert_eq!(block_on(wait(a)), Some(b"second".to_vec()));

        let sender = std::thread::spawn(move || {
            send(b, b"async".to_vec());
        });
        assert_eq!(block_on(wait(b)), Some(b"async".to_vec()));
        sender.join().expect("sender thread");

        let closer = std::thread::spawn(move || {
            close(a);
        });
        assert_eq!(block_on(wait(b)), None);
        closer.join().expect("closer thread");

        assert_eq!(peer(a), None);
        assert_eq!(peer(b), None);
        send(a, b"ignored".to_vec());
        assert_eq!(try_take(a), None);
    }

    #[test]
    fn close_preserves_queued_peer_messages_until_drained() {
        let (a, b) = channel();
        send(b, b"queued".to_vec());
        close(a);
        assert_eq!(peer(a), None);
        assert_eq!(peer(b), None);
        assert_eq!(try_take(b), Some(b"queued".to_vec()));
        assert_eq!(try_take(b), None);
        assert_eq!(block_on(wait(b)), None);
        send(b, b"ignored".to_vec());
        assert_eq!(try_take(b), None);
        close(b);
        assert_eq!(peer(b), None);
    }

    #[test]
    fn close_wakes_peer_after_draining_queued_messages() {
        let (a, b) = channel();
        send(b, b"first".to_vec());
        send(b, b"second".to_vec());
        close(a);
        assert_eq!(block_on(wait(b)), Some(b"first".to_vec()));
        assert_eq!(block_on(wait(b)), Some(b"second".to_vec()));
        assert_eq!(block_on(wait(b)), None);
        close(b);
    }

    #[test]
    fn finish_drains_queued_messages_before_closing() {
        let (a, b) = channel();
        send(a, b"queued".to_vec());
        finish(a);
        assert_eq!(peer(b), None);
        assert_eq!(block_on(wait(a)), Some(b"queued".to_vec()));
        assert_eq!(block_on(wait(a)), None);
        send(b, b"ignored".to_vec());
        assert_eq!(try_take(a), None);
        close(a);
        assert_eq!(peer(a), None);
    }

    #[test]
    fn broadcast_channels_deliver_to_peers_and_close_unregisters() {
        let first = broadcast_open("shared");
        let second = broadcast_open("shared");
        let other = broadcast_open("other");
        broadcast_post(first, "shared", b"one");
        assert_eq!(try_take(first), None);
        assert_eq!(try_take(second), Some(b"one".to_vec()));
        assert_eq!(try_take(other), None);

        let reader = second;
        let sender = std::thread::spawn(move || {
            broadcast_post(first, "shared", b"two");
        });
        assert_eq!(block_on(wait(reader)), Some(b"two".to_vec()));
        sender.join().expect("sender thread");

        broadcast_close(second, "shared");
        assert_eq!(block_on(wait(second)), None);
        broadcast_post(first, "shared", b"three");
        assert_eq!(try_take(second), None);
        broadcast_close(first, "shared");
        broadcast_close(other, "other");
    }

    #[test]
    fn worker_spec_context_carries_serialized_state() {
        let spec = WorkerSpec {
            entry: WorkerEntry::ModuleEval("postMessage(1)".to_owned()),
            argv: vec!["[worker eval]".to_owned()],
            data: vec![1, 2],
            environment_data: vec![3, 4],
            env: "{}".to_owned(),
            parent_port: 10,
            parent_peer: 11,
            thread_id: 12,
        };
        let (entry, context) = spec.into_parts();
        assert!(matches!(entry, WorkerEntry::ModuleEval(_)));
        assert_eq!(context.thread_id, 12);
        assert_eq!(context.port, 10);
        assert_eq!(context.peer, 11);
        assert_eq!(context.argv, vec!["[worker eval]"]);
        assert_eq!(context.data, vec![1, 2]);
        assert_eq!(context.environment_data, vec![3, 4]);
        assert_eq!(context.env, "{}");
    }

    #[test]
    fn worker_state_wakes_waiters_and_records_outcome() {
        let (done, outcome) = watch::channel(None);
        let state = Arc::new(WorkerState::new(0, outcome));
        let waiter_a = Arc::clone(&state);
        let waiter_b = Arc::clone(&state);
        let thread_a = std::thread::spawn(move || block_on(waiter_a.wait()));
        let thread_b = std::thread::spawn(move || block_on(waiter_b.wait()));
        let _ = done.send(Some(Ok(())));
        assert!(matches!(thread_a.join().expect("waiter A"), Some(Ok(()))));
        assert!(matches!(thread_b.join().expect("waiter B"), Some(Ok(()))));

        let (done, outcome) = watch::channel(None);
        let id = next_thread_id();
        workers().insert(id, Arc::new(WorkerState::new(0, outcome)));
        let _ = done.send(Some(Err(WorkerError {
            name: "Error".to_owned(),
            message: "boom".to_owned(),
            code: Some("ERR_TEST".to_owned()),
        })));
        let error = block_on(wait_outcome(id))
            .and_then(Result::err)
            .map(|e| e.message);
        assert_eq!(error, Some("boom".to_owned()));
        assert!(!workers().contains_key(&id));
        assert!(block_on(wait_outcome(id)).is_none());

        let (done, outcome) = watch::channel(None);
        let abandoned = WorkerState::new(0, outcome);
        drop(done);
        assert!(block_on(abandoned.wait()).is_none());
    }
}
