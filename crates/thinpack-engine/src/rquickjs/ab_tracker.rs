//! Native `QuickJS` `ArrayBuffer` and `TypedArray` memory accounting.
//!
//! Replaces JavaScript `Proxy` + `WeakMap` + `FinalizationRegistry` wrappers
//! with direct C constructors backed by a custom `realloc_func`. Every
//! allocation, resize, transfer, detach, and GC finalization updates an atomic
//! byte counter in O(1) without allocating JavaScript wrapper objects or
//! entering JS traps.

use std::alloc::{Layout, alloc_zeroed, dealloc, realloc};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rquickjs::{Ctx, qjs};

/// Alignment sufficient for `Float64Array`, `BigInt64Array`, and `Atomics`.
const AB_ALIGN: usize = 16;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct TrackedHeader {
    /// Logical byte length currently accounted for in `external_bytes`.
    tracked_len: usize,
    /// Backing data allocation size in bytes (always `>= 1`).
    alloc_size: usize,
}

const HEADER_SIZE: usize = std::mem::size_of::<TrackedHeader>();
const MAX_ARRAY_BUFFER_LEN: u64 = i32::MAX as u64;
const TYPED_ARRAY_COUNT: usize = 12;

/// Descriptor table matching `QuickJS`'s `JSTypedArrayEnum` (0..12).
struct TypedArraySpec {
    name: &'static CStr,
    shift: u32,
}

const TYPED_ARRAY_SPECS: [TypedArraySpec; TYPED_ARRAY_COUNT] = [
    TypedArraySpec {
        name: c"Uint8ClampedArray",
        shift: 0,
    },
    TypedArraySpec {
        name: c"Int8Array",
        shift: 0,
    },
    TypedArraySpec {
        name: c"Uint8Array",
        shift: 0,
    },
    TypedArraySpec {
        name: c"Int16Array",
        shift: 1,
    },
    TypedArraySpec {
        name: c"Uint16Array",
        shift: 1,
    },
    TypedArraySpec {
        name: c"Int32Array",
        shift: 2,
    },
    TypedArraySpec {
        name: c"Uint32Array",
        shift: 2,
    },
    TypedArraySpec {
        name: c"BigInt64Array",
        shift: 3,
    },
    TypedArraySpec {
        name: c"BigUint64Array",
        shift: 3,
    },
    TypedArraySpec {
        name: c"Float16Array",
        shift: 1,
    },
    TypedArraySpec {
        name: c"Float32Array",
        shift: 2,
    },
    TypedArraySpec {
        name: c"Float64Array",
        shift: 3,
    },
];

/// Atomic live byte counters shared between `ArrayBufferTracker`, `sab.rs`, and `memoryUsage`.
#[derive(Default)]
pub(crate) struct MemoryCounters {
    external_bytes: AtomicUsize,
    shared_bytes: AtomicUsize,
}

impl MemoryCounters {
    pub(crate) fn external_bytes(&self) -> usize {
        self.external_bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn shared_bytes(&self) -> usize {
        self.shared_bytes.load(Ordering::Relaxed)
    }

    fn sub_atomic(counter: &AtomicUsize, bytes: usize) {
        if bytes != 0 {
            let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_sub(bytes))
            });
        }
    }

    fn add_external(&self, bytes: usize) {
        if bytes != 0 {
            self.external_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn sub_external(&self, bytes: usize) {
        Self::sub_atomic(&self.external_bytes, bytes);
    }

    pub(crate) fn add_shared(&self, bytes: usize) {
        if bytes != 0 {
            self.shared_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub(crate) fn sub_shared(&self, bytes: usize) {
        Self::sub_atomic(&self.shared_bytes, bytes);
    }
}

/// Per-runtime byte counters and native constructor handles for `ArrayBuffer`
/// and `TypedArray` tracking.
pub(crate) struct ArrayBufferTracker {
    counters: Arc<MemoryCounters>,
    rt: Cell<*mut qjs::JSRuntime>,
    ab_ctor: Cell<qjs::JSValue>,
    native_ab_ctor: Cell<qjs::JSValue>,
    native_ta_ctors: Cell<[qjs::JSValue; TYPED_ARRAY_COUNT]>,
    sab_class_id: Cell<qjs::JSClassID>,
}

impl Default for ArrayBufferTracker {
    fn default() -> Self {
        Self {
            counters: Arc::new(MemoryCounters::default()),
            rt: Cell::new(ptr::null_mut()),
            ab_ctor: Cell::new(qjs::JS_UNDEFINED),
            native_ab_ctor: Cell::new(qjs::JS_UNDEFINED),
            native_ta_ctors: Cell::new([qjs::JS_UNDEFINED; TYPED_ARRAY_COUNT]),
            sab_class_id: Cell::new(qjs::JS_INVALID_CLASS_ID),
        }
    }
}

impl ArrayBufferTracker {
    pub(crate) fn counters(&self) -> Arc<MemoryCounters> {
        Arc::clone(&self.counters)
    }

    fn add_external(&self, bytes: usize) {
        self.counters.add_external(bytes);
    }

    fn sub_external(&self, bytes: usize) {
        self.counters.sub_external(bytes);
    }

    pub(crate) fn add_shared(&self, bytes: usize) {
        self.counters.add_shared(bytes);
    }

    pub(crate) fn sub_shared(&self, bytes: usize) {
        self.counters.sub_shared(bytes);
    }

    /// Releases retained constructor `JSValue`s before `JS_FreeRuntime` runs
    /// and unregisters the thread-local runtime mapping.
    pub(crate) fn clear_values(&self) {
        let rt = self.rt.replace(ptr::null_mut());
        if !rt.is_null() {
            unregister_tracker(rt);
            // SAFETY: `rt` is still live when called from `RQuickJsRuntime::drop`
            // (or on startup rollback) and every stored `JSValue` is owned here.
            unsafe {
                free_if_defined(rt, self.ab_ctor.replace(qjs::JS_UNDEFINED));
                free_if_defined(rt, self.native_ab_ctor.replace(qjs::JS_UNDEFINED));
                let ctors = self
                    .native_ta_ctors
                    .replace([qjs::JS_UNDEFINED; TYPED_ARRAY_COUNT]);
                for ctor in ctors {
                    free_if_defined(rt, ctor);
                }
            }
        }
    }
}

unsafe fn free_if_defined(rt: *mut qjs::JSRuntime, value: qjs::JSValue) {
    // SAFETY: `JS_IsUndefined` only inspects the value tag; `rt` is live.
    unsafe {
        if !qjs::JS_IsUndefined(value) {
            qjs::JS_FreeValueRT(rt, value);
        }
    }
}

thread_local! {
    /// Single-entry hot cache for the common case of one runtime per thread.
    static LAST_TRACKER: Cell<(*mut qjs::JSRuntime, *const ArrayBufferTracker)> =
        const { Cell::new((ptr::null_mut(), ptr::null())) };
    static TRACKERS: RefCell<Vec<(*mut qjs::JSRuntime, *const ArrayBufferTracker)>> =
        const { RefCell::new(Vec::new()) };
}

fn register_tracker(rt: *mut qjs::JSRuntime, tracker: *const ArrayBufferTracker) {
    LAST_TRACKER.set((rt, tracker));
    TRACKERS.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|entry| entry.0 == rt) {
            entry.1 = tracker;
        } else {
            list.push((rt, tracker));
        }
    });
}

