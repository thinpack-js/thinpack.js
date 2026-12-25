use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::marker::PhantomData;
use std::ptr;
use std::rc::Weak;
use std::sync::atomic::{AtomicUsize, Ordering};

use rquickjs::qjs;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::buffers::ExternalBufferState;
use super::external::FinalizerState;
use super::functions::release_env_functions;
use super::threadsafe::ThreadsafeFunction;

pub(super) const NAPI_OK: i32 = 0;
pub(super) const NAPI_INVALID_ARG: i32 = 1;
pub(super) const NAPI_OBJECT_EXPECTED: i32 = 2;
pub(super) const NAPI_STRING_EXPECTED: i32 = 3;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_NAME_EXPECTED: i32 = 4;
pub(super) const NAPI_FUNCTION_EXPECTED: i32 = 5;
pub(super) const NAPI_NUMBER_EXPECTED: i32 = 6;
pub(super) const NAPI_BOOLEAN_EXPECTED: i32 = 7;
pub(super) const NAPI_ARRAY_EXPECTED: i32 = 8;
pub(super) const NAPI_GENERIC_FAILURE: i32 = 9;
pub(super) const NAPI_PENDING_EXCEPTION: i32 = 10;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_CANCELLED: i32 = 11;
pub(super) const NAPI_ESCAPE_CALLED_TWICE: i32 = 12;
pub(super) const NAPI_HANDLE_SCOPE_MISMATCH: i32 = 13;
pub(super) const NAPI_CALLBACK_SCOPE_MISMATCH: i32 = 14;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_QUEUE_FULL: i32 = 15;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_CLOSING: i32 = 16;
pub(super) const NAPI_BIGINT_EXPECTED: i32 = 17;
pub(super) const NAPI_DATE_EXPECTED: i32 = 18;
pub(super) const NAPI_ARRAYBUFFER_EXPECTED: i32 = 19;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_DETACHABLE_ARRAYBUFFER_EXPECTED: i32 = 20;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_WOULD_DEADLOCK: i32 = 21;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_NO_EXTERNAL_BUFFERS_ALLOWED: i32 = 22;
#[expect(
    dead_code,
    reason = "Node-API status code used in status table diagnostics"
)]
pub(super) const NAPI_CANNOT_RUN_JS: i32 = 23;

pub(super) const NAPI_UNDEFINED: i32 = 0;
pub(super) const NAPI_NULL: i32 = 1;
pub(super) const NAPI_BOOLEAN: i32 = 2;
pub(super) const NAPI_NUMBER: i32 = 3;
pub(super) const NAPI_STRING: i32 = 4;
pub(super) const NAPI_SYMBOL: i32 = 5;
pub(super) const NAPI_OBJECT: i32 = 6;
pub(super) const NAPI_FUNCTION: i32 = 7;
pub(super) const NAPI_EXTERNAL: i32 = 8;
pub(super) const NAPI_BIGINT: i32 = 9;

// Mirrors Node.js src/js_native_api_v8.cc error_messages and napi_get_last_error_info.
static ERROR_MESSAGES: [&CStr; 24] = [
    c"",
    c"Invalid argument",
    c"An object was expected",
    c"A string was expected",
    c"A string or symbol was expected",
    c"A function was expected",
    c"A number was expected",
    c"A boolean was expected",
    c"An array was expected",
    c"Unknown failure",
    c"An exception is pending",
    c"The async work item was cancelled",
    c"napi_escape_handle already called on scope",
    c"Invalid handle scope usage",
    c"Invalid callback scope usage",
    c"Thread-safe function queue is full",
    c"Thread-safe function handle is closing",
    c"A bigint was expected",
    c"A date was expected",
    c"An arraybuffer was expected",
    c"A detachable arraybuffer was expected",
    c"Main thread would deadlock",
    c"External buffers are not allowed",
    c"Cannot run JavaScript",
];

