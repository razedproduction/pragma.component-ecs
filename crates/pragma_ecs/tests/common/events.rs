//! Events against a naive model (DECISIONS #24, #26, #40).
//!
//! Writer systems send their own lists of events every frame, reader systems read on the frames
//! their pattern says (skipping others), and between frames the world sends events
//! (`World::send_event`, also before the resource exists), updates `Events<T>` by hand and reads
//! through an outside `EventCursor`. The model keeps every event ever sent with the number of
//! updates before it was sent: an event is kept until two more updates, a cursor yields the kept
//! events after it. Every read, every reader's `len()` and the kept events after every step must
//! match, on 1 and 4 workers. With `manual` the schedule is built with
//! `ScheduleBuilder::manual_event_update`: its frames only publish, and `World::update_events`
//! steps update (DECISIONS #45).
//!
//! The frame loop (`check_frames`): per frame a fixed-step schedule runs 0..k times, then the
//! other phases once each, then `World::update_events`, every schedule with the manual update.
//! Every reader's every run must read what the two-buffer model gives, and a reader that runs in
//! every frame must read every event exactly once, in publishing order.
//!
//! Used by `tests/events.rs` and the `events` fuzz target.

use std::sync::{Arc, Mutex};

use pragma_ecs::{EcsError, EventCursor, EventReader, EventWriter, Events, Schedule, World};

use super::bytes::Bytes;
use super::commands::pools;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ev(pub u32);

/// A step between frames, or a frame.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// One run of the schedule.
    Frame,
    /// `World::send_event`.
    Send(u32),
    /// `Events::update` on the world's resource (nothing without one).
    Update,
    /// A read through an outside `EventCursor` (nothing without the resource).
    Read,
    /// `World::update_events`.
    UpdateEvents,
}

/// One case: the systems and the steps.
#[derive(Clone, Debug)]
pub struct Case {
    /// Per writer system: the events it sends on its k-th run, cycled; at least one list each.
    pub writers: Vec<Vec<Vec<u32>>>,
    /// Per reader system: whether it reads on its k-th run, cycled; at least one entry each.
    pub readers: Vec<Vec<bool>>,
    pub steps: Vec<Step>,
    /// The schedule is built with `manual_event_update`: a frame does not update.
    pub manual: bool,
}

/// Decodes fuzzer input into a case, within the bounds of the property test's strategy.
pub fn decode(data: &[u8]) -> Case {
    let mut bytes = Bytes::new(data);
    let manual = bytes.bool();
    let mut writers = Vec::new();
    for _ in 0..bytes.below(4) {
        let mut lists = Vec::new();
        for _ in 0..1 + bytes.below(3) {
            lists.push((0..bytes.below(4)).map(|_| bytes.u32()).collect());
        }
        writers.push(lists);
    }
    let mut readers = Vec::new();
    for _ in 0..bytes.below(4) {
        readers.push((0..1 + bytes.below(4)).map(|_| bytes.bool()).collect());
    }
    let mut steps = Vec::new();
    while !bytes.is_empty() && steps.len() < 64 {
        steps.push(match bytes.below(7) {
            0..=2 => Step::Frame,
            3 => Step::Send(bytes.u32()),
            4 => Step::Update,
            5 => Step::UpdateEvents,
            _ => Step::Read,
        });
    }
    Case {
        writers,
        readers,
        steps,
        manual,
    }
}

/// What a reader saw: (frame, reader, `len()` before reading, the events read).
type Seen = (usize, usize, usize, Vec<u32>);

/// The two-buffer rule written out naively.
#[derive(Debug, Default)]
struct Model {
    /// Whether the world has an `Events<Ev>`.
    exists: bool,
    /// Every event ever sent (its id is its index) and the number of updates before it was sent.
    all: Vec<(u32, u64)>,
    updates: u64,
}

impl Model {
    fn send(&mut self, value: u32) {
        self.exists = true;
        self.all.push((value, self.updates));
    }

    fn update(&mut self) {
        if self.exists {
            self.updates += 1;
        }
    }

    /// An event lives through the update after it was sent and is dropped by the next one.
    fn kept(&self, sent_after: u64) -> bool {
        sent_after + 2 > self.updates
    }

    fn kept_from(&self, cursor: usize) -> Vec<u32> {
        self.all[cursor.min(self.all.len())..]
            .iter()
            .filter(|(_, sent_after)| self.kept(*sent_after))
            .map(|(value, _)| *value)
            .collect()
    }

    /// Reads from `cursor` (an event id) and moves it past every event sent.
    fn read(&self, cursor: &mut usize) -> Vec<u32> {
        let read = self.kept_from(*cursor);
        *cursor = self.all.len();
        read
    }
}

