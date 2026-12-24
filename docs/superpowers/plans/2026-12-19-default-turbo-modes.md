# Default and Turbo Execution Modes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the user-facing `sprint` mode name with `default`, make default `auto:8`, and add `turbo` as an uncapped-by-count worker policy while preserving all existing memory and machine admission guards.

**Architecture:** Keep continuation decisions and worker policy as two independent fields of an execution preset. `ExecMode` owns named presets in `thrust-core`; the runner resolves presets only for explicit mode selection and converts preset workers into the existing runner `Workers` policy. `sprint` remains a parse-time compatibility alias for `default`, but all help, logs, eval arms, settings examples, and tests use `default`.

**Tech Stack:** Rust 2024, serde, existing `thrust-core`, `thrust` runner, rusqlite metadata, and Windows-first admission code. No new dependencies.

**Status snapshot:** Product files contain partial mode edits that have not been completed or verified:

- `ExecMode` already names `Default`, `Sprint`, `Overnight`, `Thrifty`, and `Turbo`.
- `PresetWorkers` already separates fixed, auto, and unlimited policies.
- `Workers::Unlimited` and initial parsing/admission branches already exist.
- Existing tests and several public surfaces are not fully updated.
- The worktree also contains unrelated dirty files; do not revert or package them into this change.

**Key design decisions**

1. **Default is `auto:8`, not fixed `8`.** It starts only for ready tasks and scales from the machine's available memory and CPU/other-run sharing, never forcing a session with no task.
2. **Turbo is no worker-count cap.** It still:
   - reserves machine memory with `THRUST_RUN_RESERVE` / `--reserve`;
   - charges estimated memory per session;
   - applies warming-session charges;
   - performs step-down below the critical memory threshold;
   - participates in the machine admission lock;
   - never bypasses disk or task readiness guards.
3. **The range in `auto:8` is 1–8.** The existing admission logic already implements the lower bound as at least one progress session and upper-bounds by `max`, ready tasks, memory, CPU, and other runs.
4. **Sprint compatibility remains.** `--mode sprint` and `run.mode: "sprint"` resolve to `Default` for one release cycle. Help and canonical output show `default`.
5. **No mode remains unchanged.** It does not read mode settings or apply mode presets.
6. **Explicit values win.** Precedence remains flag worker, settings worker, environment continuation, then mode preset.

**Execution mode table**

| Mode | Worker policy | Continuation | Meaning |
|---|---|---|---|
| `default` | `Auto { max: 8 }` | off | Normal dynamic concurrency, capped at eight |
| `overnight` | fixed 1 | on | Serial continuation-oriented runs |
| `thrifty` | fixed 1 | off | Serial, lower-spawn behavior |
| `turbo` | unlimited | off | Task/memory/disk limited, no session-count cap |

References:

- [ExecMode implementation](../../../crates/thrust-core/src/execmode.rs)
- [Runner mode resolution](../../../crates/thrust/src/runner/mode.rs)
- [Machine admission](../../../crates/thrust/src/runner/admit.rs)
- [Existing operations documentation](../../operations.md)

## Global Constraints

- Windows is first-class; preserve Unix compilation.
- No new dependencies.
- No shell use with untrusted titles or task text.
- Keep hooks and merge gates unchanged.
- Preserve `THRUST_RUN_RESERVE`, `--reserve`, `--session-mem`, memory step-down, and machine-wide admission.
- Every commit should pass the repository checks.
- Use existing test patterns; do not add coverage that restates constants.
- Do not alter unrelated dirty files.

## Review Focus

1. **Default must mean `auto:8`, not fixed eight.** A run with one ready task must start one session.
2. **No mode must remain behaviorally unchanged.** Sprint/default settings must not leak into a run with no mode.
3. **Sprint compatibility must not appear as canonical help.** It is accepted but displayed/resolved as `default`.
4. **Turbo must remain memory-safe.** Turbo must never start past the memory charge/floor and must step down at critical memory.
5. **Machine sharing must still work.** Other live runners must participate in auto sharing; Turbo should consume available memory but must not bypass live-run safety or admission locking.
6. **Precedence must remain stable.** `--workers`, settings workers, and `THRUST_CONTINUATION` must beat presets.
7. **Settings/CLI errors must remain precise.** Unknown modes are exit 2 for flags and exit 1 for settings.

---

### Task 1: Finish and harden the mode model

**Files:**
- Modify: `crates/thrust-core/src/execmode.rs`
- Test: `crates/thrust-core/src/execmode.rs`
- Modify: `crates/thrust-core/tests` only if there is an existing public contract test that currently names modes

