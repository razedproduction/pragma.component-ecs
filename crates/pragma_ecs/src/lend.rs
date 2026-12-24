//! Lending the world's columns to the frame graph for one frame (DECISIONS #18).
//!
//! Before a frame, the store of every component type some system uses ([`Columns<T>`]: its
//! columns in every table) is swapped with an empty one kept in the graph resource of the same
//! type. Systems borrow `Columns<T>` through the graph's per-resource lock, so systems with
//! disjoint component access run in parallel without `unsafe`. After the frame the same swap puts
//! the store back. A swap moves three words per component type, however many tables there are,
//! and never allocates (DECISIONS #46).
#![forbid(unsafe_code)]

use std::any::TypeId;
use std::mem;

use crate::store::Columns;
use crate::{Component, World};

/// The world itself during a frame: its tables' types and entities, the lent columns empty.
/// Every system reads it, so it never orders systems.
pub(crate) struct WorldSlot(pub(crate) World);

/// The name the frame graph reports for the lent columns of a component type: the component's
/// own name, if `resource` names a [`Columns`] slot.
pub(crate) fn data_name(resource: String) -> String {
    let wrapper = std::any::type_name::<Columns<()>>();
    let prefix = wrapper.strip_suffix("()>").unwrap_or(wrapper);
    match resource
        .strip_prefix(prefix)
        .and_then(|inner| inner.strip_suffix('>'))
    {
        Some(component) => component.to_owned(),
        None => resource,
    }
}

/// Lends and returns the columns of one component type.
#[derive(Clone, Copy)]
pub(crate) struct Lender {
    pub(crate) ty: TypeId,
    prepare: fn(&mut World),
    swap: fn(&mut World),
}

impl Lender {
    pub(crate) fn of<T: Component>() -> Self {
        Self {
            ty: TypeId::of::<T>(),
            prepare: prepare::<T>,
            swap: swap::<T>,
        }
    }

    /// Makes sure the graph resource exists. Nothing is lent yet.
    pub(crate) fn prepare(&self, world: &mut World) {
        (self.prepare)(world);
    }

    /// Lends the columns, or returns them if they are lent. Does not allocate.
    pub(crate) fn swap(&self, world: &mut World) {
        (self.swap)(world);
    }
}

fn prepare<T: Component>(world: &mut World) {
    let resources = world.resources_mut();
    if !resources.contains::<Columns<T>>() {
        resources.insert(Columns::<T>::default());
    }
}

fn swap<T: Component>(world: &mut World) {
    let (stores, resources) = world.lend_parts();
    // Without a store no table has the type: the resource stays empty.
    if let Some(store) = stores
        .id(TypeId::of::<T>())
        .and_then(|id| stores.typed_mut::<T>(id))
        && let Some(lent) = resources.get_mut::<Columns<T>>()
    {
        mem::swap(store, lent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Position(u32);

    #[test]
    fn lending_twice_returns_the_columns() {
        let mut world = World::new();
        let e = world.spawn().unwrap();
        world.insert(e, Position(7)).unwrap();
        let lender = Lender::of::<Position>();
        lender.prepare(&mut world);

        lender.swap(&mut world);
        assert!(world.get::<Position>(e).is_none(), "the column is lent");
        let lent = world.lend_parts().1.get_mut::<Columns<Position>>().unwrap();
        assert_eq!(
            lent.tables()
                .iter()
                .map(|column| column.values().len())
                .sum::<usize>(),
            1
        );
        assert!(format!("{lent:?}").starts_with("Columns"));

        lender.swap(&mut world);
        assert_eq!(world.get::<Position>(e).map(|p| p.0), Some(7));
    }

    #[test]
    fn graph_names_of_lent_columns_are_component_names() {
        let name = std::any::type_name::<Columns<Position>>().to_owned();
        assert_eq!(data_name(name), std::any::type_name::<Position>());
        assert_eq!(data_name("game::Score".to_owned()), "game::Score");
    }
}