#[repr(C)]
#[derive(Debug)]
pub(crate) struct NapiExtendedErrorInfo {
    pub(super) error_message: *const c_char,
    pub(super) engine_reserved: *mut c_void,
    pub(super) engine_error_code: u32,
    pub(super) error_code: i32,
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct NapiNodeVersion {
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) patch: u32,
    pub(super) release: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NapiTypeTag {
    pub(super) lower: u64,
    pub(super) upper: u64,
}

pub(super) struct InstanceData {
    pub(super) data: *mut c_void,
    pub(super) finalize: NapiFinalize,
    pub(super) hint: *mut c_void,
}

pub(super) type NapiAsyncCleanupHook = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;

pub(super) struct AsyncCleanupHookEntry {
    pub(super) env: *mut NapiEnv,
    pub(super) hook: NapiAsyncCleanupHook,
    pub(super) arg: *mut c_void,
}

pub(super) struct AsyncContextState {
    pub(super) _env: *mut NapiEnv,
}

pub(super) const NAPI_WRITABLE: u32 = 1 << 0;
pub(super) const NAPI_ENUMERABLE: u32 = 1 << 1;
pub(super) const NAPI_CONFIGURABLE: u32 = 1 << 2;
pub(super) const NAPI_STATIC: u32 = 1 << 10;

pub(super) const NAPI_AUTO_LENGTH: usize = usize::MAX;

pub(super) const PROP_CONFIGURABLE: c_int = 1;
pub(super) const PROP_WRITABLE: c_int = 2;
pub(super) const PROP_ENUMERABLE: c_int = 4;

pub(super) type NapiCallback =
    Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>;
pub(super) type NapiFinalize = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void, *mut c_void)>;
pub(super) type NapiCleanupHook = Option<unsafe extern "C" fn(*mut c_void)>;
pub(super) type NapiAsyncExecute = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void)>;
pub(super) type NapiAsyncComplete = Option<unsafe extern "C" fn(*mut NapiEnv, c_int, *mut c_void)>;

pub struct HandleSlot {
    pub(super) value: qjs::JSValue,
}

impl fmt::Debug for HandleSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("HandleSlot").finish_non_exhaustive()
    }
}

pub(crate) struct RefSlot {
    pub(super) value: qjs::JSValue,
    pub(super) refcount: u32,
}

pub(crate) struct Deferred {
    pub(super) resolve: qjs::JSValue,
    pub(super) reject: qjs::JSValue,
}

pub(crate) struct AsyncWork {
    pub(super) execute: NapiAsyncExecute,
    pub(super) complete: NapiAsyncComplete,
    pub(super) data: *mut c_void,
}

pub(super) struct WrapEntry {
    pub(super) native: *mut c_void,
    pub(super) finalize: NapiFinalize,
    pub(super) hint: *mut c_void,
}

pub(crate) struct CallbackInfo {
    pub(super) this_val: qjs::JSValue,
    pub(super) argc: usize,
    pub(super) argv: *mut qjs::JSValue,
    pub(super) data: *mut c_void,
    pub(super) new_target: Option<qjs::JSValue>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NapiPropertyDescriptor {
    pub(super) utf8name: *const c_char,
    pub(super) name: *mut HandleSlot,
    pub(super) method: NapiCallback,
    pub(super) getter: NapiCallback,
    pub(super) setter: NapiCallback,
    pub(super) value: *mut HandleSlot,
    pub(super) attributes: u32,
    pub(super) data: *mut c_void,
}

const HANDLE_CHUNK_LEN: usize = 64;

#[derive(Default)]
pub(super) struct HandleArena {
    #[expect(
        clippy::vec_box,
        reason = "handle slot pointers passed to addons must remain stable across chunk growth"
    )]
    chunks: Vec<Box<[UnsafeCell<HandleSlot>; HANDLE_CHUNK_LEN]>>,
    len: usize,
    escaped: Vec<(usize, *mut HandleSlot)>,
}

impl HandleArena {
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    pub(super) fn push(&mut self, value: qjs::JSValue) -> *mut HandleSlot {
        let chunk_index = self.len / HANDLE_CHUNK_LEN;
        let slot_index = self.len % HANDLE_CHUNK_LEN;
        if chunk_index == self.chunks.len() {
            self.chunks.push(Box::new(std::array::from_fn(|_| {
                UnsafeCell::new(HandleSlot {
                    value: qjs::JS_UNDEFINED,
                })
            })));
        }
        let slot = self.chunks[chunk_index][slot_index].get();
        // SAFETY: `slot` is the next unused arena entry and `self` is borrowed exclusively;
        // writing via the `UnsafeCell` pointer does not alias any live handle slot.
        unsafe {
            (*slot).value = value;
        }
        self.len += 1;
        slot
    }

    pub(super) fn push_escaped(
        &mut self,
        owner_depth: usize,
        value: qjs::JSValue,
    ) -> *mut HandleSlot {
        let handle = Box::into_raw(Box::new(HandleSlot { value }));
        self.escaped.push((owner_depth, handle));
        handle
    }

