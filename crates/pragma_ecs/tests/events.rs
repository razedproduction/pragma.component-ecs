//! Events published at the sync point (DECISIONS #24, #26).
//!
//! The property test runs random writer and reader systems (readers skipping frames) together
//! with sends, manual updates and reads from outside the schedule, and checks every read and the
//! kept events against a naive model of the two buffers, on 1 and 4 workers, with the automatic
//! and the manual event update (DECISIONS #45). A second property runs a frame loop of phases
//! and a fixed step with one `World::update_events` per frame. The oracles (`common/events.rs`)
//! are shared with the `events` fuzz target (DECISIONS #30, #40).
// Test code: a panic is a test failure.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::needless_pass_by_value
)]

mod common;

use common::events::{Case, FrameLoop, Phase, Step, check, check_frames, decode, decode_frames};
use pragma_core::prelude::{PoolConfig, ThreadPool};
use pragma_ecs::{
    EcsError, EventCursor, EventReader, EventWriter, Events, Res, ResMut, Schedule, World,
};
use proptest::prelude::*;

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => Just(Step::Frame),
        1 => any::<u32>().prop_map(Step::Send),
        1 => Just(Step::Update),
        1 => Just(Step::UpdateEvents),
        1 => Just(Step::Read),
    ]
}

fn phase() -> impl Strategy<Value = Phase> {
    (
        proptest::collection::vec(
            proptest::collection::vec(proptest::collection::vec(any::<u32>(), 0..3), 1..4),
            0..3,
        ),
        0..3_usize,
    )
        .prop_map(|(writers, readers)| Phase { writers, readers })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Invariant: every reader, inside or outside systems, reads exactly the kept events it has
    /// not read yet, in sending order, and the world keeps exactly the events of the last two
    /// updates, on 1 and 4 workers.
    #[test]
    fn events_match_a_two_buffer_model(
        writers in proptest::collection::vec(
            proptest::collection::vec(proptest::collection::vec(any::<u32>(), 0..4), 1..4),
            0..4,
        ),
        readers in proptest::collection::vec(proptest::collection::vec(any::<bool>(), 1..5), 0..4),
        steps in proptest::collection::vec(step(), 0..64),
        manual in any::<bool>(),
    ) {
        check(&Case { writers, readers, steps, manual });
    }

    /// Invariant (E1): in a frame loop (a fixed step 0..k times per frame, then the other
    /// phases, then `World::update_events`, every schedule with the manual update) every read
    /// matches the two-buffer model counted in frames, and a reader that runs every frame reads
    /// every event exactly once, in publishing order, on 1 and 4 workers.
    #[test]
    fn a_frame_loop_reads_every_event_once(
        phases in proptest::collection::vec(phase(), 1..4),
        frames in proptest::collection::vec(0..5_usize, 0..24),
    ) {
        check_frames(&FrameLoop { phases, frames });
    }

    /// The fuzz target's decoder: arbitrary bytes are a valid case.
    #[test]
    fn decoded_bytes_match_the_two_buffer_model(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        check(&decode(&data));
        check_frames(&decode_frames(&data));
    }
}

// Behaviour of single schedules.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ping(u32);

/// What each reader has seen, frame by frame.
#[derive(Default)]
struct Seen(Vec<Vec<u32>>);

#[derive(Default)]
struct Late(Vec<Vec<u32>>);

fn pool(workers: usize) -> ThreadPool {
    ThreadPool::new(PoolConfig::default().with_workers(workers)).unwrap()
}

fn writer<const BASE: u32>(
    mut pings: EventWriter<Ping>,
    frame: Res<Frame>,
) -> Result<(), EcsError> {
    pings.send(Ping(BASE + frame.0))?;
    pings.send(Ping(BASE + frame.0 + 1))?;
    assert_eq!(pings.len(), 2);
    Ok(())
}

struct Frame(u32);

struct Frame2(u32);

fn second_writer(mut pings: EventWriter<Ping>, frame: Res<Frame2>) -> Result<(), EcsError> {
    pings.send(Ping(1000 + frame.0))
}

fn tick(mut frame: ResMut<Frame>, mut other: ResMut<Frame2>) {
    frame.0 += 10;
    other.0 += 10;
}

fn reader(mut pings: EventReader<Ping>, mut seen: ResMut<Seen>) {
    let unread = pings.len();
    assert_eq!(pings.is_empty(), unread == 0);
    seen.0.push(pings.read().map(|p| p.0).collect());
    assert!(pings.is_empty());
}

fn late_reader(mut pings: EventReader<Ping>, mut seen: ResMut<Late>) {
    seen.0.push(pings.read().map(|p| p.0).collect());
}

fn world() -> World {
    let mut world = World::new();
    world.insert_resource(Frame(0));
    world.insert_resource(Frame2(0));
    world.insert_resource(Seen::default());
    world.insert_resource(Late::default());
    world
}

fn schedule() -> Schedule {
    let mut builder = Schedule::builder();
    // Registration order decides the publishing order: `second` before `first`.
    builder.add_system("second", second_writer).unwrap();
    builder.add_system("first", writer::<0>).unwrap();
    builder.add_system("reader", reader).unwrap();
    builder
        .add_system_with("tick", tick, |c| c.after("first").after("second"))
        .unwrap();
    builder.build().unwrap()
}

