//! Where storage spends its time, `pragma_ecs` next to `hecs` and `bevy_ecs` (DECISIONS #46).
//! `baseline.rs` compares whole workloads; this file isolates the costs that do not depend on
//! the number of rows of a large table. Each criterion group is one workload, each function in
//! it one library (a library without an equivalent has none):
//!
//! - `tables_{read,write}_{1,2,4,8}`: a query of 1 to 8 elements over 4 rows in each of 256
//!   tables, so nearly all of the time is the switch to the next table;
//! - `tables_changed_{none,all}`: a `Changed` filter over the same tables (`hecs` has none);
//! - `moves_{2,4,8}`: add and remove a component on 10 000 entities that have 2 to 8 others;
//! - `moves_commands_{2,8}`: the same through deferred commands;
//! - `random_get`, `random_get_mut`: 10 000 lookups in random order among 100 000 entities;
//! - `spawn_{2,8}`, `despawn_random`: 10 000 entities; `respawn`: 1000 spawns and despawns in a
//!   warm world;
//! - `frame_tables`: a frame of eight small systems over the 256 tables on one worker (`hecs`
//!   has no systems); `frame_lend`: the same frame with systems that touch no row;
//! - `rows_for`, `rows_for_each`: `(&mut, &)` over 100 000 rows of one table, the large-table
//!   case that the others must not be traded for.
//!
//! `cargo bench --manifest-path baseline/Cargo.toml --bench storage`
#![allow(missing_docs, clippy::unwrap_used, clippy::cast_precision_loss)]

use std::hint::black_box;

use bevy_ecs::component::Component;
use bevy_ecs::prelude as bevy;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use pragma_ecs::pragma_core::prelude::{PoolConfig, ThreadPool};

const MOVED: usize = 10_000;
const LARGE: usize = 100_000;
const ROWS_PER_TABLE: usize = 4;

/// Eight distinct component types of 12 bytes.
#[derive(Clone, Copy, Component)]
struct C<const K: usize>([f32; 3]);

/// Eight markers; their combinations put entities into 256 tables.
#[derive(Clone, Copy, Component)]
struct Mark<const K: usize>;

