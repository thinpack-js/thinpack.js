//! Host import objects and the import map builder.

use rustc_hash::FxHashMap;

use crate::error::Error;
use crate::function::Function;
use crate::global::Global;
use crate::memory::Memory;
use crate::table::Table;
use crate::types::ExternKind;

/// An owned WebAssembly external object.
#[derive(Debug)]
pub enum Extern {
    /// Function.
    Func(Function),
    /// Global.
    Global(Global),
    /// Table.
    Table(Table),
    /// Linear memory.
    Memory(Memory),
}

impl Extern {
    /// Returns the kind of this external object.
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

impl From<Function> for Extern {
    fn from(function: Function) -> Self {
        Self::Func(function)
    }
}

impl From<Global> for Extern {
    fn from(global: Global) -> Self {
        Self::Global(global)
    }
}

impl From<Table> for Extern {
    fn from(table: Table) -> Self {
        Self::Table(table)
    }
}

impl From<Memory> for Extern {
    fn from(memory: Memory) -> Self {
        Self::Memory(memory)
    }
}

/// A host import map keyed by `(module, name)`.
///
/// `Imports` is consumed by [`crate::WasmStore::instantiate`]; imported
/// objects stay alive with the instance and all handles exported from it.
#[derive(Debug, Default)]
pub struct Imports {
    entries: FxHashMap<String, FxHashMap<String, Extern>>,
}

impl Imports {
    /// Creates an empty import map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Defines an import for `module.name`.
    ///
    /// Defining the same pair twice replaces the previous value.
    pub fn define(&mut self, module: &str, name: &str, value: impl Into<Extern>) -> &mut Self {
        let entry = if let Some(module_map) = self.entries.get_mut(module) {
            module_map
        } else {
            self.entries.entry(module.to_owned()).or_default()
        };
        entry.insert(name.to_owned(), value.into());
        self
    }

    pub(crate) fn find(&self, module: &str, name: &str) -> Option<&Extern> {
        self.entries.get(module)?.get(name)
    }

    pub(crate) fn into_values(self) -> Vec<Extern> {
        self.entries
            .into_values()
            .flat_map(FxHashMap::into_values)
            .collect()
    }
}

pub(crate) fn import_type_mismatch(module: &str, name: &str) -> Error {
    Error::ImportTypeMismatch {
        module: module.to_owned(),
        name: name.to_owned(),
    }
}
