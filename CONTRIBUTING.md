# Contributing

## Before a PR

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
python tools/audit_workspace.py .
cargo deny check
cargo run --release -p ecs_sim -- --suite
```

If the simulation's behaviour changes on purpose, regenerate the golden hashes with
`cargo run --release -p ecs_sim -- --suite --ticks 200 --bless` (and `--ticks 3000`) and
explain the change in the PR. A property of the world gets its oracle in
`crates/pragma_ecs/tests/common/`, used by both a proptest and a fuzz target in `fuzz/`
(`cargo +nightly fuzz run <target>`, Linux). Breaking the public API needs a version bump:
CI runs `cargo semver-checks` against `main`, and the bench gate fails a regression above 10 %.

## Module contract

A new crate or module is considered done when it has:

1. **A place in a layer**: an entry in `layers.toml`, dependencies only on lower layers.
2. **A typed error**: a `#[non_exhaustive]` enum via `thiserror`, no `unwrap`/`expect`/`panic!`/indexing.
3. **Tests**: unit tests and property tests for invariants (entity reuse, storage moves, query results
   against a naive oracle).
4. **Documentation**: `//!` in `lib.rs` and an example on every public type; `missing_docs` is clean.
5. **A benchmark** (`criterion`), if the module is on a hot path (iteration, spawn/despawn, adding
   and removing components).

## `unsafe`

Allowed in one file, `crates/pragma_ecs/src/raw.rs`, by DECISIONS #46; forbidden everywhere else
(#6). The rules, checked by the audit and the lints:

- A crate with `unsafe` is listed in `unsafe_allowed` in `layers.toml`. Its root has
  `#![deny(unsafe_code)]`, every source file without a budget `#![forbid(unsafe_code)]`.
- `[unsafe_budget]` holds the exact count per file with its decisions. Growth, a new file or a new
  crate needs a new decision with measurements against the best safe variant.
- Every block has a `// SAFETY:` comment that says why it holds, not what it does.
- CI runs the storage tests under Miri. Locally (the tests that use a thread pool need
  `-Zmiri-tree-borrows -Zmiri-ignore-leaks`, because of its crossbeam-epoch):

  ```bash
  MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test -p pragma_ecs --test storage
  ```

## Dependencies

- Pure Rust only (`deny.toml`). Before adding one, run `cargo tree -e build -i cc` and the audit.
- The version goes only into `[workspace.dependencies]`; in the crate, `{ workspace = true }`.
- Depend on the `pragma_core` facade, not on individual `pragma_*` crates of pragma.core.
- A new dependency or an exception to the rules means a row in `DECISIONS.md`.

## Commits

[Conventional Commits](https://www.conventionalcommits.org/): `feat(storage): ...`, `fix(query): ...`,
`docs: ...`, `ci: ...`, `refactor(world): ...`. A breaking change is `feat(query)!: ...` plus an
entry in `CHANGELOG.md`.