/// The component that is added and removed.
#[derive(Clone, Copy, Component)]
struct Extra(#[allow(dead_code)] u32);

fn c<const K: usize>(i: usize) -> C<K> {
    C([i as f32; 3])
}

fn step<const A: usize, const B: usize>(a: &mut C<A>, b: &C<B>) {
    for (a, b) in a.0.iter_mut().zip(b.0) {
        *a += b * 0.016;
    }
}

macro_rules! bundle {
    (2, $i:expr) => {
        (c::<0>($i), c::<1>($i))
    };
    (4, $i:expr) => {
        (c::<0>($i), c::<1>($i), c::<2>($i), c::<3>($i))
    };
    (8, $i:expr) => {
        (
            c::<0>($i),
            c::<1>($i),
            c::<2>($i),
            c::<3>($i),
            c::<4>($i),
            c::<5>($i),
            c::<6>($i),
            c::<7>($i),
        )
    };
}

/// `$n` entities with `$width` components in every library.
macro_rules! pragma_world {
    ($width:tt, $n:expr) => {{
        let mut world = pragma_ecs::World::new();
        let ids: Vec<_> = (0..$n)
            .map(|i| world.spawn_bundle(bundle!($width, i)).unwrap())
            .collect();
        (world, ids)
    }};
}
macro_rules! hecs_world {
    ($width:tt, $n:expr) => {{
        let mut world = hecs::World::new();
        let ids: Vec<_> = (0..$n).map(|i| world.spawn(bundle!($width, i))).collect();
        (world, ids)
    }};
}
macro_rules! bevy_world {
    ($width:tt, $n:expr) => {{
        let mut world = bevy::World::new();
        let ids: Vec<_> = (0..$n)
            .map(|i| world.spawn(bundle!($width, i)).id())
            .collect();
        (world, ids)
    }};
}

/// Calls `$mark!(K)` for every marker whose bit is set in `$bits`.
macro_rules! marks {
    ($bits:expr, $mark:ident) => {
        marks!(@ $bits, $mark, 0 1 2 3 4 5 6 7)
    };
    (@ $bits:expr, $mark:ident, $($k:literal)*) => {
        $(if $bits & (1 << $k) != 0 { $mark!($k); })*
    };
}

fn pragma_tables() -> pragma_ecs::World {
    let mut world = pragma_ecs::World::new();
    for i in 0..256 * ROWS_PER_TABLE {
        let e = world.spawn_bundle(bundle!(8, i)).unwrap();
        macro_rules! mark {
            ($k:literal) => {
                world.insert(e, Mark::<$k>).unwrap()
            };
        }
        marks!(i % 256, mark);
    }
    world
}

fn hecs_tables() -> hecs::World {
    let mut world = hecs::World::new();
    for i in 0..256 * ROWS_PER_TABLE {
        let e = world.spawn(bundle!(8, i));
        macro_rules! mark {
            ($k:literal) => {
                world.insert_one(e, Mark::<$k>).unwrap()
            };
        }
        marks!(i % 256, mark);
    }
    world
}

fn bevy_tables() -> bevy::World {
    let mut world = bevy::World::new();
    for i in 0..256 * ROWS_PER_TABLE {
        let e = world.spawn(bundle!(8, i)).id();
        macro_rules! mark {
            ($k:literal) => {
                world.entity_mut(e).insert(Mark::<$k>)
            };
        }
        marks!(i % 256, mark);
    }
    world
}

macro_rules! tables_group {
    ($c:expr, $name:literal, $data:ty, |$row:pat_param| $body:expr) => {{
        let mut g = $c.benchmark_group($name);
        let mut world = pragma_tables();
        let mut query = pragma_ecs::Query::<$data>::new().unwrap();
        g.bench_function("pragma_ecs", |b| {
            b.iter(|| {
                #[allow(unused_mut)]
                for $row in query.iter_mut(&mut world).unwrap() {
                    $body;
                }
            });
        });
        let mut world = hecs_tables();
        let mut query = hecs::PreparedQuery::<$data>::new();
        g.bench_function("hecs", |b| {
            b.iter(|| {
                #[allow(unused_mut)]
                for $row in query.query_mut(&mut world) {
                    $body;
                }
            });
        });
        let mut world = bevy_tables();
        let mut query = world.query::<$data>();
        g.bench_function("bevy_ecs", |b| {
            b.iter(|| {
                #[allow(unused_mut)]
                for $row in query.iter_mut(&mut world) {
                    $body;
                }
            });
        });
        g.finish();
    }};
}

type W4 = (
    &'static mut C<0>,
    &'static mut C<1>,
    &'static mut C<2>,
    &'static mut C<3>,
);
type R4 = (&'static C<0>, &'static C<1>, &'static C<2>, &'static C<3>);
type W8 = (
    &'static mut C<0>,
    &'static mut C<1>,
    &'static mut C<2>,
    &'static mut C<3>,
    &'static mut C<4>,
    &'static mut C<5>,
    &'static mut C<6>,
    &'static mut C<7>,
);
type R8 = (
    &'static C<0>,
    &'static C<1>,
    &'static C<2>,
    &'static C<3>,
    &'static C<4>,
    &'static C<5>,
    &'static C<6>,
    &'static C<7>,
);

fn tables(crit: &mut Criterion) {
    tables_group!(crit, "tables_read_1", &C<0>, |a| black_box(a.0[0]));
    tables_group!(crit, "tables_read_2", (&C<0>, &C<1>), |(a, b)| black_box(
        a.0[0] + b.0[0]
    ));
    tables_group!(crit, "tables_read_4", R4, |(a, b, c, d)| black_box(
        a.0[0] + b.0[0] + c.0[0] + d.0[0]
    ));
    tables_group!(crit, "tables_read_8", R8, |(a, b, c, d, e, f, g, h)| {
        black_box(a.0[0] + b.0[0] + c.0[0] + d.0[0] + e.0[0] + f.0[0] + g.0[0] + h.0[0])
    });
    tables_group!(crit, "tables_write_1", &mut C<0>, |mut a| a.0[0] += 1.0);
    tables_group!(crit, "tables_write_2", (&mut C<0>, &mut C<1>), |(
        mut a,
        mut b,
    )| {
        a.0[0] += 1.0;
        b.0[0] += 1.0;
    });
    tables_group!(crit, "tables_write_4", W4, |(
        mut a,
        mut b,
        mut c,
        mut d,
    )| {
        a.0[0] += 1.0;
        b.0[0] += 1.0;
        c.0[0] += 1.0;
        d.0[0] += 1.0;
    });
    tables_group!(crit, "tables_write_8", W8, |(
        mut a,
        mut b,
        mut c,
        mut d,
        mut e,
        mut f,
        mut g,
        mut h,
    )| {
        a.0[0] += 1.0;
        b.0[0] += 1.0;
        c.0[0] += 1.0;
        d.0[0] += 1.0;
        e.0[0] += 1.0;
        f.0[0] += 1.0;
        g.0[0] += 1.0;
        h.0[0] += 1.0;
    });
}

fn changed(crit: &mut Criterion) {
    let mut g = crit.benchmark_group("tables_changed_none");
    let mut world = pragma_tables();
    let mut query = pragma_ecs::Query::<(&C<0>, &C<1>), pragma_ecs::Changed<C<0>>>::new().unwrap();
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| query.iter(&world).unwrap().count());
    });
    let mut bevy_world = bevy_tables();
    let mut state =
        bevy_ecs::system::SystemState::<bevy::Query<(&C<0>, &C<1>), bevy::Changed<C<0>>>>::new(
            &mut bevy_world,
        );
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| state.get(&bevy_world).unwrap().iter().count());
    });
    g.finish();

    let mut g = crit.benchmark_group("tables_changed_all");
    let mut write = pragma_ecs::Query::<&mut C<0>>::new().unwrap();
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| {
            for mut a in write.iter_mut(&mut world).unwrap() {
                a.0[0] += 1.0;
            }
            query.iter(&world).unwrap().count()
        });
    });
    let mut write = bevy_ecs::system::SystemState::<bevy::Query<&mut C<0>>>::new(&mut bevy_world);
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| {
            for mut a in &mut write.get_mut(&mut bevy_world).unwrap() {
                a.0[0] += 1.0;
            }
            state.get(&bevy_world).unwrap().iter().count()
        });
    });
    g.finish();
}

