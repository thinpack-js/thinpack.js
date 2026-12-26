//! Process-global backing-store registry and `Atomics.waitAsync` / `Atomics.notify`
//! coordination for `QuickJS` `SharedArrayBuffer`s.
//!
//! `QuickJS` identifies shared backing stores by raw pointer inside its object
//! wire format, so every runtime in the process must agree on allocation,
//! reference counting and deallocation. The registry below owns allocations made
//! through `sab_alloc` and tolerates foreign pointers (for example buffers created
//! through `JS_NewArrayBuffer(..., is_shared = true)` / `ArrayBuffer::from_source_shared`).
//!
//! `QuickJS` implements blocking `Atomics.wait`/`Atomics.notify` but omits
//! `Atomics.waitAsync`. This module installs native `Atomics.waitAsync` and wraps
//! `Atomics.notify` over a process-global waiter queue keyed by shared backing-store
//! cell address so cross-thread worker notifications wake pending promises directly
//! through Tokio's `Waker` while keeping the event loop alive (ref'd) until wakeup
//! or timeout.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_int, c_void};
use std::future::Future;
use std::mem::align_of;
use std::pin::Pin;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use rquickjs::function::Rest;
use rquickjs::{Ctx, Exception, Function, Object, Persistent, Value, qjs};
use rustc_hash::FxHashMap;

use super::ab_tracker::ArrayBufferTracker;
use super::convert::{make_js_error, value_into_raw};
use crate::dispatch::OpDispatcher;
use crate::error::JsError;
use crate::extension::DirectOpOutput;
use crate::value::PromiseId;

/// Alignment sufficient for `Atomics` and all built-in typed array element types.
const SAB_ALIGNMENT: usize = 16;

/// Upper bound (~100 years) on finite `Atomics.waitAsync` timeouts so huge floats
/// cannot overflow `tokio::time::Sleep` or `Instant`.
const MAX_WAIT_TIMEOUT_SECS: f64 = 100.0 * 365.0 * 86_400.0;

#[derive(Debug)]
struct BackingStore {
    layout: Layout,
    refs: usize,
}

static BACKING_STORES: LazyLock<Mutex<FxHashMap<usize, BackingStore>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

fn registry() -> MutexGuard<'static, FxHashMap<usize, BackingStore>> {
    BACKING_STORES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Increments the reference count of a backing store allocated by [`sab_alloc`],
/// returning its tracked byte size if managed by the shared registry.
///
/// Unknown pointers are ignored: they belong to an external owner whose lifetime
/// `QuickJS` manages elsewhere.
pub(crate) fn dup_backing_store(address: usize) -> usize {
    let mut stores = registry();
    if let Some(store) = stores.get_mut(&address) {
        store.refs = store.refs.saturating_add(1);
        return store.layout.size();
    }
    0
}

/// Releases one reference to a backing store and frees it when the count reaches zero,
/// returning its tracked byte size if managed by the shared registry.
///
/// Unknown pointers are ignored for the same reason as in [`dup_backing_store`].
pub(crate) fn free_backing_store(address: usize) -> usize {
    let (size, layout) = {
        let mut stores = registry();
        let Some(store) = stores.get_mut(&address) else {
            return 0;
        };
        let size = store.layout.size();
        if store.refs > 1 {
            store.refs -= 1;
            return size;
        }
        let layout = stores.remove(&address).map(|store| store.layout);
        (size, layout)
    };
    if let Some(layout) = layout {
        // SAFETY: `address` was allocated by `alloc_zeroed` with `layout` in
        // `sab_alloc`, and the registry entry was removed after the final
        // reference was dropped, so no other owner can access it.
        unsafe {
            dealloc(ptr::with_exposed_provenance_mut::<u8>(address), layout);
        }
    }
    size
}

unsafe extern "C" fn sab_alloc(opaque: *mut c_void, size: qjs::size_t) -> *mut c_void {
    let Ok(size) = usize::try_from(size) else {
        return ptr::null_mut();
    };
    let size = size.max(1);
    let Ok(layout) = Layout::from_size_align(size, SAB_ALIGNMENT) else {
        return ptr::null_mut();
    };
    // SAFETY: `layout` has non-zero size; `alloc_zeroed` returns a null pointer
    // on allocation failure and otherwise a zeroed allocation owned by us.
    let allocation = unsafe { alloc_zeroed(layout) };
    if allocation.is_null() {
        return ptr::null_mut();
    }
    registry().insert(
        allocation.expose_provenance(),
        BackingStore { layout, refs: 1 },
    );
    if !opaque.is_null() {
        // SAFETY: `opaque` points to the `ArrayBufferTracker` owned by the
        // runtime for its entire lifetime.
        unsafe { (&*opaque.cast::<ArrayBufferTracker>()).add_shared(size) };
    }
    allocation.cast::<c_void>()
}

unsafe extern "C" fn sab_free(opaque: *mut c_void, pointer: *mut c_void) {
    if pointer.is_null() {
        return;
    }
    let size = free_backing_store(pointer.expose_provenance());
    if size != 0 && !opaque.is_null() {
        // SAFETY: `opaque` points to the `ArrayBufferTracker` owned by the
        // runtime for its entire lifetime (including during `JS_FreeRuntime`).
        unsafe { (&*opaque.cast::<ArrayBufferTracker>()).sub_shared(size) };
    }
}

unsafe extern "C" fn sab_dup(opaque: *mut c_void, pointer: *mut c_void) {
    if pointer.is_null() {
        return;
    }
    let size = dup_backing_store(pointer.expose_provenance());
    if size != 0 && !opaque.is_null() {
        // SAFETY: `opaque` points to the `ArrayBufferTracker` owned by the
        // runtime for its entire lifetime.
        unsafe { (&*opaque.cast::<ArrayBufferTracker>()).add_shared(size) };
    }
}