#[test]
fn events_arrive_once_next_frame_in_registration_order() {
    for workers in [1, 4] {
        let pool = pool(workers);
        let mut world = world();
        let mut schedule = schedule();
        // Writers and readers never conflict: no explicit order between them was needed.
        for _ in 0..3 {
            schedule.run(&mut world, &pool).unwrap();
        }
        let seen = &world.resource::<Seen>().unwrap().0;
        assert_eq!(
            seen,
            &[vec![], vec![1000, 0, 1], vec![1010, 10, 11]],
            "{workers} workers"
        );
        // The events of the last frame are kept for the next one.
        let events = world.resource::<Events<Ping>>().unwrap();
        assert_eq!(
            events.iter().map(|p| p.0).collect::<Vec<_>>(),
            [1010, 10, 11, 1020, 20, 21]
        );
    }
}

#[test]
fn a_reader_added_later_or_skipping_a_frame_still_sees_kept_events() {
    let pool = pool(2);
    let mut world = world();
    let mut schedule = schedule();
    schedule.run(&mut world, &pool).unwrap();
    schedule.run(&mut world, &pool).unwrap();

    // A second schedule with a reader that runs every other frame: it sees the events of the
    // last two sync points, each once.
    let mut builder = Schedule::builder();
    builder.add_system("late", late_reader).unwrap();
    let mut late = builder.build().unwrap();
    late.run(&mut world, &pool).unwrap();
    // `late`'s own sync point updated the buffers once more, as a second schedule does.
    schedule.run(&mut world, &pool).unwrap();
    late.run(&mut world, &pool).unwrap();
    let seen = &world.resource::<Late>().unwrap().0;
    assert_eq!(seen[0], [1000, 0, 1, 1010, 10, 11]);
    assert_eq!(seen[1], [1020, 20, 21]);
}

#[test]
fn events_sent_from_outside_and_schedules_creating_the_resource() {
    let pool = pool(1);
    let mut world = world();
    let mut schedule = schedule();
    // The schedule creates `Events<Ping>` before the first frame.
    assert!(!world.contains_resource::<Events<Ping>>());
    world.send_event(Ping(7)).unwrap();
    schedule.run(&mut world, &pool).unwrap();
    assert_eq!(world.resource::<Seen>().unwrap().0, [vec![7]]);

    // A cursor outside systems.
    let mut cursor = EventCursor::<Ping>::default();
    let events = world.resource::<Events<Ping>>().unwrap();
    assert_eq!(cursor.unread(&events), 4);
    assert_eq!(cursor.read(&events).count(), 4);

    // A reader over another world starts from the beginning there.
    let mut other = self::world();
    other.send_event(Ping(42)).unwrap();
    schedule.run(&mut other, &pool).unwrap();
    assert_eq!(other.resource::<Seen>().unwrap().0, [vec![42]]);
}

fn failing_writer(mut pings: EventWriter<Ping>) -> Result<(), String> {
    pings.send(Ping(99)).map_err(|e| e.to_string())?;
    Err("refused".to_owned())
}

#[test]
fn events_of_a_failed_system_are_discarded() {
    let pool = pool(2);
    let mut world = world();
    let mut builder = Schedule::builder();
    builder.add_system("failing", failing_writer).unwrap();
    builder.add_system("first", writer::<0>).unwrap();
    let mut schedule = builder.build().unwrap();
    assert!(matches!(
        schedule.run(&mut world, &pool),
        Err(EcsError::SystemFailed { .. })
    ));
    let events = world.resource::<Events<Ping>>().unwrap();
    assert_eq!(events.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1]);
}

// The manual event update (E1, DECISIONS #45).

fn manual_schedule() -> Schedule {
    let mut builder = Schedule::builder().manual_event_update();
    builder.add_system("first", writer::<0>).unwrap();
    builder.add_system("reader", reader).unwrap();
    builder
        .add_system_with("tick", tick, |c| c.after("first"))
        .unwrap();
    builder.build().unwrap()
}

#[test]
fn an_event_of_the_first_of_k_runs_is_read_until_two_world_updates() {
    for workers in [1, 4] {
        let pool = pool(workers);
        for k in 1..6 {
            let mut world = world();
            let mut schedule = manual_schedule();
            // A fixed step runs k times in one frame; the first run's events are 0 and 1.
            for _ in 0..k {
                schedule.run(&mut world, &pool).unwrap();
            }
            // A reader in another schedule, which runs later in the frame or in the next one.
            let mut builder = Schedule::builder().manual_event_update();
            builder.add_system("late", late_reader).unwrap();
            let mut late = builder.build().unwrap();
            late.run(&mut world, &pool).unwrap();
            world.update_events();
            schedule.run(&mut world, &pool).unwrap();
            late.run(&mut world, &pool).unwrap();
            world.update_events();
            late.run(&mut world, &pool).unwrap();

            let all: Vec<u32> = (0..k).flat_map(|run| [10 * run, 10 * run + 1]).collect();
            let seen = &world.resource::<Seen>().unwrap().0;
            // The reader in the same schedule saw each run's events from the next run on, all
            // of them, however many runs there were.
            let mut expected = vec![vec![]];
            expected.extend((0..k).map(|run| vec![10 * run, 10 * run + 1]));
            assert_eq!(seen, &expected, "{workers} workers, k = {k}");
            let late = &world.resource::<Late>().unwrap().0;
            assert_eq!(late[0], all, "every run's events in the frame, k = {k}");
            assert_eq!(late[1], [10 * k, 10 * k + 1], "k = {k}");
            // After the second update the first frame's events are gone: nothing older is read.
            assert!(late[2].is_empty());
            let kept: Vec<u32> = world
                .resource::<Events<Ping>>()
                .unwrap()
                .iter()
                .map(|p| p.0)
                .collect();
            assert_eq!(kept, [10 * k, 10 * k + 1], "k = {k}");
        }
    }
}