fn unregister_tracker(rt: *mut qjs::JSRuntime) {
    LAST_TRACKER.with(|last| {
        if last.get().0 == rt {
            last.set((ptr::null_mut(), ptr::null()));
        }
    });
    TRACKERS.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(pos) = list.iter().position(|entry| entry.0 == rt) {
            list.swap_remove(pos);
        }
    });
}

#[inline]
unsafe fn lookup_tracker(ctx: *mut qjs::JSContext) -> Option<&'static ArrayBufferTracker> {
    // SAFETY: `ctx` is live for the duration of the QuickJS C callback.
    let rt = unsafe { qjs::JS_GetRuntime(ctx) };
    let (cached_rt, cached_ptr) = LAST_TRACKER.get();
    if cached_rt == rt && !cached_ptr.is_null() {
        // SAFETY: `cached_ptr` points to the `Box<ArrayBufferTracker>` owned
        // by the live `RQuickJsRuntime` for `rt`.
        return Some(unsafe { &*cached_ptr });
    }
    let ptr = TRACKERS.with(|list| {
        list.borrow()
            .iter()
            .find(|entry| entry.0 == rt)
            .map(|entry| entry.1)
    })?;
    LAST_TRACKER.set((rt, ptr));
    // SAFETY: `ptr` points to the `Box<ArrayBufferTracker>` owned by the live
    // `RQuickJsRuntime` for `rt`.
    Some(unsafe { &*ptr })
}

/// Writes `header` into the 16-byte-aligned start of a tracked buffer block.
///
/// # Safety
/// `base` must be 16-byte aligned and valid for writing `size_of::<TrackedHeader>()` bytes.
#[allow(
    clippy::cast_ptr_alignment,
    reason = "base is allocated with AB_ALIGN (16 bytes), matching TrackedHeader"
)]
const unsafe fn write_tracked_header(base: *mut u8, header: TrackedHeader) {
    // SAFETY: caller guarantees `base` is 16-byte aligned and writable.
    unsafe { base.cast::<TrackedHeader>().write(header) };
}

/// Reads the `TrackedHeader` stored at the 16-byte-aligned start of a tracked block.
///
/// # Safety
/// `base` must be 16-byte aligned and point to an initialized `TrackedHeader`.
#[allow(
    clippy::cast_ptr_alignment,
    reason = "base was allocated with AB_ALIGN (16 bytes), matching TrackedHeader"
)]
const unsafe fn read_tracked_header(base: *mut u8) -> TrackedHeader {
    // SAFETY: caller guarantees `base` is 16-byte aligned and initialized.
    unsafe { base.cast::<TrackedHeader>().read() }
}

fn alloc_tracked_data(tracker: &ArrayBufferTracker, len: usize) -> Option<*mut u8> {
    let alloc_size = len.max(1);
    let total = HEADER_SIZE.checked_add(alloc_size)?;
    let layout = Layout::from_size_align(total, AB_ALIGN).ok()?;
    // SAFETY: `layout` has non-zero size (`>= 17`) and 16-byte alignment.
    let base = unsafe { alloc_zeroed(layout) };
    if base.is_null() {
        return None;
    }
    // SAFETY: `base` is 16-byte aligned and large enough for `TrackedHeader`.
    unsafe {
        write_tracked_header(
            base,
            TrackedHeader {
                tracked_len: len,
                alloc_size,
            },
        );
    }
    tracker.add_external(len);
    // SAFETY: `HEADER_SIZE` is within the allocated block (`HEADER_SIZE + alloc_size`).
    Some(unsafe { base.add(HEADER_SIZE) })
}

unsafe fn free_tracked_data(tracker: &ArrayBufferTracker, data: *mut u8) {
    // SAFETY: `data` was returned by `alloc_tracked_data` at offset `HEADER_SIZE`.
    unsafe {
        let base = data.sub(HEADER_SIZE);
        let header = read_tracked_header(base);
        let layout = Layout::from_size_align_unchecked(HEADER_SIZE + header.alloc_size, AB_ALIGN);
        tracker.sub_external(header.tracked_len);
        dealloc(base, layout);
    }
}

