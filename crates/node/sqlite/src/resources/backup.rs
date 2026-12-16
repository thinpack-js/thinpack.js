use std::cell::RefCell;
use std::rc::Rc;

use rusqlite::backup::{Backup, Progress, StepResult};
use rusqlite::{Connection, OpenFlags, ffi};
use thinpack_engine::{CallbackId, OpState, OpValue};
use thinpack_ops::{JsErrorBox, op2};

use super::Resources;
use crate::callbacks;
use crate::errors::{error, errstr, rusqlite_error, sqlite_error};

#[op2(nofast)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "op2 shared OpState parameter must be owned by value"
)]
pub(super) fn op_sqlite_backup(
    state: Rc<RefCell<OpState>>,
    #[smi] source: u32,
    #[string] path: &str,
    #[string] source_name: &str,
    #[string] target_name: &str,
    #[smi] rate: u32,
    progress: Option<u32>,
) -> Result<(), JsErrorBox> {
    if source_name.contains('\0') || target_name.contains('\0') {
        return Err(error(
            "ERR_INVALID_ARG_VALUE",
            "The database name contains a null byte.",
        ));
    }
    let pages = i32::try_from(rate).unwrap_or(i32::MAX);
    let source_conn = { state.borrow().borrow::<Resources>().connection(source)? };
    let mut destination = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .map_err(rusqlite_error)?;

    let source_guard = source_conn.borrow();
    let backup = Backup::new_with_names(&source_guard, source_name, &mut destination, target_name)
        .map_err(rusqlite_error)?;

    let progress = progress.map(CallbackId);
    let mut failure = None;
    loop {
        match backup.step(pages) {
            Ok(StepResult::Done) => break,
            Ok(StepResult::More) => {
                if let Some(progress) = progress
                    && !report(&state, progress, backup.progress())
                {
                    failure = Some(error(
                        "ERR_SQLITE_ERROR",
                        "the backup progress callback failed",
                    ));
                    break;
                }
            }
            Ok(StepResult::Busy) => {
                failure = Some(sqlite_error(ffi::SQLITE_BUSY, &errstr(ffi::SQLITE_BUSY)));
                break;
            }
            Ok(StepResult::Locked) => {
                failure = Some(sqlite_error(
                    ffi::SQLITE_LOCKED,
                    &errstr(ffi::SQLITE_LOCKED),
                ));
                break;
            }
            Ok(_) => {
                failure = Some(sqlite_error(ffi::SQLITE_ERROR, &errstr(ffi::SQLITE_ERROR)));
                break;
            }
            Err(cause) => {
                failure = Some(rusqlite_error(cause));
                break;
            }
        }
    }
    drop(backup);
    drop(source_guard);
    callbacks::finish(&state, failure)
}

fn report(state: &Rc<RefCell<OpState>>, progress: CallbackId, status: Progress) -> bool {
    let info = OpValue::Object(vec![
        (
            "totalPages".to_owned(),
            OpValue::Number(f64::from(status.pagecount)),
        ),
        (
            "remainingPages".to_owned(),
            OpValue::Number(f64::from(status.remaining)),
        ),
    ]);
    callbacks::invoke(state, progress, &[info]).is_some()
}