struct WaiterState {
    woken: bool,
    cancelled: bool,
    waker: Option<Waker>,
}

struct WaiterEntry {
    id: u64,
    state: Mutex<WaiterState>,
}

impl WaiterEntry {
    fn new() -> Arc<Self> {
        let id = NEXT_WAITER_ID.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            id,
            state: Mutex::new(WaiterState {
                woken: false,
                cancelled: false,
                waker: None,
            }),
        })
    }
}

static NEXT_WAITER_ID: AtomicU64 = AtomicU64::new(1);

/// Process-global async waiter queues keyed by shared-memory cell address.
///
/// Lock order is strictly `WAITERS` -> `WaiterEntry::state` everywhere.
static WAITERS: LazyLock<Mutex<FxHashMap<usize, VecDeque<Arc<WaiterEntry>>>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

fn waiters_map() -> MutexGuard<'static, FxHashMap<usize, VecDeque<Arc<WaiterEntry>>>> {
    WAITERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes `entry` from `WAITERS` if still queued and marks it cancelled unless
/// `Atomics.notify` already woke it. Returns `true` if the waiter had already
/// been woken by `Atomics.notify`.
fn remove_waiter_if_pending(cell_addr: usize, entry: &Arc<WaiterEntry>) -> bool {
    let mut map = waiters_map();
    if let Some(queue) = map.get_mut(&cell_addr) {
        if let Some(position) = queue.iter().position(|item| item.id == entry.id) {
            queue.remove(position);
        }
        if queue.is_empty() {
            map.remove(&cell_addr);
        }
    }
    let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.woken {
        return true;
    }
    state.cancelled = true;
    state.waker = None;
    false
}

fn static_str_output(label: &'static str) -> DirectOpOutput {
    Box::new(move |ctx| {
        rquickjs::String::from_str(ctx.clone(), label).map(rquickjs::String::into_value)
    })
}

struct WaitAsyncFuture {
    cell_addr: usize,
    entry: Arc<WaiterEntry>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    finished: bool,
}

impl Future for WaitAsyncFuture {
    type Output = Result<DirectOpOutput, JsError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        {
            let mut state = this
                .entry
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.woken {
                this.finished = true;
                return Poll::Ready(Ok(static_str_output("ok")));
            }
            if !state
                .waker
                .as_ref()
                .is_some_and(|waker| waker.will_wake(cx.waker()))
            {
                state.waker = Some(cx.waker().clone());
            }
        }
        if let Some(sleep) = this.sleep.as_mut()
            && sleep.as_mut().poll(cx).is_ready()
        {
            let woken = remove_waiter_if_pending(this.cell_addr, &this.entry);
            this.finished = true;
            let label = if woken { "ok" } else { "timed-out" };
            return Poll::Ready(Ok(static_str_output(label)));
        }
        Poll::Pending
    }
}

impl Drop for WaitAsyncFuture {
    fn drop(&mut self) {
        if !self.finished {
            let _ = remove_waiter_if_pending(self.cell_addr, &self.entry);
        }
    }
}

struct PendingWaitAsync {
    resolve: qjs::JSValue,
    reject: qjs::JSValue,
}

impl PendingWaitAsync {
    unsafe fn free_rt(self, rt: *mut qjs::JSRuntime) {
        // SAFETY: caller guarantees `rt` is live and `self` uniquely owns both values.
        unsafe {
            qjs::JS_FreeValueRT(rt, self.resolve);
            qjs::JS_FreeValueRT(rt, self.reject);
        }
    }

    fn settle_str(self, ctx: &Ctx<'_>, label: &str) -> rquickjs::Result<()> {
        let js_str = rquickjs::String::from_str(ctx.clone(), label)?;
        let value = js_str.into_value();
        self.call_settle(ctx, false, &value)
    }

    fn call_settle(self, ctx: &Ctx<'_>, is_reject: bool, arg: &Value<'_>) -> rquickjs::Result<()> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let settle_fn = if is_reject { self.reject } else { self.resolve };
        let mut arg_raw = arg.as_raw();
        // SAFETY: `ctx_ptr` is live, `settle_fn` is an owned resolving function
        // created by `JS_NewPromiseCapability`, and `arg` stays rooted across `JS_Call`.
        let res =
            unsafe { qjs::JS_Call(ctx_ptr, settle_fn, qjs::JS_UNDEFINED, 1, &raw mut arg_raw) };
        // SAFETY: `self.resolve` and `self.reject` are uniquely owned by `self`
        // and released exactly once here.
        unsafe {
            qjs::JS_FreeValue(ctx_ptr, self.resolve);
            qjs::JS_FreeValue(ctx_ptr, self.reject);
        }
        // SAFETY: `JS_IsException` only inspects the tag of `res`.
        if unsafe { qjs::JS_IsException(res) } {
            return Err(rquickjs::Error::Exception);
        }
        // SAFETY: `res` is an owned non-exception value returned by `JS_Call`.
        unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
        Ok(())
    }
}

struct TrackedWaitAsync {
    cell_addr: usize,
    entry: Arc<WaiterEntry>,
    pending: PendingWaitAsync,
}

struct LocalWaitAsync {
    cell_addr: usize,
    entry: Arc<WaiterEntry>,
    deadline: Option<Instant>,
    pending: PendingWaitAsync,
}

/// Per-runtime tracking of pending `Atomics.waitAsync` JS promises and saved
/// native `Atomics.notify`.
///
/// Must be cleared in `RQuickJsRuntime::drop` before `JS_FreeRuntime` runs so
/// every raw `JSValue` and `Persistent` handle is released while the runtime is live.
#[derive(Default)]
pub(crate) struct SabWaiterTable {
    rt: Option<*mut qjs::JSRuntime>,
    native_notify: Option<Persistent<Function<'static>>>,
    pending: FxHashMap<PromiseId, TrackedWaitAsync>,
    /// Fallback waiters used only when no op dispatcher (`CoreState`) is attached
    /// (bare `RuntimeCore::new()` with zero extensions).
    local_waiters: FxHashMap<u64, LocalWaitAsync>,
}