unsafe extern "C" fn tracked_ab_realloc(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    ptr: *mut c_void,
    new_size: qjs::size_t,
) -> *mut c_void {
    if ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `opaque` is the `ArrayBufferTracker` pointer registered when
    // creating the buffer; `RQuickJsRuntime` keeps it alive past `JS_FreeRuntime`.
    let tracker = unsafe { &*opaque.cast::<ArrayBufferTracker>() };
    let data = ptr.cast::<u8>();
    if new_size == 0 {
        // SAFETY: `data` was allocated by `alloc_tracked_data` or a prior
        // resize in `tracked_ab_realloc`.
        unsafe { free_tracked_data(tracker, data) };
        return ptr::null_mut();
    }
    let Ok(new_len) = usize::try_from(new_size) else {
        return ptr::null_mut();
    };
    let Some(new_total) = HEADER_SIZE.checked_add(new_len) else {
        return ptr::null_mut();
    };
    if Layout::from_size_align(new_total, AB_ALIGN).is_err() {
        return ptr::null_mut();
    }
    // SAFETY: `data` sits at `base + HEADER_SIZE` with layout matching `header.alloc_size`.
    unsafe {
        let base = data.sub(HEADER_SIZE);
        let header = read_tracked_header(base);
        let old_layout =
            Layout::from_size_align_unchecked(HEADER_SIZE + header.alloc_size, AB_ALIGN);
        let new_base = realloc(base, old_layout, new_total);
        if new_base.is_null() {
            return ptr::null_mut();
        }
        write_tracked_header(
            new_base,
            TrackedHeader {
                tracked_len: new_len,
                alloc_size: new_len,
            },
        );
        if new_len >= header.tracked_len {
            tracker.add_external(new_len - header.tracked_len);
        } else {
            tracker.sub_external(header.tracked_len - new_len);
        }
        new_base.add(HEADER_SIZE).cast::<c_void>()
    }
}

unsafe fn create_tracked_array_buffer(
    ctx: *mut qjs::JSContext,
    tracker: &ArrayBufferTracker,
    len: usize,
    max_len: usize,
) -> qjs::JSValue {
    let Some(data) = alloc_tracked_data(tracker, len) else {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowOutOfMemory(ctx) };
    };
    let (Ok(qjs_len), Ok(qjs_max_len)) =
        (qjs::size_t::try_from(len), qjs::size_t::try_from(max_len))
    else {
        // SAFETY: `data` was just allocated by `alloc_tracked_data` and has not
        // been handed to QuickJS.
        unsafe { free_tracked_data(tracker, data) };
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowRangeError(ctx, c"invalid array buffer length".as_ptr()) };
    };
    let opaque = ptr::from_ref(tracker).cast_mut().cast::<c_void>();
    // SAFETY: `ctx` is live, `data` has at least `len.max(1)` initialized bytes,
    // and `tracked_ab_realloc` frees or resizes `data` with `opaque`.
    let value = unsafe {
        qjs::JS_NewArrayBuffer(
            ctx,
            data,
            qjs_len,
            qjs_max_len,
            Some(tracked_ab_realloc),
            opaque,
            false,
        )
    };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(value) } {
        // `JS_NewArrayBuffer` failed before attaching the opaque finalizer;
        // reclaim our allocation so we never leak bytes or counter state.
        // SAFETY: `data` was not attached to any live QuickJS object.
        unsafe { free_tracked_data(tracker, data) };
    }
    value
}

unsafe fn apply_subclass_prototype(
    ctx: *mut qjs::JSContext,
    obj: qjs::JSValue,
    new_target: qjs::JSValue,
    default_ctor: qjs::JSValue,
) -> qjs::JSValue {
    // SAFETY: Comparing raw `JSValue` bits/pointers for identical object check.
    let same_target = unsafe {
        qjs::JS_IsUndefined(new_target)
            || (qjs::JS_VALUE_GET_TAG(new_target) == qjs::JS_VALUE_GET_TAG(default_ctor)
                && qjs::JS_VALUE_GET_PTR(new_target) == qjs::JS_VALUE_GET_PTR(default_ctor))
    };
    if same_target {
        return obj;
    }
    // SAFETY: `ctx` is live and `new_target` is a constructor object.
    unsafe {
        let proto = qjs::JS_GetPropertyStr(ctx, new_target, c"prototype".as_ptr());
        if qjs::JS_IsException(proto) {
            qjs::JS_FreeValue(ctx, obj);
            return qjs::JS_EXCEPTION;
        }
        if qjs::JS_IsObject(proto) && qjs::JS_SetPrototype(ctx, obj, proto) < 0 {
            qjs::JS_FreeValue(ctx, proto);
            qjs::JS_FreeValue(ctx, obj);
            return qjs::JS_EXCEPTION;
        }
        qjs::JS_FreeValue(ctx, proto);
    }
    obj
}

