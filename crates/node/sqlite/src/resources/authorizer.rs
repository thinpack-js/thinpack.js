use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use rusqlite::ffi;
use thinpack_engine::{OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::{Authorizer, Resources};
use crate::callbacks::{self, OwnedCallback};
use crate::errors::connection_error;

#[op2(nofast)]
pub(super) fn op_sqlite_set_authorizer(
    state: &mut OpState,
    #[smi] id: u32,
    callback: Option<u32>,
) -> Result<(), JsErrorBox> {
    let owned = callback.map(|cb| OwnedCallback::new(state, cb));
    let connection = state.borrow::<Resources>().connection(id)?;
    let Some(function) = owned else {
        {
            let conn = connection.borrow();
            // SAFETY: the connection handle is alive here, and clearing the authorizer
            // takes no user data, so the callback cannot run after this returns.
            unsafe { ffi::sqlite3_set_authorizer(conn.handle(), None, ptr::null_mut()) };
        }
        state.borrow_mut::<Resources>().authorizers.remove(&id);
        return Ok(());
    };
    let mut authorizer = Box::new(Authorizer { function });
    let rc = {
        let conn = connection.borrow();
        // SAFETY: `authorizer` is a fresh box that SQLite points at until it is
        // replaced or detached on connection close; if registration fails it is
        // dropped immediately below without overwriting the prior entry.
        unsafe {
            ffi::sqlite3_set_authorizer(
                conn.handle(),
                Some(authorize),
                (&raw mut *authorizer).cast::<c_void>(),
            )
        }
    };
    if rc != ffi::SQLITE_OK {
        return Err(connection_error(&connection.borrow()));
    }
    state
        .borrow_mut::<Resources>()
        .authorizers
        .insert(id, authorizer);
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
    // SAFETY: `user_data` is the pointer registered by `op_sqlite_set_authorizer`
    // for this connection. Copy the callback id before entering JS so clearing
    // or replacing the authorizer inside the callback cannot leave a dangling
    // `&Authorizer` reference.
    let callback = unsafe { &*(user_data as *const Authorizer) }.function.id();
    let text = |value: *const c_char| {
        if value.is_null() {
            OpValue::Null
        } else {
            // SAFETY: the null case is handled above, and SQLite passes
            // NUL-terminated strings that stay valid for the whole call.
            OpValue::Text(
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned(),
            )
        }
    };
    let values = [
        OpValue::Number(f64::from(action)),
        text(arg1),
        text(arg2),
        text(database),
        text(trigger),
    ];
    let outcome = callbacks::with_frame(|state| {
        callbacks::invoke(state, callback, &values).and_then(|value| callbacks::int32_value(&value))
    });
    outcome.flatten().unwrap_or(ffi::SQLITE_DENY)
}
