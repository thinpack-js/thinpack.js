//! Error types for the WebAssembly runtime.

use std::fmt;

use crate::types::{ExternKind, ValType};

/// A WebAssembly call-stack frame captured from a trap trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrapFrame {
    /// Index of the function within the module's function index space.
    pub func_index: u32,
    /// Byte offset within the function body.
    pub func_offset: usize,
    /// Byte offset within the WebAssembly module binary.
    pub module_offset: usize,
}

impl fmt::Display for TrapFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "wasm-function[{}]:0x{:x}",
            self.func_index, self.module_offset
        )
    }
}

/// An error returned by a WebAssembly operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A module could not be compiled or validated.
    #[error("WebAssembly compile error: {0}")]
    Compile(String),
    /// A WebAssembly function trapped or a host callback returned an error.
    #[error("WebAssembly trap: {message}")]
    Trap {
        /// Trap message.
        message: String,
        /// Call-stack frames captured when the trap occurred, innermost first.
        frames: Vec<TrapFrame>,
    },
    /// Instantiation failed.
    #[error("WebAssembly instantiation error: {0}")]
    Instantiate(String),
    /// No export with the requested name exists.
    #[error("WebAssembly export not found: {0}")]
    ExportNotFound(String),
    /// An export exists but has a different kind than requested.
    #[error("WebAssembly export {name} has kind {found:?}, expected {expected:?}")]
    ExportKindMismatch {
        /// Export name.
        name: String,
        /// Requested kind.
        expected: ExternKind,
        /// Actual kind.
        found: ExternKind,
    },
    /// A required import was not supplied.
    #[error("missing WebAssembly import {module}.{name}")]
    ImportMissing {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
    },
    /// A supplied import has an incompatible type.
    #[error("incompatible WebAssembly import {module}.{name}")]
    ImportTypeMismatch {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
    },
    /// The module imports a memory or table, which WAMR's wasm-c-api build
    /// cannot link from host objects.
    #[error("unsupported WebAssembly import kind {kind:?} for {module}.{name}")]
    UnsupportedImport {
        /// Import module name.
        module: String,
        /// Import field name.
        name: String,
        /// Import kind.
        kind: ExternKind,
    },
    /// A function received the wrong number of arguments.
    #[error("expected {expected} WebAssembly arguments, got {actual}")]
    ArgumentCountMismatch {
        /// Expected argument count.
        expected: usize,
        /// Actual argument count.
        actual: usize,
    },
    /// A host callback returned the wrong number of results.
    #[error("expected {expected} WebAssembly results, got {actual}")]
    ResultCountMismatch {
        /// Expected result count.
        expected: usize,
        /// Actual result count.
        actual: usize,
    },
    /// A value does not match the expected value type.
    #[error("expected WebAssembly value {expected:?}, got {found:?}")]
    TypeMismatch {
        /// Expected type.
        expected: ValType,
        /// Type of the supplied value.
        found: ValType,
    },
    /// A value type is not supported by this operation.
    #[error("unsupported WebAssembly value type {0:?}")]
    UnsupportedValue(ValType),
    /// A global was modified through an immutable handle.
    #[error("WebAssembly global is immutable")]
    ImmutableGlobal,
    /// A table or memory index was out of bounds.
    #[error("WebAssembly index {index} is out of bounds (size {size})")]
    IndexOutOfBounds {
        /// Requested index.
        index: u32,
        /// Current length in elements or pages.
        size: u32,
    },
    /// A memory byte range was out of bounds.
    #[error("WebAssembly memory range {offset}..+{len} is out of bounds (size {size})")]
    MemoryOutOfBounds {
        /// Requested byte offset.
        offset: usize,
        /// Requested byte length.
        len: usize,
        /// Current memory size in bytes.
        size: usize,
    },
    /// `memory.grow` failed to grow memory.
    #[error("WebAssembly memory.grow failed")]
    MemoryGrowFailed,
    /// `table.grow` failed to grow the table.
    #[error("WebAssembly table.grow failed")]
    TableGrowFailed,
    /// Writing or clearing a table element failed.
    #[error("WebAssembly table.set failed")]
    TableSetFailed,
    /// WAMR returned an invalid value kind.
    #[error("invalid WebAssembly value kind {0}")]
    InvalidValueType(u8),
    /// WAMR returned malformed module metadata.
    #[error("invalid WebAssembly module metadata")]
    InvalidMetadata,
    /// An operation received a handle belonging to a different store.
    #[error("WebAssembly object belongs to another store")]
    StoreMismatch,
    /// Allocating an engine or store failed.
    #[error("failed to initialize the WebAssembly runtime")]
    RuntimeCreationFailed,
    /// The external WAMR shared library could not be loaded or was missing a
    /// required wasm-c-api symbol.
    #[error("WebAssembly runtime library unavailable: {0}")]
    RuntimeUnavailable(String),
    /// A WAMR object copy or reference allocation failed.
    #[error("WebAssembly object allocation failed")]
    AllocationFailed,
    /// The loaded WAMR library does not implement host-allocated linear
    /// memories (`wasm_memory_new` returned an unbacked stub).
    #[error("host-created WebAssembly memory is not supported by this WebAssembly runtime")]
    HostMemoryUnsupported,
}

impl Error {
    /// Constructs an [`Error::Trap`] without call-stack frames.
    #[must_use]
    pub fn trap(message: impl Into<String>) -> Self {
        Self::Trap {
            message: message.into(),
            frames: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, TrapFrame};

    #[test]
    fn trap_frame_formats_in_v8_style() {
        let frame = TrapFrame {
            func_index: 3,
            func_offset: 0x12,
            module_offset: 0x4a,
        };
        assert_eq!(frame.to_string(), "wasm-function[3]:0x4a");
    }

    #[test]
    fn error_trap_helper_preserves_message_without_frames() {
        let error = Error::trap("unreachable");
        assert_eq!(error.to_string(), "WebAssembly trap: unreachable");
        assert!(matches!(
            error,
            Error::Trap { ref message, ref frames } if message == "unreachable" && frames.is_empty()
        ));
    }
}