unsafe extern "C" fn array_buffer_ctor(
    ctx: *mut qjs::JSContext,
    new_target: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
) -> qjs::JSValue {
    // SAFETY: `ctx` is live for the duration of this QuickJS constructor call.
    let Some(tracker) = (unsafe { lookup_tracker(ctx) }) else {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowInternalError(ctx, c"tracker missing".as_ptr()) };
    };
    let native_ctor = tracker.native_ab_ctor.get();
    if arg_count <= 0 {
        // SAFETY: `ctx`, `native_ctor`, and `new_target` are live; 0-byte AB needs no tracking.
        return unsafe {
            qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 0, ptr::null_mut())
        };
    }
    // SAFETY: `arg_count >= 1` guarantees `arg_values` points to at least `arg_count` values.
    let slice =
        unsafe { std::slice::from_raw_parts(arg_values, usize::try_from(arg_count).unwrap_or(0)) };
    let mut len: u64 = 0;
    // SAFETY: `ctx` is live and `slice[0]` is a valid `JSValue`.
    if unsafe { qjs::JS_ToIndex(ctx, &raw mut len, slice[0]) } < 0 {
        return qjs::JS_EXCEPTION;
    }
    let mut max_len: u64 = 0;
    let mut has_max_byte_length = false;
    // SAFETY: `JS_IsObject` only inspects the value tag.
    let has_options = slice.len() >= 2 && unsafe { qjs::JS_IsObject(slice[1]) };
    if has_options {
        // SAFETY: `slice[1]` is a live JS object.
        let val = unsafe { qjs::JS_GetPropertyStr(ctx, slice[1], c"maxByteLength".as_ptr()) };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(val) } {
            return qjs::JS_EXCEPTION;
        }
        // SAFETY: `JS_IsUndefined` only inspects the value tag.
        if !unsafe { qjs::JS_IsUndefined(val) } {
            has_max_byte_length = true;
            let mut max_u64: u64 = 0;
            // SAFETY: `val` is owned; read `maxByteLength` as index via `JS_ToIndex`.
            let rc = unsafe { qjs::JS_ToIndex(ctx, &raw mut max_u64, val) };
            // SAFETY: `val` is owned here.
            unsafe { qjs::JS_FreeValue(ctx, val) };
            if rc < 0 {
                return qjs::JS_EXCEPTION;
            }
            if len > max_u64 || max_u64 > MAX_ARRAY_BUFFER_LEN {
                // SAFETY: `ctx` is live.
                return unsafe {
                    qjs::JS_ThrowRangeError(ctx, c"invalid array buffer max length".as_ptr())
                };
            }
            max_len = max_u64;
        }
    }
    if len == 0 && max_len == 0 {
        // Pass already-coerced values so user `valueOf`/`maxByteLength` getters
        // are never evaluated twice (and cannot mutate between checks).
        if !has_max_byte_length {
            // SAFETY: `ctx`, `native_ctor`, and `new_target` are live; 0-byte fixed AB.
            return unsafe {
                qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 0, ptr::null_mut())
            };
        }
        // SAFETY: construct a temporary `{ maxByteLength: 0 }` object to preserve
        // `resizable === true` without re-reading user options.
        return unsafe {
            let opts = qjs::JS_NewObject(ctx);
            if qjs::JS_IsException(opts) {
                return qjs::JS_EXCEPTION;
            }
            let zero = qjs::JS_MKVAL(qjs::JS_TAG_INT, 0);
            if qjs::JS_DefinePropertyValueStr(
                ctx,
                opts,
                c"maxByteLength".as_ptr(),
                zero,
                c_int::try_from(qjs::JS_PROP_C_W_E).unwrap_or(0),
            ) < 0
            {
                qjs::JS_FreeValue(ctx, opts);
                return qjs::JS_EXCEPTION;
            }
            let mut coerced = [zero, opts];
            let ret =
                qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 2, coerced.as_mut_ptr());
            qjs::JS_FreeValue(ctx, opts);
            ret
        };
    }
    if len > MAX_ARRAY_BUFFER_LEN {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowRangeError(ctx, c"invalid array buffer length".as_ptr()) };
    }
    let (Ok(len_usize), Ok(max_usize)) = (usize::try_from(len), usize::try_from(max_len)) else {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowRangeError(ctx, c"invalid array buffer length".as_ptr()) };
    };
    // SAFETY: `ctx` is live and `len_usize`/`max_usize` are validated.
    let obj = unsafe { create_tracked_array_buffer(ctx, tracker, len_usize, max_usize) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(obj) } {
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `obj`, `new_target`, and `ab_ctor` are live in `ctx`.
    unsafe { apply_subclass_prototype(ctx, obj, new_target, tracker.ab_ctor.get()) }
}

/// Fast path for `new TypedArray(sameKindTypedArray)`: allocates a tracked
/// `ArrayBuffer`, copies the raw bytes, and wraps it in `new_target`.
/// Returns `None` if `source` cannot take the fast path (detached, 0-length, or error cleared).
unsafe fn try_clone_same_typed_array(
    ctx: *mut qjs::JSContext,
    tracker: &ArrayBufferTracker,
    native_ctor: qjs::JSValue,
    new_target: qjs::JSValue,
    source: qjs::JSValue,
) -> Option<qjs::JSValue> {
    let mut byte_offset: qjs::size_t = 0;
    let mut byte_len: qjs::size_t = 0;
    let mut bpe: qjs::size_t = 0;
    // SAFETY: `source` is a TypedArray in `ctx`.
    let src_ab = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            ctx,
            source,
            &raw mut byte_offset,
            &raw mut byte_len,
            &raw mut bpe,
        )
    };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(src_ab) } {
        // Clear exception and fall back to native constructor so it reports exact error.
        // SAFETY: an exception is pending in `ctx`.
        unsafe { qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx)) };
        return None;
    }
    let mut total_ab_len: qjs::size_t = 0;
    // SAFETY: `src_ab` is a live owned ArrayBuffer/SAB in `ctx`.
    let src_ptr = unsafe { qjs::JS_GetArrayBuffer(ctx, &raw mut total_ab_len, src_ab) };
    if src_ptr.is_null() {
        // Clear any pending exception (e.g. detached buffer) before falling back.
        // SAFETY: `ctx` is live and `src_ab` is owned here.
        unsafe {
            if qjs::JS_HasException(ctx) {
                qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            }
            qjs::JS_FreeValue(ctx, src_ab);
        }
        return None;
    }
    let ok_bounds = usize::try_from(byte_len).is_ok_and(|len| {
        len > 0
            && usize::try_from(byte_offset).is_ok_and(|off| {
                usize::try_from(total_ab_len).is_ok_and(|total| off.saturating_add(len) <= total)
            })
    });
    if !ok_bounds {
        // SAFETY: `src_ab` is owned here.
        unsafe { qjs::JS_FreeValue(ctx, src_ab) };
        return None;
    }
    let len = usize::try_from(byte_len).unwrap_or(0);
    let off = usize::try_from(byte_offset).unwrap_or(0);
    // SAFETY: allocate tracked buffer and copy bytes before releasing `src_ab`.
    let mut ab = unsafe { create_tracked_array_buffer(ctx, tracker, len, 0) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(ab) } {
        // SAFETY: `src_ab` is owned here.
        unsafe { qjs::JS_FreeValue(ctx, src_ab) };
        return Some(qjs::JS_EXCEPTION);
    }
    let mut dst_len: qjs::size_t = 0;
    // SAFETY: `ab` is a live tracked ArrayBuffer in `ctx`.
    let dst_ptr = unsafe { qjs::JS_GetArrayBuffer(ctx, &raw mut dst_len, ab) };
    if !dst_ptr.is_null() {
        // SAFETY: both slices are non-overlapping and `len` bytes in bounds.
        unsafe {
            ptr::copy_nonoverlapping(src_ptr.add(off), dst_ptr, len);
        }
    }
    // SAFETY: `src_ab` is owned here and no longer needed after copying.
    unsafe { qjs::JS_FreeValue(ctx, src_ab) };
    // SAFETY: wrap the tracked `ArrayBuffer` in the requested TypedArray/subclass.
    let ret = unsafe { qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 1, &raw mut ab) };
    // SAFETY: `ab` is owned here; `ret` holds its own reference.
    unsafe { qjs::JS_FreeValue(ctx, ab) };
    Some(ret)
}