impl Drop for SabWaiterTable {
    fn drop(&mut self) {
        self.clear();
    }
}

impl SabWaiterTable {
    pub(crate) fn clear(&mut self) {
        for waiter in self.pending.values() {
            let _ = remove_waiter_if_pending(waiter.cell_addr, &waiter.entry);
        }
        for waiter in self.local_waiters.values() {
            let _ = remove_waiter_if_pending(waiter.cell_addr, &waiter.entry);
        }
        if let Some(rt) = self.rt.take() {
            for (_, waiter) in self.pending.drain() {
                // SAFETY: `rt` is still live when `SabWaiterTable::clear` runs
                // during `RQuickJsRuntime::drop`.
                unsafe { waiter.pending.free_rt(rt) };
            }
            for (_, waiter) in self.local_waiters.drain() {
                // SAFETY: `rt` is still live when `SabWaiterTable::clear` runs.
                unsafe { waiter.pending.free_rt(rt) };
            }
        } else {
            self.pending.clear();
            self.local_waiters.clear();
        }
        self.native_notify = None;
    }

    pub(crate) fn has_local_waiters(&self) -> bool {
        !self.local_waiters.is_empty()
    }

    pub(crate) fn next_local_deadline(&self) -> Option<Instant> {
        self.local_waiters
            .values()
            .filter_map(|waiter| waiter.deadline)
            .min()
    }

    fn take_due_local_waiter(&mut self, now: Instant) -> Option<LocalWaitAsync> {
        let id = self
            .local_waiters
            .iter()
            .filter_map(|(&id, waiter)| {
                waiter
                    .deadline
                    .filter(|&deadline| deadline <= now)
                    .map(|deadline| (deadline, id))
            })
            .min()
            .map(|(_, id)| id)?;
        self.local_waiters.remove(&id)
    }
}

pub(crate) enum WaitAsyncSettle {
    Settled(rquickjs::Result<()>),
    NotOwned(Result<DirectOpOutput, JsError>),
}

/// Settles a pending `Atomics.waitAsync` promise when `promise_id` belongs to
/// this runtime's waiter table; returns [`WaitAsyncSettle::NotOwned`] for normal op promises.
pub(crate) fn try_settle_wait_async(
    ctx: &Ctx<'_>,
    waiters: &RefCell<SabWaiterTable>,
    promise_id: PromiseId,
    value: Result<DirectOpOutput, JsError>,
) -> WaitAsyncSettle {
    let Some(tracked) = waiters.borrow_mut().pending.remove(&promise_id) else {
        return WaitAsyncSettle::NotOwned(value);
    };
    let pending = tracked.pending;
    let outcome = match value {
        Ok(build) => match build(ctx) {
            Ok(js_val) => pending.call_settle(ctx, false, &js_val),
            Err(rquickjs::Error::Exception) => {
                let err = ctx.catch();
                pending.call_settle(ctx, true, &err)
            }
            Err(error) => {
                let ctx_ptr = ctx.as_raw().as_ptr();
                // SAFETY: `ctx_ptr` is live and `pending` owns both handles.
                unsafe {
                    qjs::JS_FreeValue(ctx_ptr, pending.resolve);
                    qjs::JS_FreeValue(ctx_ptr, pending.reject);
                }
                Err(error)
            }
        },
        Err(error) => match make_js_error(ctx, &error) {
            Ok(js_err) => pending.call_settle(ctx, true, &js_err),
            Err(err) => {
                let ctx_ptr = ctx.as_raw().as_ptr();
                // SAFETY: `ctx_ptr` is live and `pending` owns both handles.
                unsafe {
                    qjs::JS_FreeValue(ctx_ptr, pending.resolve);
                    qjs::JS_FreeValue(ctx_ptr, pending.reject);
                }
                Err(err)
            }
        },
    };
    WaitAsyncSettle::Settled(outcome)
}

/// Runs at most one expired local fallback `waitAsync` waiter (only used when
/// no `OpDispatcher` / `CoreState` is installed).
pub(crate) fn run_due_local_waiter(
    ctx: &Ctx<'_>,
    waiters: &RefCell<SabWaiterTable>,
    now: Instant,
) -> rquickjs::Result<bool> {
    let Some(waiter) = waiters.borrow_mut().take_due_local_waiter(now) else {
        return Ok(false);
    };
    let woken = remove_waiter_if_pending(waiter.cell_addr, &waiter.entry);
    let label = if woken { "ok" } else { "timed-out" };
    waiter.pending.settle_str(ctx, label)?;
    Ok(true)
}

#[derive(Clone, Copy)]
enum WaitableKind {
    Int32,
    BigInt64,
}

struct WaitableCell {
    kind: WaitableKind,
    cell_ptr: *mut u8,
    cell_addr: usize,
}

struct WaitableBuffer {
    kind: WaitableKind,
    base_ptr: *mut u8,
    byte_offset: usize,
    byte_length: usize,
    bytes_per_element: usize,
}

fn typed_array_enum_i32(value: qjs::JSTypedArrayEnum) -> c_int {
    c_int::try_from(i64::from(value)).unwrap_or(-1)
}

