//! `QuickJS` promise hook controller and JavaScript registration helpers.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use rquickjs::function::Opt;
use rquickjs::{Ctx, Exception, Function, Persistent, Value, qjs};

use super::super::modules::ModuleStore;

#[derive(Default)]
pub(crate) struct PromiseHooksState {
    init: Option<Persistent<Function<'static>>>,
    before: Option<Persistent<Function<'static>>>,
    after: Option<Persistent<Function<'static>>>,
    resolve: Option<Persistent<Function<'static>>>,
    flush: Option<Persistent<Function<'static>>>,
}

impl PromiseHooksState {
    pub(crate) fn clear(&mut self) {
        self.init = None;
        self.before = None;
        self.after = None;
        self.resolve = None;
        self.flush = None;
    }
}

struct PromiseHookData {
    rt: *mut qjs::JSRuntime,
    modules: Rc<RefCell<ModuleStore>>,
    has_pending_modules: Rc<Cell<bool>>,
    state: Rc<RefCell<PromiseHooksState>>,
    user_hooks_active: Rc<Cell<bool>>,
    attached: Cell<bool>,
    sync_await_bracket_open: Cell<bool>,
}

impl PromiseHookData {
    fn sync(&self) {
        let should_attach = self.user_hooks_active.get() || self.has_pending_modules.get();
        if should_attach == self.attached.get() {
            return;
        }
        self.attached.set(should_attach);
        if should_attach {
            let opaque = std::ptr::from_ref(self).cast_mut().cast::<c_void>();
            // SAFETY: `self.rt` stays live until `RQuickJsRuntime::drop` calls
            // `detach()`, and `self` lives at a stable heap address in the `Rc`
            // owned by `RQuickJsRuntime`.
            unsafe {
                qjs::JS_SetPromiseHook(self.rt, Some(raw_promise_hook), opaque);
            }
        } else {
            // SAFETY: `self.rt` stays live until `RQuickJsRuntime::drop` finishes.
            unsafe {
                qjs::JS_SetPromiseHook(self.rt, None, std::ptr::null_mut());
            }
        }
    }

    fn detach(&self) {
        self.sync_await_bracket_open.set(false);
        if !self.attached.replace(false) {
            return;
        }
        // SAFETY: `self.rt` is still live when `detach()` is invoked.
        unsafe {
            qjs::JS_SetPromiseHook(self.rt, None, std::ptr::null_mut());
        }
    }
}

pub(crate) struct PromiseHookController {
    data: Rc<PromiseHookData>,
}

impl PromiseHookController {
    pub(crate) fn new(
        rt: *mut qjs::JSRuntime,
        modules: Rc<RefCell<ModuleStore>>,
        state: Rc<RefCell<PromiseHooksState>>,
        user_hooks_active: Rc<Cell<bool>>,
    ) -> Self {
        let has_pending_modules = modules.borrow().has_pending_promises_flag();
        Self {
            data: Rc::new(PromiseHookData {
                rt,
                modules,
                has_pending_modules,
                state,
                user_hooks_active,
                attached: Cell::new(false),
                sync_await_bracket_open: Cell::new(false),
            }),
        }
    }

    pub(crate) fn downgrade(&self) -> WeakPromiseHookController {
        WeakPromiseHookController {
            data: Rc::downgrade(&self.data),
        }
    }

    pub(crate) fn detach(&self) {
        self.data.detach();
    }

    /// Flushes any open synchronous-`await` async-context bracket enqueued by
    /// the JS `resolve` promise hook. Single `Cell<bool>` read on the hot path.
    pub(crate) fn flush_sync_await_bracket(&self, ctx: &Ctx<'_>) {
        if !self.data.sync_await_bracket_open.replace(false) {
            return;
        }
        let persistent = self
            .data
            .state
            .try_borrow()
            .ok()
            .and_then(|hooks| hooks.flush.clone());
        let Some(persistent) = persistent else {
            return;
        };
        let Ok(function) = persistent.restore(ctx) else {
            return;
        };
        if matches!(function.call::<_, ()>(()), Err(rquickjs::Error::Exception)) {
            let _ = ctx.catch();
        }
    }
}

#[derive(Clone)]
pub(crate) struct WeakPromiseHookController {
    data: Weak<PromiseHookData>,
}

impl WeakPromiseHookController {
    pub(crate) fn sync(&self) {
        if let Some(data) = self.data.upgrade() {
            data.sync();
        }
    }

    fn clear_sync_await_bracket(&self) {
        if let Some(data) = self.data.upgrade() {
            data.sync_await_bracket_open.set(false);
        }
    }
}

