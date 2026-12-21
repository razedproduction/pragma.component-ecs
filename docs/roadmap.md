# pragma.component-ecs roadmap

The principle, as in pragma.core: **a vertical slice before breadth**. A small simulation example
should run through world → queries → systems on the frame graph as early as possible, and every
later milestone is verified on it.

Legend: ✅ done · 🚧 in progress · 📋 planned

| Milestone | Version | Essence | Status |
|---|---|---|---|
| M0 | 0.0.1 | Repository foundation | ✅ |
| M1 | 0.1.0 | Entities and component storage | ✅ |
| M2 | 0.2.0 | Queries | ✅ (released in 1.0.0) |
| M3 | 0.3.0 | Systems on the pragma.core frame graph, vertical slice | ✅ (released in 1.0.0) |
| M4 | 0.4.0 | Commands, events, change detection | ✅ (released in 1.0.0) |
| M5 | 0.5.0 | Hardening: determinism, fuzz, benches, semver | ✅ (released in 1.0.0) |
| M6 | 1.0.0 | Stable API, publication | ✅ |
| — | 1.0.1 | Patch: `send_event` without memory, events oracle and fuzzing, MSRV tests | ✅ |
| — | 1.0.2 | Patch: one query iteration path, staggered column growth | ✅ |
| — | 1.1.0 | The runtime's requirement E1: event update control (manual update, `World::update_events`) | ✅ |
| — | 1.2.0 | The runtime's requirements E2–E4: per-system enable flag, every failure of a run, despawn detection | 📋 |

---

## M0 — Foundation ✅

- [x] Workspace, edition 2024, pinned toolchain, MSRV 1.88, strict lints (no panics)
- [x] `deny.toml`, `layers.toml`, `tools/audit_workspace.py`
- [x] CI: Windows + Linux, fmt, clippy, test, doc, MSRV, deny, audit
- [x] `pragma_ecs` skeleton with `EcsError`, depending on `pragma_core` 1.x
- [x] Docs: README, architecture, roadmap, DECISIONS, CONTRIBUTING, CHANGELOG

## M1 — Entities and storage (0.1.0) ✅