- [ ] **Step 1: Define canonical and alias behavior cleanly.**

Keep canonical enum names `Default`, `Overnight`, `Thrifty`, and `Turbo`. Implement `parse("sprint")` as a compatibility alias resolving to `Default`. If retaining a `Sprint` variant is unnecessary, remove it and use custom serde support if serialized mode values need compatibility.

Add or confirm:

```rust
pub enum PresetWorkers {
    Fixed(usize),
    Auto { max: usize },
    Unlimited,
}

pub const ALL: [ExecMode; 4] =
    [ExecMode::Default, ExecMode::Overnight, ExecMode::Thrifty, ExecMode::Turbo];
```

- [ ] **Step 2: Set the presets.**

```text
Default  -> Auto { max: 8 }, continuation false
Overnight -> Fixed(1), continuation true
Thrifty -> Fixed(1), continuation false
Turbo -> Unlimited, continuation false
```

- [ ] **Step 3: Add focused tests.**

Test:

1. Default preset is `Auto { max: 8 }` and continuation off.
2. Sprint parses to Default.
3. Overnight remains fixed 1 with continuation on.
4. Thrifty remains fixed 1 with continuation off.
5. Turbo is unlimited with continuation off.
6. Unknown names report `default, overnight, thrifty or turbo`.
7. Case and surrounding whitespace parsing are unchanged.
8. Serde round-trips canonical default and rejects or aliases sprint according to the compatibility policy.

---

### Task 2: Finish worker admission for unlimited Turbo

**Files:**
- Modify: `crates/thrust/src/runner/admit.rs`
- Test: `crates/thrust/src/runner/admit.rs`
- Test: `crates/thrust/tests/run_mode.rs`
- Test: `crates/thrust/tests/run_cap.rs` if it exercises the worker count

- [ ] **Step 1: Replace partial branches with complete `Workers::Unlimited` semantics.**

Update `Workers`:

```rust
pub enum Workers {
    Fixed(usize),
    Auto { max: usize },
    Unlimited,
}
```

Parse `unlimited` with the same existing whitespace/case behavior. Decide whether to expose only internal Turbo or also `--workers unlimited`; either way keep parser/help consistent.

- [ ] **Step 2: Implement unknown-memory behavior.**

Unlimited should only use ready tasks and existing unknown-memory limits. Because there is no memory reading:

- do not claim more sessions than ready + active;
- retain the existing progress-first behavior;
- do not start more than available memory permits once memory becomes known;
- avoid representing unknown memory as a count cap in Turbo.

- [ ] **Step 3: Implement known-memory behavior.**

The existing formula for the memory term remains authoritative:

```text
1 + (available - warming_charge - reserve) / per_session
```

For Unlimited:

- remove any fixed, CPU, or machine-wide count cap;
- keep the memory term;
- keep the ready-task term;
- keep `active + others == 0` progress behavior;
- keep the existing step-down check;
- keep warming-session charges.

Recommended unit cases:

| Workers | Ready | Active | Others | Memory | Expected |
|---|---:|---:|---:|---|---|
| Unlimited | 6 | 0 | 0 | enough | Claim 6 |
| Unlimited | 3 | 2 | 0 | enough | 0 or 1 as ready+active fits |
| Unlimited | 8 | 0 | 0 | enough for 3 sessions | Claim 3 |
| Unlimited | 8 | 0 | 2 | enough | no fixed/auto count cap applies |
| Auto 8 | 1 | 0 | 0 | enough | Claim 1 |
| Auto 8 | 8 | 0 | 0 | enough for 8 | Claim 8 |
| Auto 8 | 8 | 0 | 0 | enough for 5 | Claim 5 |

Machine-wide sharing should remain specific to `Auto`, not Unlimited. Turbo may still be guarded by `admit.lock` and memory.

- [ ] **Step 4: Fix `runs.workers` storage/logging.**

Store or log a complete representation for unlimited. Do not accidentally encode it as `0` or `usize::MAX` in user-facing text. If `runs.workers` has a numeric schema, decide and document the compatibility representation before implementation.

---

### Task 3: Wire mode resolution and precedence

**Files:**
- Modify: `crates/thrust/src/runner/mode.rs`
- Modify: `crates/thrust/src/runner/mod.rs`
- Test: `crates/thrust/src/runner/mode.rs`
- Test: `crates/thrust/tests/run_mode.rs`

- [ ] **Step 1: Resolve preset worker policies.**

Convert `PresetWorkers::Fixed`, `PresetWorkers::Auto`, and `PresetWorkers::Unlimited` into runner `Workers` values.

