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
use std::ffi::c_void;
use std::future::Future;
use std::mem::align_of;
use std::pin::Pin;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use rquickjs::function::Rest;
use rquickjs::object::Property;
use rquickjs::{Ctx, Exception, Function, IntoJs, Object, Persistent, Promise, Value, qjs};
use rustc_hash::FxHashMap;

use super::ab_tracker::ArrayBufferTracker;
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

struct WaiterSlot {
    woken: bool,
    waker: Option<Waker>,
}

#[derive(Default)]
struct WaiterHub {
    next_id: u64,
    queues: FxHashMap<usize, VecDeque<u64>>,
    slots: FxHashMap<u64, WaiterSlot>,
}

impl WaiterHub {
    fn register(&mut self, cell_addr: usize) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.queues.entry(cell_addr).or_default().push_back(id);
        self.slots.insert(
            id,
            WaiterSlot {
                woken: false,
                waker: None,
            },
        );
        id
    }

    /// Removes `waiter_id` and reports whether `Atomics.notify` already woke it.
    fn cancel(&mut self, cell_addr: usize, waiter_id: u64) -> bool {
        if let Some(queue) = self.queues.get_mut(&cell_addr) {
            if let Some(pos) = queue.iter().position(|&id| id == waiter_id) {
                queue.remove(pos);
            }
            if queue.is_empty() {
                self.queues.remove(&cell_addr);
            }
        }
        self.slots.remove(&waiter_id).is_some_and(|slot| slot.woken)
    }

    fn poll(&mut self, waiter_id: u64, waker: &Waker) -> Option<&'static str> {
        let Some(slot) = self.slots.get_mut(&waiter_id) else {
            return Some("timed-out");
        };
        if slot.woken {
            self.slots.remove(&waiter_id);
            return Some("ok");
        }
        if !slot.waker.as_ref().is_some_and(|w| w.will_wake(waker)) {
            slot.waker = Some(waker.clone());
        }
        None
    }

    fn notify(&mut self, cell_addr: usize, max_count: usize) -> Vec<(u64, Option<Waker>)> {
        let mut woken = Vec::new();
        let Some(mut queue) = self.queues.remove(&cell_addr) else {
            return woken;
        };
        while woken.len() < max_count {
            let Some(id) = queue.pop_front() else {
                break;
            };
            if let Some(slot) = self.slots.get_mut(&id) {
                slot.woken = true;
                woken.push((id, slot.waker.take()));
            }
        }
        if !queue.is_empty() {
            self.queues.insert(cell_addr, queue);
        }
        woken
    }
}

/// Process-global async waiter queues and states keyed by shared-memory cell address.
static WAITERS: LazyLock<Mutex<WaiterHub>> = LazyLock::new(|| Mutex::new(WaiterHub::default()));

fn waiters_hub() -> MutexGuard<'static, WaiterHub> {
    WAITERS.lock().unwrap_or_else(PoisonError::into_inner)
}

struct WaitAsyncFuture {
    cell_addr: usize,
    waiter_id: u64,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    finished: bool,
}

impl Future for WaitAsyncFuture {
    type Output = Result<DirectOpOutput, JsError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut ready = waiters_hub().poll(this.waiter_id, cx.waker());
        if ready.is_none()
            && let Some(sleep) = this.sleep.as_mut()
            && sleep.as_mut().poll(cx).is_ready()
        {
            let woken = waiters_hub().cancel(this.cell_addr, this.waiter_id);
            ready = Some(if woken { "ok" } else { "timed-out" });
        }
        let Some(label) = ready else {
            return Poll::Pending;
        };
        this.finished = true;
        Poll::Ready(Ok(Box::new(move |ctx| label.into_js(ctx))))
    }
}

impl Drop for WaitAsyncFuture {
    fn drop(&mut self) {
        if !self.finished {
            let _ = waiters_hub().cancel(self.cell_addr, self.waiter_id);
        }
    }
}

struct PendingWaiter {
    cell_addr: usize,
    waiter_id: u64,
    deadline: Option<Instant>,
    resolve: Persistent<Function<'static>>,
}

impl PendingWaiter {
    fn resolve<'js>(self, ctx: &Ctx<'js>, value: impl IntoJs<'js>) -> rquickjs::Result<()> {
        let _: Value<'js> = self.resolve.restore(ctx)?.call((value,))?;
        Ok(())
    }
}

/// Per-runtime tracking of pending `Atomics.waitAsync` JS promises and saved
/// native `Atomics.notify`.
///
/// Must be cleared in `RQuickJsRuntime::drop` before `JS_FreeRuntime` runs so
/// every `Persistent` handle is released while the runtime is live.
#[derive(Default)]
pub(crate) struct SabWaiterTable {
    native_notify: Option<Persistent<Function<'static>>>,
    pending: FxHashMap<PromiseId, PendingWaiter>,
    /// Fallback waiters used only when no op dispatcher (`CoreState`) is attached
    /// (bare `RuntimeCore::new()` with zero extensions).
    local_waiters: FxHashMap<u64, PendingWaiter>,
}

