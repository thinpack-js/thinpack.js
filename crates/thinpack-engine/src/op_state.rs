use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use crate::host::HostCallbacks;

/// Engine-neutral resource id; ids are monotonic and never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceId(pub u32);

/// Type-erased resource table; insert returns monotonic ids, wrong-type takes/removes
/// leave entries intact, and removed resources drop immediately.
#[derive(Default)]
pub struct ResourceTable {
    slots: Vec<Option<Box<dyn Any>>>,
}

impl ResourceTable {
    /// Creates an empty resource table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a resource and returns its newly allocated id.
    /// # Panics
    /// Panics if the monotonic `u32` id space is exhausted.
    pub fn insert<T: Any + 'static>(&mut self, resource: T) -> ResourceId {
        let raw_id = u32::try_from(self.slots.len()).expect("resource id space exhausted");
        self.slots.push(Some(Box::new(resource)));
        ResourceId(raw_id)
    }

    /// Alias for [`insert`](Self::insert), matching host resource-table conventions.
    /// # Panics
    /// Panics if the monotonic `u32` id space is exhausted.
    pub fn add<T: Any + 'static>(&mut self, resource: T) -> ResourceId {
        self.insert(resource)
    }

    /// Returns a shared reference to the resource if it exists and has type `T`.
    #[must_use]
    pub fn get<T: Any + 'static>(&self, id: ResourceId) -> Option<&T> {
        self.slots.get(Self::index(id)?)?.as_ref()?.downcast_ref()
    }

    /// Returns a mutable reference to the resource if it exists and has type `T`.
    #[must_use]
    pub fn get_mut<T: Any + 'static>(&mut self, id: ResourceId) -> Option<&mut T> {
        let slot = self.slots.get_mut(Self::index(id)?)?;
        slot.as_mut()?.downcast_mut()
    }

    /// Removes and returns the resource if it exists and has type `T`.
    /// A mismatched type leaves the resource in the table.
    pub fn take<T: Any + 'static>(&mut self, id: ResourceId) -> Option<T> {
        let slot = self.slots.get_mut(Self::index(id)?)?;
        match slot.take()?.downcast::<T>() {
            Ok(resource) => Some(*resource),
            Err(resource) => {
                *slot = Some(resource);
                None
            }
        }
    }

    /// Removes a resource without inspecting its type, returning whether it existed.
    #[must_use]
    pub fn remove(&mut self, id: ResourceId) -> bool {
        let slot = Self::index(id).and_then(|index| self.slots.get_mut(index));
        slot.is_some_and(|slot| slot.take().is_some())
    }

    /// Returns whether a resource with `id` is present.
    #[must_use]
    pub fn contains(&self, id: ResourceId) -> bool {
        let slot = Self::index(id).and_then(|index| self.slots.get(index));
        slot.is_some_and(Option::is_some)
    }

    /// Returns the number of stored resources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Returns whether the table has no resources.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    fn index(id: ResourceId) -> Option<usize> {
        usize::try_from(id.0).ok()
    }
}

impl fmt::Debug for ResourceTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceTable")
            .field("len", &self.len())
            .finish()
    }
}

/// Per-runtime state for state-aware op handlers, owning a [`ResourceTable`] and typed
/// extension data; host guards from [`RuntimeCore::op_state`](crate::RuntimeCore::op_state)
/// / [`RuntimeCore::op_state_mut`](crate::RuntimeCore::op_state_mut) must drop first.
#[derive(Default)]
pub struct OpState {
    resources: ResourceTable,
    data: HashMap<TypeId, Box<dyn Any>>,
    host: Option<Rc<dyn HostCallbacks>>,
}

impl OpState {
    /// Creates an empty op state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the backend host callback interface for this runtime.
    pub fn set_host(&mut self, host: Rc<dyn HostCallbacks>) {
        self.host = Some(host);
    }

    /// Returns the backend host callback interface, when installed.
    #[must_use]
    pub fn host(&self) -> Option<&Rc<dyn HostCallbacks>> {
        self.host.as_ref()
    }

    /// Returns the owned resource table.
    #[must_use]
    pub const fn resource_table(&self) -> &ResourceTable {
        &self.resources
    }

