//! The columns of the world, stored by component type (DECISIONS #46).
//!
//! Every component type has one store: a [`Columns<T>`] with one column per table that has the
//! type, in ascending table order. A table knows its columns by address ([`ColumnAt`]). One
//! `downcast` therefore gives a query the typed columns of *all* its tables, a row moves between
//! two tables inside its store, and lending a type to a frame swaps one store.

use std::any::{Any, TypeId};
use std::collections::TryReserveError;
use std::fmt;

use crate::EcsError;
use crate::archetype::two_mut;
use crate::component::{ColumnData, Component};
use crate::fetch::StoreRef;
use crate::hash::TypeIdMap;

/// The address of a column: its component type's store and the column's place in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColumnAt {
    pub(crate) store: u32,
    pub(crate) slot: u32,
}

/// The column number of a table without the column; no store has so many.
pub(crate) const ABSENT: u32 = u32::MAX;

/// A table, store or slot number as an index. They are counted in `u32` to keep locations and
/// query caches small.
pub(crate) const fn index(id: u32) -> usize {
    // Lossless on every target with a 32-bit or wider address space.
    id as usize
}

/// Every column of the component type `T`: the element is addressed by [`ColumnAt::slot`].
///
/// Also the frame-graph resource through which a schedule lends the columns to its systems
/// (DECISIONS #18). Internal; visible only because query machinery names it.
#[doc(hidden)]
pub struct Columns<T> {
    tables: Vec<ColumnData<T>>,
    /// The column of every table, by table id: [`ABSENT`], or past the end, without one.
    slots: Vec<u32>,
}

impl<T> Default for Columns<T> {
    fn default() -> Self {
        Self {
            tables: Vec::new(),
            slots: Vec::new(),
        }
    }
}

impl<T> fmt::Debug for Columns<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Columns")
            .field("tables", &self.tables.len())
            .finish()
    }
}

impl<T> Columns<T> {
    pub(crate) fn tables(&self) -> &[ColumnData<T>] {
        &self.tables
    }

    /// The column of the table `table`, if it has one.
    #[inline]
    pub(crate) fn of_table(&self, table: u32) -> Option<&ColumnData<T>> {
        let slot = *self.slots.get(index(table))?;
        self.tables.get(index(slot))
    }

    /// The column of the table `table`, mutably, if it has one.
    #[inline]
    pub(crate) fn of_table_mut(&mut self, table: u32) -> Option<&mut ColumnData<T>> {
        let slot = *self.slots.get(index(table))?;
        self.tables.get_mut(index(slot))
    }

    pub(crate) fn tables_mut(&mut self) -> &mut [ColumnData<T>] {
        &mut self.tables
    }
}

/// A [`Columns<T>`] behind a trait object, so that a world can hold stores of different types
/// without `unsafe` (DECISIONS #9, #46).
pub(crate) trait Store: Any + Send + Sync {
    /// Reserves room for the column of the new table `table`.
    fn reserve_table(&mut self, table: u32) -> Result<(), TryReserveError>;

    /// Adds an empty column for the new table `table`, whose id is the highest so far; the room
    /// is reserved.
    fn push_table(&mut self, table: u32);

    /// Number of columns.
    fn len(&self) -> usize;

    /// Reserves room for one more row in the column `slot`; returns how many rows it then holds
    /// without growing.
    fn reserve_row(&mut self, slot: u32) -> Result<usize, TryReserveError>;

    /// Moves `row` of the column `from` to the end of the column `to`; the last row takes its
    /// place. `false` (nothing changed) if out of range. Does not allocate if `to` has room.
    fn move_row(&mut self, from: u32, to: u32, row: usize) -> bool;

    /// Drops `row` of the column `slot`; the last row takes its place. `false` if out of range.
    fn drop_row(&mut self, slot: u32, row: usize) -> bool;

    /// The row count of the column `slot`, if its ticks have as many rows (a debug check).
    fn rows(&self, slot: u32) -> Option<usize>;
}

impl<T: Component> Store for Columns<T> {
    fn reserve_table(&mut self, table: u32) -> Result<(), TryReserveError> {
        let slots = index(table).saturating_add(1);
        self.slots
            .try_reserve(slots.saturating_sub(self.slots.len()))?;
        self.tables.try_reserve(1)
    }