impl Drop for SabWaiterTable {
    fn drop(&mut self) {
        self.clear();
    }
}

impl SabWaiterTable {
    pub(crate) fn clear(&mut self) {
        if !self.pending.is_empty() || !self.local_waiters.is_empty() {
            let mut hub = waiters_hub();
            for waiter in self.pending.values().chain(self.local_waiters.values()) {
                let _ = hub.cancel(waiter.cell_addr, waiter.waiter_id);
            }
        }
        self.pending.clear();
        self.local_waiters.clear();
        self.native_notify = None;
    }

    pub(crate) fn has_local_waiters(&self) -> bool {
        !self.local_waiters.is_empty()
    }

    pub(crate) fn next_local_deadline(&self) -> Option<Instant> {
        self.local_waiters.values().filter_map(|w| w.deadline).min()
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
    let Some(waiter) = waiters.borrow_mut().pending.remove(&promise_id) else {
        return WaitAsyncSettle::NotOwned(value);
    };
    let outcome = match value {
        Ok(build) => build(ctx).and_then(|val| waiter.resolve(ctx, val)),
        Err(error) => Err(Exception::throw_message(ctx, &error.to_string())),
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
    let waiter = {
        let mut table = waiters.borrow_mut();
        let due_id = table
            .local_waiters
            .iter()
            .filter_map(|(&id, w)| w.deadline.filter(|&d| d <= now).map(|d| (d, id)))
            .min()
            .map(|(_, id)| id);
        due_id.and_then(|id| table.local_waiters.remove(&id))
    };
    let Some(waiter) = waiter else {
        return Ok(false);
    };
    let woken = waiters_hub().cancel(waiter.cell_addr, waiter.waiter_id);
    waiter.resolve(ctx, if woken { "ok" } else { "timed-out" })?;
    Ok(true)
}

struct WaitableCell {
    is_bigint: bool,
    index: usize,
    ptr: *mut u8,
    addr: usize,
}

impl WaitableCell {
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "TypedArray element offsets are aligned to element size and sab_alloc aligns backing stores to 16 bytes"
    )]
    fn matches(&self, expected: i64) -> bool {
        if self.is_bigint {
            debug_assert!(self.addr.is_multiple_of(align_of::<AtomicI64>()));
            // SAFETY: `self.ptr` points to a live, aligned 64-bit cell in a rooted `SharedArrayBuffer`.
            unsafe { (&*self.ptr.cast::<AtomicI64>()).load(Ordering::SeqCst) == expected }
        } else {
            debug_assert!(self.addr.is_multiple_of(align_of::<AtomicI32>()));
            // SAFETY: `self.ptr` points to a live, aligned 32-bit cell in a rooted `SharedArrayBuffer`.
            let current = unsafe { (&*self.ptr.cast::<AtomicI32>()).load(Ordering::SeqCst) };
            i64::from(current) == expected
        }
    }

    fn expected_value(&self, ctx: &Ctx<'_>, value: Option<&Value<'_>>) -> rquickjs::Result<i64> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let raw = value.map_or(qjs::JS_UNDEFINED, Value::as_raw);
        if self.is_bigint {
            let mut expected = 0_i64;
            // SAFETY: `ctx_ptr` and `raw` are live; `JS_ToBigInt64` converts per ECMA-262.
            if unsafe { qjs::JS_ToBigInt64(ctx_ptr, &raw mut expected, raw) } < 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(expected)
        } else {
            let mut expected = 0_i32;
            // SAFETY: `ctx_ptr` and `raw` are live; `JS_ToInt32` converts per ECMA-262.
            if unsafe { qjs::JS_ToInt32(ctx_ptr, &raw mut expected, raw) } < 0 {
                return Err(rquickjs::Error::Exception);
            }
            Ok(i64::from(expected))
        }
    }
}

fn arg_to_f64(ctx: &Ctx<'_>, value: Option<&Value<'_>>, default: f64) -> rquickjs::Result<f64> {
    let Some(value) = value.filter(|v| !v.is_undefined()) else {
        return Ok(default);
    };
    let mut num = 0.0_f64;
    // SAFETY: `ctx` and `value` are live; `JS_ToFloat64` writes `num` or throws.
    if unsafe { qjs::JS_ToFloat64(ctx.as_raw().as_ptr(), &raw mut num, value.as_raw()) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    Ok(num)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "ECMA-262 ToIndex checks finite non-negative bounds before converting to usize"
)]
fn to_atomic_index(
    ctx: &Ctx<'_>,
    index: Option<&Value<'_>>,
    len: usize,
) -> rquickjs::Result<usize> {
    let num = arg_to_f64(ctx, index, 0.0)?;
    let int = if num.is_nan() || num == 0.0 {
        0.0
    } else {
        num.trunc()
    };
    if int < 0.0 || !int.is_finite() || int >= len as f64 {
        return Err(Exception::throw_range(ctx, "out-of-range index"));
    }
    let idx = int as usize;
    (idx < len)
        .then_some(idx)
        .ok_or_else(|| Exception::throw_range(ctx, "out-of-range index"))
}

