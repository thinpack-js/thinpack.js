use std::future::Future;
use std::pin::Pin;

use crate::op_state::OpState;
use crate::value::OpValue;

/// Boxed future produced by an async or lazy op.
pub type OpFuture = Pin<Box<dyn Future<Output = OpValue> + 'static>>;

type SyncHandler = fn(&[OpValue]) -> OpValue;
type SyncStateHandler = fn(&mut OpState, &[OpValue]) -> OpValue;
type AsyncHandler = fn(Vec<OpValue>) -> OpFuture;
type AsyncStateHandler = fn(&mut OpState, Vec<OpValue>) -> OpFuture;

/// How an op is dispatched by the runtime core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpMode {
    /// Runs synchronously and returns a value directly to the caller.
    Sync,
    /// Starts a future and eagerly polls it once before scheduling it.
    Async,
    /// Starts a future but always leaves its first poll to the event loop.
    Lazy,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum OpHandler {
    Sync(SyncHandler),
    SyncWithState(SyncStateHandler),
    Async { call: AsyncHandler, lazy: bool },
    AsyncWithState { call: AsyncStateHandler, lazy: bool },
}

/// Metadata and engine-neutral handler for one registered op.
#[derive(Debug, Clone, Copy)]
pub struct OpDecl {
    name: &'static str,
    handler: OpHandler,
}

impl OpDecl {
    /// Declares a synchronous op.
    #[must_use]
    pub fn sync(name: &'static str, handler: fn(&[OpValue]) -> OpValue) -> Self {
        Self {
            name,
            handler: OpHandler::Sync(handler),
        }
    }

    /// Declares a synchronous op that receives the runtime's [`OpState`].
    #[must_use]
    pub fn sync_with_state(
        name: &'static str,
        handler: fn(&mut OpState, &[OpValue]) -> OpValue,
    ) -> Self {
        Self {
            name,
            handler: OpHandler::SyncWithState(handler),
        }
    }

    /// Declares an async op that is polled eagerly on invocation.
    #[must_use]
    pub fn async_op(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self {
            name,
            handler: OpHandler::Async {
                call: handler,
                lazy: false,
            },
        }
    }

    /// Declares an async op that receives the runtime's [`OpState`] when started.
    ///
    /// The handler runs while dispatch holds the op state borrow; it can move resources
    /// out of the state into the returned `'static` future, which is polled only after
    /// the borrow is released.
    #[must_use]
    pub fn async_op_with_state(
        name: &'static str,
        handler: fn(&mut OpState, Vec<OpValue>) -> OpFuture,
    ) -> Self {
        Self {
            name,
            handler: OpHandler::AsyncWithState {
                call: handler,
                lazy: false,
            },
        }
    }

    /// Declares an async op whose first poll happens on a driver turn.
    #[must_use]
    pub fn lazy_async(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self {
            name,
            handler: OpHandler::Async {
                call: handler,
                lazy: true,
            },
        }
    }

    /// Declares a lazy async op that receives the runtime's [`OpState`] when started.
    ///
    /// The handler runs while dispatch holds the op state borrow; it can move resources
    /// out of the state into the returned `'static` future, which is polled only after
    /// the borrow is released.
    #[must_use]
    pub fn lazy_async_with_state(
        name: &'static str,
        handler: fn(&mut OpState, Vec<OpValue>) -> OpFuture,
    ) -> Self {
        Self {
            name,
            handler: OpHandler::AsyncWithState {
                call: handler,
                lazy: true,
            },
        }
    }

    /// Returns the op's JavaScript-visible name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the op's dispatch mode.
    #[must_use]
    pub const fn mode(&self) -> OpMode {
        match self.handler {
            OpHandler::Sync(_) | OpHandler::SyncWithState(_) => OpMode::Sync,
            OpHandler::Async { lazy: false, .. }
            | OpHandler::AsyncWithState { lazy: false, .. } => OpMode::Async,
            OpHandler::Async { lazy: true, .. } | OpHandler::AsyncWithState { lazy: true, .. } => {
                OpMode::Lazy
            }
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.handler
    }
}

/// A named collection of op declarations registered together.
#[derive(Debug, Clone)]
pub struct Extension {
    name: String,
    ops: Vec<OpDecl>,
}

impl Extension {
    /// Creates an empty extension.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ops: Vec::new(),
        }
    }

    /// Adds an op declaration to this extension.
    #[must_use]
    pub fn op(mut self, op: OpDecl) -> Self {
        self.ops.push(op);
        self
    }

    /// Returns the extension's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the extension's op declarations in registration order.
    #[must_use]
    pub fn ops(&self) -> &[OpDecl] {
        &self.ops
    }

    pub(crate) fn into_ops(self) -> Vec<OpDecl> {
        self.ops
    }
}