    fn drain_values(&mut self, mark: usize) -> SmallVec<[qjs::JSValue; 16]> {
        let count = self.len.saturating_sub(mark);
        if count == 0 {
            return SmallVec::new();
        }
        let mut values = SmallVec::with_capacity(count);
        for index in mark..self.len {
            let slot = self.chunks[index / HANDLE_CHUNK_LEN][index % HANDLE_CHUNK_LEN].get();
            // SAFETY: `self.len` is truncated to `mark` immediately below and `self` is
            // borrowed exclusively, so no handle in `mark..self.len` remains live.
            values.push(unsafe { ptr::replace(&raw mut (*slot).value, qjs::JS_UNDEFINED) });
        }
        self.len = mark;
        values
    }

    pub(super) fn drain_from(
        &mut self,
        mark: usize,
        new_depth: usize,
    ) -> (SmallVec<[qjs::JSValue; 16]>, SmallVec<[*mut HandleSlot; 4]>) {
        let values = self.drain_values(mark);
        let escaped = if self.escaped.is_empty() {
            SmallVec::new()
        } else {
            self.escaped
                .extract_if(.., |(depth, _)| *depth > new_depth)
                .map(|(_, handle)| handle)
                .collect()
        };
        (values, escaped)
    }

    pub(super) fn drain_all(
        &mut self,
    ) -> (SmallVec<[qjs::JSValue; 16]>, SmallVec<[*mut HandleSlot; 4]>) {
        let values = self.drain_values(0);
        self.chunks.clear();
        let escaped = self.escaped.drain(..).map(|(_, handle)| handle).collect();
        (values, escaped)
    }
}

static NEXT_SCOPE_TOKEN: AtomicUsize = AtomicUsize::new(1);