/// Validates that `typed_array` is an `Int32Array` or `BigInt64Array` backed by
/// a `SharedArrayBuffer` and resolves `index` to its atomic cell.
///
/// Returns `Ok(None)` without touching `index` when `typed_array` is not a
/// shared waitable typed array.
fn resolve_waitable_cell(
    ctx: &Ctx<'_>,
    typed_array: &Value<'_>,
    index: Option<&Value<'_>>,
) -> rquickjs::Result<Option<WaitableCell>> {
    let Some(obj) = typed_array.as_object() else {
        return Ok(None);
    };
    let Some((is_bigint, raw, buf)) = obj
        .as_typed_array::<i32>()
        .and_then(|ta| ta.as_raw().map(|r| (false, r, ta.arraybuffer())))
        .or_else(|| {
            obj.as_typed_array::<i64>()
                .and_then(|ta| ta.as_raw().map(|r| (true, r, ta.arraybuffer())))
        })
    else {
        return Ok(None);
    };
    // SAFETY: `JS_IsArrayBuffer` is true for regular `ArrayBuffer` and false for `SharedArrayBuffer`.
    if unsafe { qjs::JS_IsArrayBuffer(buf?.as_value().as_raw()) } {
        return Ok(None);
    }

    let bpe = if is_bigint { 8 } else { 4 };
    let element_index = to_atomic_index(ctx, index, raw.len() / bpe)?;
    // SAFETY: `element_index * bpe + bpe <= raw.len()` and `typed_array` roots the backing store.
    let ptr = unsafe { raw.cast::<u8>().as_ptr().add(element_index * bpe) };
    Ok(Some(WaitableCell {
        is_bigint,
        index: element_index,
        ptr,
        addr: ptr.expose_provenance(),
    }))
}

/// Returns `None` for infinite wait, `Some(Duration::ZERO)` for `<= 0` (immediate
/// `"timed-out"`), or a positive finite `Duration` clamped to [`MAX_WAIT_TIMEOUT_SECS`].
fn to_wait_timeout(
    ctx: &Ctx<'_>,
    timeout: Option<&Value<'_>>,
) -> rquickjs::Result<Option<Duration>> {
    let ms = arg_to_f64(ctx, timeout, f64::INFINITY)?;
    if ms.is_nan() || (ms.is_infinite() && ms.is_sign_positive()) {
        Ok(None)
    } else if ms <= 0.0 {
        Ok(Some(Duration::ZERO))
    } else {
        let secs = (ms / 1000.0).min(MAX_WAIT_TIMEOUT_SECS);
        Ok(Some(
            Duration::from_secs_f64(secs).max(Duration::from_nanos(1)),
        ))
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "count is checked finite and positive and clamped to usize::MAX before casting"
)]
fn to_notify_count(ctx: &Ctx<'_>, count: Option<&Value<'_>>) -> rquickjs::Result<usize> {
    let num = arg_to_f64(ctx, count, f64::INFINITY)?;
    if num.is_nan() || num <= 0.0 {
        Ok(0)
    } else if !num.is_finite() || num >= usize::MAX as f64 {
        Ok(usize::MAX)
    } else {
        Ok(num.trunc() as usize)
    }
}

fn make_wait_result<'js>(
    ctx: &Ctx<'js>,
    is_async: bool,
    value: impl IntoJs<'js>,
) -> rquickjs::Result<Value<'js>> {
    let result = Object::new(ctx.clone())?;
    result.set("async", is_async)?;
    result.set("value", value)?;
    Ok(result.into_value())
}

