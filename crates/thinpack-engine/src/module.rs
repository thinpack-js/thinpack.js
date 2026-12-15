use std::collections::HashMap;

use crate::error::ExceptionInfo;

/// Engine-neutral identifier assigned to a registered module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub u32);

/// Engine-neutral module evaluation status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleStatus {
    /// Evaluation has not finished, including while top-level await is pending.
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
struct RegisteredModule(String, String, bool);

/// Core-owned module source cache keyed by specifier.
#[derive(Debug, Default)]
pub(crate) struct ModuleRegistry {
    modules: Vec<RegisteredModule>,
    ids: HashMap<String, ModuleId>,
}

impl ModuleRegistry {
    pub(crate) fn check_registration(&self, specifier: &str, source: &str) -> Registration {
        if let Some(&id) = self.ids.get(specifier) {
            return if self.module(id).is_some_and(|module| module.1 == source) {
                Registration::Existing(id)
            } else {
                Registration::Conflicting
            };
        }
        let raw_id = u32::try_from(self.modules.len()).expect("module registry exceeded u32 ids");
        Registration::New(ModuleId(raw_id))
    }

    pub(crate) fn insert(&mut self, id: ModuleId, specifier: String, source: String) {
        self.ids.insert(specifier.clone(), id);
        self.modules
            .push(RegisteredModule(specifier, source, false));
    }

    pub(crate) fn evaluation(&self, specifier: &str) -> Option<(ModuleId, bool)> {
        let &id = self.ids.get(specifier)?;
        Some((id, self.module(id)?.2))
    }

    pub(crate) fn mark_evaluation_started(&mut self, id: ModuleId) {
        let index = usize::try_from(id.0).expect("module id does not fit usize");
        self.modules[index].2 = true;
    }

    pub(crate) fn specifier(&self, id: ModuleId) -> Option<&str> {
        self.module(id).map(|module| module.0.as_str())
    }

    fn module(&self, id: ModuleId) -> Option<&RegisteredModule> {
        usize::try_from(id.0)
            .ok()
            .and_then(|index| self.modules.get(index))
    }
}