/// The schedule of the case's systems, logging what the readers see into `log`.
fn schedule(case: &Case, log: &Arc<Mutex<Vec<Seen>>>) -> Schedule {
    let mut builder = Schedule::builder();
    if case.manual {
        builder = builder.manual_event_update();
    }
    for (i, lists) in case.writers.iter().enumerate() {
        let lists = lists.clone();
        let mut run = 0;
        builder
            .add_system(
                format!("w{i}"),
                move |mut writer: EventWriter<'_, Ev>| -> Result<(), EcsError> {
                    let list = &lists[run % lists.len()];
                    run += 1;
                    for &value in list {
                        writer.send(Ev(value))?;
                    }
                    Ok(())
                },
            )
            .unwrap();
    }
    for (i, pattern) in case.readers.iter().enumerate() {
        let (pattern, log) = (pattern.clone(), Arc::clone(log));
        let mut run = 0;
        builder
            .add_system(
                format!("r{i}"),
                move |mut reader: EventReader<'_, '_, Ev>| {
                    let frame = run;
                    run += 1;
                    if pattern[frame % pattern.len()] {
                        let unread = reader.len();
                        let read = reader.read().map(|event| event.0).collect();
                        log.lock().unwrap().push((frame, i, unread, read));
                    }
                },
            )
            .unwrap();
    }
    builder.build().unwrap()
}

/// The events the world keeps, or `None` without the resource.
fn kept(world: &World) -> Option<Vec<u32>> {
    let events = world.resource::<Events<Ev>>()?;
    let kept: Vec<u32> = events.iter().map(|event| event.0).collect();
    assert_eq!(events.len(), kept.len());
    Some(kept)
}

/// Invariant: every reader, inside or outside systems, reads exactly the kept events it has not
/// read yet, in sending order (system writers in registration order at the sync point), and the
/// world keeps exactly the events of the last two updates, on 1 and 4 workers.
pub fn check(case: &Case) {
    let uses_events = !case.writers.is_empty() || !case.readers.is_empty();
    let mut model = Model::default();
    let mut expected_seen = Vec::new();
    let mut expected_outside = Vec::new();
    let mut readers = vec![0; case.readers.len()];
    let mut outside = 0;
    let mut expected_kept = Vec::new();
    let mut frame = 0;
    for step in &case.steps {
        match *step {
            Step::Frame => {
                if uses_events {
                    model.exists = true;
                    for (i, pattern) in case.readers.iter().enumerate() {
                        if pattern[frame % pattern.len()] {
                            let read = model.read(&mut readers[i]);
                            expected_seen.push((frame, i, read.len(), read));
                        }
                    }
                    if !case.manual {
                        model.update();
                    }
                    for lists in &case.writers {
                        for &value in &lists[frame % lists.len()] {
                            model.send(value);
                        }
                    }
                }
                frame += 1;
            }
            Step::Send(value) => model.send(value),
            Step::Update | Step::UpdateEvents => model.update(),
            Step::Read => expected_outside.push(
                model
                    .exists
                    .then(|| (model.kept_from(outside).len(), model.read(&mut outside))),
            ),
        }
        expected_kept.push(model.exists.then(|| model.kept_from(0)));
    }

    for pool in pools() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut schedule = schedule(case, &log);
        let mut world = World::new();
        let mut cursor = EventCursor::<Ev>::default();
        let mut seen_outside = Vec::new();
        let mut actual_kept = Vec::new();
        for step in &case.steps {
            match *step {
                Step::Frame => schedule.run(&mut world, pool).unwrap(),
                Step::Send(value) => world.send_event(Ev(value)).unwrap(),
                Step::Update => {
                    if let Some(events) = world.resource_mut::<Events<Ev>>() {
                        events.update();
                    }
                }
                Step::UpdateEvents => world.update_events(),
                Step::Read => seen_outside.push(world.resource::<Events<Ev>>().map(|events| {
                    let unread = cursor.unread(&events);
                    (unread, cursor.read(&events).map(|event| event.0).collect())
                })),
            }
            actual_kept.push(kept(&world));
        }
        let mut seen = log.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, expected_seen, "readers in systems");
        assert_eq!(seen_outside, expected_outside, "the outside cursor");
        assert_eq!(
            actual_kept, expected_kept,
            "the kept events after each step"
        );
    }
}

/// One schedule of a frame loop: its writer and reader systems.
#[derive(Clone, Debug)]
pub struct Phase {
    /// Per writer system: the events it sends on its k-th run, cycled; at least one list each.
    pub writers: Vec<Vec<Vec<u32>>>,
    /// Number of reader systems; each reads on every run.
    pub readers: usize,
}

/// A frame loop: `phases[0]` is the fixed step, run `frames[f]` times in frame `f`; the other
/// phases run once per frame, in order; then `World::update_events`.
#[derive(Clone, Debug)]
pub struct FrameLoop {
    /// At least one: the fixed step.
    pub phases: Vec<Phase>,
    pub frames: Vec<usize>,
}

