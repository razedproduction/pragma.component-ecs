//! The storage under stress: what the `unsafe` of `raw.rs` must uphold (DECISIONS #46), checked
//! through the public API and small enough for Miri. Every component is dropped exactly once,
//! also when dropping or cloning one panics; zero-sized and over-aligned components; references
//! from one query do not alias. Systems and threads: `storage_parallel.rs`.
// Test code: a panic is a test failure.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use pragma_ecs::{Added, Changed, Entity, Query, World};

/// Counts the components alive; once armed, the next explosive one dropped or cloned panics.
#[derive(Clone, Default)]
struct Ledger {
    alive: Arc<AtomicUsize>,
    armed: Arc<AtomicBool>,
}

impl Ledger {
    fn alive(&self) -> usize {
        self.alive.load(Relaxed)
    }

    /// A component of kind `K`.
    fn part<const K: usize>(&self, value: u32, explosive: bool) -> Part<K> {
        self.alive.fetch_add(1, Relaxed);
        Part {
            value,
            text: value.to_string(),
            explosive,
            ledger: self.clone(),
        }
    }

    fn explode(&self, explosive: bool) {
        assert!(!(explosive && self.armed.swap(false, Relaxed)), "boom");
    }
}

/// A component that owns heap memory; the kinds are different component types.
struct Part<const K: usize> {
    value: u32,
    text: String,
    explosive: bool,
    ledger: Ledger,
}

impl<const K: usize> Part<K> {
    fn check(&self) -> u32 {
        assert_eq!(self.text, self.value.to_string());
        self.value
    }
}

impl<const K: usize> Clone for Part<K> {
    fn clone(&self) -> Self {
        self.ledger.explode(self.explosive);
        self.ledger.part(self.check(), self.explosive)
    }
}

impl<const K: usize> Drop for Part<K> {
    fn drop(&mut self) {
        self.check();
        self.ledger.alive.fetch_sub(1, Relaxed);
        self.ledger.explode(self.explosive);
    }
}

/// Aligned to more than any allocation is by default.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(align(256))]
struct Wide(u8);

/// Zero-sized, and over-aligned on top.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(align(64))]
struct Nothing;

fn is_aligned<T>(value: &T) -> bool {
    std::ptr::from_ref(value)
        .addr()
        .is_multiple_of(align_of::<T>())
}

/// The rows of `world` as its queries see them, checked against lookups by entity.
fn check_world(world: &World, expected: usize) {
    let mut rows = 0;
    let mut query = Query::<(
        Entity,
        Option<&Part<0>>,
        Option<&Part<1>>,
        Option<&Part<2>>,
        Option<&Wide>,
        Option<&Nothing>,
    )>::new()
    .unwrap();
    for (entity, a, b, c, wide, nothing) in query.iter(world).unwrap() {
        rows += 1;
        assert_eq!(
            a.map(Part::check),
            world.get::<Part<0>>(entity).map(Part::check)
        );
        assert_eq!(
            b.map(Part::check),
            world.get::<Part<1>>(entity).map(Part::check)
        );
        assert_eq!(
            c.map(Part::check),
            world.get::<Part<2>>(entity).map(Part::check)
        );
        assert_eq!(wide, world.get::<Wide>(entity));
        assert_eq!(nothing, world.get::<Nothing>(entity));
        assert!(wide.is_none_or(is_aligned) && nothing.is_none_or(is_aligned));
    }
    assert_eq!((rows, world.len()), (expected, expected));
}

/// The number of components of the kinds of [`Part`] an entity of the model has.
fn parts(model: &BTreeMap<Entity, [Option<u32>; 3]>) -> usize {
    model.values().flatten().flatten().count()
}