macro_rules! moves_group {
    ($c:expr, $name:literal, $width:tt) => {{
        let mut g = $c.benchmark_group($name);
        let (mut world, ids) = pragma_world!($width, MOVED);
        g.bench_function("pragma_ecs", |b| {
            b.iter(|| {
                for &e in &ids {
                    world.insert(e, Extra(1)).unwrap();
                }
                for &e in &ids {
                    black_box(world.remove::<Extra>(e).unwrap());
                }
            });
        });
        let (mut world, ids) = hecs_world!($width, MOVED);
        g.bench_function("hecs", |b| {
            b.iter(|| {
                for &e in &ids {
                    world.insert_one(e, Extra(1)).unwrap();
                }
                for &e in &ids {
                    black_box(world.remove_one::<Extra>(e).unwrap());
                }
            });
        });
        let (mut world, ids) = bevy_world!($width, MOVED);
        g.bench_function("bevy_ecs", |b| {
            b.iter(|| {
                for &e in &ids {
                    world.entity_mut(e).insert(Extra(1));
                }
                for &e in &ids {
                    world.entity_mut(e).remove::<Extra>();
                }
            });
        });
        g.finish();
    }};
}

fn pool() -> ThreadPool {
    ThreadPool::new(PoolConfig::default().with_workers(1)).unwrap()
}

