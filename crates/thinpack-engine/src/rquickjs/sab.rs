//! Process-global backing-store registry for `QuickJS` `SharedArrayBuffer`s.
//!
//! `QuickJS` identifies shared backing stores by raw pointer inside its object
//! wire format, so every runtime in the process must agree on allocation,
//! reference counting and deallocation. The registry below owns allocations made
//! through `sab_alloc` and tolerates foreign pointers (for example buffers created
//! through `JS_NewArrayBuffer(..., is_shared = true)` / `ArrayBuffer::from_source_shared`).

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::c_void;
use std::ptr;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use rquickjs::Ctx;
use rquickjs::qjs;
use rquickjs::qjs::size_t;
use rustc_hash::FxHashMap;

use super::ab_tracker::ArrayBufferTracker;

/// Alignment sufficient for `Atomics` and all built-in typed array element types.
const SAB_ALIGNMENT: usize = 16;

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

unsafe extern "C" fn sab_alloc(opaque: *mut c_void, size: size_t) -> *mut c_void {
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

/// Installs the process-global shared backing-store functions on the context's runtime.
///
/// Must run before any JavaScript executes in the runtime so both JS-created and
/// deserialized `SharedArrayBuffer`s use the shared registry.
pub(crate) fn install_shared_array_buffer_hooks(ctx: &Ctx<'_>, tracker: &ArrayBufferTracker) {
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
    unsafe {
        let runtime = qjs::JS_GetRuntime(ctx_ptr);
        qjs::JS_SetSharedArrayBufferFunctions(runtime, &raw const functions);
        qjs::JS_SetCanBlock(runtime, true);
    }
}
