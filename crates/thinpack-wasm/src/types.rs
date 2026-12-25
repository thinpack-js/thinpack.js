//! WebAssembly type, import and export metadata.

use std::slice;

use crate::error::Error;
use crate::ffi::{
    self, RawExportType, RawExternType, RawFuncType, RawImportType, RawLimits, RawMemoryType,
    RawModule, RawVec, WASM_EXTERN_FUNC, WASM_EXTERN_GLOBAL, WASM_EXTERN_MEMORY, WASM_EXTERN_TABLE,
    WASM_EXTERNREF, WASM_F32, WASM_F64, WASM_FUNCREF, WASM_I32, WASM_I64, WASM_V128,
};

/// A WebAssembly value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValType {
    /// 32-bit integer.
    I32,
    /// 64-bit integer.
    I64,
    /// 32-bit floating point.
    F32,
    /// 64-bit floating point.
    F64,
    /// 128-bit SIMD vector.
    V128,
    /// Host reference (`externref`).
    ExternRef,
    /// Function reference (`funcref`).
    FuncRef,
}

impl ValType {
    pub(crate) const fn from_raw(kind: u8) -> Result<Self, Error> {
        match kind {
            WASM_I32 => Ok(Self::I32),
            WASM_I64 => Ok(Self::I64),
            WASM_F32 => Ok(Self::F32),
            WASM_F64 => Ok(Self::F64),
            WASM_V128 => Ok(Self::V128),
            WASM_EXTERNREF => Ok(Self::ExternRef),
            WASM_FUNCREF => Ok(Self::FuncRef),
            other => Err(Error::InvalidValueType(other)),
        }
    }

    pub(crate) const fn as_raw(self) -> u8 {
        match self {
            Self::I32 => WASM_I32,
            Self::I64 => WASM_I64,
            Self::F32 => WASM_F32,
            Self::F64 => WASM_F64,
            Self::V128 => WASM_V128,
            Self::ExternRef => WASM_EXTERNREF,
            Self::FuncRef => WASM_FUNCREF,
        }
    }
}

/// The kind of an import or export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternKind {
    /// Exported or imported function.
    Func,
    /// Exported or imported global.
    Global,
    /// Exported or imported table.
    Table,
    /// Exported or imported linear memory.
    Memory,
}

impl ExternKind {
    pub(crate) const fn from_raw(kind: u8) -> Result<Self, Error> {
        match kind {
            WASM_EXTERN_FUNC => Ok(Self::Func),
            WASM_EXTERN_GLOBAL => Ok(Self::Global),
            WASM_EXTERN_TABLE => Ok(Self::Table),
            WASM_EXTERN_MEMORY => Ok(Self::Memory),
            _ => Err(Error::InvalidMetadata),
        }
    }
}

/// A function signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    params: Vec<ValType>,
    results: Vec<ValType>,
}

impl FuncType {
    /// Creates a function type from parameter and result types.
    #[must_use]
    pub fn new(
        params: impl IntoIterator<Item = ValType>,
        results: impl IntoIterator<Item = ValType>,
    ) -> Self {
        Self {
            params: params.into_iter().collect(),
            results: results.into_iter().collect(),
        }
    }

    /// Parameter types in declaration order.
    #[must_use]
    pub fn params(&self) -> &[ValType] {
        &self.params
    }

    /// Result types in declaration order.
    #[must_use]
    pub fn results(&self) -> &[ValType] {
        &self.results
    }
}

/// Size limits for a table or memory.
///
/// WAMR reports its effective maximum rather than the presence of an explicit
/// `maximum` field in the binary. An absent maximum can therefore appear as
/// WAMR's engine limit (for example 65,536 pages for wasm32 memory); `None` is
/// used when WAMR reports `u32::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Minimum size in pages (memory) or elements (table).
    pub min: u32,
    /// Maximum size, when WAMR reports one.
    pub max: Option<u32>,
}

/// A global's value type and mutability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalType {
    /// Value type stored in the global.
    pub value: ValType,
    /// Whether the global can be modified after instantiation.
    pub mutable: bool,
}

/// A table's element type and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableType {
    /// Element type; WAMR supports funcref and externref tables.
    pub element: ValType,
    /// Minimum and maximum table size.
    pub limits: Limits,
}

/// A linear memory's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryType {
    /// Minimum and maximum size in 64 KiB pages.
    pub limits: Limits,
}

/// The type of an import or export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternType {
    /// Function signature.
    Func(FuncType),
    /// Global type.
    Global(GlobalType),
    /// Table type.
    Table(TableType),
    /// Linear memory type.
    Memory(MemoryType),
}

