//! Archetype tables (DECISIONS #8): entities with the same component set share a table whose
//! columns are parallel to its `entities` row list. The columns themselves live in the stores of
//! their component types (DECISIONS #46); a table holds their addresses.
#![forbid(unsafe_code)]

use std::any::TypeId;
use std::slice;

use crate::hash::TypeIdMap;
use crate::store::{ColumnAt, Stores};
use crate::{EcsError, Entity};

/// The cached transition by adding or removing one component type.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Edge {
    /// The table reached; the table itself if it already has the type that is added (never
    /// cached).
    pub(crate) to: u32,
    /// The column of the type: in the table reached when adding, in the table left when removing.
    pub(crate) at: ColumnAt,
}

/// The cached transition by inserting a bundle (DECISIONS #35).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BundleEdge {
    /// The table reached; the table itself if it already has every type of the bundle.
    pub(crate) to: u32,
    /// Where the list of the bundle's columns in that table, in tuple order, starts in the
    /// world's `bundle_columns`.
    pub(crate) columns: usize,
}

pub(crate) struct Archetype {
    /// Component types, sorted and unique.
    types: Vec<TypeId>,
    /// The column of every entry of `types`, in the same order.
    columns: Vec<ColumnAt>,
    /// The entity of every row.
    entities: Vec<Entity>,
    /// How many rows fit without growing `entities` or a column.
    room: usize,
    /// Cached transitions: the archetype reached by adding / removing one component type.
    add_edges: TypeIdMap<TypeId, Edge>,
    remove_edges: TypeIdMap<TypeId, Edge>,
    /// Cached transitions by bundle type. From the empty archetype, the table a bundle spawns
    /// into.
    bundle_edges: TypeIdMap<TypeId, BundleEdge>,
}

impl Archetype {
    /// A table for `types` (sorted, unique) with `columns` parallel to them.
    pub(crate) fn new(types: Vec<TypeId>, columns: Vec<ColumnAt>) -> Self {
        debug_assert!(types.windows(2).all(|w| matches!(w, [a, b] if a < b)));
        debug_assert_eq!(types.len(), columns.len());
        Self {
            types,
            columns,
            entities: Vec::new(),
            room: 0,
            add_edges: TypeIdMap::default(),
            remove_edges: TypeIdMap::default(),
            bundle_edges: TypeIdMap::default(),
        }
    }

    pub(crate) fn types(&self) -> &[TypeId] {
        &self.types
    }

    pub(crate) fn entities(&self) -> &[Entity] {
        &self.entities
    }

    /// Number of rows.
    pub(crate) fn len(&self) -> usize {
        self.entities.len()
    }

    /// The column of the type `ty`, if the table has one.
    pub(crate) fn column(&self, ty: TypeId) -> Option<ColumnAt> {
        let i = self.types.binary_search(&ty).ok()?;
        self.columns.get(i).copied()
    }

    /// The cached transition by adding (`add`) or removing the component type `ty`.
    pub(crate) fn edge(&self, add: bool, ty: TypeId) -> Option<Edge> {
        let edges = if add {
            &self.add_edges
        } else {
            &self.remove_edges
        };
        edges.get(&ty).copied()
    }

    /// Caches a transition. A cache is an optimization: running out of memory just skips it.
    pub(crate) fn cache_edge(&mut self, add: bool, ty: TypeId, edge: Edge) {
        let edges = if add {
            &mut self.add_edges
        } else {
            &mut self.remove_edges
        };
        if edges.try_reserve(1).is_ok() {
            edges.insert(ty, edge);
        }
    }

    pub(crate) fn bundle_edge(&self, bundle: TypeId) -> Option<BundleEdge> {
        self.bundle_edges.get(&bundle).copied()
    }

    /// Reserves room for the transition of one more bundle; `false` if out of memory.
    pub(crate) fn reserve_bundle_edge(&mut self) -> bool {
        self.bundle_edges.try_reserve(1).is_ok()
    }

    /// Caches the transition by a bundle; the room is reserved.
    pub(crate) fn cache_bundle_edge(&mut self, bundle: TypeId, edge: BundleEdge) {
        self.bundle_edges.insert(bundle, edge);
    }

    /// Reserves room for one more row in every column, so that the next push does not allocate.
    #[inline]
    pub(crate) fn reserve_row(&mut self, stores: &mut Stores) -> Result<(), EcsError> {
        if self.entities.len() < self.room {
            return Ok(());
        }
        self.grow(stores)
    }