pub(super) fn alloc_scope_token() -> usize {
    loop {
        let token = NEXT_SCOPE_TOKEN.fetch_add(1, Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

pub(super) struct ScopeMark {
    handle_mark: usize,
    token: usize,
    escapable: bool,
    escaped: bool,
}

#[derive(Default)]
pub(super) struct EnvState {
    pub(super) handles: HandleArena,
    pub(super) scope_marks: Vec<ScopeMark>,
    pub(super) pending_exception: Option<qjs::JSValue>,
    pub(super) wraps: FxHashMap<i32, WrapEntry>,
    pub(super) next_wrap_id: i32,
    pub(super) references: FxHashMap<usize, Box<RefSlot>>,
    pub(super) deferreds: FxHashMap<usize, Box<Deferred>>,
    pub(super) async_works: FxHashMap<usize, Box<AsyncWork>>,
    pub(super) cleanup_hooks: Vec<(NapiCleanupHook, *mut c_void)>,
    pub(super) function_ids: Vec<u32>,
    pub(super) threadsafe_functions: FxHashMap<usize, Box<ThreadsafeFunction>>,
    pub(super) external_buffers: Vec<Weak<RefCell<ExternalBufferState>>>,
    pub(super) finalizers: Vec<Weak<RefCell<FinalizerState>>>,
    pub(super) instance_data: Option<InstanceData>,
    pub(super) external_memory: i64,
    pub(super) async_cleanup_hooks: FxHashMap<usize, Box<AsyncCleanupHookEntry>>,
    pub(super) async_contexts: FxHashMap<usize, Box<AsyncContextState>>,
    pub(super) callback_scopes: Vec<usize>,
}

/// Opaque marker type for handle-scope tokens encoded without heap allocation.
#[repr(C)]
pub(crate) struct NapiHandleScope {
    _private: [u8; 0],
}

pub struct NapiEnv {
    pub(super) ctx: *mut qjs::JSContext,
    pub(super) state: RefCell<EnvState>,
    wrap_symbol: qjs::JSValue,
    pub(super) wrap_atom: qjs::JSAtom,
    tag_symbol: qjs::JSValue,
    pub(super) tag_atom: qjs::JSAtom,
    finalizers_symbol: qjs::JSValue,
    pub(super) finalizers_atom: qjs::JSAtom,
    pub(super) value_class: qjs::JSClassID,
    pub(super) buffer_prototype: Cell<Option<qjs::JSValue>>,
    filename: CString,
    last_error: RefCell<NapiExtendedErrorInfo>,
    node_version: NapiNodeVersion,
}

impl fmt::Debug for NapiEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NapiEnv")
            .field("filename", &self.filename)
            .finish_non_exhaustive()
    }
}

fn make_hidden_key(
    ctx: *mut qjs::JSContext,
    description: &CStr,
) -> Result<(qjs::JSValue, qjs::JSAtom), ()> {
    let symbol = unsafe { qjs::JS_NewSymbol(ctx, description.as_ptr(), false) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(symbol) } == qjs::JS_TAG_EXCEPTION {
        return Err(());
    }
    let atom = unsafe { qjs::JS_ValueToAtom(ctx, symbol) };
    if atom == 0 {
        unsafe { qjs::JS_FreeValue(ctx, symbol) };
        return Err(());
    }
    Ok((symbol, atom))
}

// Node's node_api_get_module_file_name returns the file:// URL produced by
// node::url::FromFilePath (src/node_api.cc); keep the same URL shape here.
fn module_file_url(filename: &str) -> String {
    if let Ok(url) = url::Url::from_file_path(filename) {
        return url.into();
    }
    if filename.starts_with('/')
        && let Ok(url) = url::Url::parse(&format!("file://{filename}"))
    {
        return url.into();
    }
    filename.to_owned()
}

impl NapiEnv {
    pub(super) fn new(ctx: *mut qjs::JSContext, filename: &str) -> Result<Self, ()> {
        let (wrap_symbol, wrap_atom) = make_hidden_key(ctx, c"thinpack.napi.wrap")?;
        let Ok((tag_symbol, tag_atom)) = make_hidden_key(ctx, c"thinpack.napi.type_tag") else {
            unsafe {
                qjs::JS_FreeValue(ctx, wrap_symbol);
                qjs::JS_FreeAtom(ctx, wrap_atom);
            }
            return Err(());
        };
        let Ok((finalizers_symbol, finalizers_atom)) =
            make_hidden_key(ctx, c"thinpack.napi.finalizers")
        else {
            unsafe {
                qjs::JS_FreeValue(ctx, wrap_symbol);
                qjs::JS_FreeAtom(ctx, wrap_atom);
                qjs::JS_FreeValue(ctx, tag_symbol);
                qjs::JS_FreeAtom(ctx, tag_atom);
            }
            return Err(());
        };
        let Ok(value_class) = super::external::register_value_class(ctx) else {
            unsafe {
                qjs::JS_FreeValue(ctx, wrap_symbol);
                qjs::JS_FreeAtom(ctx, wrap_atom);
                qjs::JS_FreeValue(ctx, tag_symbol);
                qjs::JS_FreeAtom(ctx, tag_atom);
                qjs::JS_FreeValue(ctx, finalizers_symbol);
                qjs::JS_FreeAtom(ctx, finalizers_atom);
            }
            return Err(());
        };
        let filename = CString::new(module_file_url(filename)).map_err(|_| ())?;
        Ok(Self {
            ctx,
            state: RefCell::new(EnvState::default()),
            wrap_symbol,
            wrap_atom,
            tag_symbol,
            tag_atom,
            finalizers_symbol,
            finalizers_atom,
            value_class,
            buffer_prototype: Cell::new(None),
            filename,
            last_error: RefCell::new(NapiExtendedErrorInfo {
                error_message: ptr::null(),
                engine_reserved: ptr::null_mut(),
                engine_error_code: 0,
                error_code: NAPI_OK,
            }),
            node_version: NapiNodeVersion {
                major: 26,
                minor: 13,
                patch: 1,
                release: c"node".as_ptr(),
            },
        })
    }

    pub(super) fn record_status(&self, status: i32) {
        let mut error = self.last_error.borrow_mut();
        error.error_message = ptr::null();
        error.engine_reserved = ptr::null_mut();
        error.engine_error_code = 0;
        error.error_code = status;
    }

    pub(super) fn prepare_last_error_info(&self) -> *const NapiExtendedErrorInfo {
        {
            let mut error = self.last_error.borrow_mut();
            let max_code = i32::try_from(ERROR_MESSAGES.len()).unwrap_or(i32::MAX);
            let code = if (0..max_code).contains(&error.error_code) {
                error.error_code
            } else {
                NAPI_GENERIC_FAILURE
            };
            error.error_code = code;
            if code == NAPI_OK {
                error.error_message = ptr::null();
                error.engine_reserved = ptr::null_mut();
                error.engine_error_code = 0;
            } else {
                error.error_message = ERROR_MESSAGES[usize::try_from(code).unwrap_or(0)].as_ptr();
            }
        }
        let error = self.last_error.borrow();
        ptr::from_ref(&*error)
    }

    pub(super) fn module_filename(&self) -> *const c_char {
        self.filename.as_ptr()
    }

    pub(super) const fn node_version(&self) -> &NapiNodeVersion {
        &self.node_version
    }

    pub(super) fn adjust_external_memory(&self, change: i64) -> i64 {
        let mut state = self.state.borrow_mut();
        state.external_memory = state.external_memory.saturating_add(change);
        state.external_memory
    }

    pub(super) const fn ptr(&self) -> *mut Self {
        let pointer: *const Self = self;
        pointer.cast_mut()
    }

    pub(super) fn push_scope(&self) {
        let mut state = self.state.borrow_mut();
        let handle_mark = state.handles.len();
        state.scope_marks.push(ScopeMark {
            handle_mark,
            token: 0,
            escapable: false,
            escaped: false,
        });
    }

    fn push_tagged_scope(&self, escapable: bool) -> usize {
        let token = alloc_scope_token();
        let mut state = self.state.borrow_mut();
        let handle_mark = state.handles.len();
        state.scope_marks.push(ScopeMark {
            handle_mark,
            token,
            escapable,
            escaped: false,
        });
        token
    }

    fn free_handles(
        &self,
        values: SmallVec<[qjs::JSValue; 16]>,
        escaped: SmallVec<[*mut HandleSlot; 4]>,
    ) {
        for value in values {
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
            }
        }
        for handle in escaped {
            let value = unsafe { (*handle).value };
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
                drop(Box::from_raw(handle));
            }
        }
    }

    pub(super) fn pop_scope(&self) -> bool {
        let drained = {
            let mut state = self.state.borrow_mut();
            let Some(mark) = state.scope_marks.pop() else {
                return false;
            };
            let new_depth = state.scope_marks.len();
            if mark.handle_mark == state.handles.len() && state.handles.escaped.is_empty() {
                None
            } else {
                Some(state.handles.drain_from(mark.handle_mark, new_depth))
            }
        };
        if let Some((values, escaped)) = drained {
            self.free_handles(values, escaped);
        }
        true
    }

    fn close_tagged_scope(&self, token: usize, escapable: bool) -> Result<(), i32> {
        let drained = {
            let mut state = self.state.borrow_mut();
            let matches_top = state
                .scope_marks
                .last()
                .is_some_and(|mark| mark.token == token && mark.escapable == escapable);
            if !matches_top {
                let exists = state
                    .scope_marks
                    .iter()
                    .any(|mark| mark.token == token && mark.escapable == escapable);
                return Err(if exists {
                    NAPI_HANDLE_SCOPE_MISMATCH
                } else {
                    NAPI_INVALID_ARG
                });
            }
            let mark = state.scope_marks.pop().ok_or(NAPI_HANDLE_SCOPE_MISMATCH)?;
            let new_depth = state.scope_marks.len();
            if mark.handle_mark == state.handles.len() && state.handles.escaped.is_empty() {
                None
            } else {
                Some(state.handles.drain_from(mark.handle_mark, new_depth))
            }
        };
        if let Some((values, escaped)) = drained {
            self.free_handles(values, escaped);
        }
        Ok(())
    }

    fn escape_tagged_scope(
        &self,
        token: usize,
        value: qjs::JSValue,
    ) -> Result<*mut HandleSlot, i32> {
        let mut state = self.state.borrow_mut();
        let Some(index) = state
            .scope_marks
            .iter()
            .rposition(|mark| mark.token == token && mark.escapable)
        else {
            return Err(NAPI_INVALID_ARG);
        };
        if state.scope_marks[index].escaped {
            return Err(NAPI_ESCAPE_CALLED_TWICE);
        }
        state.scope_marks[index].escaped = true;
        let duplicate = unsafe { qjs::JS_DupValue(self.ctx, value) };
        Ok(state.handles.push_escaped(index, duplicate))
    }

    pub(super) fn make_handle(&self, value: qjs::JSValue) -> *mut HandleSlot {
        self.state.borrow_mut().handles.push(value)
    }

    pub(super) fn make_handle_dup(&self, value: qjs::JSValue) -> *mut HandleSlot {
        let duplicate = unsafe { qjs::JS_DupValue(self.ctx, value) };
        self.make_handle(duplicate)
    }

    pub(super) fn value(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
        if handle.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        Ok(unsafe { (*handle).value })
    }

    pub(super) fn result_handle(
        &self,
        result: *mut *mut HandleSlot,
        value: qjs::JSValue,
    ) -> Result<(), i32> {
        if result.is_null() {
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
            }
            return Err(NAPI_INVALID_ARG);
        }
        unsafe {
            *result = self.make_handle(value);
        }
        Ok(())
    }

    pub(super) fn capture_exception(&self) -> i32 {
        let exception = unsafe { qjs::JS_GetException(self.ctx) };
        self.set_pending_exception(exception);
        NAPI_PENDING_EXCEPTION
    }

    pub(super) fn set_pending_exception(&self, exception: qjs::JSValue) {
        let old = self.state.borrow_mut().pending_exception.replace(exception);
        if let Some(old) = old {
            unsafe {
                qjs::JS_FreeValue(self.ctx, old);
            }
        }
    }

    pub(super) fn take_pending_exception(&self) -> Option<qjs::JSValue> {
        self.state.borrow_mut().pending_exception.take()
    }

    pub(super) fn check_rc(&self, rc: c_int) -> Result<(), i32> {
        if rc < 0 {
            Err(self.capture_exception())
        } else {
            Ok(())
        }
    }

    pub(super) fn check_owned(&self, value: qjs::JSValue) -> Result<qjs::JSValue, i32> {
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
            Err(self.capture_exception())
        } else {
            Ok(value)
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "environment teardown must order cleanup hooks, instance data, finalizers, references, and handles"
    )]
    pub(super) fn destroy(&self) {
        let hooks = std::mem::take(&mut self.state.borrow_mut().cleanup_hooks);
        for (hook, arg) in hooks.into_iter().rev() {
            if let Some(hook) = hook {
                unsafe { hook(arg) };
            }
        }
        let env_ptr = self.ptr();
        let hook_handles: Vec<usize> = self
            .state
            .borrow()
            .async_cleanup_hooks
            .keys()
            .copied()
            .collect();
        for key in hook_handles {
            let Some((hook, arg)) = self
                .state
                .borrow()
                .async_cleanup_hooks
                .get(&key)
                .map(|entry| (entry.hook, entry.arg))
            else {
                continue;
            };
            if let Some(hook) = hook {
                // Keep the entry registered while the hook runs so it can
                // call `napi_remove_async_cleanup_hook` on its own handle.
                let handle = key as *mut c_void;
                unsafe { hook(handle, arg) };
            }
        }
        let remaining: Vec<Box<AsyncCleanupHookEntry>> = self
            .state
            .borrow_mut()
            .async_cleanup_hooks
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for mut entry in remaining {
            // Keep handles valid for addons that call
            // `napi_remove_async_cleanup_hook` after teardown has begun.
            entry.env = ptr::null_mut();
            let _ = Box::into_raw(entry);
        }
        let wraps = self
            .state
            .borrow_mut()
            .wraps
            .drain()
            .map(|(_, wrap)| wrap)
            .collect::<Vec<_>>();
        for wrap in wraps {
            if let Some(finalize) = wrap.finalize {
                unsafe { finalize(env_ptr, wrap.native, wrap.hint) };
            }
        }
        let drain_finalizers = || {
            loop {
                let finalizers = std::mem::take(&mut self.state.borrow_mut().finalizers);
                if finalizers.is_empty() {
                    break;
                }
                for finalizer in finalizers {
                    if let Some(finalizer) = finalizer.upgrade() {
                        let invocation = finalizer.borrow_mut().take_finalize();
                        if let Some(invocation) = invocation {
                            invocation.run();
                        }
                    }
                }
            }
        };
        drain_finalizers();
        // Node runs `napi_set_instance_data` finalizers in the same tracked
        // list as wrap finalizers; object destructors may still read instance
        // data, so release it only after those callbacks have run.
        let instance_data = self.state.borrow_mut().instance_data.take();
        if let Some(instance_data) = instance_data
            && let Some(finalize) = instance_data.finalize
        {
            unsafe { finalize(env_ptr, instance_data.data, instance_data.hint) };
        }
        // Drain any finalizers posted via `node_api_post_finalizer` during
        // `instance_data.finalize` so no queued job outlives `NapiEnv` or its
        // loaded shared library.
        drain_finalizers();
        let references = self
            .state
            .borrow_mut()
            .references
            .drain()
            .collect::<Vec<_>>();
        for (_, reference) in references {
            unsafe {
                qjs::JS_FreeValue(self.ctx, reference.value);
            }
        }
        let deferreds = self
            .state
            .borrow_mut()
            .deferreds
            .drain()
            .collect::<Vec<_>>();
        for (_, deferred) in deferreds {
            unsafe {
                qjs::JS_FreeValue(self.ctx, deferred.resolve);
                qjs::JS_FreeValue(self.ctx, deferred.reject);
            }
        }
        self.state.borrow_mut().async_works.clear();
        self.state.borrow_mut().async_contexts.clear();
        self.state.borrow_mut().callback_scopes.clear();
        let threadsafe_functions =
            std::mem::take(&mut self.state.borrow_mut().threadsafe_functions);
        for (_, tsfn) in threadsafe_functions {
            tsfn.destroy(self);
        }
        let external_buffers = std::mem::take(&mut self.state.borrow_mut().external_buffers);
        for buffer in external_buffers {
            if let Some(buffer) = buffer.upgrade() {
                buffer.borrow_mut().finalize();
            }
        }
        let (values, escaped) = self.state.borrow_mut().handles.drain_all();
        self.free_handles(values, escaped);
        if let Some(exception) = self.state.borrow_mut().pending_exception.take() {
            unsafe {
                qjs::JS_FreeValue(self.ctx, exception);
            }
        }
        if let Some(proto) = self.buffer_prototype.take() {
            unsafe {
                qjs::JS_FreeValue(self.ctx, proto);
            }
        }
        unsafe {
            qjs::JS_FreeValue(self.ctx, self.wrap_symbol);
            qjs::JS_FreeAtom(self.ctx, self.wrap_atom);
            qjs::JS_FreeValue(self.ctx, self.tag_symbol);
            qjs::JS_FreeAtom(self.ctx, self.tag_atom);
            qjs::JS_FreeValue(self.ctx, self.finalizers_symbol);
            qjs::JS_FreeAtom(self.ctx, self.finalizers_atom);
        }
        let function_ids = std::mem::take(&mut self.state.borrow_mut().function_ids);
        release_env_functions(self.ctx, function_ids);
    }
}