unsafe extern "C" fn typed_array_ctor(
    ctx: *mut qjs::JSContext,
    new_target: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    magic: c_int,
) -> qjs::JSValue {
    let Some(kind) = usize::try_from(magic)
        .ok()
        .filter(|&kind| kind < TYPED_ARRAY_COUNT)
    else {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowInternalError(ctx, c"invalid typed array kind".as_ptr()) };
    };
    // SAFETY: `ctx` is live for the duration of this QuickJS constructor call.
    let Some(tracker) = (unsafe { lookup_tracker(ctx) }) else {
        // SAFETY: `ctx` is live.
        return unsafe { qjs::JS_ThrowInternalError(ctx, c"tracker missing".as_ptr()) };
    };
    let native_ctor = tracker.native_ta_ctors.get()[kind];
    if arg_count <= 0 {
        // SAFETY: 0-arg TypedArray has 0 bytes; delegate directly to native ctor.
        return unsafe {
            qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 0, ptr::null_mut())
        };
    }
    // SAFETY: `arg_count >= 1` guarantees `arg_values[0]` is readable.
    let first = unsafe { *arg_values };
    // SAFETY: `JS_IsObject` only inspects the value tag.
    if unsafe { qjs::JS_IsObject(first) } {
        // Fast path 1: `new TypedArray(existingArrayBuffer, offset, len)` (including
        // `new FastBuffer(allocPool, offset, len)` and `Buffer.prototype.subarray`).
        // The underlying ArrayBuffer is already tracked (or shared via `sab.rs`).
        // SAFETY: `first` is a live object; `JS_IsArrayBuffer`/`JS_GetClassID` only inspect it.
        let is_buffer = unsafe {
            qjs::JS_IsArrayBuffer(first) || qjs::JS_GetClassID(first) == tracker.sab_class_id.get()
        };
        if is_buffer {
            // SAFETY: delegates directly to the native C constructor with zero JS overhead.
            return unsafe {
                qjs::JS_CallConstructor2(ctx, native_ctor, new_target, arg_count, arg_values)
            };
        }

        // Fast path 2: copying from same-type TypedArray (`new Uint8Array(otherUint8Array)`).
        // SAFETY: `JS_GetTypedArrayType` only inspects `first`'s class id.
        let src_kind = unsafe { qjs::JS_GetTypedArrayType(first) };
        if src_kind == magic {
            // SAFETY: `ctx`, `tracker`, `native_ctor`, `new_target`, and `first` are live.
            let cloned =
                unsafe { try_clone_same_typed_array(ctx, tracker, native_ctor, new_target, first) };
            if let Some(cloned) = cloned {
                return cloned;
            }
        }

        // Other objects (iterables, array-likes, cross-type TypedArrays): delegate to native ctor.
        // SAFETY: `ctx`, `native_ctor`, `new_target`, `arg_values` are live.
        return unsafe {
            qjs::JS_CallConstructor2(ctx, native_ctor, new_target, arg_count, arg_values)
        };
    }

    // Length path: `new Uint8Array(len)` / `new FastBuffer(len)`.
    let mut len: u64 = 0;
    // SAFETY: `ctx` is live and `first` is a valid non-object `JSValue`.
    if unsafe { qjs::JS_ToIndex(ctx, &raw mut len, first) } < 0 {
        return qjs::JS_EXCEPTION;
    }
    if len == 0 {
        // SAFETY: 0-length view has 0 bytes to track; pass 0 args to avoid re-coercion.
        return unsafe {
            qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 0, ptr::null_mut())
        };
    }
    let Some(byte_len_usize) = len
        .checked_shl(TYPED_ARRAY_SPECS[kind].shift)
        .filter(|&bytes| bytes <= MAX_ARRAY_BUFFER_LEN)
        .and_then(|bytes| usize::try_from(bytes).ok())
    else {
        // Delegate overflow/out-of-range length to native constructor so QuickJS
        // throws its exact RangeError.
        // SAFETY: `ctx`, `native_ctor`, `new_target`, `arg_values` are live.
        return unsafe {
            qjs::JS_CallConstructor2(ctx, native_ctor, new_target, arg_count, arg_values)
        };
    };
    // SAFETY: `ctx` is live and `byte_len_usize` is within QuickJS limits.
    let mut ab = unsafe { create_tracked_array_buffer(ctx, tracker, byte_len_usize, 0) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(ab) } {
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `native_ctor` wraps `ab` into the requested TypedArray (or subclass `new_target`).
    let ret = unsafe { qjs::JS_CallConstructor2(ctx, native_ctor, new_target, 1, &raw mut ab) };
    // SAFETY: `ab` is owned locally; `ret` holds its own reference on success.
    unsafe { qjs::JS_FreeValue(ctx, ab) };
    ret
}