    /// The growth path of [`reserve_row`](Self::reserve_row): grows what is full.
    #[cold]
    fn grow(&mut self, stores: &mut Stores) -> Result<(), EcsError> {
        let entities = self.entities.len().saturating_add(1);
        let oom = |_| EcsError::OutOfMemory { entities };
        self.entities.try_reserve(1).map_err(oom)?;
        let mut room = self.entities.capacity();
        for at in &self.columns {
            if let Some(store) = stores.get_mut(at.store) {
                room = room.min(store.reserve_row(at.slot).map_err(oom)?);
            }
        }
        self.room = room;
        Ok(())
    }

    /// Appends a row for `entity`; returns its number. The caller reserves the room first
    /// ([`reserve_row`](Self::reserve_row)) and fills the columns.
    pub(crate) fn push_entity(&mut self, entity: Entity) -> usize {
        let row = self.entities.len();
        self.entities.push(entity);
        row
    }

    /// Whether every column has exactly one row per entity (a debug check).
    pub(crate) fn is_aligned(&self, stores: &Stores) -> bool {
        let rows = Some(self.entities.len());
        self.columns.iter().all(|at| stores.rows(*at) == rows)
    }

    /// Removes `row` from the entity list (the last row takes its place) and returns the entity
    /// now at `row`, if any, so the caller can update its location. Columns are handled separately.
    pub(crate) fn swap_remove_entity(&mut self, row: usize) -> Option<Entity> {
        if row >= self.entities.len() {
            return None;
        }
        self.entities.swap_remove(row);
        self.entities.get(row).copied()
    }

    /// Moves the components of `row` to the end of the columns of `dest` (room reserved): the
    /// columns both tables have, the last row of each taking the place of `row`. One table must
    /// have every type of the other; returns the number of columns of `self` left as they are.
    /// The entity lists are left to the caller.
    pub(crate) fn move_row(&self, row: usize, dest: &Self, stores: &mut Stores) -> usize {
        // Both lists are in type order, so one pass pairs the columns by store.
        let mut targets = dest.columns.iter();
        let adding = dest.columns.len() > self.columns.len();
        let mut left = 0_usize;
        let mut target = targets.next();
        for from in &self.columns {
            while adding && target.is_some_and(|to| to.store != from.store) {
                target = targets.next();
            }
            match target {
                Some(to) if to.store == from.store => {
                    let moved = stores
                        .get_mut(from.store)
                        .is_some_and(|store| store.move_row(from.slot, to.slot, row));
                    debug_assert!(moved, "row {row} out of range");
                    target = targets.next();
                }
                _ => left = left.saturating_add(1),
            }
        }
        left
    }
}

/// Drops the components of a row that is already gone from its table's entity list. If dropping
/// one panics, the others are still removed, so the columns stay parallel (DECISIONS #46).
pub(crate) struct DropRow<'a> {
    stores: &'a mut Stores,
    columns: slice::Iter<'a, ColumnAt>,
    row: usize,
}

impl<'a> DropRow<'a> {
    pub(crate) fn new(stores: &'a mut Stores, table: &'a Archetype, row: usize) -> Self {
        Self {
            stores,
            columns: table.columns.iter(),
            row,
        }
    }

    pub(crate) fn run(&mut self) {
        while let Some(at) = self.columns.next() {
            let dropped = self
                .stores
                .get_mut(at.store)
                .is_some_and(|store| store.drop_row(at.slot, self.row));
            debug_assert!(dropped, "row {} out of range", self.row);
        }
    }
}

impl Drop for DropRow<'_> {
    fn drop(&mut self) {
        self.run();
    }
}

/// Mutable references to two different elements of a slice; `None` if `a == b` or out of range.
pub(crate) fn two_mut<T>(slice: &mut [T], a: usize, b: usize) -> Option<(&mut T, &mut T)> {
    if a < b {
        let (left, right) = slice.split_at_mut_checked(b)?;
        Some((left.get_mut(a)?, right.first_mut()?))
    } else if b < a {
        let (left, right) = slice.split_at_mut_checked(a)?;
        let (eb, ea) = (left.get_mut(b)?, right.first_mut()?);
        Some((ea, eb))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_mut_rejects_aliasing_and_out_of_range() {
        let mut v = [1, 2, 3];
        assert!(two_mut(&mut v, 1, 1).is_none());
        assert!(two_mut(&mut v, 0, 3).is_none());
        let (a, b) = two_mut(&mut v, 2, 0).unwrap();
        std::mem::swap(a, b);
        assert_eq!(v, [3, 2, 1]);
    }
}
