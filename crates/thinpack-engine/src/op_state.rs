use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;

/// Engine-neutral identifier for a resource stored in a [`ResourceTable`].
///
/// Ids are allocated monotonically and are never reused. An id that has been removed,
/// or that belonged to a dropped table, can never alias a newer resource, so stale ids
/// fail lookups cleanly instead of resolving to an unrelated value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceId(pub u32);

/// Type-erased table of runtime resources owned by an [`OpState`].
///
/// Resources are owned by the table and dropped when they are taken or removed, or when
/// the table itself is dropped. [`insert`](Self::insert) returns a monotonic
/// [`ResourceId`] that is not reused. Typed lookups downcast to the requested type;
/// [`take`](Self::take) and [`remove`](Self::remove) on a mismatched or unknown id leave
/// the table unchanged.
#[derive(Default)]
pub struct ResourceTable {
    resources: HashMap<ResourceId, Box<dyn Any>>,
    next_id: u32,
}

impl ResourceTable {
    /// Creates an empty resource table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a resource and returns its newly allocated id.
    ///
    /// # Panics
    ///
    /// Panics if the monotonic `u32` id space is exhausted.
    pub fn insert<T: Any + 'static>(&mut self, resource: T) -> ResourceId {
        let id = ResourceId(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("resource id space exhausted");
        self.resources.insert(id, Box::new(resource));
        id
    }

    /// Returns a shared reference to the resource if it exists and has type `T`.
    #[must_use]
    pub fn get<T: Any + 'static>(&self, id: ResourceId) -> Option<&T> {
        self.resources
            .get(&id)
            .and_then(|resource| resource.downcast_ref::<T>())
    }

    /// Returns a mutable reference to the resource if it exists and has type `T`.
    #[must_use]
    pub fn get_mut<T: Any + 'static>(&mut self, id: ResourceId) -> Option<&mut T> {
        self.resources
            .get_mut(&id)
            .and_then(|resource| resource.downcast_mut::<T>())
    }

    /// Removes and returns the resource if it exists and has type `T`.
    ///
    /// A mismatched type leaves the resource in the table.
    pub fn take<T: Any + 'static>(&mut self, id: ResourceId) -> Option<T> {
        let resource = self.resources.remove(&id)?;
        match resource.downcast::<T>() {
            Ok(resource) => Some(*resource),
            Err(resource) => {
                self.resources.insert(id, resource);
                None
            }
        }
    }

    /// Removes a resource without inspecting its type, returning whether it existed.
    #[must_use]
    pub fn remove(&mut self, id: ResourceId) -> bool {
        self.resources.remove(&id).is_some()
    }

    /// Returns whether a resource with `id` is present.
    #[must_use]
    pub fn contains(&self, id: ResourceId) -> bool {
        self.resources.contains_key(&id)
    }

    /// Returns the number of stored resources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.resources.len()
    }

    /// Returns whether the table has no resources.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }
}

impl fmt::Debug for ResourceTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceTable")
            .field("len", &self.resources.len())
            .finish_non_exhaustive()
    }
}

/// Mutable per-runtime state passed to state-aware op handlers.
///
/// `OpState` owns the engine-neutral [`ResourceTable`] and optional typed extension data.
/// The core owns one `OpState` per [`RuntimeCore`](crate::RuntimeCore) and shares it
/// through its core state. Handlers receive a short-lived `&mut OpState` while the core
/// starts or invokes them; dispatch releases that borrow before polling futures or calling
/// back into the backend. Host access through
/// [`RuntimeCore::op_state`](crate::RuntimeCore::op_state) /
/// [`RuntimeCore::op_state_mut`](crate::RuntimeCore::op_state_mut) also borrows the shared
/// core state, so hosts must not invoke ops or run event-loop turns while a guard is held.
#[derive(Default)]
pub struct OpState {
    resources: ResourceTable,
    data: HashMap<TypeId, Box<dyn Any>>,
}

impl OpState {
    /// Creates an empty op state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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