#[test]
fn the_first_run_events_survive_k_runs_only_with_the_manual_update() {
    let pool = pool(2);
    let kept = |world: &World| -> Vec<u32> {
        world
            .resource::<Events<Ping>>()
            .unwrap()
            .iter()
            .map(|p| p.0)
            .collect()
    };
    // The default: every run updates, so after 4 runs only the last two runs' events are kept.
    let mut world = world();
    let mut builder = Schedule::builder();
    builder.add_system("first", writer::<0>).unwrap();
    builder
        .add_system_with("tick", tick, |c| c.after("first"))
        .unwrap();
    let mut automatic = builder.build().unwrap();
    for _ in 0..4 {
        automatic.run(&mut world, &pool).unwrap();
    }
    assert_eq!(kept(&world), [20, 21, 30, 31]);
    // `update_events` also works with automatic schedules: one more update.
    world.update_events();
    assert_eq!(kept(&world), [30, 31]);

    let mut world = self::world();
    let mut builder = Schedule::builder().manual_event_update();
    builder.add_system("first", writer::<0>).unwrap();
    builder
        .add_system_with("tick", tick, |c| c.after("first"))
        .unwrap();
    let mut manual = builder.build().unwrap();
    for _ in 0..4 {
        manual.run(&mut world, &pool).unwrap();
    }
    assert_eq!(kept(&world), [0, 1, 10, 11, 20, 21, 30, 31]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pong(u32);

#[test]
fn update_events_updates_every_event_type_of_the_world_once() {
    let pool = pool(2);
    let mut world = World::new();
    // Two manual schedules using `Ping`, one of them also `Pong`: each type is listed once.
    let mut builder = Schedule::builder().manual_event_update();
    builder
        .add_system("ping", |mut pings: EventWriter<Ping>| pings.send(Ping(1)))
        .unwrap();
    let mut a = builder.build().unwrap();
    let mut builder = Schedule::builder().manual_event_update();
    builder
        .add_system("ping", |mut pings: EventWriter<Ping>| pings.send(Ping(2)))
        .unwrap();
    builder
        .add_system("pong", |mut pongs: EventWriter<Pong>| pongs.send(Pong(3)))
        .unwrap();
    let mut b = builder.build().unwrap();
    // A type known only from `send_event`, and one whose resource was inserted by hand.
    world.send_event(7_u64).unwrap();
    world.insert_resource(Events::<u8>::new());
    world.send_event(8_u8).unwrap();
    a.run(&mut world, &pool).unwrap();
    b.run(&mut world, &pool).unwrap();
    a.run(&mut world, &pool).unwrap();

    let lens = |world: &World| {
        (
            world.resource::<Events<Ping>>().unwrap().len(),
            world.resource::<Events<Pong>>().unwrap().len(),
            world.resource::<Events<u64>>().unwrap().len(),
            world.resource::<Events<u8>>().unwrap().len(),
        )
    };
    assert_eq!(lens(&world), (3, 1, 1, 1));
    world.update_events(); // once each: everything is kept for one more update
    assert_eq!(lens(&world), (3, 1, 1, 1));
    world.update_events();
    assert_eq!(lens(&world), (0, 0, 0, 0));

    // A removed `Events<T>` is skipped; inserted again by hand, it is listed once more and
    // updated once, not twice.
    world.remove_resource::<Events<Pong>>().unwrap();
    world.update_events();
    let mut pongs = Events::new();
    pongs.send(Pong(4)).unwrap();
    world.insert_resource(pongs);
    b.run(&mut world, &pool).unwrap();
    assert_eq!(world.resource::<Events<Pong>>().unwrap().len(), 2);
    world.update_events();
    assert_eq!(world.resource::<Events<Pong>>().unwrap().len(), 2);
    world.update_events();
    assert_eq!(world.resource::<Events<Pong>>().unwrap().len(), 0);

    // `Events<T>` moved to another world is listed there too.
    let moved = world.remove_resource::<Events<u64>>().unwrap();
    let mut other = World::new();
    other.insert_resource(moved);
    other.send_event(9_u64).unwrap();
    other.update_events();
    other.update_events();
    assert!(other.resource::<Events<u64>>().unwrap().is_empty());
}