    /// Returns the owned resource table mutably.
    #[must_use]
    pub const fn resource_table_mut(&mut self) -> &mut ResourceTable {
        &mut self.resources
    }

    /// Inserts a resource and returns its id.
    pub fn insert_resource<T: Any + 'static>(&mut self, resource: T) -> ResourceId {
        self.resources.insert(resource)
    }

    /// Returns a shared reference to a typed resource.
    #[must_use]
    pub fn get_resource<T: Any + 'static>(&self, id: ResourceId) -> Option<&T> {
        self.resources.get::<T>(id)
    }

    /// Returns a mutable reference to a typed resource.
    #[must_use]
    pub fn get_resource_mut<T: Any + 'static>(&mut self, id: ResourceId) -> Option<&mut T> {
        self.resources.get_mut::<T>(id)
    }

    /// Takes a typed resource out of the table, keeping it on a type mismatch.
    pub fn take_resource<T: Any + 'static>(&mut self, id: ResourceId) -> Option<T> {
        self.resources.take::<T>(id)
    }

    /// Removes a resource without inspecting its type.
    #[must_use]
    pub fn remove_resource(&mut self, id: ResourceId) -> bool {
        self.resources.remove(id)
    }

    /// Returns whether a resource id is present.
    #[must_use]
    pub fn contains_resource(&self, id: ResourceId) -> bool {
        self.resources.contains(id)
    }

    /// Stores typed extension data, replacing and returning any previous value of `T`.
    pub fn put<T: Any + 'static>(&mut self, value: T) -> Option<T> {
        self.data
            .insert(TypeId::of::<T>(), Box::new(value))
            .and_then(downcast::<T>)
    }

    /// Returns a shared reference to typed extension data.
    #[must_use]
    pub fn get<T: Any + 'static>(&self) -> Option<&T> {
        let value = self.data.get(&TypeId::of::<T>());
        value.and_then(|value| value.downcast_ref::<T>())
    }

    /// Returns a mutable reference to typed extension data.
    #[must_use]
    pub fn get_mut<T: Any + 'static>(&mut self) -> Option<&mut T> {
        let value = self.data.get_mut(&TypeId::of::<T>());
        value.and_then(|value| value.downcast_mut::<T>())
    }

    /// Removes and returns typed extension data.
    pub fn take<T: Any + 'static>(&mut self) -> Option<T> {
        self.data.remove(&TypeId::of::<T>()).and_then(downcast::<T>)
    }

    /// Returns whether typed extension data is stored for `T`.
    #[must_use]
    pub fn contains<T: Any + 'static>(&self) -> bool {
        self.data.contains_key(&TypeId::of::<T>())
    }

    /// Returns typed extension data, panicking when it is missing.
    ///
    /// # Panics
    ///
    /// Panics when no value of type `T` is stored.
    #[must_use]
    #[allow(
        clippy::should_implement_trait,
        reason = "hoisted capability accessors target the conventional borrow/borrow_mut names"
    )]
    pub fn borrow<T: Any + 'static>(&self) -> &T {
        self.get()
            .expect("OpState data of requested type is missing")
    }

    /// Returns typed extension data mutably, panicking when it is missing.
    ///
    /// # Panics
    ///
    /// Panics when no value of type `T` is stored.
    #[must_use]
    #[allow(
        clippy::should_implement_trait,
        reason = "hoisted capability accessors target the conventional borrow/borrow_mut names"
    )]
    pub fn borrow_mut<T: Any + 'static>(&mut self) -> &mut T {
        self.get_mut()
            .expect("OpState data of requested type is missing")
    }

    /// Returns typed extension data when present.
    #[must_use]
    pub fn try_borrow<T: Any + 'static>(&self) -> Option<&T> {
        self.get()
    }

    /// Returns typed extension data mutably when present.
    #[must_use]
    pub fn try_borrow_mut<T: Any + 'static>(&mut self) -> Option<&mut T> {
        self.get_mut()
    }
}

fn downcast<T: Any + 'static>(value: Box<dyn Any>) -> Option<T> {
    value.downcast::<T>().ok().map(|value| *value)
}

impl fmt::Debug for OpState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpState")
            .field("resources", &self.resources)
            .finish_non_exhaustive()
    }
}