impl ExternType {
    /// Returns the kind of this external type.
    #[must_use]
    pub const fn kind(&self) -> ExternKind {
        match self {
            Self::Func(_) => ExternKind::Func,
            Self::Global(_) => ExternKind::Global,
            Self::Table(_) => ExternKind::Table,
            Self::Memory(_) => ExternKind::Memory,
        }
    }
}

/// A module import descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Import module name.
    pub module: String,
    /// Import field name.
    pub name: String,
    /// Imported external type.
    pub ty: ExternType,
}

/// A module export descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    /// Export name.
    pub name: String,
    /// Exported external type.
    pub ty: ExternType,
}

pub(crate) unsafe fn read_imports(module: *const RawModule) -> Result<Vec<Import>, Error> {
    let mut raw = RawVec::empty();
    // SAFETY: `module` is a live module handle and `raw` is an empty output vector.
    unsafe { ffi::wasm_module_imports(module, std::ptr::from_mut(&mut raw)) };
    let result = (|| {
        let count = raw.num_elems;
        if count == 0 {
            return Ok(Vec::new());
        }
        let data = raw.data.cast::<*const RawImportType>();
        if data.is_null() {
            return Err(Error::InvalidMetadata);
        }
        // SAFETY: WAMR initialized `raw.data` with `count` import type pointers.
        let items = unsafe { slice::from_raw_parts(data, count) };
        let mut imports = Vec::with_capacity(count);
        for &item in items {
            if item.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `item` is a live import type owned by the temporary vector.
            let module_name = unsafe { read_name(ffi::wasm_importtype_module(item))? };
            // SAFETY: same as above.
            let field_name = unsafe { read_name(ffi::wasm_importtype_name(item))? };
            // SAFETY: same as above; the returned pointer is borrowed from `item`.
            let extern_type = unsafe { read_extern_type(ffi::wasm_importtype_type(item))? };
            imports.push(Import {
                module: module_name,
                name: field_name,
                ty: extern_type,
            });
        }
        Ok(imports)
    })();
    // SAFETY: `raw` was initialized by `wasm_module_imports` and owns its entries.
    unsafe { ffi::wasm_importtype_vec_delete(std::ptr::from_mut(&mut raw)) };
    result
}

pub(crate) unsafe fn read_exports(module: *const RawModule) -> Result<Vec<Export>, Error> {
    let mut raw = RawVec::empty();
    // SAFETY: `module` is a live module handle and `raw` is an empty output vector.
    unsafe { ffi::wasm_module_exports(module, std::ptr::from_mut(&mut raw)) };
    let result = (|| {
        let count = raw.num_elems;
        if count == 0 {
            return Ok(Vec::new());
        }
        let data = raw.data.cast::<*const RawExportType>();
        if data.is_null() {
            return Err(Error::InvalidMetadata);
        }
        // SAFETY: WAMR initialized `raw.data` with `count` export type pointers.
        let items = unsafe { slice::from_raw_parts(data, count) };
        let mut exports = Vec::with_capacity(count);
        for &item in items {
            if item.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `item` is a live export type owned by the temporary vector.
            let name = unsafe { read_name(ffi::wasm_exporttype_name(item))? };
            // SAFETY: same as above; the returned pointer is borrowed from `item`.
            let ty = unsafe { read_extern_type(ffi::wasm_exporttype_type(item))? };
            exports.push(Export { name, ty });
        }
        Ok(exports)
    })();
    // SAFETY: `raw` was initialized by `wasm_module_exports` and owns its entries.
    unsafe { ffi::wasm_exporttype_vec_delete(std::ptr::from_mut(&mut raw)) };
    result
}

unsafe fn read_name(raw: *const RawVec) -> Result<String, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` points to a WAMR name vector owned by its parent metadata.
    let vec = unsafe { &*raw };
    if vec.num_elems == 0 {
        return Ok(String::new());
    }
    if vec.data.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `vec.data` points to `vec.num_elems` bytes owned by WAMR.
    let bytes = unsafe { slice::from_raw_parts(vec.data.cast::<u8>(), vec.num_elems) };
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

unsafe fn read_val_types(raw: *const RawVec) -> Result<Vec<ValType>, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` points to a WAMR value type vector owned by its parent type.
    let vec = unsafe { &*raw };
    if vec.num_elems == 0 {
        return Ok(Vec::new());
    }
    if vec.data.is_null() {
        return Err(Error::InvalidMetadata);
    }
    let data = vec.data.cast::<*const ffi::RawValType>();
    // SAFETY: WAMR initialized `vec.data` with `vec.num_elems` value type pointers.
    let items = unsafe { slice::from_raw_parts(data, vec.num_elems) };
    let mut out = Vec::with_capacity(items.len());
    for &item in items {
        if item.is_null() {
            return Err(Error::InvalidMetadata);
        }
        // SAFETY: `item` is a live value type pointer borrowed from the vector.
        let kind = unsafe { ffi::wasm_valtype_kind(item) };
        out.push(ValType::from_raw(kind)?);
    }
    Ok(out)
}