#[test]
fn every_component_is_dropped_once_whatever_happens_to_its_entity() {
    let ledger = Ledger::default();
    let mut world = World::new();
    let mut model: BTreeMap<Entity, [Option<u32>; 3]> = BTreeMap::new();
    let mut random = 0x9E37_79B9_u32;
    let steps = if cfg!(miri) { 150 } else { 5_000 };
    for step in 0..steps {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let pick = usize::try_from(random >> 8).unwrap();
        let entity = model.keys().nth(pick % model.len().max(1)).copied();
        match (random % 12, entity) {
            (0..=1, _) | (_, None) => {
                let bundle = (ledger.part::<0>(step, false), ledger.part::<2>(step, false));
                let entity = world.spawn_bundle(bundle).unwrap();
                model.insert(entity, [Some(step), None, Some(step)]);
            }
            (2, _) => {
                model.insert(world.spawn().unwrap(), [None; 3]);
            }
            (3, Some(e)) => {
                world.despawn(e).unwrap();
                model.remove(&e);
            }
            (4, Some(e)) => {
                let old = world.insert(e, ledger.part::<0>(step, false)).unwrap();
                let old = old.map(|part| part.check());
                assert_eq!(old, model.get_mut(&e).unwrap()[0].replace(step));
            }
            (5, Some(e)) => {
                let old = world.insert(e, ledger.part::<1>(step, false)).unwrap();
                let old = old.map(|part| part.check());
                assert_eq!(old, model.get_mut(&e).unwrap()[1].replace(step));
            }
            (6, Some(e)) => {
                let old = world.remove::<Part<0>>(e).unwrap();
                let old = old.map(|part| part.check());
                assert_eq!(old, model.get_mut(&e).unwrap()[0].take());
            }
            (7, Some(e)) => {
                let old = world.remove::<Part<2>>(e).unwrap();
                let old = old.map(|part| part.check());
                assert_eq!(old, model.get_mut(&e).unwrap()[2].take());
            }
            (8, Some(e)) => {
                let bundle = (
                    ledger.part::<1>(step, false),
                    Wide(1),
                    ledger.part::<0>(step, false),
                );
                world.insert_bundle(e, bundle).unwrap();
                let parts = model.get_mut(&e).unwrap();
                (parts[0], parts[1]) = (Some(step), Some(step));
            }
            (9, Some(e)) => drop(world.insert(e, Nothing).unwrap()),
            (10, Some(e)) => {
                world.remove::<Wide>(e).unwrap();
                world.remove::<Nothing>(e).unwrap();
            }
            (_, Some(e)) => assert_eq!(
                world.get::<Part<1>>(e).map(Part::check),
                model[&e][1],
                "a lookup changes nothing"
            ),
        }
        assert_eq!(ledger.alive(), parts(&model));
    }
    check_world(&world, model.len());
    drop(world);
    assert_eq!(ledger.alive(), 0);
}

/// A world of `count` entities with three parts each; the parts of kind `K` are explosive.
fn explosive_world<const K: usize>(ledger: &Ledger, count: u32) -> (World, Vec<Entity>) {
    let mut world = World::new();
    let entities = (0..count)
        .map(|i| {
            let bundle = (
                ledger.part::<0>(i, K == 0),
                ledger.part::<1>(i, K == 1),
                ledger.part::<2>(i, K == 2),
            );
            world.spawn_bundle(bundle).unwrap()
        })
        .collect();
    (world, entities)
}

/// Runs `f`, in which an armed component panics.
fn boom(ledger: &Ledger, f: impl FnOnce()) {
    ledger.armed.store(true, Relaxed);
    let panic = catch_unwind(AssertUnwindSafe(f)).unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"boom"));
}

fn panics_in_drop<const K: usize>() {
    let ledger = Ledger::default();
    let (mut world, entities) = explosive_world::<K>(&ledger, 5);

    // Despawning: the entity is gone with all of its components, the other rows are intact.
    boom(&ledger, || world.despawn(entities[1]).unwrap());
    assert!(!world.contains(entities[1]));
    assert_eq!(ledger.alive(), 12);
    check_world(&world, 4);

    // Replacing in place, and in a row that moves to another table: every value is replaced.
    boom(&ledger, || {
        let bundle = (ledger.part::<2>(20, false), ledger.part::<K>(21, false));
        // Two parts of one kind are no bundle: replace that kind alone then.
        if K == 2 {
            let (_, last) = bundle;
            world.insert_bundle(entities[0], (last,)).unwrap();
        } else {
            world.insert_bundle(entities[0], bundle).unwrap();
        }
    });
    assert_eq!(world.get::<Part<K>>(entities[0]).map(Part::check), Some(21));
    assert_eq!(ledger.alive(), 12);
    boom(&ledger, || {
        let bundle = (Nothing, ledger.part::<K>(30, false), Wide(3));
        world.insert_bundle(entities[2], bundle).unwrap();
    });
    assert_eq!(world.get::<Part<K>>(entities[2]).map(Part::check), Some(30));
    assert_eq!(world.get::<Wide>(entities[2]), Some(&Wide(3)));
    assert_eq!(world.get::<Nothing>(entities[2]), Some(&Nothing));
    assert_eq!(ledger.alive(), 12);
    check_world(&world, 4);

    // Moving rows runs no code of the component, so nothing explodes.
    ledger.armed.store(true, Relaxed);
    world.insert(entities[3], Wide(9)).unwrap();
    world.remove::<Wide>(entities[3]).unwrap();
    assert!(ledger.armed.load(Relaxed), "still armed");

    // The world still works, and dropping it drops the rest although one drop panics.
    ledger.armed.store(false, Relaxed);
    world.spawn_bundle((ledger.part::<K>(40, true),)).unwrap();
    check_world(&world, 5);
    boom(&ledger, move || drop(world));
    assert_eq!(ledger.alive(), 0);
}