/// RAII guard that releases a `QuickJS` atom on drop.
pub(super) struct AtomGuard<'a> {
    ctx: *mut qjs::JSContext,
    atom: qjs::JSAtom,
    _marker: PhantomData<&'a NapiEnv>,
}

impl<'a> AtomGuard<'a> {
    pub(super) fn new(env: &'a NapiEnv, atom: qjs::JSAtom) -> Result<Self, i32> {
        if atom == 0 {
            Err(env.capture_exception())
        } else {
            Ok(Self {
                ctx: env.ctx,
                atom,
                _marker: PhantomData,
            })
        }
    }

    pub(super) fn from_cstr(env: &'a NapiEnv, name: *const c_char) -> Result<Self, i32> {
        if name.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let atom = unsafe { qjs::JS_NewAtom(env.ctx, name) };
        Self::new(env, atom)
    }

    pub(super) fn from_value(env: &'a NapiEnv, value: qjs::JSValue) -> Result<Self, i32> {
        let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, value) };
        Self::new(env, atom)
    }

    pub(super) fn from_u32(env: &'a NapiEnv, index: u32) -> Result<Self, i32> {
        let atom = unsafe { qjs::JS_NewAtomUInt32(env.ctx, index) };
        Self::new(env, atom)
    }

    pub(super) const fn raw(&self) -> qjs::JSAtom {
        self.atom
    }
}

