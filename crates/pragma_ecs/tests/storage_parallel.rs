//! The storage shared between threads: what the `unsafe` of `raw.rs` must uphold (DECISIONS #46)
//! when systems and the chunks of a query run in parallel, small enough for Miri. Apart from
//! `storage.rs` because the thread pool keeps global memory, so Miri must not look for leaks here.
// Test code: a panic is a test failure.
#![allow(clippy::unwrap_used, clippy::panic, clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use pragma_core::prelude::{Grain, PoolConfig, ThreadPool};
use pragma_ecs::{Changed, EcsError, Query, Schedule, View, World};

/// Aligned to more than any allocation is by default.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(align(256))]
struct Wide(u8);

/// Zero-sized, and over-aligned on top.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(align(64))]
struct Nothing;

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
fn parallel_chunks_and_systems_do_not_alias() {
    fn write_u32(mut rows: View<(&mut u32, Option<&Wide>)>) -> Result<(), EcsError> {
        rows.par_for_each_mut(Grain::Fixed(3), |(mut a, wide)| {
            *a += wide.map_or(1, |w| u32::from(w.0));
        })
    }
    fn write_u64(mut rows: View<(&mut u64, Option<&Wide>)>) -> Result<(), EcsError> {
        for (mut b, wide) in rows.iter_mut()? {
            *b += wide.map_or(1, |w| u64::from(w.0));
        }
        Ok(())
    }
    fn compare(mut rows: View<(&u32, &u64), Changed<u32>>) -> Result<(), EcsError> {
        rows.par_for_each(Grain::Fixed(4), |(a, b)| assert_eq!(u64::from(*a), *b))
    }
    let mut world = mixed_world(40);
    let pool = ThreadPool::new(PoolConfig::default().with_workers(3)).unwrap();
    let mut builder = Schedule::builder();
    builder.add_system("u32", write_u32).unwrap();
    builder.add_system("u64", write_u64).unwrap();
    builder
        .add_system_with("compare", compare, |config| {
            config.after("u32").after("u64")
        })
        .unwrap();
    let mut schedule = builder.build().unwrap();
    for _ in 0..if cfg!(miri) { 3 } else { 200 } {
        schedule.run(&mut world, &pool).unwrap();
        // A new table between frames.
        let i = 1000_u32;
        world.spawn_bundle((i, u64::from(i), Wide(1))).unwrap();
    }
    let mut query = Query::<(&mut u32, &u64)>::new().unwrap();
    query
        .par_for_each_mut(&mut world, &pool, Grain::Fixed(2), |(mut a, b)| {
            assert_eq!(u64::from(*a), *b);
            *a = 0;
        })
        .unwrap();
}

/// Panics when cloned while its flag is set.
struct Fuse(Arc<AtomicBool>, String);

impl Clone for Fuse {
    fn clone(&self) -> Self {
        assert!(!self.0.swap(false, Relaxed), "boom");
        Self(Arc::clone(&self.0), self.1.clone())
    }
}

#[test]
fn a_panicking_system_gives_the_columns_back() {
    fn copy(mut rows: View<(&mut String, &Fuse)>) -> Result<(), EcsError> {
        for (mut text, fuse) in rows.iter_mut()? {
            *text = fuse.clone().1;
        }
        Ok(())
    }
    let armed = Arc::new(AtomicBool::new(true));
    let mut world = World::new();
    for i in 0..3 {
        let fuse = Fuse(Arc::clone(&armed), format!("{i}"));
        world.spawn_bundle((fuse, String::new())).unwrap();
    }
    let mut builder = Schedule::builder();
    builder.add_system("copy", copy).unwrap();
    let mut schedule = builder.build().unwrap();
    let pool = ThreadPool::new(PoolConfig::default().with_workers(1)).unwrap();
    assert!(matches!(
        schedule.run(&mut world, &pool),
        Err(EcsError::SystemPanicked { .. })
    ));
    schedule.run(&mut world, &pool).unwrap();
    let mut query = Query::<(&String, &Fuse)>::new().unwrap();
    let rows = query.iter(&world).unwrap();
    assert_eq!(rows.filter(|(text, fuse)| **text == fuse.1).count(), 3);
    drop(world);
    assert_eq!(Arc::strong_count(&armed), 1);
}
