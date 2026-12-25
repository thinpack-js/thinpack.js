mod connection;
mod fd;
mod listener;
mod transport;

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use rustc_hash::FxHashMap;
#[cfg(windows)]
use rustc_hash::FxHashSet;
use thinpack_core::CancelFlag;
use thinpack_core::uv::{UV_EBADF, io_error_to_uv};
use thinpack_ops::{JsErrorBox, OpDecl};
use tokio::sync::oneshot;

pub use connection::{TakeStreamError, TakenStream, take_transport};
pub use transport::{ListenerKind, stream_info};

use connection::Connection;
use listener::Listener;

pub(crate) const OPS: &[OpDecl] = &[
    listener::op_net_listen(),
    listener::op_net_listen_unix(),
    fd::op_net_listen_fd(),
    listener::op_net_accept(),
    listener::op_net_close_listener(),
    listener::op_net_listen_info(),
    connection::op_net_connect(),
    connection::op_net_connect_unix(),
    fd::op_net_from_fd(),
    connection::op_net_cancel_read(),
    connection::op_net_cancel_connect(),
    connection::op_net_read(),
    connection::op_net_try_write(),
    connection::op_net_try_writev(),
    connection::op_net_write(),
    connection::op_net_shutdown(),
    connection::op_net_close(),
    connection::op_net_info(),
    connection::op_net_set_no_delay(),
    connection::op_net_set_keep_alive(),
];

pub(crate) struct NetState {
    next_connection_id: Cell<u32>,
    next_listener_id: Cell<u32>,
    connections: RefCell<FxHashMap<u32, Rc<Connection>>>,
    listeners: RefCell<FxHashMap<u32, Rc<Listener>>>,
    connect_cancels: RefCell<FxHashMap<u32, oneshot::Sender<()>>>,
    #[cfg(windows)]
    shutdown_reads: RefCell<FxHashSet<u32>>,
}

impl Default for NetState {
    fn default() -> Self {
        Self {
            next_connection_id: Cell::new(1),
            next_listener_id: Cell::new(1),
            connections: RefCell::new(FxHashMap::default()),
            listeners: RefCell::new(FxHashMap::default()),
            connect_cancels: RefCell::new(FxHashMap::default()),
            #[cfg(windows)]
            shutdown_reads: RefCell::new(FxHashSet::default()),
        }
    }
}

impl NetState {
    fn next_connection_id(&self) -> u32 {
        let id = self.next_connection_id.get();
        self.next_connection_id.set(id + 1);
        id
    }

    fn next_listener_id(&self) -> u32 {
        let id = self.next_listener_id.get();
        self.next_listener_id.set(id + 1);
        id
    }

    #[cfg(windows)]
    fn take_pipe_eof(&self, id: u32) -> bool {
        self.shutdown_reads.borrow_mut().remove(&id)
    }
}

#[cfg(unix)]
impl Drop for NetState {
    fn drop(&mut self) {
        for listener in self.listeners.get_mut().values() {
            listener.cleanup_unix_socket();
        }
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "`io::Error` is a `map_err` sink: taking a reference would only force a closure at every call site"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    JsErrorBox::new("Error", io_error_to_uv(&error).to_string())
}

fn option_error(error: io::Error) -> JsErrorBox {
    if error.kind() == io::ErrorKind::Unsupported {
        JsErrorBox::coded("ENOTSUP", error)
    } else {
        io_error(error)
    }
}

fn cancelled(detail: &str) -> JsErrorBox {
    JsErrorBox::coded("ECANCELED", detail)
}

fn bad_connection() -> JsErrorBox {
    JsErrorBox::new("Error", UV_EBADF.to_string())
}