- [ ] **Step 2: Preserve precedence.**

The resolved value must continue to follow:

```text
--workers / --mode flag worker
< .thrust/settings.json workers >
THRUST_CONTINUATION
mode preset
```

`--mode default --workers 3` is fixed 3.
`--mode turbo --workers 4` is fixed 4.
`THRUST_CONTINUATION=0 --mode overnight` disables continuation.
`THRUST_CONTINUATION=1 --mode thrifty` enables continuation.

- [ ] **Step 3: Update the resolved run log.**

Examples:

```text
mode default: workers auto:8 (preset), continuation off (preset)
mode overnight: workers 1 (preset), continuation on (preset)
mode thrifty: workers 1 (preset), continuation off (preset)
mode turbo: workers unlimited (preset), continuation off (preset)
mode default: workers 3 (flag), continuation on (THRUST_CONTINUATION)
```

If mode is `Sprint` only from legacy serde input, normalize it to Default before display.

- [ ] **Step 4: Update integration tests.**

Replace fixed sprint assumptions:

1. Default run with 3 ready tasks starts at most 3 sessions.
2. Default run with 12 ready tasks and a roomy machine starts 8 sessions.
3. Existing `--workers 2` override under Default.
4. Settings `run.mode: "default"` applies.
5. Legacy `run.mode: "sprint"` resolves to Default.
6. A flag mode beats a bad or valid settings mode.
7. Unknown flag mode exits 2.
8. Unknown settings mode exits 1.
9. No mode with settings worker 3 remains unchanged.
10. Turbo accepts only ready tasks and is memory bounded.

---

### Task 4: Update CLI and documentation surfaces

**Files:**
- Modify: `crates/thrust/src/cli/registry.rs`
- Modify: `crates/thrust/src/runner/mod.rs`
- Modify: `README.md`
- Modify: `docs/operations.md`
- Modify: `docs/help/worktree-merge.md`
- Modify: `docs/setup.md`
- Modify: `docs/eval.md`
- Modify: `eval/arms.json`
- Modify: `xtask/src/eval.rs`
- Search all remaining user-facing `sprint`

- [ ] **Step 1: Make canonical names `default|overnight|thrifty|turbo`.**

Update usage strings and any lists that accept mode names.

- [ ] **Step 2: Retain backward compatibility silently.**

Accept `sprint` as alias input, but do not list it in canonical help or evaluation arms.

- [ ] **Step 3: Document worker behavior.**

Describe default as `auto:8`, explicitly 1–8 where ready tasks, memory, CPUs, and sharing allow.

Describe Turbo as count-unlimited but still:

- memory limited;
- reserve protected;
- task count limited;
- stepped down on critical memory;
- subject to disk and admission guards.

- [ ] **Step 4: Update eval.**

Add canonical arm names for default and turbo only if they are useful for evaluation. Preserve any existing sprint arm name as a compatibility/null comparison only if intentionally retained.

The likely arm set is:

```text
thrust-default
thrust-overnight
thrust-thrifty
thrust-turbo
```

Do not compare fixed worker count and mode behavior accidentally.

---

### Task 5: Verify the implementation

- [ ] **Step 1: Format.**

```powershell
cargo fmt --check
```

- [ ] **Step 2: Run the smallest targeted suites first.**

```powershell
cargo test -p thrust-core execmode
cargo test -p thrust-board runner::admit
cargo test -p thrust-board runner::mode
cargo test -p thrust-board --test run_mode
cargo test -p thrust-board --test run_cap
```

- [ ] **Step 3: Run the full repository gates.**

```powershell
cargo xtask ci --brief
```

Or, for direct baseline commands:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```

- [ ] **Step 4: Verify observable CLI behavior.**

Check:

```text
thrust run --help
thrust run --board <id> --mode default
thrust run --board <id> --mode turbo
thrust run --board <id> --mode sprint
```

For default and turbo, confirm stderr identifies workers and source. Confirm a legacy sprint run log is either normalized to default or no longer advertises sprint.

---

## Handoff

When implementation starts, begin with Task 1 and Task 2. Do not implement alongside unrelated work in the dirty worktree. Before editing, inspect the current diff of only:

- `crates/thrust-core/src/execmode.rs`
- `crates/thrust/src/runner/admit.rs`
- `crates/thrust/src/runner/mode.rs`
- `crates/thrust/src/runner/mod.rs`
- mode-facing tests and docs

The partial changes listed in the status snapshot should be treated as existing work to complete, not evidence that the implementation is finished. Validate each file for compile errors and update test expectations before changing public docs.

