use std::collections::HashMap;

use crate::error::ExceptionInfo;

/// Engine-neutral identifier assigned to a registered module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub u32);

/// Engine-neutral module evaluation status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleStatus {
    /// The module has not finished evaluating, including while top-level await is
    /// waiting on asynchronous work.
    Pending,
    /// The module and its dependencies evaluated successfully.
    Evaluated,
    /// Module compilation, linking or evaluation threw or rejected with this exception.
    Rejected(ExceptionInfo),
}

pub(crate) enum Registration {
    Existing(ModuleId),
    Conflicting,
    New(ModuleId),
}

#[derive(Debug)]
struct RegisteredModule {
    specifier: String,
    source: String,
    evaluation_started: bool,
}

/// Core-owned module source cache keyed by specifier.
///
/// The registry assigns stable ids, rejects conflicting re-registrations and ensures
/// each module starts evaluation at most once.
#[derive(Debug)]
pub(crate) struct ModuleRegistry {
    modules: Vec<RegisteredModule>,
    ids: HashMap<String, ModuleId>,
}

impl ModuleRegistry {
    pub(crate) fn new() -> Self {
        Self {
            modules: Vec::new(),
            ids: HashMap::new(),
        }
    }

    pub(crate) fn check_registration(&self, specifier: &str, source: &str) -> Registration {
        if let Some(&id) = self.ids.get(specifier) {
            return if self
                .module(id)
                .is_some_and(|module| module.source == source)
            {
                Registration::Existing(id)
            } else {
                Registration::Conflicting
            };
        }
        let raw_id = u32::try_from(self.modules.len()).expect("module registry exceeded u32 ids");
        Registration::New(ModuleId(raw_id))
    }

    pub(crate) fn insert(&mut self, id: ModuleId, specifier: String, source: String) {
        debug_assert_eq!(usize::try_from(id.0).ok(), Some(self.modules.len()));
        self.ids.insert(specifier.clone(), id);
        self.modules.push(RegisteredModule {
            specifier,
            source,
            evaluation_started: false,
        });
    }

    pub(crate) fn evaluation(&self, specifier: &str) -> Option<(ModuleId, bool)> {
        let id = *self.ids.get(specifier)?;
        let started = self
            .module(id)
            .is_some_and(|module| module.evaluation_started);
        Some((id, started))
    }

    pub(crate) fn mark_evaluation_started(&mut self, id: ModuleId) {
        let index = usize::try_from(id.0).expect("module id does not fit usize");
        self.modules[index].evaluation_started = true;
    }

    pub(crate) fn specifier(&self, id: ModuleId) -> Option<&str> {
        self.module(id).map(|module| module.specifier.as_str())
    }

    fn module(&self, id: ModuleId) -> Option<&RegisteredModule> {
        usize::try_from(id.0)
            .ok()
            .and_then(|index| self.modules.get(index))
    }
}