fn atomics_wait_async_impl<'js>(
    ctx: &Ctx<'js>,
    dispatcher: &RefCell<Option<OpDispatcher>>,
    waiters: &RefCell<SabWaiterTable>,
    args: &[Value<'js>],
) -> rquickjs::Result<Value<'js>> {
    let cell = args
        .first()
        .and_then(|ta| resolve_waitable_cell(ctx, ta, args.get(1)).transpose())
        .transpose()?
        .ok_or_else(|| {
            Exception::throw_type(
                ctx,
                "not an Int32Array or BigInt64Array backed by a SharedArrayBuffer",
            )
        })?;
    let expected = cell.expected_value(ctx, args.get(2))?;
    let timeout = to_wait_timeout(ctx, args.get(3))?;

    // Check shared memory and enqueue the waiter under the same lock so a
    // concurrent `Atomics.store` + `Atomics.notify` from a worker thread can
    // never be lost between the value check and waiter registration.
    let waiter_id = {
        let mut hub = waiters_hub();
        if !cell.matches(expected) {
            drop(hub);
            return make_wait_result(ctx, false, "not-equal");
        }
        if timeout == Some(Duration::ZERO) {
            drop(hub);
            return make_wait_result(ctx, false, "timed-out");
        }
        hub.register(cell.addr)
    };

    let (promise, resolve, _) = Promise::new(ctx).inspect_err(|_| {
        let _ = waiters_hub().cancel(cell.addr, waiter_id);
    })?;
    let mut pending_waiter = PendingWaiter {
        cell_addr: cell.addr,
        waiter_id,
        deadline: None,
        resolve: Persistent::save(ctx, resolve),
    };

    let core_state = dispatcher.borrow().as_ref().map(OpDispatcher::core_state);
    if let Some(core_state) = core_state {
        let future = Box::pin(WaitAsyncFuture {
            cell_addr: cell.addr,
            waiter_id,
            sleep: timeout.map(|d| Box::pin(tokio::time::sleep(d))),
            finished: false,
        });
        let promise_id = {
            let mut state = core_state.borrow_mut();
            let id = state.allocate_promise(false);
            state.register_pending_op(id, future);
            id
        };
        waiters
            .borrow_mut()
            .pending
            .insert(promise_id, pending_waiter);
    } else {
        pending_waiter.deadline = timeout.and_then(|d| Instant::now().checked_add(d));
        waiters
            .borrow_mut()
            .local_waiters
            .insert(waiter_id, pending_waiter);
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

    let Some(cell) = args
        .first()
        .and_then(|ta| resolve_waitable_cell(ctx, ta, args.get(1)).transpose())
        .transpose()?
    else {
        return call_native_notify(ctx, native_notify, args);
    };
    let max_count = to_notify_count(ctx, args.get(2))?;
    if max_count == 0 {
        return Ok(Value::new_int(ctx.clone(), 0));
    }

    let woken_entries = waiters_hub().notify(cell.addr, max_count);
    let woken_async = woken_entries.len();
    for (waiter_id, waker) in woken_entries {
        if let Some(waker) = waker {
            waker.wake();
        } else {
            let local = waiters.borrow_mut().local_waiters.remove(&waiter_id);
            if let Some(local) = local {
                let _ = waiters_hub().cancel(local.cell_addr, waiter_id);
                local.resolve(ctx, "ok")?;
            }
        }
    }

    let remaining = max_count.saturating_sub(woken_async);
    let native_woken = match native_notify {
        Some(native) if remaining > 0 && max_count == usize::MAX => {
            native.call::<_, f64>((args[0].clone(), cell.index as f64))?
        }
        Some(native) if remaining > 0 => {
            native.call::<_, f64>((args[0].clone(), cell.index as f64, remaining as f64))?
        }
        _ => 0.0,
    };

    (woken_async as f64 + native_woken).into_js(ctx)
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
    atomics: &Object<'js>,
    name: &str,
    length: usize,
    func: Function<'js>,
) -> rquickjs::Result<()> {
    atomics.prop(
        name,
        Property::from(func.with_name(name)?.with_length(length)?)
            .writable()
            .configurable(),
    )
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
    // SAFETY: `ctx` is live for the duration of this call; `JS_SetSharedArrayBufferFunctions`
    // copies `functions`, and `JS_SetCanBlock` enables `Atomics.wait`.
    unsafe {
        let runtime = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
        qjs::JS_SetSharedArrayBufferFunctions(runtime, &raw const functions);
        qjs::JS_SetCanBlock(runtime, true);
    }

    let Ok(atomics) = ctx.globals().get::<_, Object<'js>>("Atomics") else {
        return Ok(());
    };
    waiters.borrow_mut().native_notify = atomics
        .get::<_, Function<'js>>("notify")
        .ok()
        .map(|func| Persistent::save(ctx, func));

    let (wait_dispatcher, wait_table) = (Rc::clone(dispatcher), Rc::clone(waiters));
    define_atomics_method(
        &atomics,
        "waitAsync",
        4,
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                atomics_wait_async_impl(&call_ctx, &wait_dispatcher, &wait_table, &args.0)
            },
        )?,
    )?;

    let notify_table = Rc::clone(waiters);
    define_atomics_method(
        &atomics,
        "notify",
        3,
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, args: Rest<Value<'js>>| {
                atomics_notify_impl(&call_ctx, &notify_table, &args.0)
            },
        )?,
    )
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
