# Handoff: Default and Turbo Modes

## Requested outcome

Rename the existing `sprint` execution mode to `default` and make it use `auto:8`:

- default = 1–8 sessions as ready tasks, memory, CPUs, and other runners permit;
- overnight = 1 worker, continuation on;
- thrifty = 1 worker, continuation off;
- turbo = no worker-count cap, continuation off;
- memory, reserve, disk, and step-down guards remain in force;
- `sprint` remains accepted as a compatibility alias but is not canonical help.

## Current state

Partial edits exist in the worktree. They are not complete or verified:

- `crates/thrust-core/src/execmode.rs`: canonical Default/Turbo types and presets partially added.
- `crates/thrust/src/runner/admit.rs`: `Workers::Unlimited` parsing and some admission branches partially added.
- `crates/thrust/src/runner/mode.rs`: preset worker conversion partially added.
- `xtask/src/eval.rs` has partial mode-related changes plus unrelated eval changes.

Do not assume these partial edits compile or preserve behavior. Review and test them before adding more.

The worktree also contains unrelated modifications. Do not revert, format, or include them unless they are tightly coupled to this feature.

## Files to inspect first

1. `crates/thrust-core/src/execmode.rs`
2. `crates/thrust/src/runner/admit.rs`
3. `crates/thrust/src/runner/mode.rs`
4. `crates/thrust/src/runner/mod.rs`
5. `crates/thrust/tests/run_mode.rs`
6. `crates/thrust/tests/run_cap.rs`
7. `crates/thrust/src/cli/registry.rs`

Related documentation:

- `docs/operations.md`
- `docs/help/worktree-merge.md`
- `docs/setup.md`
- `docs/eval.md`
- `README.md`

## Implementation sequence

1. Stabilize `ExecMode`, `PresetWorkers`, and parser/serde behavior.
2. Complete `Workers::Unlimited` admission semantics.
3. Update mode resolution and log output.
4. Replace public sprint references with default, keeping sprint as a parser alias.
5. Update eval arm names and fixtures only in the same feature scope.
6. Add focused tests for default, sprint alias, Turbo, precedence, and no-mode behavior.
7. Run targeted tests, then `cargo xtask ci --brief`.

## Important semantic rules

### Default

Default is `auto:8`, so the runner should treat it as:

- fixed count is not 8;
- ready task count is a limit;
- memory is a limit;
- CPU is a limit;
- machine-wide sessions are a limit for Auto sharing;
- at least one session may start for machine progress under the existing rules.

### Turbo

Turbo means no worker-count cap, not no safeguards. It must still:

- enforce reserve and per-session memory estimates;
- stop sessions at critical memory;
- count warming sessions;
- respect ready tasks;
- use the admission lock;
- remain subject to disk and task guards.

### Precedence

```text
1. --workers
2. settings workers
3. THRUST_CONTINUATION
4. mode preset
```

Without a mode, runner behavior is unchanged.

## Compatibility

- `--mode sprint` resolves to Default.
- `run.mode: "sprint"` resolves to Default.
- `thrust-sprint` can remain as an eval compatibility arm if intentional.
- Canonical help, docs, settings examples, and run logs should say `default`.
- If adding `--workers unlimited`, document it alongside `N | auto | auto:N`.

## Acceptance tests

- Default with 12 ready tasks and enough memory starts no more than 8.
- Default with 3 ready tasks starts only 3.
- Default with one ready task starts one.
- Default with memory for five starts no more than five.
- Sprint alias resolves and logs as Default.
- Overnight remains 1 worker, continuation on.
- Thrifty remains 1 worker, continuation off.
- Turbo starts only ready tasks and remains bounded by memory.
- `THRUST_CONTINUATION=0` disables continuation even under overnight.
- `THRUST_CONTINUATION=1` enables it under thrifty.
- `--workers` overrides mode workers.
- Settings workers override preset workers.
- No mode leaves existing behavior unchanged.

## Verification

Run first:

```powershell
cargo test -p thrust-core execmode
cargo test -p thrust-board runner::admit
cargo test -p thrust-board runner::mode
cargo test -p thrust-board --test run_mode
cargo test -p thrust-board --test run_cap
```

Then:

```powershell
cargo xtask ci --brief
```

The full plan is at [docs/superpowers/plans/2026-12-19-default-turbo-modes.md](docs/superpowers/plans/2026-12-19-default-turbo-modes.md).