impl Drop for AtomGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            qjs::JS_FreeAtom(self.ctx, self.atom);
        }
    }
}

/// RAII guard that releases an owned `QuickJS` value unless ownership is transferred.
pub(super) struct OwnedValue<'a> {
    ctx: *mut qjs::JSContext,
    value: qjs::JSValue,
    _marker: PhantomData<&'a NapiEnv>,
}

impl<'a> OwnedValue<'a> {
    pub(super) const fn new(env: &'a NapiEnv, value: qjs::JSValue) -> Self {
        Self {
            ctx: env.ctx,
            value,
            _marker: PhantomData,
        }
    }

    pub(super) const fn raw(&self) -> qjs::JSValue {
        self.value
    }

    pub(super) const fn into_raw(self) -> qjs::JSValue {
        let value = self.value;
        std::mem::forget(self);
        value
    }
}

impl Drop for OwnedValue<'_> {
    fn drop(&mut self) {
        unsafe {
            qjs::JS_FreeValue(self.ctx, self.value);
        }
    }
}

pub(super) fn env_from_pointer(env: *mut NapiEnv) -> Option<&'static NapiEnv> {
    if env.is_null() {
        return None;
    }
    Some(unsafe { &*env })
}

pub(super) fn napi_call(env: *mut NapiEnv, body: impl FnOnce(&NapiEnv) -> Result<(), i32>) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    match body(env) {
        Ok(()) => {
            env.record_status(NAPI_OK);
            NAPI_OK
        }
        Err(status) => {
            env.record_status(status);
            status
        }
    }
}