fn validate_waitable_typed_array<'js>(
    ctx: &Ctx<'js>,
    typed_array: &Value<'js>,
) -> rquickjs::Result<Option<WaitableBuffer>> {
    let raw = typed_array.as_raw();
    // SAFETY: `JS_GetTypedArrayType` inspects the value tag/class without mutating state.
    let ta_type = unsafe { qjs::JS_GetTypedArrayType(raw) };
    let kind = if ta_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_INT32) {
        WaitableKind::Int32
    } else if ta_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_BIG_INT64) {
        WaitableKind::BigInt64
    } else {
        return Ok(None);
    };

    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut byte_offset: qjs::size_t = 0;
    let mut byte_length: qjs::size_t = 0;
    let mut bytes_per_element: qjs::size_t = 0;
    // SAFETY: `typed_array` is a live typed array in `ctx`; `JS_GetTypedArrayBuffer`
    // returns an owned buffer JSValue or `JS_EXCEPTION`.
    let buffer = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            ctx_ptr,
            raw,
            &raw mut byte_offset,
            &raw mut byte_length,
            &raw mut bytes_per_element,
        )
    };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(buffer) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `JS_IsArrayBuffer` returns `true` for regular `ArrayBuffer` and
    // `false` for `SharedArrayBuffer`.
    let is_non_shared = unsafe { qjs::JS_IsArrayBuffer(buffer) };
    if is_non_shared {
        // SAFETY: `buffer` is uniquely owned here.
        unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
        return Ok(None);
    }
    let mut buffer_size: qjs::size_t = 0;
    // SAFETY: `buffer` is a live `SharedArrayBuffer` in `ctx`; `JS_GetArrayBuffer`
    // returns its backing-store pointer without transferring ownership.
    let base_ptr = unsafe { qjs::JS_GetArrayBuffer(ctx_ptr, &raw mut buffer_size, buffer) };
    // SAFETY: `buffer` is uniquely owned here; the backing store stays live while
    // `typed_array` remains rooted on the caller's stack.
    unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
    if base_ptr.is_null() {
        return Err(rquickjs::Error::Exception);
    }
    let Ok(byte_offset) = usize::try_from(byte_offset) else {
        return Ok(None);
    };
    let Ok(byte_length) = usize::try_from(byte_length) else {
        return Ok(None);
    };
    let Ok(bytes_per_element) = usize::try_from(bytes_per_element) else {
        return Ok(None);
    };
    let Ok(buffer_size) = usize::try_from(buffer_size) else {
        return Ok(None);
    };
    if bytes_per_element == 0 || byte_offset.saturating_add(byte_length) > buffer_size {
        return Ok(None);
    }
    Ok(Some(WaitableBuffer {
        kind,
        base_ptr,
        byte_offset,
        byte_length,
        bytes_per_element,
    }))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "ECMA-262 ToIndex checks finite non-negative bounds before converting to usize"
)]
fn to_atomic_index<'js>(
    ctx: &Ctx<'js>,
    index: Option<&Value<'js>>,
    elem_count: usize,
) -> rquickjs::Result<usize> {
    let Some(value) = index else {
        return if elem_count == 0 {
            Err(Exception::throw_range(ctx, "out-of-range index"))
        } else {
            Ok(0)
        };
    };
    if value.is_undefined() {
        return if elem_count == 0 {
            Err(Exception::throw_range(ctx, "out-of-range index"))
        } else {
            Ok(0)
        };
    }
    let mut num = 0.0_f64;
    // SAFETY: `ctx` and `value` are live; `JS_ToFloat64` writes `num` or throws.
    if unsafe { qjs::JS_ToFloat64(ctx.as_raw().as_ptr(), &raw mut num, value.as_raw()) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    let integer = if num.is_nan() || num == 0.0 {
        0.0
    } else {
        num.trunc()
    };
    if integer < 0.0 || !integer.is_finite() || integer >= elem_count as f64 {
        return Err(Exception::throw_range(ctx, "out-of-range index"));
    }
    let idx = integer as usize;
    if idx >= elem_count {
        return Err(Exception::throw_range(ctx, "out-of-range index"));
    }
    Ok(idx)
}

fn resolve_waitable_cell<'js>(
    ctx: &Ctx<'js>,
    typed_array: &Value<'js>,
    index: Option<&Value<'js>>,
) -> rquickjs::Result<WaitableCell> {
    let Some(WaitableBuffer {
        kind,
        base_ptr,
        byte_offset,
        byte_length,
        bytes_per_element,
    }) = validate_waitable_typed_array(ctx, typed_array)?
    else {
        return Err(Exception::throw_type(
            ctx,
            "not an Int32Array or BigInt64Array backed by a SharedArrayBuffer",
        ));
    };
    let elem_count = byte_length / bytes_per_element;
    let element_index = to_atomic_index(ctx, index, elem_count)?;
    let elem_offset = byte_offset + element_index * bytes_per_element;
    // SAFETY: `elem_offset + bytes_per_element <= byte_offset + byte_length <= buffer_size`
    // was verified in `validate_waitable_typed_array` and `to_atomic_index`.
    let cell_ptr = unsafe { base_ptr.add(elem_offset) };
    let cell_addr = cell_ptr.expose_provenance();
    Ok(WaitableCell {
        kind,
        cell_ptr,
        cell_addr,
    })
}

enum WaitTimeout {
    Zero,
    Finite(Duration),
    Infinite,
}

fn to_wait_timeout<'js>(
    ctx: &Ctx<'js>,
    timeout: Option<&Value<'js>>,
) -> rquickjs::Result<WaitTimeout> {
    let Some(value) = timeout else {
        return Ok(WaitTimeout::Infinite);
    };
    if value.is_undefined() {
        return Ok(WaitTimeout::Infinite);
    }
    let mut ms = 0.0_f64;
    // SAFETY: `ctx` and `value` are live; `JS_ToFloat64` writes `ms` or throws.
    if unsafe { qjs::JS_ToFloat64(ctx.as_raw().as_ptr(), &raw mut ms, value.as_raw()) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    if ms.is_nan() || (ms.is_infinite() && ms.is_sign_positive()) {
        return Ok(WaitTimeout::Infinite);
    }
    if ms <= 0.0 {
        return Ok(WaitTimeout::Zero);
    }
    let secs = (ms / 1000.0).min(MAX_WAIT_TIMEOUT_SECS);
    Ok(WaitTimeout::Finite(Duration::from_secs_f64(secs)))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "count is checked finite and positive and clamped to usize::MAX before casting"
)]
fn to_notify_count<'js>(ctx: &Ctx<'js>, count: Option<&Value<'js>>) -> rquickjs::Result<usize> {
    let Some(value) = count else {
        return Ok(usize::MAX);
    };
    if value.is_undefined() {
        return Ok(usize::MAX);
    }
    let mut num = 0.0_f64;
    // SAFETY: `ctx` and `value` are live; `JS_ToFloat64` writes `num` or throws.
    if unsafe { qjs::JS_ToFloat64(ctx.as_raw().as_ptr(), &raw mut num, value.as_raw()) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    if num.is_nan() || num <= 0.0 {
        return Ok(0);
    }
    if !num.is_finite() || num >= usize::MAX as f64 {
        return Ok(usize::MAX);
    }
    Ok(num.trunc() as usize)
}

