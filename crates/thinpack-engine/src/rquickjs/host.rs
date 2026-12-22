use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use super::convert::{ConversionError, js_value_to_op_value_raw, op_value_ref_to_js};
use super::error::exception_details;
use crate::host::{CallbackId, HostCallbackError, HostCallbacks};
use crate::value::OpValue;
use rquickjs::function::Args;
use rquickjs::{Ctx, Function, Persistent, Value, qjs};
use rustc_hash::FxHashMap;

thread_local! {
    static ACTIVE_CONTEXT: Cell<*mut qjs::JSContext> = const { Cell::new(std::ptr::null_mut()) };
}

/// Keeps the raw context pointer available to host callbacks for the duration of an op call.
pub(crate) struct ActiveContextGuard {
    previous: *mut qjs::JSContext,
}

impl ActiveContextGuard {
    pub(crate) fn enter(ctx: &Ctx<'_>) -> Self {
        let pointer = ctx.as_raw().as_ptr();
        let previous = ACTIVE_CONTEXT.with(|slot| slot.replace(pointer));
        Self { previous }
    }
}

impl Drop for ActiveContextGuard {
    fn drop(&mut self) {
        ACTIVE_CONTEXT.with(|slot| slot.set(self.previous));
    }
}

pub(crate) fn active_context() -> Option<NonNull<qjs::JSContext>> {
    let pointer = ACTIVE_CONTEXT.with(Cell::get);
    NonNull::new(pointer)
}

/// Strong JavaScript references registered through `__thinpack.core.registerCallback`.
#[derive(Default)]
pub(crate) struct CallbackTable {
    next_id: u32,
    callbacks: FxHashMap<u32, Persistent<Value<'static>>>,
}

impl CallbackTable {
    pub(crate) fn insert(&mut self, value: Persistent<Value<'static>>) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.callbacks.insert(id, value);
        id
    }

    pub(crate) fn get(&self, id: u32) -> Option<Persistent<Value<'static>>> {
        self.callbacks.get(&id).cloned()
    }

    pub(crate) fn remove(&mut self, id: u32) {
        self.callbacks.remove(&id);
    }

    pub(crate) fn clear(&mut self) {
        self.callbacks.clear();
    }
}

/// Backend host callback bridge for the rquickjs runtime.
#[derive(Clone)]
pub(crate) struct RQuickJsHost {
    callbacks: Rc<RefCell<CallbackTable>>,
}

impl RQuickJsHost {
    pub(crate) const fn new(callbacks: Rc<RefCell<CallbackTable>>) -> Self {
        Self { callbacks }
    }
}

impl HostCallbacks for RQuickJsHost {
    fn call_callback(
        &self,
        callback: CallbackId,
        args: &[OpValue],
    ) -> Result<OpValue, HostCallbackError> {
        let Some(ctx_ptr) = active_context() else {
            return Err(HostCallbackError::Unavailable);
        };
        let persistent = self
            .callbacks
            .borrow()
            .get(callback.0)
            .ok_or(HostCallbackError::UnknownCallback(callback))?;
        // SAFETY: `ActiveContextGuard` keeps the active JSContext pointer valid while an
        // op handler runs under the runtime lock; `from_raw` duplicates the context
        // reference and the local `Ctx` drops it after the callback returns.
        let ctx = unsafe { Ctx::from_raw(ctx_ptr) };
        let value = persistent
            .restore(&ctx)
            .map_err(|error| HostCallbackError::Engine(error.to_string()))?;
        let Some(function) = value.into_function() else {
            return Err(HostCallbackError::UnsupportedValue(
                "registered callback is not a function".to_owned(),
            ));
        };
        let mut js_args = Args::new(ctx.clone(), args.len());
        for argument in args {
            let converted = op_value_ref_to_js(&ctx, argument)
                .map_err(|error| HostCallbackError::Engine(error.to_string()))?;
            js_args
                .push_arg(converted)
                .map_err(|error| HostCallbackError::Engine(error.to_string()))?;
        }
        let result: rquickjs::Result<Value<'_>> = function.call_arg(js_args);
        match result {
            Ok(result) => js_value_to_op_value_raw(result).map_err(conversion_error),
            Err(rquickjs::Error::Exception) => {
                let thrown = ctx.catch();
                Err(HostCallbackError::Exception(exception_details(&thrown)))
            }
            Err(error) => Err(HostCallbackError::Engine(error.to_string())),
        }
    }

    fn release_callback(&self, callback: CallbackId) {
        self.callbacks.borrow_mut().remove(callback.0);
    }
}

/// Registers the hidden callback helpers on `__engineCore`.
pub(crate) fn install_callback_helpers<'js>(
    ctx: &Ctx<'js>,
    helpers: &rquickjs::Object<'js>,
    callbacks: Rc<RefCell<CallbackTable>>,
) -> rquickjs::Result<()> {
    let register_callbacks = Rc::clone(&callbacks);
    helpers.set(
        "registerCallback",
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<u32> {
                if !value.is_function() {
                    return Err(rquickjs::Exception::throw_type(
                        &call_ctx,
                        "expected a function",
                    ));
                }
                Ok(register_callbacks
                    .borrow_mut()
                    .insert(Persistent::save(&call_ctx, value)))
            },
        )?,
    )?;
    helpers.set(
        "unregisterCallback",
        Function::new(ctx.clone(), move |_call_ctx: Ctx<'js>, id: u32| {
            callbacks.borrow_mut().remove(id);
        })?,
    )?;
    Ok(())
}

fn conversion_error(error: ConversionError) -> HostCallbackError {
    match error {
        ConversionError::Unsupported(message) => HostCallbackError::UnsupportedValue(message),
        ConversionError::QuickJs(error) => HostCallbackError::Engine(error.to_string()),
    }
}