/// Rust equivalent of `QuickJS`'s inline `JS_NewCFunctionMagic` for
/// `JS_CFUNC_constructor_magic`.
///
/// # Safety
/// `ctx` must be a live `QuickJS` context pointer, and `name` must be a valid
/// NUL-terminated C string readable for the duration of this call.
unsafe fn new_c_constructor_magic(
    ctx: *mut qjs::JSContext,
    func: unsafe extern "C" fn(
        *mut qjs::JSContext,
        qjs::JSValue,
        c_int,
        *mut qjs::JSValue,
        c_int,
    ) -> qjs::JSValue,
    name: *const c_char,
    length: c_int,
    magic: c_int,
) -> qjs::JSValue {
    let cfunc = qjs::JSCFunctionType {
        constructor_magic: Some(func),
    };
    // SAFETY: `QuickJS`'s inline `JS_NewCFunctionMagic` writes `func` into the
    // `JSCFunctionType` union and passes `cfunc.generic` to `JS_NewCFunction2`.
    // When `cproto == JS_CFUNC_constructor_magic`, QuickJS stores the pointer
    // verbatim into `p->u.cfunc.c_function` and invokes it exclusively through
    // `generic_magic(ctx, new_target, argc, argv, magic)`, matching `func`'s ABI.
    // Caller guarantees `ctx` and `name` are live and valid.
    unsafe {
        qjs::JS_NewCFunction2(
            ctx,
            cfunc.generic,
            name,
            length,
            qjs::JSCFunctionEnum_JS_CFUNC_constructor_magic,
            magic,
        )
    }
}