#[test]
fn a_panic_in_a_components_drop_leaves_the_world_consistent() {
    panics_in_drop::<0>();
    panics_in_drop::<1>();
    panics_in_drop::<2>();
}

#[test]
fn a_panic_in_a_components_clone_leaves_the_world_consistent() {
    let ledger = Ledger::default();
    let (mut world, entities) = explosive_world::<1>(&ledger, 3);
    let mut query = Query::<(&mut Part<0>, &Part<1>)>::new().unwrap();
    boom(&ledger, || {
        for (mut a, b) in query.iter_mut(&mut world).unwrap() {
            a.value = 7;
            a.text = "7".to_owned();
            drop(b.clone());
        }
    });
    let of_first = world.get::<Part<1>>(entities[0]).unwrap();
    boom(&ledger, || {
        drop((ledger.part::<0>(8, false), of_first.clone()))
    });
    assert_eq!(ledger.alive(), 9);

    check_world(&world, 3);
    drop(world);
    assert_eq!(ledger.alive(), 0);
}

/// Entities in several tables, with and without each component.
fn mixed_world(count: u32) -> World {
    let mut world = World::new();
    for i in 0..count {
        let e = world.spawn_bundle((i, u64::from(i))).unwrap();
        if i % 2 == 0 {
            world.insert(e, Wide(1)).unwrap();
        }
        if i % 3 == 0 {
            world.insert(e, Nothing).unwrap();
        }
        if i % 5 == 0 {
            world.remove::<u64>(e).unwrap();
        }
    }
    world
}

#[test]
fn items_of_a_query_are_used_together_without_aliasing() {
    let mut world = mixed_world(40);
    let mut query = Query::<(&mut u32, &mut u64, Option<&Wide>, &u8)>::new().unwrap();
    let ids: Vec<Entity> = Query::<Entity>::new()
        .unwrap()
        .iter(&world)
        .unwrap()
        .collect();
    for e in &ids {
        world.insert(*e, 1_u8).unwrap();
    }
    // Every reference of every row alive at once, then written in reverse.
    let mut items: Vec<_> = query.iter_mut(&mut world).unwrap().collect();
    assert_eq!(items.len(), 32);
    for (a, b, wide, one) in items.iter_mut().rev() {
        **a += u32::from(**one);
        **b += u64::from(wide.map_or(0, |w| w.0));
    }
    drop(items);
    let mut sums = Query::<(&u32, &u64, Option<&Wide>)>::new().unwrap();
    for (a, b, wide) in sums.iter(&world).unwrap() {
        assert_eq!(u64::from(*a) + u64::from(wide.is_some()), *b + 1);
    }

    // The same component read twice; the same type filtered by its ticks and written.
    let mut twice = Query::<(&u32, &u32, Option<&u32>)>::new().unwrap();
    assert!(
        twice
            .iter(&world)
            .unwrap()
            .all(|(a, b, c)| a == b && c == Some(a))
    );
    let mut changed = Query::<&mut u32, (Changed<u32>, Added<u8>)>::new().unwrap();
    assert_eq!(
        changed
            .iter_mut(&mut world)
            .unwrap()
            .map(|mut a| *a += 1)
            .count(),
        40
    );
    assert_eq!(changed.iter_mut(&mut world).unwrap().count(), 0);
}

#[test]
fn worlds_and_their_items_cross_threads_like_their_components() {
    fn send_sync<T: Send + Sync>(_: &T) {}
    let mut world = mixed_world(8);
    send_sync(&world);
    let mut read = Query::<(&u32, Option<&Wide>)>::new().unwrap();
    let mut write = Query::<&mut u32>::new().unwrap();
    send_sync(&read);
    let rows = read.iter(&world).unwrap();
    send_sync(&rows);
    let count = std::thread::scope(|scope| scope.spawn(move || rows.count()).join().unwrap());
    assert_eq!(count, 8);
    let rows = write.iter_mut(&mut world).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || rows.for_each(|mut a| *a = 1));
    });
    world = std::thread::spawn(move || world).join().unwrap();
    assert_eq!(read.iter(&world).unwrap().map(|(a, _)| *a).sum::<u32>(), 8);
}
