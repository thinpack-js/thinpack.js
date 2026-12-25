//! Linear memory handles.

use std::fmt;
use std::ptr;
use std::rc::Rc;

use crate::engine::StoreInner;
use crate::error::Error;
use crate::ffi::{self, RawMemory};
use crate::imports::Extern;
use crate::types::{Limits, MemoryType};

/// WebAssembly memory page size in bytes (64 KiB).
pub const PAGE_SIZE: usize = 65_536;

/// An owned exported or host-created linear memory handle.
///
/// Memory is shared mutable state by WebAssembly's design. This wrapper does
/// not hand out Rust references into memory; use [`Memory::read`],
/// [`Memory::write`], or the raw [`Memory::data_ptr`] helper for a zero-copy
/// view. WAMR may relocate linear memory when a `memory.grow` executes, so a
/// pointer from [`Memory::data_ptr`] must be refreshed after calls that can
/// grow memory.
pub struct Memory {
    raw: *mut RawMemory,
    max_pages: Option<u32>,
    store: Rc<StoreInner>,
    imports: Option<Rc<Vec<Extern>>>,
}

impl fmt::Debug for Memory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Memory")
            .field("pages", &self.size())
            .field("max_pages", &self.max_pages)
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
        max_pages: Option<u32>,
        store: Rc<StoreInner>,
        imports: Rc<Vec<Extern>>,
    ) -> Self {
        Self {
            raw,
            max_pages,
            store,
            imports: Some(imports),
        }
    }

    pub(crate) const fn from_host(
        raw: *mut RawMemory,
        max_pages: Option<u32>,
        store: Rc<StoreInner>,
    ) -> Self {
        Self {
            raw,
            max_pages,
            store,
            imports: None,
        }
    }

    pub(crate) fn as_extern_ptr(&self) -> *mut ffi::RawExtern {
        // SAFETY: `self.raw` is a live memory handle; the C helper only
        // reinterprets the pointer as its common extern header.
        unsafe { ffi::wasm_memory_as_extern(self.raw) }
    }

    pub(crate) const fn store_ref(&self) -> &Rc<StoreInner> {
        &self.store
    }

    pub(crate) const fn max_pages(&self) -> Option<u32> {
        self.max_pages
    }

    /// Creates another handle referencing the same underlying linear memory.
    ///
    /// Both handles observe each other's writes and `grow` updates, allowing a
    /// single host or exported memory to be imported into multiple instances
    /// while remaining accessible on the host.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AllocationFailed`] if WAMR cannot clone the memory
    /// handle wrapper.
    pub fn try_clone(&self) -> Result<Self, Error> {
        // SAFETY: `self.raw` is a live memory handle owned by `self`.
        let copy = unsafe { ffi::wasm_memory_copy(self.raw) };
        if copy.is_null() {
            return Err(Error::AllocationFailed);
        }
        Ok(Self {
            raw: copy,
            max_pages: self.max_pages,
            store: Rc::clone(&self.store),
            imports: self.imports.clone(),
        })
    }

    /// Returns the memory's current type (current page count as `min` and
    /// declared maximum, if any).
    #[must_use]
    pub fn ty(&self) -> MemoryType {
        MemoryType {
            limits: Limits {
                min: self.size(),
                max: self.max_pages,
            },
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

    /// Returns the base pointer of the linear memory, or null when unavailable
    /// (for example when the memory has 0 pages).
    ///
    /// WAMR may move the base when wasm or host code grows memory, so the
    /// pointer is only valid until the next call into an instance or a memory
    /// growth. Dereferencing it is unsafe; the caller must stay within
    /// [`Memory::data_size`] bytes and must not create aliasing Rust references
    /// while another operation writes the memory.
    #[must_use]
    pub fn data_ptr(&self) -> *mut u8 {
        // SAFETY: `self.raw` is a live memory handle; WAMR returns the base
        // pointer of the linear memory.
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
        // to at least `size` bytes owned by the live memory.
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
    /// # Errors
    ///
    /// Returns [`Error::MemoryGrowFailed`] if the requested growth exceeds the
    /// memory's maximum page limit, fails to allocate, or runs against an
    /// unpatched WAMR library whose `wasm_memory_grow` stub always fails.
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