fn make_wait_result<'js>(
    ctx: &Ctx<'js>,
    is_async: bool,
    value: Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let result = Object::new(ctx.clone())?;
    result.set("async", is_async)?;
    result.set("value", value)?;
    Ok(result.into_value())
}

fn make_promise_capability<'js>(
    ctx: &Ctx<'js>,
) -> rquickjs::Result<(Value<'js>, PendingWaitAsync)> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    // SAFETY: `ctx_ptr` is live and `resolving` has room for two owned JSValues.
    let promise = unsafe { qjs::JS_NewPromiseCapability(ctx_ptr, resolving.as_mut_ptr()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(promise) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `promise` is a freshly created owned JSValue belonging to `ctx`.
    let promise_val = unsafe { Value::from_raw(ctx.clone(), promise) };
    Ok((
        promise_val,
        PendingWaitAsync {
            resolve: resolving[0],
            reject: resolving[1],
        },
    ))
}

enum ExpectedValue {
    Int32(i32),
    BigInt64(i64),
}

fn to_expected_value<'js>(
    ctx: &Ctx<'js>,
    kind: WaitableKind,
    value: Option<&Value<'js>>,
) -> rquickjs::Result<ExpectedValue> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let raw = value.map_or(qjs::JS_UNDEFINED, Value::as_raw);
    match kind {
        WaitableKind::Int32 => {
            let mut expected = 0_i32;
            // SAFETY: `ctx_ptr` and `raw` are live; `JS_ToInt32` converts per ECMA-262.
            if unsafe { qjs::JS_ToInt32(ctx_ptr, &raw mut expected, raw) } < 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(ExpectedValue::Int32(expected))
        }
        WaitableKind::BigInt64 => {
            let mut expected = 0_i64;
            // SAFETY: `ctx_ptr` and `raw` are live; `JS_ToBigInt64` converts per ECMA-262.
            if unsafe { qjs::JS_ToBigInt64(ctx_ptr, &raw mut expected, raw) } < 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(ExpectedValue::BigInt64(expected))
        }
    }
}

#[expect(
    clippy::cast_ptr_alignment,
    reason = "TypedArray element offsets are aligned to element size and sab_alloc aligns backing stores to 16 bytes"
)]
fn cell_matches(cell: &WaitableCell, expected: &ExpectedValue) -> bool {
    match (cell.kind, expected) {
        (WaitableKind::Int32, ExpectedValue::Int32(expected)) => {
            debug_assert!(cell.cell_addr.is_multiple_of(align_of::<AtomicI32>()));
            // SAFETY: `cell.cell_ptr` points to a live, properly aligned 32-bit cell
            // inside a `SharedArrayBuffer` rooted by the caller's typed array.
            let current = unsafe { (&*cell.cell_ptr.cast::<AtomicI32>()).load(Ordering::SeqCst) };
            current == *expected
        }
        (WaitableKind::BigInt64, ExpectedValue::BigInt64(expected)) => {
            debug_assert!(cell.cell_addr.is_multiple_of(align_of::<AtomicI64>()));
            // SAFETY: `cell.cell_ptr` points to a live, properly aligned 64-bit cell
            // inside a `SharedArrayBuffer` rooted by the caller's typed array.
            let current = unsafe { (&*cell.cell_ptr.cast::<AtomicI64>()).load(Ordering::SeqCst) };
            current == *expected
        }
        _ => unreachable!("WaitableKind and ExpectedValue always match"),
    }
}