/// Decodes fuzzer input into a frame loop, within the bounds of the property test's strategy.
pub fn decode_frames(data: &[u8]) -> FrameLoop {
    let mut bytes = Bytes::new(data);
    let mut phases = Vec::new();
    for _ in 0..1 + bytes.below(3) {
        let mut writers = Vec::new();
        for _ in 0..bytes.below(3) {
            let mut lists = Vec::new();
            for _ in 0..1 + bytes.below(3) {
                lists.push((0..bytes.below(3)).map(|_| bytes.u32()).collect());
            }
            writers.push(lists);
        }
        phases.push(Phase {
            writers,
            readers: usize::from(bytes.below(3)),
        });
    }
    let mut frames = Vec::new();
    while !bytes.is_empty() && frames.len() < 24 {
        frames.push(usize::from(bytes.below(5)));
    }
    FrameLoop { phases, frames }
}

/// What a reader in a frame loop saw: (phase, reader, run of its schedule, the events read).
type PhaseSeen = (usize, usize, usize, Vec<u32>);

/// The schedule of one phase, with the manual event update, logging into `log`.
fn phase_schedule(index: usize, phase: &Phase, log: &Arc<Mutex<Vec<PhaseSeen>>>) -> Schedule {
    let mut builder = Schedule::builder().manual_event_update();
    for (i, lists) in phase.writers.iter().enumerate() {
        let lists = lists.clone();
        let mut run = 0;
        builder
            .add_system(
                format!("w{i}"),
                move |mut writer: EventWriter<'_, Ev>| -> Result<(), EcsError> {
                    let list = &lists[run % lists.len()];
                    run += 1;
                    for &value in list {
                        writer.send(Ev(value))?;
                    }
                    Ok(())
                },
            )
            .unwrap();
    }
    for reader in 0..phase.readers {
        let log = Arc::clone(log);
        let mut run = 0;
        builder
            .add_system(
                format!("r{reader}"),
                move |mut events: EventReader<'_, '_, Ev>| {
                    let read = events.read().map(|event| event.0).collect();
                    log.lock().unwrap().push((index, reader, run, read));
                    run += 1;
                },
            )
            .unwrap();
    }
    builder.build().unwrap()
}

/// Invariant (E1, DECISIONS #45): in a frame loop of schedules with the manual event update and
/// one `World::update_events` per frame, every reader's run reads what the two-buffer model
/// gives (updates counted in frames, not schedule runs), the world keeps the model's events after
/// every frame, and a reader that runs in every frame (one outside the fixed step) reads every
/// event published before its last run exactly once, in publishing order; on 1 and 4 workers.
pub fn check_frames(case: &FrameLoop) {
    let uses: Vec<bool> = case
        .phases
        .iter()
        .map(|phase| !phase.writers.is_empty() || phase.readers > 0)
        .collect();
    let mut model = Model::default();
    let mut runs = vec![0; case.phases.len()];
    let mut cursors: Vec<Vec<usize>> = case.phases.iter().map(|p| vec![0; p.readers]).collect();
    let mut expected_seen = Vec::new();
    let mut expected_kept = Vec::new();
    // Every event in publishing order, and per reader outside the fixed step the number of
    // events published before its last run.
    let mut published = Vec::new();
    let mut before_last: Vec<Vec<usize>> = case.phases.iter().map(|p| vec![0; p.readers]).collect();
    for &steps in &case.frames {
        let order = std::iter::repeat_n(0, steps).chain(1..case.phases.len());
        for index in order {
            let phase = &case.phases[index];
            if !uses[index] {
                continue;
            }
            model.exists = true;
            let run = runs[index];
            for reader in 0..phase.readers {
                let read = model.read(&mut cursors[index][reader]);
                expected_seen.push((index, reader, run, read));
                before_last[index][reader] = published.len();
            }
            for lists in &phase.writers {
                for &value in &lists[run % lists.len()] {
                    model.send(value);
                    published.push(value);
                }
            }
            runs[index] += 1;
        }
        model.update();
        expected_kept.push(model.exists.then(|| model.kept_from(0)));
    }
    expected_seen.sort();

    for pool in pools() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut schedules: Vec<Schedule> = (0..case.phases.len())
            .map(|index| phase_schedule(index, &case.phases[index], &log))
            .collect();
        let mut world = World::new();
        let mut actual_kept = Vec::new();
        for &steps in &case.frames {
            let (fixed, others) = schedules.split_first_mut().unwrap();
            for _ in 0..steps {
                fixed.run(&mut world, pool).unwrap();
            }
            for schedule in others {
                schedule.run(&mut world, pool).unwrap();
            }
            world.update_events();
            actual_kept.push(kept(&world));
        }
        let mut seen = log.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, expected_seen, "readers in the phases");
        assert_eq!(
            actual_kept, expected_kept,
            "the kept events after each frame"
        );

        // Exactly once: a reader outside the fixed step runs in every frame.
        for (index, phase) in case.phases.iter().enumerate().skip(1) {
            for reader in 0..phase.readers {
                let all: Vec<u32> = seen
                    .iter()
                    .filter(|(p, r, _, _)| (*p, *r) == (index, reader))
                    .flat_map(|(_, _, _, read)| read.iter().copied())
                    .collect();
                assert_eq!(
                    all,
                    published[..before_last[index][reader]],
                    "phase {index} reader {reader} reads every event once"
                );
            }
        }
    }
}
