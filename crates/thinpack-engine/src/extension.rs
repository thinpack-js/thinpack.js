use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use rquickjs::{Ctx, Value, qjs};

use crate::error::JsError;
use crate::op_state::OpState;
use crate::source::ExtensionFileSource;
use crate::value::OpValue;

/// Boxed future produced by an async or lazy op.
pub type OpFuture = Pin<Box<dyn Future<Output = OpValue> + 'static>>;

/// Deferred JS value constructor produced when a direct async op resolves.
pub type DirectOpOutput = Box<dyn for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<Value<'js>>>;

/// Boxed future produced by a direct async or lazy op.
pub type DirectOpFuture = Pin<Box<dyn Future<Output = Result<DirectOpOutput, JsError>> + 'static>>;

/// Shared op-state handle passed to state-aware handlers that may retain it asynchronously.
pub type SharedOpState = Rc<RefCell<OpState>>;

pub(crate) type SyncHandler = fn(&[OpValue]) -> OpValue;
pub(crate) type SyncStateHandler = fn(&mut OpState, &[OpValue]) -> OpValue;
pub(crate) type SyncSharedStateHandler = fn(SharedOpState, &[OpValue]) -> OpValue;
pub(crate) type AsyncHandler = fn(Vec<OpValue>) -> OpFuture;
pub(crate) type AsyncStateHandler = fn(&mut OpState, Vec<OpValue>) -> OpFuture;
pub(crate) type AsyncSharedStateHandler = fn(SharedOpState, Vec<OpValue>) -> OpFuture;
pub(crate) type DirectSyncHandler = fn(&Ctx<'_>, &[qjs::JSValue]) -> Result<qjs::JSValue, JsError>;
pub(crate) type DirectSyncStateHandler =
    fn(&Ctx<'_>, &mut OpState, &[qjs::JSValue]) -> Result<qjs::JSValue, JsError>;
pub(crate) type DirectSyncSharedStateHandler =
    fn(&Ctx<'_>, SharedOpState, &[qjs::JSValue]) -> Result<qjs::JSValue, JsError>;
pub(crate) type DirectAsyncHandler =
    fn(&Ctx<'_>, &[qjs::JSValue]) -> Result<DirectOpFuture, JsError>;
pub(crate) type DirectAsyncSharedStateHandler =
    fn(&Ctx<'_>, SharedOpState, &[qjs::JSValue]) -> Result<DirectOpFuture, JsError>;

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
    DirectSync(DirectSyncHandler),
    DirectSyncWithState(DirectSyncStateHandler),
    DirectSyncWithSharedState(DirectSyncSharedStateHandler),
    DirectAsync(DirectAsyncHandler, bool),
    DirectAsyncWithSharedState(DirectAsyncSharedStateHandler, bool),
}

/// Metadata and engine-neutral handler for one registered op.
#[derive(Debug, Clone, Copy)]
pub struct OpDecl {
    name: &'static str,
    mutable_buffer_mask: u64,
    handler: OpHandler,
}

impl OpDecl {
    const fn new(name: &'static str, handler: OpHandler) -> Self {
        Self {
            name,
            mutable_buffer_mask: 0,
            handler,
        }
    }

    /// Declares a synchronous op.
    #[must_use]
    pub const fn sync(name: &'static str, handler: fn(&[OpValue]) -> OpValue) -> Self {
        Self::new(name, OpHandler::Sync(handler))
    }

    /// Declares a synchronous op that receives the runtime's [`OpState`].
    #[must_use]
    pub const fn sync_with_state(name: &'static str, handler: SyncStateHandler) -> Self {
        Self::new(name, OpHandler::SyncWithState(handler))
    }

    /// Declares an async op that is polled eagerly on invocation.
    #[must_use]
    pub const fn async_op(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self::new(name, OpHandler::Async(handler, false))
    }

    /// Declares an async op receiving [`OpState`], which may move resources into its future.
    #[must_use]
    pub const fn async_op_with_state(name: &'static str, handler: AsyncStateHandler) -> Self {
        Self::new(name, OpHandler::AsyncWithState(handler, false))
    }

    /// Declares an async op whose first poll happens on a driver turn.
    #[must_use]
    pub const fn lazy_async(name: &'static str, handler: fn(Vec<OpValue>) -> OpFuture) -> Self {
        Self::new(name, OpHandler::Async(handler, true))
    }

    /// Declares a lazy async op receiving [`OpState`], which may move resources into its future.
    #[must_use]
    pub const fn lazy_async_with_state(name: &'static str, handler: AsyncStateHandler) -> Self {
        Self::new(name, OpHandler::AsyncWithState(handler, true))
    }

    /// Declares a sync op receiving a shared [`OpState`] handle.
    #[must_use]
    pub const fn sync_with_shared_state(
        name: &'static str,
        handler: SyncSharedStateHandler,
    ) -> Self {
        Self::new(name, OpHandler::SyncWithSharedState(handler))
    }

    /// Declares an eager async op receiving a shared [`OpState`] handle.
    #[must_use]
    pub const fn async_op_with_shared_state(
        name: &'static str,
        handler: AsyncSharedStateHandler,
    ) -> Self {
        Self::new(name, OpHandler::AsyncWithSharedState(handler, false))
    }

    /// Declares a lazy async op receiving a shared [`OpState`] handle.
    #[must_use]
    pub const fn lazy_async_with_shared_state(
        name: &'static str,
        handler: AsyncSharedStateHandler,
    ) -> Self {
        Self::new(name, OpHandler::AsyncWithSharedState(handler, true))
    }

    /// Declares a direct synchronous op backed by raw `rquickjs` values.
    #[must_use]
    pub const fn direct_sync(name: &'static str, handler: DirectSyncHandler) -> Self {
        Self::new(name, OpHandler::DirectSync(handler))
    }

    /// Declares a direct synchronous op receiving the runtime's [`OpState`].
    #[must_use]
    pub const fn direct_sync_with_state(
        name: &'static str,
        handler: DirectSyncStateHandler,
    ) -> Self {
        Self::new(name, OpHandler::DirectSyncWithState(handler))
    }

    /// Declares a direct synchronous op receiving a shared [`OpState`] handle.
    #[must_use]
    pub const fn direct_sync_with_shared_state(
        name: &'static str,
        handler: DirectSyncSharedStateHandler,
    ) -> Self {
        Self::new(name, OpHandler::DirectSyncWithSharedState(handler))
    }

    /// Declares a direct async op backed by raw `rquickjs` values.
    #[must_use]
    pub const fn direct_async(name: &'static str, handler: DirectAsyncHandler, lazy: bool) -> Self {
        Self::new(name, OpHandler::DirectAsync(handler, lazy))
    }

    /// Declares a direct async op receiving a shared [`OpState`] handle.
    #[must_use]
    pub const fn direct_async_with_shared_state(
        name: &'static str,
        handler: DirectAsyncSharedStateHandler,
        lazy: bool,
    ) -> Self {
        Self::new(name, OpHandler::DirectAsyncWithSharedState(handler, lazy))
    }

    /// Marks value-argument indices whose arguments cross as [`OpValue::MutableBytes`].
    ///
    /// Bit `i` corresponds to the `i`-th JavaScript value argument in declaration order;
    /// state arguments do not consume a JS argument index. Backends copy the mutated
    /// cell bytes back to the original JavaScript view after a synchronous call. Mutable
    /// buffers are only supported for synchronous ops.
    #[must_use]
    pub const fn with_mutable_buffer_mask(mut self, mask: u64) -> Self {
        self.mutable_buffer_mask = mask;
        self
    }

    /// Returns the bitmask of value-argument indices that expect mutable buffers.
    #[must_use]
    pub const fn mutable_buffer_mask(&self) -> u64 {
        self.mutable_buffer_mask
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
            OpHandler::Sync(_)
            | OpHandler::SyncWithState(_)
            | OpHandler::SyncWithSharedState(_)
            | OpHandler::DirectSync(_)
            | OpHandler::DirectSyncWithState(_)
            | OpHandler::DirectSyncWithSharedState(_) => OpMode::Sync,
            OpHandler::Async(_, false)
            | OpHandler::AsyncWithState(_, false)
            | OpHandler::AsyncWithSharedState(_, false)
            | OpHandler::DirectAsync(_, false)
            | OpHandler::DirectAsyncWithSharedState(_, false) => OpMode::Async,
            OpHandler::Async(_, true)
            | OpHandler::AsyncWithState(_, true)
            | OpHandler::AsyncWithSharedState(_, true)
            | OpHandler::DirectAsync(_, true)
            | OpHandler::DirectAsyncWithSharedState(_, true) => OpMode::Lazy,
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.handler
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