pub(super) const fn require_out<T>(out: *mut T) -> Result<(), i32> {
    if out.is_null() {
        Err(NAPI_INVALID_ARG)
    } else {
        Ok(())
    }
}

pub(super) fn write_out<T>(out: *mut T, value: T) -> Result<(), i32> {
    require_out(out)?;
    unsafe {
        *out = value;
    }
    Ok(())
}

pub(super) fn qjs_len(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

pub(super) fn usize_len(length: u64) -> usize {
    usize::try_from(length).unwrap_or(usize::MAX)
}

pub(super) const fn c_bytes<'a>(pointer: *const c_char, length: usize) -> Result<&'a [u8], i32> {
    if pointer.is_null() {
        if length == 0 || length == NAPI_AUTO_LENGTH {
            return Ok(&[]);
        }
        return Err(NAPI_INVALID_ARG);
    }
    let length = if length == NAPI_AUTO_LENGTH {
        unsafe { CStr::from_ptr(pointer) }.to_bytes().len()
    } else {
        length
    };
    Ok(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) })
}

pub(super) fn require_object(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    if unsafe { qjs::JS_VALUE_GET_TAG(value) } != qjs::JS_TAG_OBJECT {
        return Err(NAPI_OBJECT_EXPECTED);
    }
    Ok(value)
}