fn atomics_wait_async_impl<'js>(
    ctx: &Ctx<'js>,
    dispatcher: &RefCell<Option<OpDispatcher>>,
    waiters: &RefCell<SabWaiterTable>,
    args: &[Value<'js>],
) -> rquickjs::Result<Value<'js>> {
    let typed_array = args
        .first()
        .ok_or_else(|| Exception::throw_type(ctx, "not a SharedArrayBuffer TypedArray"))?;
    let cell = resolve_waitable_cell(ctx, typed_array, args.get(1))?;
    let expected = to_expected_value(ctx, cell.kind, args.get(2))?;
    let timeout = to_wait_timeout(ctx, args.get(3))?;

    // Check shared memory and enqueue the waiter under the same lock so a
    // concurrent `Atomics.store` + `Atomics.notify` from a worker thread can
    // never be lost between the value check and waiter registration.
    let entry = {
        let mut map = waiters_map();
        if !cell_matches(&cell, &expected) {
            drop(map);
            let label = rquickjs::String::from_str(ctx.clone(), "not-equal")?.into_value();
            return make_wait_result(ctx, false, label);
        }
        if matches!(timeout, WaitTimeout::Zero) {
            drop(map);
            let label = rquickjs::String::from_str(ctx.clone(), "timed-out")?.into_value();
            return make_wait_result(ctx, false, label);
        }
        let entry = WaiterEntry::new();
        map.entry(cell.cell_addr)
            .or_default()
            .push_back(Arc::clone(&entry));
        entry
    };

    let (promise, pending) = match make_promise_capability(ctx) {
        Ok(pair) => pair,
        Err(error) => {
            let _ = remove_waiter_if_pending(cell.cell_addr, &entry);
            return Err(error);
        }
    };

    let core_state = dispatcher.borrow().as_ref().map(OpDispatcher::core_state);
    if let Some(core_state) = core_state {
        let sleep = match timeout {
            WaitTimeout::Finite(duration) => Some(Box::pin(tokio::time::sleep(duration))),
            WaitTimeout::Infinite | WaitTimeout::Zero => None,
        };
        let future = Box::pin(WaitAsyncFuture {
            cell_addr: cell.cell_addr,
            entry: Arc::clone(&entry),
            sleep,
            finished: false,
        });
        let promise_id = {
            let mut state = core_state.borrow_mut();
            let id = state.allocate_promise(false);
            state.register_pending_op(id, future);
            id
        };
        waiters.borrow_mut().pending.insert(
            promise_id,
            TrackedWaitAsync {
                cell_addr: cell.cell_addr,
                entry,
                pending,
            },
        );
    } else {
        let deadline = match timeout {
            WaitTimeout::Finite(duration) => Instant::now().checked_add(duration),
            WaitTimeout::Infinite | WaitTimeout::Zero => None,
        };
        waiters.borrow_mut().local_waiters.insert(
            entry.id,
            LocalWaitAsync {
                cell_addr: cell.cell_addr,
                entry,
                deadline,
                pending,
            },
        );
    }

    make_wait_result(ctx, true, promise)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Atomics.notify returns a JS Number count of woken agents"
)]
fn atomics_notify_impl<'js>(
    ctx: &Ctx<'js>,
    waiters: &RefCell<SabWaiterTable>,
    args: &[Value<'js>],
) -> rquickjs::Result<Value<'js>> {
    let native_notify = waiters
        .borrow()
        .native_notify
        .as_ref()
        .map(|func| func.clone().restore(ctx))
        .transpose()?;

    let Some(typed_array) = args.first() else {
        return call_native_notify(ctx, native_notify, args);
    };
    let Some(WaitableBuffer {
        base_ptr,
        byte_offset,
        byte_length,
        bytes_per_element,
        ..
    }) = validate_waitable_typed_array(ctx, typed_array)?
    else {
        return call_native_notify(ctx, native_notify, args);
    };
    let elem_count = byte_length / bytes_per_element;
    let element_index = to_atomic_index(ctx, args.get(1), elem_count)?;
    let max_count = to_notify_count(ctx, args.get(2))?;
    if max_count == 0 {
        return Ok(Value::new_int(ctx.clone(), 0));
    }
    let elem_offset = byte_offset + element_index * bytes_per_element;
    // SAFETY: bounds verified by `validate_waitable_typed_array` + `to_atomic_index`.
    let cell_addr = unsafe { base_ptr.add(elem_offset) }.expose_provenance();

    let mut woken_entries: Vec<(u64, Option<Waker>)> = Vec::new();
    {
        let mut map = waiters_map();
        if let Some(queue) = map.get_mut(&cell_addr) {
            while woken_entries.len() < max_count {
                let Some(entry) = queue.pop_front() else {
                    break;
                };
                let mut state = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state.cancelled {
                    continue;
                }
                state.woken = true;
                let waker = state.waker.take();
                woken_entries.push((entry.id, waker));
            }
            if queue.is_empty() {
                map.remove(&cell_addr);
            }
        }
    }

    let woken_async = woken_entries.len();
    for (entry_id, waker) in woken_entries {
        if let Some(waker) = waker {
            waker.wake();
        } else {
            let local = waiters.borrow_mut().local_waiters.remove(&entry_id);
            if let Some(local) = local {
                local.pending.settle_str(ctx, "ok")?;
            }
        }
    }

    let remaining = if max_count == usize::MAX {
        usize::MAX
    } else {
        max_count.saturating_sub(woken_async)
    };
    let native_woken = if remaining > 0 {
        if let Some(native) = native_notify {
            let idx_val = Value::new_number(ctx.clone(), element_index as f64);
            let woken: f64 = if remaining == usize::MAX {
                native.call((typed_array.clone(), idx_val))?
            } else {
                let count_val = Value::new_number(ctx.clone(), remaining as f64);
                native.call((typed_array.clone(), idx_val, count_val))?
            };
            woken
        } else {
            0.0
        }
    } else {
        0.0
    };

    Ok(Value::new_number(
        ctx.clone(),
        woken_async as f64 + native_woken,
    ))
}

fn call_native_notify<'js>(
    ctx: &Ctx<'js>,
    native_notify: Option<Function<'js>>,
    args: &[Value<'js>],
) -> rquickjs::Result<Value<'js>> {
    let Some(native) = native_notify else {
        return Err(Exception::throw_type(ctx, "Atomics.notify is unavailable"));
    };
    let mut call_args = rquickjs::function::Args::new(ctx.clone(), args.len());
    for arg in args {
        call_args.push_arg(arg.clone())?;
    }
    native.call_arg(call_args)
}