    fn push_table(&mut self, table: u32) {
        self.slots.resize(index(table), ABSENT);
        self.slots
            .push(u32::try_from(self.tables.len()).unwrap_or(ABSENT));
        self.tables.push(ColumnData::default());
    }

    fn len(&self) -> usize {
        self.tables.len()
    }

    fn reserve_row(&mut self, slot: u32) -> Result<usize, TryReserveError> {
        match self.tables.get_mut(index(slot)) {
            Some(column) => column.reserve_row(),
            None => Ok(0),
        }
    }

    fn move_row(&mut self, from: u32, to: u32, row: usize) -> bool {
        two_mut(&mut self.tables, index(from), index(to))
            .is_some_and(|(source, dest)| source.move_row(row, dest))
    }

    fn drop_row(&mut self, slot: u32, row: usize) -> bool {
        self.tables
            .get_mut(index(slot))
            .and_then(|column| column.swap_remove(row))
            .is_some()
    }

    fn rows(&self, slot: u32) -> Option<usize> {
        self.tables.get(index(slot))?.aligned_len()
    }
}

/// An empty store of `T`.
pub(crate) fn new_store<T: Component>() -> Box<dyn Store> {
    Box::new(Columns::<T>::default())
}

/// The stores of a world, numbered in the order their component types were first used.
#[derive(Default)]
pub(crate) struct Stores {
    list: Vec<Box<dyn Store>>,
    ids: TypeIdMap<TypeId, u32>,
}

impl Stores {
    /// The number of the store of the component type `ty`.
    pub(crate) fn id(&self, ty: TypeId) -> Option<u32> {
        self.ids.get(&ty).copied()
    }

    /// The store of `ty`, created with `new` if there is none; `None` if it cannot be allocated.
    pub(crate) fn ensure(&mut self, ty: TypeId, new: fn() -> Box<dyn Store>) -> Option<u32> {
        if let Some(id) = self.id(ty) {
            return Some(id);
        }
        let id = u32::try_from(self.list.len()).ok()?;
        self.list.try_reserve(1).ok()?;
        self.ids.try_reserve(1).ok()?;
        self.ids.insert(ty, id);
        self.list.push(new());
        Some(id)
    }

    pub(crate) fn get_mut(&mut self, id: u32) -> Option<&mut dyn Store> {
        Some(self.list.get_mut(index(id))?.as_mut())
    }

    /// Every column of `T`; empty if no table has `T`.
    pub(crate) fn columns<T: Component>(&self) -> &[ColumnData<T>] {
        self.id(TypeId::of::<T>())
            .and_then(|id| self.typed::<T>(id))
            .map_or(&[], Columns::tables)
    }

    /// The component of `T` at `row` of the table `table`.
    #[inline]
    pub(crate) fn component<T: Component>(&self, table: u32, row: usize) -> Option<&T> {
        self.typed::<T>(self.id(TypeId::of::<T>())?)?
            .of_table(table)?
            .values()
            .get(row)
    }

    /// The component of `T` at `row` of the table `table` and its changed tick, mutably.
    #[inline]
    pub(crate) fn component_mut<T: Component>(
        &mut self,
        table: u32,
        row: usize,
    ) -> Option<(&mut T, &mut u64)> {
        self.typed_mut::<T>(self.id(TypeId::of::<T>())?)?
            .of_table_mut(table)?
            .get_mut(row)
    }

    /// The store `id`, if it is the one of `T`.
    pub(crate) fn typed<T: Component>(&self, id: u32) -> Option<&Columns<T>> {
        let store: &dyn Any = self.list.get(index(id))?.as_ref();
        store.downcast_ref()
    }

    /// The store `id`, mutably, if it is the one of `T`.
    pub(crate) fn typed_mut<T: Component>(&mut self, id: u32) -> Option<&mut Columns<T>> {
        let store: &mut dyn Any = self.list.get_mut(index(id))?.as_mut();
        store.downcast_mut()
    }

    /// The column at `at`, mutably, if it holds `T`.
    pub(crate) fn column_mut<T: Component>(&mut self, at: ColumnAt) -> Option<&mut ColumnData<T>> {
        self.typed_mut::<T>(at.store)?
            .tables
            .get_mut(index(at.slot))
    }

