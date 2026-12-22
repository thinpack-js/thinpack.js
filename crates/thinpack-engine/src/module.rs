use std::rc::Rc;

use rustc_hash::FxHashMap;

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
struct RegisteredModule {
    specifier: Rc<str>,
    source: Option<String>,
    evaluation_started: bool,
}

/// Core-owned module cache keyed by specifier.
#[derive(Debug, Default)]
pub(crate) struct ModuleRegistry {
    modules: Vec<RegisteredModule>,
    ids: FxHashMap<Rc<str>, ModuleId>,
}

impl ModuleRegistry {
    pub(crate) fn check_registration(&self, specifier: &str, source: &str) -> Registration {
        if let Some(&id) = self.ids.get(specifier) {
            return if self
                .module(id)
                .is_some_and(|module| module.source.as_deref() == Some(source))
            {
                Registration::Existing(id)
            } else {
                Registration::Conflicting
            };
        }
        Registration::New(self.next_id())
    }

    pub(crate) fn next_id(&self) -> ModuleId {
        let raw_id = u32::try_from(self.modules.len()).expect("module registry exceeded u32 ids");
        ModuleId(raw_id)
    }

    pub(crate) fn insert(&mut self, id: ModuleId, specifier: &str, source: String) {
        self.insert_entry(id, specifier, Some(source), false);
    }

    pub(crate) fn insert_host(&mut self, id: ModuleId, specifier: &str) {
        self.insert_entry(id, specifier, None, true);
    }

    fn insert_entry(
        &mut self,
        id: ModuleId,
        specifier: &str,
        source: Option<String>,
        evaluation_started: bool,
    ) {
        let specifier: Rc<str> = Rc::from(specifier);
        self.ids.insert(Rc::clone(&specifier), id);
        self.modules.push(RegisteredModule {
            specifier,
            source,
            evaluation_started,
        });
    }

    pub(crate) fn evaluation(&self, specifier: &str) -> Option<(ModuleId, bool)> {
        let &id = self.ids.get(specifier)?;
        Some((id, self.module(id)?.evaluation_started))
    }

    pub(crate) fn mark_evaluation_started(&mut self, id: ModuleId) {
        let index = usize::try_from(id.0).expect("module id does not fit usize");
        self.modules[index].evaluation_started = true;
    }

    pub(crate) fn specifier(&self, id: ModuleId) -> Option<&str> {
        self.module(id).map(|module| &*module.specifier)
    }

    fn module(&self, id: ModuleId) -> Option<&RegisteredModule> {
        usize::try_from(id.0)
            .ok()
            .and_then(|index| self.modules.get(index))
    }
}
