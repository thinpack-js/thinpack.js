//! Linear memory handles.

use std::fmt;
use std::ptr;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawMemory};
use crate::imports::Extern;

/// WebAssembly memory page size in bytes (64 KiB).
pub const PAGE_SIZE: usize = 65_536;

/// An owned exported linear memory handle.
///
/// Memory is shared mutable state by WebAssembly's design. This wrapper does
/// not hand out Rust references into memory; use [`Memory::read`],
/// [`Memory::write`], or the raw [`Memory::data_ptr`] helper for a zero-copy
/// view. Unpatched WAMR may relocate linear memory when a wasm `memory.grow`
/// executes, so a pointer from [`Memory::data_ptr`] must be refreshed after
/// calls that can grow memory.
pub struct Memory {
    raw: *mut RawMemory,
    _store: Rc<StoreInner>,
    _imports: Option<Rc<Vec<Extern>>>,
}

impl fmt::Debug for Memory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Memory")
            .field("pages", &self.size())
            .field("bytes", &self.data_size())
            .finish_non_exhaustive()
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this handle and non-null.
        unsafe { ffi::wasm_memory_delete(self.raw) };
    }
}

impl Memory {
    pub(crate) const fn from_export(
        raw: *mut RawMemory,
        store: Rc<StoreInner>,
        imports: Rc<Vec<Extern>>,
    ) -> Self {
        Self {
            raw,
            _store: store,
            _imports: Some(imports),
        }
    }

    /// Returns the current memory size in pages.
    #[must_use]
    pub fn size(&self) -> u32 {
        // SAFETY: `self.raw` is a live memory handle.
        unsafe { ffi::wasm_memory_size(self.raw) }
    }

    /// Returns the current memory size in bytes.
    #[must_use]
    pub fn data_size(&self) -> usize {
        // SAFETY: `self.raw` is a live memory handle.
        unsafe { ffi::wasm_memory_data_size(self.raw) }
    }

    /// Returns the base pointer of the linear memory, or null when unavailable.
    ///
    /// Unpatched WAMR may move the base when wasm code executes `memory.grow`,
    /// so the pointer is only valid until the next call into the instance or a
    /// memory growth. Dereferencing it is unsafe; the caller must stay within
    /// [`Memory::data_size`] bytes and must not create aliasing Rust references
    /// while another operation writes the memory.
    #[must_use]
    pub fn data_ptr(&self) -> *mut u8 {
        // SAFETY: `self.raw` is a live memory handle; WAMR returns the base
        // pointer of the instance's linear memory.
        unsafe { ffi::wasm_memory_data(self.raw) }
    }

    fn checked_range_ptr(&self, offset: usize, len: usize) -> Result<Option<*mut u8>, Error> {
        let size = self.data_size();
        if offset.checked_add(len).is_none_or(|end| end > size) {
            return Err(Error::MemoryOutOfBounds { offset, len, size });
        }
        if len == 0 {
            return Ok(None);
        }
        let data = self.data_ptr();
        if data.is_null() {
            return Err(Error::InvalidMetadata);
        }
        // SAFETY: `offset + len <= size` was validated above and `data` points
        // to at least `size` bytes owned by the live instance.
        Ok(Some(unsafe { data.add(offset) }))
    }

    /// Copies `len` bytes starting at `offset` into a new vector.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemoryOutOfBounds`] if the range exceeds the current
    /// memory size.
    pub fn read(&self, offset: usize, len: usize) -> Result<Vec<u8>, Error> {
        let Some(src) = self.checked_range_ptr(offset, len)? else {
            return Ok(Vec::new());
        };
        let mut bytes = Vec::with_capacity(len);
        // SAFETY: `checked_range_ptr` validated that `src` points to at least
        // `len` readable bytes of live linear memory, `bytes` has capacity for
        // `len` bytes without overlapping wasm memory, and `copy_nonoverlapping`
        // initializes all `len` bytes before `set_len`.
        unsafe {
            ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), len);
            bytes.set_len(len);
        }
        Ok(bytes)
    }

    /// Copies `bytes` to `offset` in linear memory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemoryOutOfBounds`] if the range exceeds the current
    /// memory size.
    pub fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        let Some(dst) = self.checked_range_ptr(offset, bytes.len())? else {
            return Ok(());
        };
        // SAFETY: `checked_range_ptr` validated that `dst` points to at least
        // `bytes.len()` writable bytes of live linear memory, which cannot
        // overlap the borrowed slice `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
        Ok(())
    }

    /// Grows memory by `delta` pages and returns the previous page count.
    ///
    /// Upstream WAMR 2.4.6's wasm-c-api does not implement host-side
    /// `wasm_memory_grow` (it always reports failure), so this method currently
    /// returns [`Error::MemoryGrowFailed`] for every call. Modules can still
    /// grow memory via the wasm `memory.grow` instruction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MemoryGrowFailed`] if the memory cannot grow (which is
    /// always the case with unpatched WAMR).
    pub fn grow(&self, delta: u32) -> Result<u32, Error> {
        let previous = self.size();
        // SAFETY: `self.raw` is a live memory handle.
        if unsafe { ffi::wasm_memory_grow(self.raw, delta) } {
            Ok(previous)
        } else {
            Err(Error::MemoryGrowFailed)
        }
    }
}