    /// Takes a typed resource out of the table, leaving it in place on a type mismatch.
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
            .and_then(|previous| previous.downcast::<T>().ok().map(|value| *value))
    }

    /// Returns a shared reference to typed extension data.
    #[must_use]
    pub fn get<T: Any + 'static>(&self) -> Option<&T> {
        self.data
            .get(&TypeId::of::<T>())
            .and_then(|value| value.downcast_ref::<T>())
    }

    /// Returns a mutable reference to typed extension data.
    #[must_use]
    pub fn get_mut<T: Any + 'static>(&mut self) -> Option<&mut T> {
        self.data
            .get_mut(&TypeId::of::<T>())
            .and_then(|value| value.downcast_mut::<T>())
    }

    /// Removes and returns typed extension data.
    pub fn take<T: Any + 'static>(&mut self) -> Option<T> {
        self.data
            .remove(&TypeId::of::<T>())
            .and_then(|value| value.downcast::<T>().ok().map(|value| *value))
    }

    /// Returns whether typed extension data is stored for `T`.
    #[must_use]
    pub fn contains<T: Any + 'static>(&self) -> bool {
        self.data.contains_key(&TypeId::of::<T>())
    }
}

impl fmt::Debug for OpState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpState")
            .field("resources", &self.resources)
            .field("data_types", &self.data.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{OpState, ResourceId, ResourceTable};

    #[derive(Debug, PartialEq)]
    struct Counter(u32);

    #[derive(Debug, PartialEq)]
    struct Label(&'static str);

    #[test]
    fn resource_table_round_trips_typed_resources() {
        let mut table = ResourceTable::new();
        assert_eq!(table.len(), 0);
        assert_eq!(table.len(), 0);

        let counter = table.insert(Counter(7));
        let label = table.insert(Label("first"));

        assert_eq!(counter, ResourceId(0));
        assert_eq!(label, ResourceId(1));
        assert_eq!(table.len(), 2);
        assert!(!table.is_empty());
        assert!(table.contains(counter));
        assert_eq!(table.get::<Counter>(counter), Some(&Counter(7)));
        assert_eq!(table.get::<Label>(label), Some(&Label("first")));

        table.get_mut::<Counter>(counter).expect("mutable").0 += 5;
        assert_eq!(table.get::<Counter>(counter), Some(&Counter(12)));

        assert_eq!(table.take::<Label>(label), Some(Label("first")));
        assert!(!table.contains(label));
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn resource_table_type_mismatch_leaves_resource_in_place() {
        let mut table = ResourceTable::new();
        let counter = table.insert(Counter(3));

        assert_eq!(table.get::<Label>(counter), None);
        assert_eq!(table.get_mut::<Label>(counter), None);
        assert_eq!(table.take::<Label>(counter), None);
        assert!(table.contains(counter));
        assert_eq!(table.get::<Counter>(counter), Some(&Counter(3)));
        assert!(table.remove(counter));
        assert_eq!(table.len(), 0);
    }

    #[test]
    fn resource_table_stale_and_out_of_range_ids_fail_cleanly() {
        let mut table = ResourceTable::new();
        let first = table.insert(Counter(1));
        assert!(table.remove(first));

        assert!(!table.contains(first));
        assert_eq!(table.get::<Counter>(first), None);
        assert_eq!(table.get_mut::<Counter>(first), None);
        assert_eq!(table.take::<Counter>(first), None);
        assert!(!table.remove(first));

        let second = table.insert(Counter(2));
        assert_ne!(second, first, "removed ids must not be reused");

        assert_eq!(table.get::<Counter>(ResourceId(99)), None);
        assert_eq!(table.get_mut::<Counter>(ResourceId(99)), None);
        assert_eq!(table.take::<Counter>(ResourceId(99)), None);
        assert!(!table.remove(ResourceId(99)));
        assert!(!table.contains(ResourceId(99)));
        assert_eq!(table.get::<Counter>(second), Some(&Counter(2)));
    }

    #[test]
    fn op_state_wraps_resources_and_typed_extension_data() {
        let mut state = OpState::new();
        assert_eq!(state.resource_table().len(), 0);

        let counter = state.insert_resource(Counter(1));
        assert!(state.contains_resource(counter));
        assert_eq!(state.get_resource::<Counter>(counter), Some(&Counter(1)));
        state
            .get_resource_mut::<Counter>(counter)
            .expect("mutable")
            .0 = 9;
        assert_eq!(
            state.resource_table().get::<Counter>(counter),
            Some(&Counter(9))
        );
        assert_eq!(state.take_resource::<Counter>(counter), Some(Counter(9)));
        assert!(!state.remove_resource(counter));

        assert!(state.put(Counter(4)).is_none());
        assert!(state.contains::<Counter>());
        assert_eq!(state.get::<Counter>(), Some(&Counter(4)));
        state.get_mut::<Counter>().expect("mutable").0 = 5;
        assert_eq!(state.put(Counter(6)), Some(Counter(5)));
        assert_eq!(state.take::<Counter>(), Some(Counter(6)));
        assert!(!state.contains::<Counter>());
    }
}