fn define_atomics_method<'js>(
    ctx: &Ctx<'js>,
    atomics: &Object<'js>,
    name: &CStr,
    name_str: &str,
    length: i32,
    func: Function<'js>,
) -> rquickjs::Result<()> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let func_raw = func.as_raw();
    let name_val = value_into_raw(
        ctx,
        rquickjs::String::from_str(ctx.clone(), name_str)?.into_value(),
    );
    let configurable = c_int::try_from(qjs::JS_PROP_CONFIGURABLE).expect("JS_PROP_CONFIGURABLE");
    let method_flags = c_int::try_from(qjs::JS_PROP_WRITABLE | qjs::JS_PROP_CONFIGURABLE)
        .expect("JS_PROP flags fit c_int");
    // SAFETY: `ctx_ptr` and `func_raw` are live; `JS_DefinePropertyValueStr` consumes `name_val`.
    if unsafe {
        qjs::JS_DefinePropertyValueStr(ctx_ptr, func_raw, c"name".as_ptr(), name_val, configurable)
    } < 0
    {
        return Err(rquickjs::Error::Exception);
    }
    let len_val = value_into_raw(ctx, Value::new_int(ctx.clone(), length));
    // SAFETY: `ctx_ptr` and `func_raw` are live; `JS_DefinePropertyValueStr` consumes `len_val`.
    if unsafe {
        qjs::JS_DefinePropertyValueStr(ctx_ptr, func_raw, c"length".as_ptr(), len_val, configurable)
    } < 0
    {
        return Err(rquickjs::Error::Exception);
    }
    let func_owned = value_into_raw(ctx, func.into_value());
    // SAFETY: `ctx_ptr` and `atomics` are live; `JS_DefinePropertyValueStr` consumes `func_owned`.
    if unsafe {
        qjs::JS_DefinePropertyValueStr(
            ctx_ptr,
            atomics.as_raw(),
            name.as_ptr(),
            func_owned,
            method_flags,
        )
    } < 0
    {
        return Err(rquickjs::Error::Exception);
    }
    Ok(())
}

