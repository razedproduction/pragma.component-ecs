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
| — | 1.1.1 | Patch: columns stored by component type, `unsafe` in one private module | ✅ |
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

## 1.1.1 — unsafe storage for fragmented worlds ✅

Scheduled on 2026-12-25 at the owner's request: narrowly scoped `unsafe` where a measurement shows
the gain over the best safe variant. Reviewed and measured on the reference PC. DECISIONS #46.

- [x] Benchmarks that isolate per-table overhead, row moves, lookups, spawning and the frame path,
      against `hecs` and `bevy_ecs` (`baseline/benches/storage.rs`)
- [x] The best practical safe variant first, in its own commits: columns stored by component type
- [x] `unsafe` only where it beats that variant: one length per column and the cast of a store, in
      the private module `src/raw.rs` (22 occurrences); four other variants measured and rejected
- [x] A decision that names what it supersedes, exact budget, audit per file
- [x] Miri in CI, drop, panic, layout and allocation-failure tests, the existing oracles and fuzz
      targets
- [x] No change to the public API, to change detection or to determinism
- [x] Review and measurements on the reference PC (Windows, 8 logical cores)
- [x] Merge (PR #22)
- [x] Publication on crates.io (`pragma_ecs` 1.1.1) and the tag `v1.1.1`, 2026-12-25

### Review record

**Range.** `b72db77..codex/ecs-unsafe-storage`. For comparisons: base `2c50e18` (the library of
`b72db77` plus the benchmark), best safe variant `4164f4a`, with `unsafe` `45a713e`, `b2f9853` (the
`unsafe` column), and on top of it the fix of `rows_for_each`, `44251d9`, described below.

**Results.** `cargo bench --manifest-path baseline/Cargo.toml --bench storage`, 5 interleaved
processes per column, 4-core cloud Xeon. The machine is noisy: a difference inside the spreads says
nothing.

| workload (µs, median ± half spread in %) | base | safe | `unsafe` | hecs | bevy_ecs |
|---|---|---|---|---|---|
| `despawn_random` | 597.40 ± 7 | 571.86 ± 61 | 520.03 ± 5 | 390.29 ± 3 | 1 296.82 ± 15 |
| `frame_lend` | 119.70 ± 18 | 2.44 ± 3 | 2.43 ± 4 | – | 0.18 ± 3 |
| `frame_tables` | 154.47 ± 5 | 26.87 ± 4 | 26.06 ± 5 | – | 37.37 ± 3 |
| `moves_2` | 1 614.70 ± 5 | 1 359.83 ± 34 | 1 106.65 ± 8 | 943.35 ± 4 | 1 408.57 ± 9 |
| `moves_4` | 2 670.75 ± 6 | 2 071.76 ± 6 | 1 682.95 ± 5 | 1 737.55 ± 4 | 1 847.59 ± 9 |
| `moves_8` | 6 223.74 ± 20 | 4 143.12 ± 11 | 3 446.07 ± 14 | 3 473.36 ± 4 | 2 815.17 ± 118 |
| `moves_commands_2` | 1 906.87 ± 5 | 1 538.87 ± 4 | 1 431.32 ± 9 | 2 959.75 ± 4 | 1 698.61 ± 12 |
| `moves_commands_8` | 7 271.08 ± 22 | 4 773.59 ± 22 | 4 003.13 ± 13 | 7 290.32 ± 5 | 3 270.74 ± 18 |
| `random_get` | 204.14 ± 31 | 118.54 ± 20 | 99.63 ± 10 | 216.11 ± 8 | 115.02 ± 11 |
| `random_get_mut` | 233.29 ± 10 | 151.39 ± 10 | 133.34 ± 35 | 146.12 ± 7 | 134.51 ± 7 |
| `respawn` | 115.26 ± 36 | 92.44 ± 6 | 65.60 ± 4 | 59.65 ± 6 | 114.66 ± 7 |
| `rows_for` | 149.67 ± 5 | 151.84 ± 6 | 150.07 ± 5 | 153.55 ± 43 | 138.70 ± 8 |
| `rows_for_each` | 146.11 ± 6 | 148.18 ± 7 | 149.90 ± 6 | 170.68 ± 8 | 161.43 ± 5 |
| `spawn_2` | 558.06 ± 54 | 461.26 ± 5 | 355.39 ± 5 | 307.35 ± 8 | 530.54 ± 10 |
| `spawn_8` | 2 093.06 ± 55 | 1 283.44 ± 4 | 928.40 ± 6 | 1 077.76 ± 4 | 948.77 ± 12 |
| `tables_changed_all` | 39.57 ± 4 | 6.62 ± 4 | 7.22 ± 7 | – | 4.84 ± 6 |
| `tables_changed_none` | 24.13 ± 4 | 1.00 ± 2 | 1.15 ± 5 | – | 2.00 ± 6 |
| `tables_read_1` | 13.68 ± 3 | 1.25 ± 19 | 1.70 ± 36 | 1.07 ± 29 | 1.23 ± 4 |
| `tables_read_2` | 17.04 ± 4 | 1.73 ± 43 | 1.68 ± 6 | 1.68 ± 7 | 2.48 ± 15 |
| `tables_read_4` | 23.24 ± 3 | 3.16 ± 4 | 3.16 ± 29 | 3.11 ± 4 | 4.18 ± 9 |
| `tables_read_8` | 32.86 ± 41 | 8.05 ± 2 | 7.95 ± 4 | 5.85 ± 3 | 8.44 ± 7 |
| `tables_write_1` | 14.12 ± 4 | 2.12 ± 27 | 1.98 ± 5 | 1.38 ± 8 | 2.59 ± 28 |
| `tables_write_2` | 16.75 ± 5 | 3.53 ± 3 | 3.50 ± 6 | 2.23 ± 8 | 4.45 ± 9 |
| `tables_write_4` | 24.97 ± 30 | 7.30 ± 27 | 6.79 ± 5 | 3.63 ± 4 | 8.86 ± 5 |
| `tables_write_8` | 56.47 ± 41 | 15.89 ± 6 | 15.46 ± 8 | 6.75 ± 4 | 16.08 ± 11 |

The workloads of the known gaps (`--bench baseline`, 4 interleaved processes, base → `45a713e`,
hecs, bevy_ecs): 20 rows in each of 26 tables 0.72 → 0.39 µs (0.26, 0.53); add and remove on 10 000
entities 1.57 → 1.10 ms (0.97, 1.35); 100 000 `(&mut Position, &Velocity)` 155 → 162 µs, ± 4 % (120,
151), level when repeated over 7 processes against a plain `Vec`; spawning 10 000 bundles 651 →
511 µs (279, 480); despawning them 193 → 188 µs (157, 450).

- *Safe part:* table switches 3–11 times faster, a frame over 256 tables 6 times, lending 49 times,
  a filter that finds nothing 24 times; moves, lookups and spawns 1.2–1.7 times.
- *`unsafe` part, on top:* 17–19 % less time for row moves (7–16 % through commands), 23–28 % for
  spawns, 29 % for spawn + despawn in a warm world, 12–16 % for lookups. Two earlier independent
  runs agree. Iteration, filters and frames: no difference beyond noise (`tables_read_1` has an
  outlier here; it was level in the other runs).
- *Large tables* (`rows_*`, `iter`): level with the base here; Windows showed a regression, below.
- *Still behind `bevy_ecs`:* `moves_8`, `moves_commands_8`, `tables_changed_all`, `rows_for` by 8 %,
  `spawn` in the older benchmark by 7 %, and `frame_lend`, a fixed 2.4 µs per frame of the frame
  graph. *Behind `hecs`:* writes over many small tables (the change ticks), eight elements read,
  `moves_2`, `spawn_2` and despawning.
- *A regression found on the way:* the safe variant `4164f4a` read the ticks of a large table twice;
  the bench gate showed `change/read_changed_10_percent` 37 % slower. `b2f9853` fixes it without
  `unsafe` (1.03 of the base over 7 processes), so the filter rows of the `unsafe` column include
  that fix.

**`rows_for_each` on Windows.** The reference PC (Zen 3) confirmed the gains, but measured 289 µs for
the base and 323 µs for both the safe and the `unsafe` variant; `rows_for` was unchanged.

- *Cause: the generated code, not its placement.* LLVM vectorizes this loop, two rows at a time. In
  the assembly for `x86_64-pc-windows-msvc` the base keeps its pointers and counter in registers
  (36 instructions per two rows). Since `bc9053b`, the first commit of the safe redesign, the inlined
  table switch holds more state, and the loop reloads its pointers and spills its counter through
  the stack: 41 instructions per two rows, 6 of them on the stack, the same in `02a77dd`, `4164f4a`
  and `b2f9853`. `llvm-mca` models 3.76 → 4.12 cycles per row on Zen 3, +10 %; +12 % was measured.
  A plain `for` loop is not vectorized over rows and does not have the problem.
- *Fix, without `unsafe`:* `fold` calls the table switch out of line when a query has several columns
  and no row filter. The loop is then the base's again: 36 instructions, none on the stack.
- *Measured* (cloud Xeon, medians of 7 interleaved processes, base / safe / `b2f9853` / fixed):
  `rows_for_each` 131.9 / 141.1 / 139.5 / **131.0 µs**, `rows_for` 141.7 / 143.8 / 143.6 / 142.8 µs.
  Against `b2f9853`, the other 23 workloads of the table (5 processes) are within 0.94–1.03, and the
  `change` and `query` benches with aligned loops within 0.96–1.02.
- *Rejected:* the table switch out of line for every query (`tables_read_1` 14 %,
  `tables_changed_all` 17 % slower); the loop over the rows out of line (what the closure captures
  leaves the registers: for every query, a sum over 2000 rows took 7 times as long); a compiler
  fence against the vectorization (`[f32; 3]` up to 45 % slower in a separate test program); `fold`
  through `next` (up to 65 % slower there).
- *On Windows* (base / `b2f9853` / `eb30438`, medians of 5 interleaved processes): `rows_for_each`
  282.7 / 323.5 / **287.5 µs**, `rows_for` 279.7 / 279.4 / 284.1, `tables_read_1` 18.52 / 2.75 / 2.74,
  `tables_read_2` 26.40 / 4.18 / 4.17, `tables_changed_all` 68.25 / 13.93 / 13.92, `moves_2` 2 802 / 1 634 /
  1 568 µs.

**Results on the reference PC** (Windows 10, Zen 3, 8 logical cores; medians of 5 interleaved
processes; before the fix of `rows_for_each`):

| workload (µs, median ± half spread in %) | base | safe | `unsafe` | hecs | bevy_ecs |
|---|---|---|---|---|---|
| `despawn_random` | 822.47 ± 1 | 908.82 ± 2 | 831.29 ± 2 | 733.74 ± 0 | 2 013.90 ± 6 |
| `frame_lend` | 210.11 ± 1 | 4.99 ± 1 | 5.11 ± 2 | – | 0.43 ± 2 |
| `frame_tables` | 257.33 ± 0 | 53.61 ± 1 | 48.07 ± 1 | – | 78.17 ± 1 |
| `moves_2` | 2 826.09 ± 28 | 1 891.01 ± 4 | 1 672.31 ± 4 | 2 035.45 ± 1 | 2 685.96 ± 15 |
| `moves_4` | 4 567.94 ± 4 | 3 281.14 ± 4 | 2 943.08 ± 9 | 3 493.90 ± 2 | 3 692.11 ± 27 |
| `moves_8` | 10 956.92 ± 2 | 7 025.33 ± 1 | 6 460.87 ± 2 | 7 139.40 ± 2 | 7 196.77 ± 21 |
| `moves_commands_2` | 3 253.54 ± 5 | 2 393.25 ± 3 | 2 163.26 ± 7 | 8 935.95 ± 3 | 2 994.59 ± 18 |
| `moves_commands_8` | 12 098.55 ± 5 | 7 895.45 ± 1 | 7 266.90 ± 3 | 19 134.35 ± 1 | 7 605.75 ± 26 |
| `random_get` | 271.96 ± 1 | 164.16 ± 0 | 129.90 ± 1 | 918.42 ± 1 | 159.95 ± 10 |
| `random_get_mut` | 343.68 ± 2 | 215.02 ± 1 | 171.57 ± 2 | 267.70 ± 1 | 190.41 ± 19 |
| `respawn` | 188.41 ± 2 | 145.97 ± 5 | 108.64 ± 4 | 123.53 ± 5 | 237.77 ± 6 |
| `rows_for` | 287.40 ± 2 | 286.02 ± 3 | 282.48 ± 1 | 446.93 ± 31 | 273.70 ± 7 |
| `rows_for_each` | 289.41 ± 2 | 323.00 ± 2 | 324.46 ± 2 | 266.11 ± 16 | 326.19 ± 3 |
| `spawn_2` | 1 990.81 ± 4 | 1 459.93 ± 5 | 1 250.63 ± 14 | 882.30 ± 1 | 1 855.34 ± 7 |
| `spawn_8` | 4 598.95 ± 3 | 3 336.04 ± 10 | 2 551.44 ± 13 | 2 300.38 ± 2 | 3 104.90 ± 13 |
| `tables_changed_all` | 69.39 ± 31 | 14.01 ± 4 | 13.93 ± 3 | – | 11.59 ± 8 |
| `tables_changed_none` | 44.34 ± 25 | 2.49 ± 1 | 2.63 ± 2 | – | 4.25 ± 3 |
| `tables_read_1` | 18.57 ± 18 | 2.89 ± 1 | 2.74 ± 1 | 2.53 ± 1 | 4.12 ± 1 |
| `tables_read_2` | 27.59 ± 12 | 4.21 ± 1 | 4.16 ± 1 | 3.26 ± 2 | 6.83 ± 1 |
| `tables_read_4` | 38.46 ± 21 | 7.35 ± 0 | 6.94 ± 2 | 4.67 ± 2 | 7.86 ± 1 |
| `tables_read_8` | 59.20 ± 16 | 13.45 ± 1 | 14.87 ± 2 | 8.05 ± 1 | 12.55 ± 1 |
| `tables_write_1` | 19.85 ± 13 | 4.13 ± 0 | 3.87 ± 1 | 3.42 ± 2 | 6.78 ± 1 |
| `tables_write_2` | 28.31 ± 16 | 5.99 ± 1 | 5.61 ± 1 | 4.44 ± 2 | 10.31 ± 4 |
| `tables_write_4` | 46.41 ± 23 | 12.02 ± 1 | 12.18 ± 1 | 6.55 ± 2 | 18.19 ± 1 |
| `tables_write_8` | 89.00 ± 25 | 30.99 ± 1 | 30.74 ± 2 | 13.06 ± 1 | 33.42 ± 1 |

The coordinator read every `unsafe` site against its invariants and the fix, without a finding. On
Windows all 181 tests pass at `eb30438`; Clippy and the audit passed at `5c5e546`.

**API impact.** None: `cargo semver-checks` against `b72db77` is clean, no new dependency. Two
effects outside the contract: a world drops its components type by type instead of table by
table, and a component type costs 4 bytes per table up to the last one that has it.

**Unsafe sites.** `crates/pragma_ecs/src/raw.rs` only, 22 occurrences: `Buffer` from and to a
`Vec`, `ColumnData` (`Send`, `Sync`, `Drop`, four slice accessors, `grow`, `push`, `move_row`,
`swap_remove`), `AnyStore::typed` and `typed_mut`.

**Checks**, all on Linux: format, Clippy, tests, doctests, rustdoc, MSRV 1.88, audit against the
base, `cargo deny`, semver-checks; `ecs_sim --suite` with 200 and 3000 ticks against the committed
hashes; Miri as in CI; ThreadSanitizer on `storage_parallel`, `parallel` and `schedule`; the four
fuzz targets for 10 minutes each on `45a713e` and 3 minutes each on `b2f9853` (CI: 60 s), 2.8
million runs, no failure. The bench gate as in CI (3 rounds) passes; its closest row is
`change/read_changed_10_percent` at 1.14, inside a wide spread, against 1.03 over 7 processes.

**CI time.** A code PR took 18 minutes before, set by the bench gate on Windows (17.8), a push to
`main` 2.5 minutes, set by the fuzz jobs. The three Miri jobs run in parallel with both. Their
tests take about 1, 1 and 2.5 minutes on the cloud machine plus the setup, so a PR should stay
the same and a push grow to about 4 minutes; to be confirmed by the first run of the workflow.

After the `rows_for_each` fix, repeated on Linux: format, Clippy, tests, rustdoc, MSRV 1.88, audit,
semver-checks, `ecs_sim --suite` with 200 ticks and the three Miri jobs; not repeated:
ThreadSanitizer, the fuzz targets and the bench gate.

**Gaps.** The author ran nothing on Windows; the measurements there are the coordinator's. Stacked Borrows does not cover the tests that use the thread
pool, because its `crossbeam-epoch` violates that model. The proptest oracles do not run under
Miri (too slow); `tests/storage.rs` has a small model test instead.

**Open questions, with proposals.**

1. *Release* (answered: yes, by the owner): no API change and a large speedup. Proposal: a patch release 1.1.1 before the E2–E4
   minor release, so that a regression can be told apart from the new features.
2. *Bench gate:* it does not measure row moves or many small tables, so losing these gains would
   show only in the nightly baseline run. Proposal: add two measurements (`moves_2` and
   `tables_read_2`) in a separate change; about one more minute per platform.
3. *Moving rows with many components:* one virtual call per component remains, and `bevy_ecs` is
   faster from eight components on. Proposal: leave it until a real workload shows it.

---

## Out of scope

Rendering, windowing, input, audio, asset loading, scene serialization formats, editor, App/plugin
framework, the game loop itself (DECISIONS #1). These belong to engines built on top.
