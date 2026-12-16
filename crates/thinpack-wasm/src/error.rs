//! Error types for the WebAssembly runtime.

use std::fmt;

use crate::types::{ExternKind, ValType};

/// An error returned by a WebAssembly operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A module could not be compiled or validated.
    Compile(String),
    /// A WebAssembly function trapped or a host callback returned an error.
    Trap(String),
    /// Instantiation failed.
    Instantiate(String),
    /// No export with the requested name exists.
    ExportNotFound(String),
    /// An export exists but has a different kind than requested.
    ExportKindMismatch {
        /// Export name.
        name: String,
        /// Requested kind.
        expected: ExternKind,
        /// Actual kind.
        found: ExternKind,
    },
    /// A required import was not supplied.
    ImportMissing {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
    },
    /// A supplied import has an incompatible type.
    ImportTypeMismatch {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
    },
    /// The module imports a memory or table, which WAMR's wasm-c-api build
    /// cannot link from host objects.
    UnsupportedImport {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
        /// Import kind.
        kind: ExternKind,
    },
    /// A function received the wrong number of arguments.
    ArgumentCountMismatch {
        /// Expected argument count.
        expected: usize,
        /// Actual argument count.
        actual: usize,
    },
    /// A host callback returned the wrong number of results.
    ResultCountMismatch {
        /// Expected result count.
        expected: usize,
        /// Actual result count.
        actual: usize,
    },
    /// A value does not match the expected value type.
    TypeMismatch {
        /// Expected type.
        expected: ValType,
        /// Type of the supplied value.
        found: ValType,
    },
    /// A value type is not supported by this operation.
    UnsupportedValue(ValType),
    /// A global was modified through an immutable handle.
    ImmutableGlobal,
    /// A table or memory index was out of bounds.
    IndexOutOfBounds {
        /// Requested index.
        index: u32,
        /// Current length in elements or pages.
        size: u32,
    },
    /// A memory byte range was out of bounds.
    MemoryOutOfBounds {
        /// Requested byte offset.
        offset: usize,
        /// Requested byte length.
        len: usize,
        /// Current memory size in bytes.
        size: usize,
    },
    /// `memory.grow` failed to grow memory.
    MemoryGrowFailed,
    /// `table.grow` failed to grow the table.
    TableGrowFailed,
    /// Writing or clearing a table element failed.
    TableSetFailed,
    /// WAMR returned an invalid value kind.
    InvalidValueType(u8),
    /// WAMR returned malformed module metadata.
    InvalidMetadata,
    /// An operation received a handle belonging to a different store.
    StoreMismatch,
    /// Allocating an engine or store failed.
    RuntimeCreationFailed,
    /// The external WAMR shared library could not be loaded or was missing a
    /// required wasm-c-api symbol.
    RuntimeUnavailable(String),
    /// A WAMR object copy or reference allocation failed.
    AllocationFailed,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(message) => write!(formatter, "WebAssembly compile error: {message}"),
            Self::Trap(message) => write!(formatter, "WebAssembly trap: {message}"),
            Self::Instantiate(message) => {
                write!(formatter, "WebAssembly instantiation error: {message}")
            }
            Self::ExportNotFound(name) => write!(formatter, "WebAssembly export not found: {name}"),
            Self::ExportKindMismatch {
                name,
                expected,
                found,
            } => write!(
                formatter,
                "WebAssembly export {name} has kind {found:?}, expected {expected:?}"
            ),
            Self::ImportMissing { module, name } => {
                write!(formatter, "missing WebAssembly import {module}.{name}")
            }
            Self::ImportTypeMismatch { module, name } => {
                write!(formatter, "incompatible WebAssembly import {module}.{name}")
            }
            Self::UnsupportedImport { module, name, kind } => write!(
                formatter,
                "unsupported WebAssembly import kind {kind:?} for {module}.{name}"
            ),
            Self::ArgumentCountMismatch { expected, actual } => write!(
                formatter,
                "expected {expected} WebAssembly arguments, got {actual}"
            ),
            Self::ResultCountMismatch { expected, actual } => write!(
                formatter,
                "expected {expected} WebAssembly results, got {actual}"
            ),
            Self::TypeMismatch { expected, found } => {
                write!(
                    formatter,
                    "expected WebAssembly value {expected:?}, got {found:?}"
                )
            }
            Self::UnsupportedValue(ty) => {
                write!(formatter, "unsupported WebAssembly value type {ty:?}")
            }
            Self::ImmutableGlobal => formatter.write_str("WebAssembly global is immutable"),
            Self::IndexOutOfBounds { index, size } => write!(
                formatter,
                "WebAssembly index {index} is out of bounds (size {size})"
            ),
            Self::MemoryOutOfBounds { offset, len, size } => write!(
                formatter,
                "WebAssembly memory range {offset}..+{len} is out of bounds (size {size})"
            ),
            Self::MemoryGrowFailed => formatter.write_str("WebAssembly memory.grow failed"),
            Self::TableGrowFailed => formatter.write_str("WebAssembly table.grow failed"),
            Self::TableSetFailed => formatter.write_str("WebAssembly table.set failed"),
            Self::InvalidValueType(kind) => {
                write!(formatter, "invalid WebAssembly value kind {kind}")
            }
            Self::InvalidMetadata => formatter.write_str("invalid WebAssembly module metadata"),
            Self::StoreMismatch => {
                formatter.write_str("WebAssembly object belongs to another store")
            }
            Self::RuntimeCreationFailed => {
                formatter.write_str("failed to initialize the WebAssembly runtime")
            }
            Self::RuntimeUnavailable(message) => {
                write!(
                    formatter,
                    "WebAssembly runtime library unavailable: {message}"
                )
            }
            Self::AllocationFailed => formatter.write_str("WebAssembly object allocation failed"),
        }
    }
}

impl std::error::Error for Error {}