- [x] **Decision:** storage model — archetype tables (DECISIONS #8, `docs/architecture.md` §3)
- [x] **Decision:** no `unsafe`: columns are `Box<dyn Column>` over `Vec<T>` (DECISIONS #9); own entity allocator (#10)
- [x] `Entity`: generational id (index + generation), stale ids are detected
- [x] `World`: `spawn`, `despawn`, `insert`, `remove`, `get`, `get_mut`
- [x] Bounded allocations: growth via `try_reserve` → `EcsError::OutOfMemory` (`tests/oom.rs`, DECISIONS #11)
- [x] Property tests against a naive `HashMap<Entity, components>` oracle (`tests/oracle.rs`)

## M2 — Queries (0.2.0) ✅

- [x] **Decisions:** `Query<Q, F>` with an archetype cache (DECISIONS #12), column borrows without
  `unsafe` (#13), declared access (#14), chunks of rows for parallel iteration (#15), `criterion` (#16)
- [x] Typed queries over `&T` / `&mut T` / `Option<&T>` (and `Entity`), filters `With` / `Without`
- [x] Declared access (read/write per component type), aliasing rejected at construction
  (`EcsError::ConflictingAccess`)
- [x] Parallel iteration via `pragma_core` `parallel_for`, identical to sequential on 1 and N workers
  (`tests/parallel.rs`)
- [x] Iteration benchmark (`criterion`, `benches/query.rs`)
- [x] Property tests of queries against the oracle (`tests/oracle.rs`)

## M3 — Systems and the vertical slice (0.3.0) ✅

- [x] **Decisions:** function systems with sealed parameters (DECISIONS #17), columns lent to the
  frame graph without `unsafe` (#18), strict ordering plus an `ordered()` mode (#19), resources in
  the world (#20), schedule lifetime and error mapping (#21), the `ecs_sim` example crate (#22)
- [x] Systems as frame-graph tasks (`Schedule`); access declared from their queries and resources
  (`View`, `Res`, `ResMut`)
- [x] Conflicting systems without an explicit order fail at build time (pragma.core
  `GraphError::AmbiguousOrder` → `EcsError::AmbiguousOrder`)
- [x] Resources (singletons): `World::insert_resource` and friends, `EcsError::MissingResource`
- [x] Example: N entities, several systems, a per-tick state hash identical on 1, 2 and N workers
  (`examples/ecs_sim`, its tests and `--verify`)
- [x] Property tests of schedules: random system sets build iff no unordered conflict, a frame
  equals a sequential run (`tests/schedule.rs`); frame benchmark (`benches/schedule.rs`)

## M4 — Commands, events, change detection (0.4.0) ✅

- [x] **Decisions:** deferred commands with ids allocated at the sync point (DECISIONS #23), one
  sync point at the end of `Schedule::run` in registration order (#24), lenient command failures
  and `EcsError::CommandFailed` (#25), events published at the sync point (#26), `u64` change
  ticks next to the values (#27), `Mut<T>` and row filters through a mask, no `unsafe` (#28)
- [x] Deferred commands (spawn/despawn/insert/remove from systems: `Commands`,
  `EntityCommands`), applied at the sync point, identical on 1 and N workers (`tests/commands.rs`
  against direct world operations, `tests/oom.rs`)
- [x] Events (double-buffered): `Events<T>`, `EventWriter`, `EventReader`, `EventCursor`,
  `World::send_event` (`tests/events.rs`)
- [x] Added / changed tracking per component: `Mut<T>`, `Added<T>`, `Changed<T>`
  (`tests/change.rs` against a per-entity tick oracle)
- [x] `examples/ecs_sim`: deaths through commands and a `Death` event, respawning, systems
  reacting to `Changed<Health>` and `Added<Age>`; the per-tick hash identical on 1, 2 and N
  workers
- [x] Benchmarks: command application (`benches/commands.rs`), change-detection overhead
  (`benches/change.rs`)

## M5 — Hardening (0.5.0) ✅

- [x] **Decisions:** a determinism suite with committed golden hashes (DECISIONS #29), cargo-fuzz
  in a separate workspace over the shared oracles (#30), a separate `baseline/` workspace with
  `hecs` and `bevy_ecs` (#31), an A/B bench gate (#32), semver-checks against `main` and the
  version 0.5.0 (#33), no change to storage or ticks after the benchmarks, bundles to M6 (#34)
- [x] Determinism suite in CI: `ecs_sim --suite`, seven scenarios on 1, 2 and N workers against
  `examples/ecs_sim/golden.txt`, Windows and Linux on every PR (200 ticks) and nightly (3000)
- [x] Fuzzing of world operations against the oracle: `fuzz/` targets `world_ops`, `commands`,
  `change_ticks` over the oracles in `crates/pragma_ecs/tests/common/`, shared with proptest
  (60 s per PR, 10 min nightly with a kept corpus)
- [x] Benchmarks against `hecs` / `bevy_ecs` as a baseline (dev only, `baseline/`), bench gate
  (`tools/bench_gate.py`, PRs on Windows and Linux)
- [x] `cargo-semver-checks` in CI (PRs, baseline `main`)

## M6 — 1.0 (1.0.0) ✅

- [x] **Decisions:** an additive sealed `Bundle` for tuples (DECISIONS #35), the API review —
  no renames, hidden items outside semver, `pub use pragma_core` (#36), the sequential query
  loop (#37), embedding documentation in the crate docs (#38), 1.0.0 directly with only
  `pragma_ecs` published (#39)
- [x] API review, rustdoc with examples, an "Integrating into an engine" section (crate docs,
  with a compiled engine skeleton); `cargo semver-checks` confirms 1.0.0 only adds to 0.5.0
- [x] Bundle spawns into the final table, for `World` and `Commands` (`spawn_bundle`,
  `insert_bundle`; DECISIONS #34: spawning was the largest gap to `hecs` / `bevy_ecs` in the
  M5 baseline — 2.46 ms → about 1.0 ms, level with `bevy_ecs`, `docs/architecture.md` §6), tested against the
  oracles, fuzzed, benchmarked; `ecs_sim` spawns through bundles with unchanged golden hashes
- [x] crates.io metadata: version 1.0.0, `publish` enabled, the crate's own README and LICENSE,
  `cargo package -p pragma_ecs` verified
- [x] Publication on crates.io (`pragma_ecs` 1.0.0) and the tag `v1.0.0`, 2026-10-15

## 1.0.1 — patch ✅

- [x] **Decision:** `World::send_event` reserves the first event before creating the resource,
  events get an oracle and a fuzz target, the MSRV job runs the tests (DECISIONS #40)
- [x] `World::send_event` without memory returns `EcsError::OutOfMemory` and leaves the world
  unchanged instead of aborting (`tests/oom.rs`)
- [x] Events against a two-buffer model (`tests/common/events.rs`): proptest and the `events`
  fuzz target
- [x] CI: the MSRV job runs `cargo test` on 1.88, not only `cargo check`
- [x] Publication on crates.io (`pragma_ecs` 1.0.1) and the tag `v1.0.1`, 2026-10-15

## 1.0.2 — patch ✅

- [x] Queries and views share one iteration path (DECISIONS #41)
- [x] Staggered column growth: the 8-table loop no longer depends on the heap layout,
  ≈ 428 → 270 µs in the bench gate (DECISIONS #42)
- [x] Bench gate: both sides built with aligned loops (DECISIONS #43)
- [x] Bench gate: one process per measurement, one malloc arena on Linux (DECISIONS #44)
- [x] Publication on crates.io (`pragma_ecs` 1.0.2) and the tag `v1.0.2`, 2026-10-15

## 1.1.0 — the runtime's requirement E1 ✅

Requested by pragma.component-runtime (its `docs/integration.md` §2.1). E1 blocks the runtime's
M1 and so the whole editor-first plan (pragma.engine `docs/roadmap.md`, stage E0), so it is
released on its own; E2–E4 follow in 1.2.0. Additive, a minor release.

- [x] **E1** (issue #14, PR #18): a schedule option that turns off the automatic event update at
      the sync point; `World::update_events` updating every event type once (DECISIONS #45)
- [x] Tests against the existing oracles (the events oracle with the manual update, a frame-loop
      oracle in the proptests and the `events` fuzz target)
- [x] Publication on crates.io (`pragma_ecs` 1.1.0) and the tag `v1.1.0`, 2026-12-10

## 1.2.0 — the runtime's requirements E2–E4 📋

Requested by pragma.component-runtime (its `docs/integration.md` §2.1). All additive, a minor
release.

- [ ] **E2** (issue #15): `Schedule::set_enabled(name, bool)`: a disabled system stays in the
      graph as a no-op and keeps its state (the editor pauses single modules with it)
- [ ] **E3** (issue #16): `Schedule::run` reports every failed system of a run
- [ ] **E4** (issue #17): entities despawned since a tick the caller keeps
- [ ] Tests against the existing oracles; a decision record per API; release `v1.2.0` (the owner)

## Candidate — unsafe storage for fragmented worlds 📋

Not scheduled. The owner now allows narrowly scoped `unsafe` in components for measured
optimizations (coordinator workspace `AGENTS.md`, "Component unsafe budgets"). DECISIONS #34
measured iteration over one large table, where `unsafe` storage would buy nothing. It did not
isolate the two cases where the M5 baseline still trails `hecs`:

- 20 rows in each of 26 tables: 1.62 µs against 0.35 µs (`bevy_ecs` 1.04 µs). The cost is fixed
  per table: one `downcast` per boxed column and the `Option` handling, not the rows.
- Adding and removing a component on 10 000 entities: 3.06 ms against 1.85 ms (`bevy_ecs`
  2.59 ms). Moving a row makes one virtual call per component.

Iteration over large tables is already memory-bound and faster than `bevy_ecs`; spawning is
fixed by bundles (DECISIONS #35), not by storage.

- [ ] Benchmarks that isolate per-table overhead (many small tables, 1–8 query elements) and row
      moves (add/remove with 2–8 components), with the best practical safe variant of each
      (for example, caching downcast slices per table) as the reference
- [ ] Only if the gap to the safe variant exceeds noise: type-erased byte columns (bytes,
      `Layout`, drop function) and cached column pointers per table, in a dedicated crate under
      `unsafe_allowed`, behind the existing safe API
- [ ] A decision that supersedes #9, #13 and #34 for that crate only, with the measured results,
      exact sites, safety invariants and per-file counts in `[unsafe_budget]`
- [ ] Miri on storage tests (Tree Borrows); equivalence tests against the current storage with
      the existing oracles, proptests and fuzz targets; drop and panic-during-move cases
- [ ] No change to the public API or to determinism; the bench gate shows the gain

---

## Out of scope

Rendering, windowing, input, audio, asset loading, scene serialization formats, editor, App/plugin
framework, the game loop itself (DECISIONS #1). These belong to engines built on top.
