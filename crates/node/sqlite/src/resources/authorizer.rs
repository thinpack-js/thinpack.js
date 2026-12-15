use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::rc::Rc;

use rusqlite::ffi;
use thinpack_engine::{CallbackId, OpState, OpValue};
use thinpack_ops::JsErrorBox;

use super::{Authorizer, Resources};
use crate::callbacks;
use crate::errors::connection_error;

impl Resources {
    pub(crate) fn set_authorizer(
        state: &Rc<RefCell<OpState>>,
        id: u32,
        callback: Option<u32>,
    ) -> Result<(), JsErrorBox> {
        let Some(callback) = callback else {
            return clear(state, id);
        };
        let connection = { state.borrow().borrow::<Self>().connection(id)? };
        // SAFETY: the connection handle is alive here; the old authorizer is detached
        // before its box is dropped below.
        unsafe {
            ffi::sqlite3_set_authorizer(connection.handle(), None, ptr::null_mut());
        }
        let mut authorizer = Box::new(Authorizer {
            function: CallbackId(callback),
        });
        // SAFETY: `authorizer` is a fresh box that is either handed to SQLite (and
        // freed by `Resources` on the next replacement or connection close) or
        // dropped below, never both.
        let rc = unsafe {
            ffi::sqlite3_set_authorizer(
                connection.handle(),
                Some(authorize),
                (&raw mut *authorizer).cast::<c_void>(),
            )
        };
        if rc != ffi::SQLITE_OK {
            return Err(connection_error(&connection));
        }
        let mut op_state = state.borrow_mut();
        op_state
            .borrow_mut::<Self>()
            .authorizers
            .insert(id, authorizer);
        Ok(())
    }
}

fn clear(state: &Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
    let connection = { state.borrow().borrow::<Resources>().connection(id)? };
    // SAFETY: the connection handle is alive here, and clearing the authorizer
    // takes no user data, so the callback cannot run after this returns.
    unsafe { ffi::sqlite3_set_authorizer(connection.handle(), None, std::ptr::null_mut()) };
    if let Some(old) = state
        .borrow_mut()
        .borrow_mut::<Resources>()
        .authorizers
        .remove(&id)
    {
        callbacks::release(state, old.function);
    }
    Ok(())
}

unsafe extern "C" fn authorize(
    user_data: *mut c_void,
    action: c_int,
    arg1: *const c_char,
    arg2: *const c_char,
    database: *const c_char,
    trigger: *const c_char,
) -> c_int {
    // SAFETY: `user_data` is the pointer registered by `set_authorizer` for this
    // connection; the box stays alive until the authorizer is replaced or the
    // connection is closed, both of which happen outside a callback.
    let authorizer = unsafe { &*(user_data as *const Authorizer) };
    let text = |value: *const c_char| {
        if value.is_null() {
            None
        } else {
            Some(
                // SAFETY: the null case is handled above, and SQLite passes
                // NUL-terminated strings that stay valid for the whole call.
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned(),
            )
        }
    };
    let arguments = (
        action,
        text(arg1),
        text(arg2),
        text(database),
        text(trigger),
    );
    let outcome = callbacks::with_frame(|state| {
        let values = [
            OpValue::Number(f64::from(arguments.0)),
            arguments.1.map_or(OpValue::Null, OpValue::Text),
            arguments.2.map_or(OpValue::Null, OpValue::Text),
            arguments.3.map_or(OpValue::Null, OpValue::Text),
            arguments.4.map_or(OpValue::Null, OpValue::Text),
        ];
        callbacks::invoke(state, authorizer.function, &values)
            .and_then(|value| callbacks::int32_value(&value))
    });
    outcome.flatten().unwrap_or(ffi::SQLITE_DENY)
}