unsafe extern "C" fn raw_promise_hook(
    ctx_ptr: *mut qjs::JSContext,
    kind: qjs::JSPromiseHookType,
    promise: qjs::JSValue,
    parent_promise: qjs::JSValue,
    opaque: *mut c_void,
) {
    if opaque.is_null() {
        return;
    }
    // SAFETY: `opaque` points to the heap-allocated `PromiseHookData` owned by
    // `RQuickJsRuntime::promise_hook` for as long as the hook is attached.
    let data = unsafe { &*opaque.cast::<PromiseHookData>() };
    if kind == qjs::JSPromiseHookType_JS_PROMISE_HOOK_RESOLVE && data.has_pending_modules.get() {
        // SAFETY: `promise` is a live JS promise value and the pointer is used
        // only as an identity key in the runtime's pending promise map.
        let pointer = unsafe { qjs::JS_VALUE_GET_PTR(promise) }.cast::<c_void>() as usize;
        if let Ok(mut store) = data.modules.try_borrow_mut() {
            store.promise_fulfilled(pointer);
        }
        if !data.has_pending_modules.get() && !data.user_hooks_active.get() {
            data.detach();
            return;
        }
    }
    if !data.user_hooks_active.get() {
        return;
    }
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return;
    };
    let persistent = {
        let Ok(hooks) = data.state.try_borrow() else {
            return;
        };
        match kind {
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_INIT => hooks.init.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_BEFORE => hooks.before.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_AFTER => hooks.after.clone(),
            qjs::JSPromiseHookType_JS_PROMISE_HOOK_RESOLVE => hooks.resolve.clone(),
            _ => None,
        }
    };
    let Some(persistent) = persistent else {
        return;
    };
    // SAFETY: QuickJS holds the runtime lock during promise hooks;
    // `Ctx::from_raw` duplicates the context refcount and drops it on exit.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    let Ok(function) = persistent.restore(&ctx) else {
        return;
    };
    // SAFETY: `promise` is a live borrowed JSValue; duplicating transfers an
    // owned reference to `Value` for the duration of the callback.
    let promise_val = unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx_ptr, promise)) };
    let result: rquickjs::Result<Value<'_>> = if kind == qjs::JSPromiseHookType_JS_PROMISE_HOOK_INIT
    {
        // SAFETY: `parent_promise` is a live borrowed JSValue (or `JS_UNDEFINED`).
        let parent_val =
            unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx_ptr, parent_promise)) };
        function.call((promise_val, parent_val))
    } else {
        function.call((promise_val,))
    };
    match result {
        Ok(value) => {
            if kind == qjs::JSPromiseHookType_JS_PROMISE_HOOK_RESOLVE
                && value.as_bool() == Some(true)
            {
                data.sync_await_bracket_open.set(true);
            }
        }
        Err(rquickjs::Error::Exception) => {
            let _ = ctx.catch();
        }
        Err(_) => {}
    }
}

pub(super) fn set_promise_hooks_function<'js>(
    ctx: &Ctx<'js>,
    state: Rc<RefCell<PromiseHooksState>>,
    active: Rc<Cell<bool>>,
    promise_hook: WeakPromiseHookController,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>,
              init: Value<'js>,
              before: Value<'js>,
              after: Value<'js>,
              resolve: Value<'js>,
              flush: Opt<Value<'js>>|
              -> rquickjs::Result<()> {
            let init = save_hook(&call_ctx, &init)?;
            let before = save_hook(&call_ctx, &before)?;
            let after = save_hook(&call_ctx, &after)?;
            let resolve = save_hook(&call_ctx, &resolve)?;
            let flush = match flush.0 {
                Some(value) => save_hook(&call_ctx, &value)?,
                None => None,
            };
            let mut hooks = state.borrow_mut();
            hooks.init = init;
            hooks.before = before;
            hooks.after = after;
            hooks.resolve = resolve;
            hooks.flush = flush;
            let has_flush = hooks.flush.is_some();
            active.set(
                hooks.init.is_some()
                    || hooks.before.is_some()
                    || hooks.after.is_some()
                    || hooks.resolve.is_some(),
            );
            drop(hooks);
            if !has_flush {
                promise_hook.clear_sync_await_bracket();
            }
            promise_hook.sync();
            Ok(())
        },
    )
}

fn save_hook<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> rquickjs::Result<Option<Persistent<Function<'static>>>> {
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let Some(function) = value.as_function() else {
        return Err(Exception::throw_type(
            ctx,
            "promise hook must be a function",
        ));
    };
    Ok(Some(Persistent::save(ctx, function.clone())))
}