/// Copies all own static properties (string and symbol keys, excluding
/// `length`, `name`, and `prototype`) from `from` to `to`.
unsafe fn copy_own_static_properties(
    ctx: *mut qjs::JSContext,
    from: qjs::JSValue,
    to: qjs::JSValue,
    skip: [qjs::JSAtom; 3],
) -> rquickjs::Result<()> {
    let mut tab: *mut qjs::JSPropertyEnum = ptr::null_mut();
    let mut len: u32 = 0;
    let mask = c_int::try_from(qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_SYMBOL_MASK).unwrap_or(0);
    // SAFETY: `ctx` and `from` are live; `JS_GetOwnPropertyNames` allocates `tab` on success.
    if unsafe { qjs::JS_GetOwnPropertyNames(ctx, &raw mut tab, &raw mut len, from, mask) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    let count = usize::try_from(len).unwrap_or(0);
    let mut result = Ok(());
    if !tab.is_null() {
        // SAFETY: `JS_GetOwnPropertyNames` initialized `count` entries in `tab`.
        let entries = unsafe { std::slice::from_raw_parts(tab, count) };
        for entry in entries {
            if skip.contains(&entry.atom) {
                continue;
            }
            // SAFETY: `ctx`, `from`, `to`, and `entry.atom` are live.
            let copied = unsafe { copy_own_property(ctx, from, to, entry.atom) };
            if let Err(error) = copied {
                result = Err(error);
                break;
            }
        }
        // SAFETY: `tab` and its atoms were allocated by `JS_GetOwnPropertyNames`.
        unsafe { qjs::JS_FreePropertyEnum(ctx, tab, len) };
    }
    result
}
/// Copies an own property descriptor (value or accessor) from `from` to `to`.
unsafe fn copy_own_property(
    ctx: *mut qjs::JSContext,
    from: qjs::JSValue,
    to: qjs::JSValue,
    atom: qjs::JSAtom,
) -> rquickjs::Result<()> {
    let mut desc = MaybeUninit::<qjs::JSPropertyDescriptor>::uninit();
    // SAFETY: `ctx`, `from`, and `atom` are live.
    let found = unsafe { qjs::JS_GetOwnProperty(ctx, desc.as_mut_ptr(), from, atom) };
    if found < 0 {
        return Err(rquickjs::Error::Exception);
    }
    if found == 0 {
        return Ok(());
    }
    // SAFETY: `JS_GetOwnProperty` initialized `desc` when returning `1`.
    let desc = unsafe { desc.assume_init() };
    let desc_flags = desc.flags.cast_unsigned();
    let flags = desc_flags
        | qjs::JS_PROP_HAS_CONFIGURABLE
        | qjs::JS_PROP_HAS_ENUMERABLE
        | if (desc_flags & qjs::JS_PROP_GETSET) != 0 {
            qjs::JS_PROP_HAS_GET | qjs::JS_PROP_HAS_SET
        } else {
            qjs::JS_PROP_HAS_VALUE | qjs::JS_PROP_HAS_WRITABLE
        };
    // SAFETY: `ctx`, `to`, `atom`, and `desc` fields are live; `JS_DefineProperty` borrows them.
    let rc = unsafe {
        qjs::JS_DefineProperty(
            ctx,
            to,
            atom,
            desc.value,
            desc.getter,
            desc.setter,
            c_int::try_from(flags).unwrap_or(0),
        )
    };
    // SAFETY: free the owned descriptor references returned by `JS_GetOwnProperty`.
    unsafe {
        qjs::JS_FreeValue(ctx, desc.value);
        qjs::JS_FreeValue(ctx, desc.getter);
        qjs::JS_FreeValue(ctx, desc.setter);
    }
    if rc < 0 {
        return Err(rquickjs::Error::Exception);
    }
    Ok(())
}

/// Looks up `QuickJS`'s internal `SharedArrayBuffer` class id without `ctx.eval`.
pub(crate) fn probe_sab_class_id(ctx: &Ctx<'_>) -> Option<qjs::JSClassID> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live; construct a 0-byte `SharedArrayBuffer` directly
    // via C API without invoking the JS parser.
    unsafe {
        let global = qjs::JS_GetGlobalObject(ctx_ptr);
        let sab_ctor = qjs::JS_GetPropertyStr(ctx_ptr, global, c"SharedArrayBuffer".as_ptr());
        qjs::JS_FreeValue(ctx_ptr, global);
        if qjs::JS_IsException(sab_ctor) {
            qjs::JS_FreeValue(ctx_ptr, qjs::JS_GetException(ctx_ptr));
            return None;
        }
        if !qjs::JS_IsFunction(ctx_ptr, sab_ctor) {
            qjs::JS_FreeValue(ctx_ptr, sab_ctor);
            return None;
        }
        let mut zero = qjs::JS_MKVAL(qjs::JS_TAG_INT, 0);
        let instance = qjs::JS_CallConstructor(ctx_ptr, sab_ctor, 1, &raw mut zero);
        qjs::JS_FreeValue(ctx_ptr, sab_ctor);
        if qjs::JS_IsException(instance) {
            qjs::JS_FreeValue(ctx_ptr, qjs::JS_GetException(ctx_ptr));
            return None;
        }
        let class_id = qjs::JS_GetClassID(instance);
        qjs::JS_FreeValue(ctx_ptr, instance);
        (class_id != qjs::JS_INVALID_CLASS_ID).then_some(class_id)
    }
}

unsafe fn install_array_buffer_ctor(
    ctx_ptr: *mut qjs::JSContext,
    global: qjs::JSValue,
    tracker: &ArrayBufferTracker,
    flags: c_int,
    skip: [qjs::JSAtom; 3],
) -> rquickjs::Result<()> {
    // SAFETY: caller guarantees `ctx_ptr` and `global` are live.
    unsafe {
        let native_ab = qjs::JS_GetPropertyStr(ctx_ptr, global, c"ArrayBuffer".as_ptr());
        if qjs::JS_IsException(native_ab) {
            return Err(rquickjs::Error::Exception);
        }
        tracker.native_ab_ctor.set(native_ab);
        let ab_proto = qjs::JS_GetPropertyStr(ctx_ptr, native_ab, c"prototype".as_ptr());
        if qjs::JS_IsException(ab_proto) {
            return Err(rquickjs::Error::Exception);
        }
        let ab_ctor = qjs::JS_NewCFunction2(
            ctx_ptr,
            Some(array_buffer_ctor),
            c"ArrayBuffer".as_ptr(),
            1,
            qjs::JSCFunctionEnum_JS_CFUNC_constructor,
            0,
        );
        if qjs::JS_IsException(ab_ctor) {
            qjs::JS_FreeValue(ctx_ptr, ab_proto);
            return Err(rquickjs::Error::Exception);
        }
        if qjs::JS_SetConstructor(ctx_ptr, ab_ctor, ab_proto) < 0 {
            qjs::JS_FreeValue(ctx_ptr, ab_proto);
            qjs::JS_FreeValue(ctx_ptr, ab_ctor);
            return Err(rquickjs::Error::Exception);
        }
        qjs::JS_FreeValue(ctx_ptr, ab_proto);

        if let Err(error) = copy_own_static_properties(ctx_ptr, native_ab, ab_ctor, skip) {
            qjs::JS_FreeValue(ctx_ptr, ab_ctor);
            return Err(error);
        }

        tracker.ab_ctor.set(qjs::JS_DupValue(ctx_ptr, ab_ctor));
        if qjs::JS_DefinePropertyValueStr(ctx_ptr, global, c"ArrayBuffer".as_ptr(), ab_ctor, flags)
            < 0
        {
            return Err(rquickjs::Error::Exception);
        }
        Ok(())
    }
}

unsafe fn install_typed_array_ctors(
    ctx_ptr: *mut qjs::JSContext,
    global: qjs::JSValue,
    tracker: &ArrayBufferTracker,
    flags: c_int,
    skip: [qjs::JSAtom; 3],
) -> rquickjs::Result<()> {
    // SAFETY: caller guarantees `ctx_ptr` and `global` are live.
    unsafe {
        let mut native_ctors = [qjs::JS_UNDEFINED; TYPED_ARRAY_COUNT];
        let install_tas = (|| -> rquickjs::Result<()> {
            for (index, spec) in TYPED_ARRAY_SPECS.iter().enumerate() {
                let native_ta = qjs::JS_GetPropertyStr(ctx_ptr, global, spec.name.as_ptr());
                if qjs::JS_IsException(native_ta) {
                    return Err(rquickjs::Error::Exception);
                }
                if !qjs::JS_IsFunction(ctx_ptr, native_ta) {
                    qjs::JS_FreeValue(ctx_ptr, native_ta);
                    continue;
                }
                native_ctors[index] = native_ta;
                let ta_proto = qjs::JS_GetPropertyStr(ctx_ptr, native_ta, c"prototype".as_ptr());
                if qjs::JS_IsException(ta_proto) {
                    return Err(rquickjs::Error::Exception);
                }
                let parent_proto = qjs::JS_GetPrototype(ctx_ptr, native_ta);
                if qjs::JS_IsException(parent_proto) {
                    qjs::JS_FreeValue(ctx_ptr, ta_proto);
                    return Err(rquickjs::Error::Exception);
                }
                let ta_ctor = new_c_constructor_magic(
                    ctx_ptr,
                    typed_array_ctor,
                    spec.name.as_ptr(),
                    3,
                    c_int::try_from(index).unwrap_or(0),
                );
                if qjs::JS_IsException(ta_ctor) {
                    qjs::JS_FreeValue(ctx_ptr, ta_proto);
                    qjs::JS_FreeValue(ctx_ptr, parent_proto);
                    return Err(rquickjs::Error::Exception);
                }
                let set_proto_rc = qjs::JS_SetPrototype(ctx_ptr, ta_ctor, parent_proto);
                qjs::JS_FreeValue(ctx_ptr, parent_proto);
                if set_proto_rc < 0 {
                    qjs::JS_FreeValue(ctx_ptr, ta_proto);
                    qjs::JS_FreeValue(ctx_ptr, ta_ctor);
                    return Err(rquickjs::Error::Exception);
                }
                let set_ctor_rc = qjs::JS_SetConstructor(ctx_ptr, ta_ctor, ta_proto);
                qjs::JS_FreeValue(ctx_ptr, ta_proto);
                if set_ctor_rc < 0 {
                    qjs::JS_FreeValue(ctx_ptr, ta_ctor);
                    return Err(rquickjs::Error::Exception);
                }
                if let Err(err) = copy_own_static_properties(ctx_ptr, native_ta, ta_ctor, skip) {
                    qjs::JS_FreeValue(ctx_ptr, ta_ctor);
                    return Err(err);
                }
                if qjs::JS_DefinePropertyValueStr(
                    ctx_ptr,
                    global,
                    spec.name.as_ptr(),
                    ta_ctor,
                    flags,
                ) < 0
                {
                    return Err(rquickjs::Error::Exception);
                }
            }
            Ok(())
        })();
        tracker.native_ta_ctors.set(native_ctors);
        install_tas
    }
}

/// Replaces `globalThis.ArrayBuffer` and all 12 `TypedArray` constructors with
/// zero-overhead native C constructors tracked by `tracker`.
pub(crate) fn install_array_buffer_tracker(
    ctx: &Ctx<'_>,
    tracker: &ArrayBufferTracker,
) -> rquickjs::Result<()> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and belongs to a single `JSRuntime`.
    let rt = unsafe { qjs::JS_GetRuntime(ctx_ptr) };
    tracker.rt.set(rt);
    register_tracker(rt, ptr::from_ref(tracker));

    if let Some(sab_class_id) = probe_sab_class_id(ctx) {
        tracker.sab_class_id.set(sab_class_id);
    }

    let flags = c_int::try_from(qjs::JS_PROP_WRITABLE | qjs::JS_PROP_CONFIGURABLE).unwrap_or(0);
    // SAFETY: `ctx_ptr` is live for the entire installation sequence below.
    unsafe {
        let global = qjs::JS_GetGlobalObject(ctx_ptr);
        let skip = [
            qjs::JS_NewAtom(ctx_ptr, c"length".as_ptr()),
            qjs::JS_NewAtom(ctx_ptr, c"name".as_ptr()),
            qjs::JS_NewAtom(ctx_ptr, c"prototype".as_ptr()),
        ];
        let result = install_array_buffer_ctor(ctx_ptr, global, tracker, flags, skip)
            .and_then(|()| install_typed_array_ctors(ctx_ptr, global, tracker, flags, skip));
        for atom in skip {
            qjs::JS_FreeAtom(ctx_ptr, atom);
        }
        qjs::JS_FreeValue(ctx_ptr, global);
        if result.is_err() {
            tracker.clear_values();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use crate::{OpValue, RuntimeCore};

    #[test]
    fn magic_typed_array_ctors_match_all_12_kinds_and_multi_runtime_lookup() {
        let mut rt_a = RuntimeCore::new().expect("rt_a");
        let mut rt_b = RuntimeCore::new().expect("rt_b");

        let script = r"
            const specs = [
                [Uint8ClampedArray, 1, 7],
                [Int8Array, 1, -7],
                [Uint8Array, 1, 200],
                [Int16Array, 2, -1234],
                [Uint16Array, 2, 54321],
                [Int32Array, 4, -123456],
                [Uint32Array, 4, 3000000000],
                [BigInt64Array, 8, -99n],
                [BigUint64Array, 8, 99n],
                [Float16Array, 2, 1.5],
                [Float32Array, 4, 2.5],
                [Float64Array, 8, 3.25],
            ];
            for (const [Ctor, bpe, sample] of specs) {
                const a = new Ctor(4);
                if (a.byteLength !== 4 * bpe) throw new Error(Ctor.name + ' byteLength');
                a[2] = sample;
                const b = new Ctor(a);
                if (b.byteLength !== 4 * bpe || b[2] !== a[2] || b.buffer === a.buffer) {
                    throw new Error(Ctor.name + ' clone');
                }
                let threw = false;
                try { Ctor(4); } catch (err) { threw = err instanceof TypeError; }
                if (!threw) throw new Error(Ctor.name + ' without new');
                class Sub extends Ctor {}
                const s = new Sub(2);
                if (!(s instanceof Sub) || !(s instanceof Ctor) || s.byteLength !== 2 * bpe) {
                    throw new Error(Ctor.name + ' subclass');
                }
            }
            'ok'
        ";

        assert_eq!(
            rt_a.evaluate(script).expect("rt_a eval"),
            OpValue::Text("ok".to_owned())
        );
        assert_eq!(
            rt_b.evaluate(script).expect("rt_b eval"),
            OpValue::Text("ok".to_owned())
        );
        // Re-evaluate on `rt_a` after `rt_b` to exercise the thread-local fallback path.
        assert_eq!(
            rt_a.evaluate("new Float64Array(3).byteLength")
                .expect("rt_a again"),
            OpValue::Number(24.0)
        );
        drop(rt_b);
        assert_eq!(
            rt_a.evaluate("new Uint16Array(5).byteLength")
                .expect("rt_a after drop"),
            OpValue::Number(10.0)
        );
    }
}
