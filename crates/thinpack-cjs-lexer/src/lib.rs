//! Node's `merve` lexer for `CommonJS` named exports.
//!
//! Vendored from `deps/merve` at the Node tag this repository tracks (MIT). Node calls
//! the same lexer from `src/node_cjs_lexer.cc`; using it keeps the export set identical
//! to `cjs-module-lexer` instead of maintaining a JavaScript tokenizer.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::os::raw::c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct MerveString {
    data: *const c_char,
    length: usize,
}

#[repr(C)]
struct MerveErrorLoc {
    line: u32,
    column: u32,
}

// SAFETY: these are the C functions exported by the vendored `merve.cpp`; the
// signatures mirror `merve_c.h`.
unsafe extern "C" {
    fn merve_parse_commonjs(
        input: *const c_char,
        length: usize,
        out_err: *mut MerveErrorLoc,
    ) -> *mut c_void;
    fn merve_is_valid(result: *mut c_void) -> bool;
    fn merve_free(result: *mut c_void);
    fn merve_get_exports_count(result: *mut c_void) -> usize;
    fn merve_get_export_name(result: *mut c_void, index: usize) -> MerveString;
    fn merve_get_reexports_count(result: *mut c_void) -> usize;
    fn merve_get_reexport_name(result: *mut c_void, index: usize) -> MerveString;
}

struct MerveHandle(*mut c_void);

impl Drop for MerveHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `merve_parse_commonjs` and is
            // owned exclusively by this guard.
            unsafe { merve_free(self.0) };
        }
    }
}

/// The named exports and re-export specifiers a `CommonJS` source exposes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Analysis {
    pub exports: BTreeSet<String>,
    pub reexports: Vec<String>,
}

/// Minimal Itanium C++ allocation runtime for the exception-free vendored
/// `merve` lexer. Packed apps provide these symbols themselves instead of
/// loading a platform `libstdc++`, which also removes a large shared-library
/// dependency from startup.
#[cfg(target_os = "linux")]
mod cxx_runtime {
    use std::ffi::c_void;

    // Keep these symbols out of `.dynsym` so builds that also link
    // `libstdc++.so.6` (such as unoptimized debug/test binaries) do not
    // interpose the C++ runtime's global allocation or throw helpers.
    std::arch::global_asm!(
        ".hidden _Znwm",
        ".hidden _ZnwmRKSt9nothrow_t",
        ".hidden _ZdlPvm",
        ".hidden _ZdlPv",
        ".hidden _ZSt7nothrow",
        ".hidden _ZSt20__throw_length_errorPKc",
        ".hidden _ZSt17__throw_bad_allocv",
    );

    // SAFETY: these are the standard C allocation functions from the linked
    // libc; `malloc` returns memory aligned for `max_align_t` (16 bytes on the
    // Linux targets Thinpack supports), matching C++ `operator new`.
    unsafe extern "C" {
        fn malloc(size: usize) -> *mut c_void;
        fn free(pointer: *mut c_void);
    }

    fn allocate(size: usize) -> *mut c_void {
        // SAFETY: `malloc` accepts any size; `max(1)` preserves a non-null
        // distinct allocation for zero-sized C++ requests.
        unsafe { malloc(size.max(1)) }
    }

    #[unsafe(export_name = "_Znwm")]
    pub(crate) extern "C" fn operator_new(size: usize) -> *mut c_void {
        let pointer = allocate(size);
        if pointer.is_null() {
            std::process::abort();
        }
        pointer
    }

    #[unsafe(export_name = "_ZnwmRKSt9nothrow_t")]
    pub(crate) extern "C" fn operator_new_nothrow(size: usize) -> *mut c_void {
        allocate(size)
    }

    #[unsafe(export_name = "_ZdlPvm")]
    pub(crate) extern "C" fn operator_delete_sized(pointer: *mut c_void, _size: usize) {
        // SAFETY: `pointer` came from `operator_new`/`malloc` and is freed once.
        unsafe { free(pointer) };
    }

    #[unsafe(export_name = "_ZdlPv")]
    pub(crate) extern "C" fn operator_delete(pointer: *mut c_void) {
        // SAFETY: `pointer` came from `operator_new`/`malloc` and is freed once.
        unsafe { free(pointer) };
    }

    #[unsafe(export_name = "_ZSt7nothrow")]
    static NOTHROW: u8 = 0;

    #[unsafe(export_name = "_ZSt20__throw_length_errorPKc")]
    pub(crate) extern "C" fn throw_length_error(_message: *const i8) -> ! {
        std::process::abort()
    }

    #[unsafe(export_name = "_ZSt17__throw_bad_allocv")]
    pub(crate) extern "C" fn throw_bad_alloc() -> ! {
        std::process::abort()
    }
}

/// Parse `source` the way Node's `cjs-module-lexer` does.
///
/// Invalid source produces an empty analysis, matching the previous tokenizer: the
/// module will fail when it executes, not while its exports are discovered.
#[must_use]
pub fn analyze(source: &str) -> Analysis {
    // Named exports and re-exports require one of these lexer patterns.
    if !source.contains("exports") && !source.contains("Object") && !source.contains("_export") {
        return Analysis::default();
    }
    let mut error = MerveErrorLoc { line: 0, column: 0 };
    // SAFETY: the pointer/length pair describes `source` for the duration of the call,
    // and `MerveHandle` frees the returned handle on drop (before `source` drops).
    let handle = MerveHandle(unsafe {
        merve_parse_commonjs(source.as_ptr().cast(), source.len(), &raw mut error)
    });
    // SAFETY: `handle.0` is either null or a live result owned by `handle`.
    if handle.0.is_null() || !unsafe { merve_is_valid(handle.0) } {
        return Analysis::default();
    }

    let mut analysis = Analysis::default();
    // SAFETY: `handle.0` is a valid analysis result and `source` stays live.
    let exports = unsafe { merve_get_exports_count(handle.0) };
    for index in 0..exports {
        // SAFETY: `index` is below the count just read, and the handle stays live.
        if let Some(name) = unsafe { string_at(merve_get_export_name(handle.0, index)) } {
            analysis.exports.insert(name);
        }
    }
    // SAFETY: `handle.0` is a valid analysis result and `source` stays live.
    let reexports = unsafe { merve_get_reexports_count(handle.0) };
    analysis.reexports.reserve(reexports);
    for index in 0..reexports {
        // SAFETY: `index` is below the count just read, and the handle stays live.
        if let Some(name) = unsafe { string_at(merve_get_reexport_name(handle.0, index)) } {
            analysis.reexports.push(name);
        }
    }
    analysis
}

/// # Safety
///
/// `value` must come from a live `merve_analysis` handle.
unsafe fn string_at(value: MerveString) -> Option<String> {
    if value.data.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a live handle, whose strings stay valid until it is
    // freed; `length` is the byte length of that string.
    let bytes = unsafe { std::slice::from_raw_parts(value.data.cast::<u8>(), value.length) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::analyze;

    #[test]
    fn finds_named_exports_and_reexports() {
        let analysis = analyze(
            "module.exports.a = 1;\nmodule.exports.b = 2;\nmodule.exports = require('./cjs');\n",
        );
        assert!(analysis.exports.contains("a"));
        assert!(analysis.exports.contains("b"));
        assert_eq!(analysis.reexports, vec!["./cjs"]);
    }

    #[test]
    fn invalid_source_has_no_exports() {
        assert!(analyze("function (").exports.is_empty());
    }
}