/// One system over `pragma_ecs` that records what `record` does.
fn recorder(
    ids: Vec<pragma_ecs::Entity>,
    record: fn(&mut pragma_ecs::Commands<'_>, pragma_ecs::Entity),
) -> pragma_ecs::Schedule {
    let mut builder = pragma_ecs::Schedule::builder();
    builder
        .add_system("record", move |mut commands: pragma_ecs::Commands<'_>| {
            for &e in &ids {
                record(&mut commands, e);
            }
        })
        .unwrap();
    builder.build().unwrap()
}

macro_rules! moves_commands_group {
    ($c:expr, $name:literal, $width:tt) => {{
        let mut g = $c.benchmark_group($name);
        let pool = pool();
        let (mut world, ids) = pragma_world!($width, MOVED);
        let mut add = recorder(ids.clone(), |c, e| c.insert(e, Extra(1)).unwrap());
        let mut remove = recorder(ids, |c, e| c.remove::<Extra>(e).unwrap());
        g.bench_function("pragma_ecs", |b| {
            b.iter(|| {
                add.run(&mut world, &pool).unwrap();
                remove.run(&mut world, &pool).unwrap();
            });
        });
        let (mut world, ids) = hecs_world!($width, MOVED);
        let mut buffer = hecs::CommandBuffer::new();
        g.bench_function("hecs", |b| {
            b.iter(|| {
                for &e in &ids {
                    buffer.insert_one(e, Extra(1));
                }
                buffer.run_on(&mut world);
                for &e in &ids {
                    buffer.remove_one::<Extra>(e);
                }
                buffer.run_on(&mut world);
            });
        });
        let (mut world, ids) = bevy_world!($width, MOVED);
        g.bench_function("bevy_ecs", |b| {
            b.iter(|| {
                let mut commands = world.commands();
                for &e in &ids {
                    commands.entity(e).insert(Extra(1));
                }
                world.flush();
                let mut commands = world.commands();
                for &e in &ids {
                    commands.entity(e).remove::<Extra>();
                }
                world.flush();
            });
        });
        g.finish();
    }};
}

fn moves(crit: &mut Criterion) {
    moves_group!(crit, "moves_2", 2);
    moves_group!(crit, "moves_4", 4);
    moves_group!(crit, "moves_8", 8);
    moves_commands_group!(crit, "moves_commands_2", 2);
    moves_commands_group!(crit, "moves_commands_8", 8);
}

/// A fixed permutation: `count` of the `ids`, in an order that visits memory at random.
fn shuffled<T: Copy>(ids: &[T], count: usize) -> Vec<T> {
    let mut order: Vec<usize> = (0..ids.len()).collect();
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    for i in (1..order.len()).rev() {
        // xorshift64
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        order.swap(i, (state % (i as u64 + 1)) as usize);
    }
    order.into_iter().take(count).map(|i| ids[i]).collect()
}

fn random(crit: &mut Criterion) {
    let (mut pragma, ids) = pragma_world!(4, LARGE);
    let pragma_ids = shuffled(&ids, MOVED);
    let (mut hecs, ids) = hecs_world!(4, LARGE);
    let hecs_ids = shuffled(&ids, MOVED);
    let (mut bevy, ids) = bevy_world!(4, LARGE);
    let bevy_ids = shuffled(&ids, MOVED);

    let mut g = crit.benchmark_group("random_get");
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| -> f32 {
            let get = |&e| pragma.get::<C<1>>(e).unwrap().0[0];
            pragma_ids.iter().map(get).sum()
        });
    });
    g.bench_function("hecs", |b| {
        b.iter(|| -> f32 {
            let get = |&e| hecs.get::<&C<1>>(e).unwrap().0[0];
            hecs_ids.iter().map(get).sum()
        });
    });
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| -> f32 {
            let get = |&e| bevy.get::<C<1>>(e).unwrap().0[0];
            bevy_ids.iter().map(get).sum()
        });
    });
    g.finish();

    let mut g = crit.benchmark_group("random_get_mut");
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| {
            for &e in &pragma_ids {
                pragma.get_mut::<C<1>>(e).unwrap().0[0] += 1.0;
            }
        });
    });
    g.bench_function("hecs", |b| {
        b.iter(|| {
            for &e in &hecs_ids {
                hecs.query_one_mut::<&mut C<1>>(e).unwrap().0[0] += 1.0;
            }
        });
    });
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| {
            for &e in &bevy_ids {
                bevy.get_mut::<C<1>>(e).unwrap().0[0] += 1.0;
            }
        });
    });
    g.finish();
}

