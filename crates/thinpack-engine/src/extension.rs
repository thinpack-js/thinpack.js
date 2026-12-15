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
    Async(AsyncHandler, bool),
    AsyncWithState(AsyncStateHandler, bool),
}

/// Metadata and engine-neutral handler for one registered op.
#[derive(Debug, Clone, Copy)]
pub struct OpDecl(&'static str, pub(crate) OpHandler);

impl OpDecl {
    /// Declares a synchronous op.
    #[must_use]
    pub fn sync(name: &'static str, handler: fn(&[OpValue]) -> OpValue) -> Self {
        Self(name, OpHandler::Sync(handler))
    }

    /// Declares a synchronous op that receives the runtime's [`OpState`].
    #[must_use]
    pub fn sync_with_state(name: &'static str, handler: SyncStateHandler) -> Self {
        Self(name, OpHandler::SyncWithState(handler))
    }

    /// Declares an async op that is polled eagerly on invocation.
    #[must_use]
    pub fn async_op(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self(name, OpHandler::Async(handler, false))
    }

    /// Declares an async op receiving [`OpState`], which may move resources into its future.
    #[must_use]
    pub fn async_op_with_state(name: &'static str, handler: AsyncStateHandler) -> Self {
        Self(name, OpHandler::AsyncWithState(handler, false))
    }

    /// Declares an async op whose first poll happens on a driver turn.
    #[must_use]
    pub fn lazy_async(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self(name, OpHandler::Async(handler, true))
    }

    /// Declares a lazy async op receiving [`OpState`], which may move resources into its future.
    #[must_use]
    pub fn lazy_async_with_state(name: &'static str, handler: AsyncStateHandler) -> Self {
        Self(name, OpHandler::AsyncWithState(handler, true))
    }

    /// Returns the op's JavaScript-visible name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.0
    }

    /// Returns the op's dispatch mode.
    #[must_use]
    pub const fn mode(&self) -> OpMode {
        match self.1 {
            OpHandler::Sync(_) | OpHandler::SyncWithState(_) => OpMode::Sync,
            OpHandler::Async(_, false) | OpHandler::AsyncWithState(_, false) => OpMode::Async,
            OpHandler::Async(_, true) | OpHandler::AsyncWithState(_, true) => OpMode::Lazy,
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.1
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