pub(super) fn require_string(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag != qjs::JS_TAG_STRING && tag != qjs::JS_TAG_STRING_ROPE {
        return Err(NAPI_STRING_EXPECTED);
    }
    Ok(value)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_version(env: *mut NapiEnv, result: *mut u32) -> i32 {
    napi_call(env, |_| write_out(result, 8))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_open_handle_scope(
    env: *mut NapiEnv,
    result: *mut *mut NapiHandleScope,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let token = env.push_tagged_scope(false);
        write_out(result, ptr::without_provenance_mut(token))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_close_handle_scope(
    env: *mut NapiEnv,
    scope: *mut NapiHandleScope,
) -> i32 {
    napi_call(env, |env| {
        if scope.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        env.close_tagged_scope(scope.addr(), false)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_get_module_file_name(
    env: *mut NapiEnv,
    result: *mut *const c_char,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, env.module_filename())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_node_version(
    env: *mut NapiEnv,
    result: *mut *const NapiNodeVersion,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, ptr::from_ref(env.node_version()))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_adjust_external_memory(
    env: *mut NapiEnv,
    change_in_bytes: i64,
    result: *mut i64,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, env.adjust_external_memory(change_in_bytes))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_instance_data(
    env: *mut NapiEnv,
    data: *mut c_void,
    finalize_cb: NapiFinalize,
    finalize_hint: *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        env.state.borrow_mut().instance_data = Some(InstanceData {
            data,
            finalize: finalize_cb,
            hint: finalize_hint,
        });
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_instance_data(
    env: *mut NapiEnv,
    result: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let data = env
            .state
            .borrow()
            .instance_data
            .as_ref()
            .map_or(ptr::null_mut(), |instance| instance.data);
        write_out(result, data)
    })
}

/// Opaque marker type for escapable handle-scope tokens encoded without heap allocation.
#[repr(C)]
pub(crate) struct NapiEscapableHandleScope {
    _private: [u8; 0],
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_open_escapable_handle_scope(
    env: *mut NapiEnv,
    result: *mut *mut NapiEscapableHandleScope,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let token = env.push_tagged_scope(true);
        write_out(result, ptr::without_provenance_mut(token))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_close_escapable_handle_scope(
    env: *mut NapiEnv,
    scope: *mut NapiEscapableHandleScope,
) -> i32 {
    napi_call(env, |env| {
        if scope.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        env.close_tagged_scope(scope.addr(), true)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_escape_handle(
    env: *mut NapiEnv,
    scope: *mut NapiEscapableHandleScope,
    escapee: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        if scope.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let raw = NapiEnv::value(escapee)?;
        require_out(result)?;
        let handle = env.escape_tagged_scope(scope.addr(), raw)?;
        write_out(result, handle)
    })
}