macro_rules! spawn_group {
    ($c:expr, $name:literal, $width:tt) => {{
        let mut g = $c.benchmark_group($name);
        g.bench_function("pragma_ecs", |b| b.iter(|| pragma_world!($width, MOVED)));
        g.bench_function("hecs", |b| b.iter(|| hecs_world!($width, MOVED)));
        g.bench_function("bevy_ecs", |b| b.iter(|| bevy_world!($width, MOVED)));
        g.finish();
    }};
}

fn spawn(crit: &mut Criterion) {
    spawn_group!(crit, "spawn_2", 2);
    spawn_group!(crit, "spawn_8", 8);

    let mut g = crit.benchmark_group("despawn_random");
    let order = shuffled(&(0..MOVED).collect::<Vec<_>>(), MOVED);
    macro_rules! despawn {
        ($name:literal, $world:ident) => {
            g.bench_function($name, |b| {
                b.iter_batched(
                    || $world!(4, MOVED),
                    |(mut world, ids)| {
                        for &i in &order {
                            let _ = black_box(world.despawn(ids[i]));
                        }
                        world
                    },
                    BatchSize::LargeInput,
                );
            });
        };
    }
    despawn!("pragma_ecs", pragma_world);
    despawn!("hecs", hecs_world);
    despawn!("bevy_ecs", bevy_world);
    g.finish();

    let mut g = crit.benchmark_group("respawn");
    let (mut world, _) = pragma_world!(4, 1000);
    g.bench_function("pragma_ecs", |b| {
        let mut ids = Vec::with_capacity(1000);
        b.iter(|| {
            ids.extend((0..1000).map(|i| world.spawn_bundle(bundle!(4, i)).unwrap()));
            ids.drain(..).for_each(|e| world.despawn(e).unwrap());
        });
    });
    let (mut world, _) = hecs_world!(4, 1000);
    g.bench_function("hecs", |b| {
        let mut ids = Vec::with_capacity(1000);
        b.iter(|| {
            ids.extend((0..1000).map(|i| world.spawn(bundle!(4, i))));
            ids.drain(..).for_each(|e| world.despawn(e).unwrap());
        });
    });
    let (mut world, _) = bevy_world!(4, 1000);
    g.bench_function("bevy_ecs", |b| {
        let mut ids = Vec::with_capacity(1000);
        b.iter(|| {
            ids.extend((0..1000).map(|i| world.spawn(bundle!(4, i)).id()));
            ids.drain(..).for_each(|e| assert!(world.despawn(e)));
        });
    });
    g.finish();
}

fn pragma_step<const A: usize, const B: usize>(
    mut view: pragma_ecs::View<'_, '_, (&mut C<A>, &C<B>)>,
) {
    for (mut a, b) in view.iter_mut().unwrap() {
        step(&mut a, b);
    }
}

fn pragma_idle<const A: usize, const B: usize>(view: pragma_ecs::View<'_, '_, (&mut C<A>, &C<B>)>) {
    black_box(&view);
}

