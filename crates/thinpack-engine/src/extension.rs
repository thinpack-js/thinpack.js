use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use crate::op_state::OpState;
use crate::source::ExtensionFileSource;
use crate::value::OpValue;

/// Boxed future produced by an async or lazy op.
pub type OpFuture = Pin<Box<dyn Future<Output = OpValue> + 'static>>;

/// Shared op-state handle passed to state-aware handlers that may retain it asynchronously.
pub type SharedOpState = Rc<RefCell<OpState>>;

type SyncHandler = fn(&[OpValue]) -> OpValue;
type SyncStateHandler = fn(&mut OpState, &[OpValue]) -> OpValue;
type SyncSharedStateHandler = fn(SharedOpState, &[OpValue]) -> OpValue;
type AsyncHandler = fn(Vec<OpValue>) -> OpFuture;
type AsyncStateHandler = fn(&mut OpState, Vec<OpValue>) -> OpFuture;
type AsyncSharedStateHandler = fn(SharedOpState, Vec<OpValue>) -> OpFuture;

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
    SyncWithSharedState(SyncSharedStateHandler),
    Async(AsyncHandler, bool),
    AsyncWithState(AsyncStateHandler, bool),
    AsyncWithSharedState(AsyncSharedStateHandler, bool),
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

    /// Declares a sync op receiving a shared [`OpState`] handle.
    #[must_use]
    pub fn sync_with_shared_state(name: &'static str, handler: SyncSharedStateHandler) -> Self {
        Self(name, OpHandler::SyncWithSharedState(handler))
    }

    /// Declares an eager async op receiving a shared [`OpState`] handle.
    #[must_use]
    pub fn async_op_with_shared_state(
        name: &'static str,
        handler: AsyncSharedStateHandler,
    ) -> Self {
        Self(name, OpHandler::AsyncWithSharedState(handler, false))
    }

    /// Declares a lazy async op receiving a shared [`OpState`] handle.
    #[must_use]
    pub fn lazy_async_with_shared_state(
        name: &'static str,
        handler: AsyncSharedStateHandler,
    ) -> Self {
        Self(name, OpHandler::AsyncWithSharedState(handler, true))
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
            OpHandler::Sync(_)
            | OpHandler::SyncWithState(_)
            | OpHandler::SyncWithSharedState(_) => OpMode::Sync,
            OpHandler::Async(_, false)
            | OpHandler::AsyncWithState(_, false)
            | OpHandler::AsyncWithSharedState(_, false) => OpMode::Async,
            OpHandler::Async(_, true)
            | OpHandler::AsyncWithState(_, true)
            | OpHandler::AsyncWithSharedState(_, true) => OpMode::Lazy,
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.1
    }
}

/// Initializes host state owned by one runtime for an extension.
pub type OpStateFn = dyn FnOnce(&mut OpState);

/// A named collection of op declarations and embedded JavaScript registered together.
#[derive(Default)]
pub struct Extension {
    /// Extension name.
    pub name: &'static str,
    /// Names of extensions that must be registered before this one.
    pub deps: &'static [&'static str],
    /// Scripts evaluated when the extension is registered.
    pub js_files: Cow<'static, [ExtensionFileSource]>,
    /// Embedded module sources loaded lazily by the module system.
    pub lazy_loaded_js_files: Cow<'static, [ExtensionFileSource]>,
    /// Op declarations exposed by this extension.
    pub ops: Cow<'static, [OpDecl]>,
    /// Host-state initialization executed before the extension's scripts.
    pub op_state_fn: Option<Box<OpStateFn>>,
}

impl fmt::Debug for Extension {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Extension")
            .field("name", &self.name)
            .field("deps", &self.deps)
            .field("js_files", &self.js_files.len())
            .field("lazy_loaded_js_files", &self.lazy_loaded_js_files.len())
            .field("ops", &self.ops.len())
            .field("has_op_state_fn", &self.op_state_fn.is_some())
            .finish()
    }
}

impl Extension {
    /// Creates an empty extension.
    #[must_use]
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }

    /// Adds an op declaration to this extension.
    #[must_use]
    pub fn op(mut self, op: OpDecl) -> Self {
        self.ops.to_mut().push(op);
        self
    }

    /// Adds a startup script evaluated during extension registration.
    #[must_use]
    pub fn js_file(mut self, source: ExtensionFileSource) -> Self {
        self.js_files.to_mut().push(source);
        self
    }

    /// Adds a lazily loaded builtin module source.
    #[must_use]
    pub fn lazy_js_file(mut self, source: ExtensionFileSource) -> Self {
        self.lazy_loaded_js_files.to_mut().push(source);
        self
    }

    /// Attaches host-state initialization for this extension.
    #[must_use]
    pub fn init_state(mut self, init: impl FnOnce(&mut OpState) + 'static) -> Self {
        self.op_state_fn = Some(Box::new(init));
        self
    }

    /// Returns the extension's name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the extension's op declarations in registration order.
    #[must_use]
    pub fn ops(&self) -> &[OpDecl] {
        &self.ops
    }
}