pub(crate) unsafe fn read_func_type(raw: *const RawFuncType) -> Result<FuncType, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` points to a live WAMR function type.
    let params = unsafe { read_val_types(ffi::wasm_functype_params(raw))? };
    // SAFETY: same as above.
    let results = unsafe { read_val_types(ffi::wasm_functype_results(raw))? };
    Ok(FuncType { params, results })
}

fn read_limits(raw: *const RawLimits) -> Result<Limits, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` is non-null and points to a limits struct embedded in a type.
    let limits = unsafe { *raw };
    Ok(Limits {
        min: limits.min,
        max: (limits.max != u32::MAX).then_some(limits.max),
    })
}

pub(crate) unsafe fn read_memory_type(raw: *const RawMemoryType) -> Result<MemoryType, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` is a live memory type pointer.
    let limits = read_limits(unsafe { ffi::wasm_memorytype_limits(raw) })?;
    Ok(MemoryType { limits })
}

pub(crate) const fn memory_limits_compatible(
    actual_pages: u32,
    actual_max: Option<u32>,
    expected: Limits,
) -> bool {
    if actual_pages < expected.min {
        return false;
    }
    match (expected.max, actual_max) {
        (None, _) => true,
        (Some(expected_max), Some(actual_max)) => actual_max <= expected_max,
        (Some(_), None) => false,
    }
}

unsafe fn read_extern_type(raw: *const RawExternType) -> Result<ExternType, Error> {
    if raw.is_null() {
        return Err(Error::InvalidMetadata);
    }
    // SAFETY: `raw` is a live external type pointer.
    let kind = unsafe { ffi::wasm_externtype_kind(raw) };
    let extern_kind = ExternKind::from_raw(kind)?;
    match extern_kind {
        ExternKind::Func => {
            // SAFETY: the kind tag says `raw` is a function type, and
            // `read_func_type` rejects a null pointer.
            let func_type = unsafe { read_func_type(ffi::wasm_externtype_as_functype_const(raw))? };
            Ok(ExternType::Func(func_type))
        }
        ExternKind::Global => {
            // SAFETY: the kind tag says `raw` is a global type.
            let raw_global = unsafe { ffi::wasm_externtype_as_globaltype_const(raw) };
            if raw_global.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `raw_global` is a live global type.
            let content = unsafe { ffi::wasm_globaltype_content(raw_global) };
            if content.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `content` is a live value type pointer.
            let kind = unsafe { ffi::wasm_valtype_kind(content) };
            // SAFETY: `raw_global` is a live global type.
            let mutable = unsafe { ffi::wasm_globaltype_mutability(raw_global) } != 0;
            Ok(ExternType::Global(GlobalType {
                value: ValType::from_raw(kind)?,
                mutable,
            }))
        }
        ExternKind::Table => {
            // SAFETY: the kind tag says `raw` is a table type.
            let raw_table = unsafe { ffi::wasm_externtype_as_tabletype_const(raw) };
            if raw_table.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `raw_table` is a live table type.
            let element = unsafe { ffi::wasm_tabletype_element(raw_table) };
            if element.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `element` is a live value type pointer.
            let kind = unsafe { ffi::wasm_valtype_kind(element) };
            // SAFETY: `raw_table` is a live table type.
            let limits = read_limits(unsafe { ffi::wasm_tabletype_limits(raw_table) })?;
            Ok(ExternType::Table(TableType {
                element: ValType::from_raw(kind)?,
                limits,
            }))
        }
        ExternKind::Memory => {
            // SAFETY: the kind tag says `raw` is a memory type.
            let raw_memory = unsafe { ffi::wasm_externtype_as_memorytype_const(raw) };
            if raw_memory.is_null() {
                return Err(Error::InvalidMetadata);
            }
            // SAFETY: `raw_memory` is a live memory type.
            let limits = read_limits(unsafe { ffi::wasm_memorytype_limits(raw_memory) })?;
            Ok(ExternType::Memory(MemoryType { limits }))
        }
    }
}