fn bevy_step<const A: usize, const B: usize>(mut query: bevy::Query<(&mut C<A>, &C<B>)>) {
    for (mut a, b) in &mut query {
        step(&mut a, b);
    }
}

fn bevy_idle<const A: usize, const B: usize>(query: bevy::Query<(&mut C<A>, &C<B>)>) {
    black_box(&query);
}

/// Eight systems, each writing one component and reading the next.
macro_rules! eight {
    ($system:ident, $add:ident) => {
        $add!($system, 0 1);
        $add!($system, 1 2);
        $add!($system, 2 3);
        $add!($system, 3 4);
        $add!($system, 4 5);
        $add!($system, 5 6);
        $add!($system, 6 7);
        $add!($system, 7 0);
    };
}

macro_rules! frame_group {
    ($c:expr, $name:literal, $pragma:ident, $bevy:ident) => {{
        let mut g = $c.benchmark_group($name);
        let pool = pool();
        let mut world = pragma_tables();
        let mut builder = pragma_ecs::Schedule::builder().ordered();
        macro_rules! add {
            ($system:ident, $a:literal $b:literal) => {
                builder
                    .add_system(stringify!($a), $system::<$a, $b>)
                    .unwrap();
            };
        }
        eight!($pragma, add);
        let mut schedule = builder.build().unwrap();
        g.bench_function("pragma_ecs", |b| {
            b.iter(|| schedule.run(&mut world, &pool).unwrap());
        });

        let mut world = bevy_tables();
        let mut schedule = bevy::Schedule::default();
        macro_rules! add {
            ($system:ident, $a:literal $b:literal) => {
                schedule.add_systems($system::<$a, $b>);
            };
        }
        eight!($bevy, add);
        g.bench_function("bevy_ecs", |b| {
            b.iter(|| schedule.run(&mut world));
        });
        g.finish();
    }};
}

fn frame(crit: &mut Criterion) {
    frame_group!(crit, "frame_tables", pragma_step, bevy_step);
    frame_group!(crit, "frame_lend", pragma_idle, bevy_idle);
}

fn rows(crit: &mut Criterion) {
    let (mut pragma, _) = pragma_world!(2, LARGE);
    let mut pragma_query = pragma_ecs::Query::<(&mut C<0>, &C<1>)>::new().unwrap();
    let (mut hecs, _) = hecs_world!(2, LARGE);
    let mut hecs_query = hecs::PreparedQuery::<(&mut C<0>, &C<1>)>::new();
    let (mut bevy, _) = bevy_world!(2, LARGE);
    let mut bevy_query = bevy.query::<(&mut C<0>, &C<1>)>();

    let mut g = crit.benchmark_group("rows_for");
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| {
            for (mut a, b) in pragma_query.iter_mut(&mut pragma).unwrap() {
                step(&mut a, b);
            }
        });
    });
    g.bench_function("hecs", |b| {
        b.iter(|| {
            for (a, b) in hecs_query.query_mut(&mut hecs) {
                step(a, b);
            }
        });
    });
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| {
            for (mut a, b) in bevy_query.iter_mut(&mut bevy) {
                step(&mut a, b);
            }
        });
    });
    g.finish();

    let mut g = crit.benchmark_group("rows_for_each");
    g.bench_function("pragma_ecs", |b| {
        b.iter(|| {
            pragma_query
                .iter_mut(&mut pragma)
                .unwrap()
                .for_each(|(mut a, b)| step(&mut a, b));
        });
    });
    g.bench_function("hecs", |b| {
        b.iter(|| {
            hecs_query
                .query_mut(&mut hecs)
                .for_each(|(a, b)| step(a, b));
        });
    });
    g.bench_function("bevy_ecs", |b| {
        b.iter(|| {
            bevy_query
                .iter_mut(&mut bevy)
                .for_each(|(mut a, b)| step(&mut a, b));
        });
    });
    g.finish();
}

criterion_group!(benches, tables, changed, moves, random, spawn, frame, rows);
criterion_main!(benches);