/// Installs the process-global shared backing-store functions and native
/// `Atomics.waitAsync` / `Atomics.notify` coordination on the context's runtime.
///
/// Must run before any JavaScript (including `bootstrap.js`) executes in the
/// runtime so both JS-created and deserialized `SharedArrayBuffer`s use the
/// shared registry and `bootstrap.js` observes `Atomics.waitAsync` already installed.
pub(crate) fn install_shared_array_buffer_hooks<'js>(
    ctx: &Ctx<'js>,
    tracker: &ArrayBufferTracker,
    dispatcher: &Rc<RefCell<Option<OpDispatcher>>>,
    waiters: &Rc<RefCell<SabWaiterTable>>,
) -> rquickjs::Result<()> {
    let functions = qjs::JSSharedArrayBufferFunctions {
        sab_alloc: Some(sab_alloc),
        sab_free: Some(sab_free),
        sab_dup: Some(sab_dup),
        sab_opaque: ptr::from_ref(tracker).cast_mut().cast::<c_void>(),
    };
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is a live context owned by the runtime for the duration
    // of this call; `JS_GetRuntime` returns its live runtime without transferring
    // ownership, `JS_SetSharedArrayBufferFunctions` copies the struct fields, and
    // `JS_SetCanBlock` only writes a boolean flag enabling `Atomics.wait`.
    let runtime_ptr = unsafe {
        let runtime = qjs::JS_GetRuntime(ctx_ptr);
        qjs::JS_SetSharedArrayBufferFunctions(runtime, &raw const functions);
        qjs::JS_SetCanBlock(runtime, true);
        runtime
    };

    let Ok(atomics) = ctx.globals().get::<_, Object<'js>>("Atomics") else {
        return Ok(());
    };
    let native_notify: Option<Function<'js>> = atomics.get("notify").ok();
    {
        let mut table = waiters.borrow_mut();
        table.rt = Some(runtime_ptr);
        table.native_notify = native_notify.map(|func| Persistent::save(ctx, func));
    }

    let wait_dispatcher = Rc::clone(dispatcher);
    let wait_table = Rc::clone(waiters);
    let wait_async_fn = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            atomics_wait_async_impl(&call_ctx, &wait_dispatcher, &wait_table, &args.0)
        },
    )?;

    let notify_table = Rc::clone(waiters);
    let notify_fn = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            atomics_notify_impl(&call_ctx, &notify_table, &args.0)
        },
    )?;

    define_atomics_method(ctx, &atomics, c"waitAsync", "waitAsync", 4, wait_async_fn)?;
    define_atomics_method(ctx, &atomics, c"notify", "notify", 3, notify_fn)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::{Extension, LoopExit, OpDecl, OpValue, RuntimeCore};

    #[expect(
        clippy::unnecessary_wraps,
        reason = "DirectSyncHandler function pointer signature requires Result"
    )]
    fn noop_sync_op(
        _ctx: &rquickjs::Ctx<'_>,
        _args: &[rquickjs::qjs::JSValue],
    ) -> Result<rquickjs::qjs::JSValue, crate::JsError> {
        Ok(rquickjs::qjs::JS_UNDEFINED)
    }

    fn runtime_with_dispatcher() -> RuntimeCore {
        let mut core = RuntimeCore::new().expect("start runtime");
        let ext =
            Extension::new("sab-test").op(OpDecl::direct_sync("op_sab_test_noop", noop_sync_op));
        core.register_extension(ext).expect("register dispatcher");
        core
    }

    fn eval_text(core: &mut RuntimeCore, source: &str) -> String {
        match core.evaluate(source).expect("eval string") {
            OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn atomics_wait_async_sync_results_and_validation() {
        let mut core = runtime_with_dispatcher();
        let outcome = eval_text(
            &mut core,
            r"
            (() => {
              const sab = new SharedArrayBuffer(16);
              const i32 = new Int32Array(sab);
              const bi64 = new BigInt64Array(sab, 8, 1);

              const rNotEq = Atomics.waitAsync(i32, 0, 1);
              const rZero = Atomics.waitAsync(i32, 0, 0, 0);
              const rNeg = Atomics.waitAsync(i32, 0, 0, -10);
              const rBigNotEq = Atomics.waitAsync(bi64, 0, 1n);

              let nonSabTypeError = false;
              try { Atomics.waitAsync(new Int32Array(4), 0, 0); } catch (e) { nonSabTypeError = e instanceof TypeError; }

              let oobRangeError = false;
              try { Atomics.waitAsync(i32, 4, 0); } catch (e) { oobRangeError = e instanceof RangeError; }

              let notifyNonSab = Atomics.notify(new Int32Array(4), 0);

              return JSON.stringify({
                meta: [Atomics.waitAsync.name, Atomics.waitAsync.length, Atomics.notify.name, Atomics.notify.length],
                rNotEq,
                rZero,
                rNeg,
                rBigNotEq,
                nonSabTypeError,
                oobRangeError,
                notifyNonSab,
              });
            })()
            ",
        );
        assert_eq!(
            outcome,
            r#"{"meta":["waitAsync",4,"notify",3],"rNotEq":{"async":false,"value":"not-equal"},"rZero":{"async":false,"value":"timed-out"},"rNeg":{"async":false,"value":"timed-out"},"rBigNotEq":{"async":false,"value":"not-equal"},"nonSabTypeError":true,"oobRangeError":true,"notifyNonSab":0}"#
        );
    }

    #[tokio::test]
    async fn atomics_wait_async_cross_thread_notify_keeps_loop_alive() {
        let mut core = runtime_with_dispatcher();
        let bytes = match core
            .evaluate(
                r#"
                globalThis.sab = new SharedArrayBuffer(16);
                globalThis.view = new Int32Array(globalThis.sab);
                globalThis.waitResult = null;
                globalThis.finalVal = null;
                const wait = Atomics.waitAsync(globalThis.view, 0, 0);
                if (!wait.async) throw new Error("expected async wait");
                wait.value.then((status) => {
                  globalThis.waitResult = status;
                  globalThis.finalVal = Atomics.load(globalThis.view, 0);
                });
                __thinpack.core.serialize(globalThis.sab);
                "#,
            )
            .expect("setup waitAsync and serialize SAB")
        {
            OpValue::Bytes(bytes) => bytes,
            other => panic!("expected serialized SAB bytes, got {other:?}"),
        };

        let notifier = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let mut worker = RuntimeCore::new().expect("worker runtime");
            let byte_list = bytes
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let woken = worker
                .evaluate(&format!(
                    r"
                    const sab = __thinpack.core.deserialize(new Uint8Array([{byte_list}]));
                    const view = new Int32Array(sab);
                    Atomics.store(view, 0, 99);
                    Atomics.notify(view, 0, 1);
                    "
                ))
                .expect("worker notify");
            assert_eq!(woken, OpValue::Number(1.0));
        });

        let exit = tokio::time::timeout(Duration::from_secs(5), core.run_until_idle())
            .await
            .expect("event loop timed out waiting for Atomics.notify")
            .expect("event loop failed");
        notifier.join().expect("worker thread panicked");

        assert_eq!(exit, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "JSON.stringify([waitResult, finalVal])"),
            r#"["ok",99]"#
        );
    }

    #[tokio::test]
    async fn atomics_wait_async_fifo_notify_count_and_timeout() {
        let mut core = runtime_with_dispatcher();
        core.evaluate(
            r#"
            globalThis.events = [];
            const sab = new SharedArrayBuffer(16);
            const view = new BigInt64Array(sab);
            const w1 = Atomics.waitAsync(view, 0, 0n);
            const w2 = Atomics.waitAsync(view, 0, 0n, 30);
            const w3 = Atomics.waitAsync(view, 0, 0n);
            w1.value.then((s) => events.push("w1:" + s));
            w2.value.then((s) => {
              events.push("w2:" + s);
              events.push("n3:" + Atomics.notify(view, 0));
            });
            w3.value.then((s) => events.push("w3:" + s));
            events.push("n1:" + Atomics.notify(view, 0, 1));
            0;
            "#,
        )
        .expect("schedule FIFO waiters");

        let exit = tokio::time::timeout(Duration::from_secs(5), core.run_until_idle())
            .await
            .expect("FIFO waiters timed out")
            .expect("event loop failed");
        assert_eq!(exit, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "events.join(',')"),
            "n1:1,w1:ok,w2:timed-out,n3:1,w3:ok"
        );
    }

    #[tokio::test]
    async fn atomics_wait_async_fallback_without_dispatcher_and_drop_cleanup() {
        let mut core = RuntimeCore::new().expect("bare runtime");
        core.evaluate(
            r#"
            globalThis.results = [];
            const sab = new SharedArrayBuffer(8);
            const view = new Int32Array(sab);
            Atomics.waitAsync(view, 0, 0, 15).value.then((s) => results.push("t:" + s));
            Atomics.waitAsync(view, 1, 0).value.then((s) => results.push("n:" + s));
            results.push("woken:" + Atomics.notify(view, 1, 1));
            0;
            "#,
        )
        .expect("setup bare runtime waitAsync");

        let exit = tokio::time::timeout(Duration::from_secs(5), core.run_until_idle())
            .await
            .expect("bare runtime waitAsync timed out")
            .expect("event loop failed");
        assert_eq!(exit, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "results.join(',')"),
            "woken:1,n:ok,t:timed-out"
        );

        let bytes = {
            let mut dropped = runtime_with_dispatcher();
            match dropped
                .evaluate(
                    r"
                    globalThis.sab = new SharedArrayBuffer(8);
                    const view = new Int32Array(globalThis.sab);
                    Atomics.waitAsync(view, 0, 0);
                    __thinpack.core.serialize(globalThis.sab);
                    ",
                )
                .expect("register pending waiter and serialize SAB")
            {
                OpValue::Bytes(bytes) => bytes,
                other => panic!("expected serialized SAB bytes, got {other:?}"),
            }
        };

        let byte_list = bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut verifier = RuntimeCore::new().expect("verifier runtime");
        let woken = verifier
            .evaluate(&format!(
                r"
                const sab = __thinpack.core.deserialize(new Uint8Array([{byte_list}]));
                Atomics.notify(new Int32Array(sab), 0);
                "
            ))
            .expect("notify after waiter runtime dropped");
        assert_eq!(
            woken,
            OpValue::Number(0.0),
            "dropping runtime must unregister its pending waitAsync entry"
        );
    }
}