    /// Reserves room for the column of `ty` in a new table and returns its future address: the
    /// caller adds the column with [`Store::push_table`].
    pub(crate) fn reserve_table(
        &mut self,
        ty: TypeId,
        table: u32,
        entities: usize,
    ) -> Result<ColumnAt, EcsError> {
        let id = self.id(ty).ok_or(EcsError::CapacityExhausted)?;
        let store = self.get_mut(id).ok_or(EcsError::CapacityExhausted)?;
        let slot = u32::try_from(store.len()).map_err(|_| EcsError::CapacityExhausted)?;
        store
            .reserve_table(table)
            .map_err(|_| EcsError::OutOfMemory { entities })?;
        Ok(ColumnAt { store: id, slot })
    }

    /// The row count of the column at `at` (a debug check).
    pub(crate) fn rows(&self, at: ColumnAt) -> Option<usize> {
        self.list.get(index(at.store))?.rows(at.slot)
    }

    /// The stores with the numbers of `plan` (ascending), shared.
    pub(crate) fn shared<'w>(
        &'w self,
        plan: &[(u32, TypeId)],
    ) -> impl Iterator<Item = (TypeId, StoreRef<'w>)> {
        plan.iter().filter_map(|(id, ty)| {
            let store: &'w dyn Any = self.list.get(index(*id))?.as_ref();
            Some((*ty, StoreRef::Shared(store)))
        })
    }

    /// The stores with the numbers of `plan` (ascending), each exclusively: the list is walked
    /// once, so no store is handed out twice (DECISIONS #13).
    pub(crate) fn unique<'w>(
        &'w mut self,
        plan: &[(u32, TypeId)],
    ) -> impl Iterator<Item = (TypeId, StoreRef<'w>)> {
        let mut rest = self.list.iter_mut();
        let mut next = 0_usize;
        plan.iter().filter_map(move |(id, ty)| {
            let store: &'w mut dyn Any = rest.nth(index(*id).checked_sub(next)?)?.as_mut();
            next = index(*id).saturating_add(1);
            Some((*ty, StoreRef::Unique(store)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_move_inside_a_store() {
        let mut stores = Stores::default();
        let id = stores
            .ensure(TypeId::of::<u32>(), new_store::<u32>)
            .unwrap();
        assert_eq!(
            stores.ensure(TypeId::of::<u32>(), new_store::<u32>),
            Some(id)
        );
        assert!(stores.typed::<u64>(id).is_none());
        let store = stores.get_mut(id).unwrap();
        for table in [1, 3] {
            store.reserve_table(table).unwrap();
            store.push_table(table);
        }
        assert!(store.reserve_row(0).unwrap() >= 1);
        let at = |slot| ColumnAt { store: id, slot };
        for (tick, value) in [(1, 1_u32), (2, 2), (3, 3)] {
            let column = stores.column_mut::<u32>(at(0)).unwrap();
            assert_eq!(column.put(column.values().len(), value, tick), None);
        }

        let store = stores.get_mut(id).unwrap();
        assert!(!store.move_row(0, 1, 3));
        assert!(!store.move_row(0, 0, 0), "one column");
        assert!(!store.move_row(0, 2, 0), "no such column");
        assert!(store.move_row(0, 1, 0));
        assert!(store.drop_row(0, 1));
        assert!(!store.drop_row(0, 1));
        assert_eq!((store.rows(0), store.rows(1)), (Some(1), Some(1)));
        assert_eq!(stores.columns::<u32>()[0].values(), [3]);
        assert_eq!(stores.columns::<u32>()[1].values(), [1]);
        assert_eq!(stores.columns::<u32>()[1].added(), [1]);
        assert!(stores.columns::<u8>().is_empty());
        let columns = stores.typed_mut::<u32>(id).unwrap();
        let of = |table| columns.of_table(table).map(ColumnData::values);
        assert_eq!([of(0), of(1), of(2)], [None, Some(&[3][..]), None]);
        assert_eq!([of(3), of(4)], [Some(&[1][..]), None]);
        assert!(columns.of_table_mut(3).is_some());
        assert!(columns.of_table_mut(2).is_none());
    }
}
