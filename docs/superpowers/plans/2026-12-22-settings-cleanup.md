# Settings Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Every key written in `.thrust/settings.json` takes effect, one precedence order applies everywhere, and `thrust doctor` shows each effective value and its source.

**Architecture:** One module, `service/settings.rs`, reads and checks the main worktree's settings file. Board creation copies the board-level values onto the board, so a later file edit never changes a running board. `thrust run` reads the run-level values when it starts.

**Tech Stack:** Rust, serde_json, rusqlite. No new crate.

**Spec:** `docs/superpowers/specs/2026-12-22-evidence-loop-design.md`, "Settings model" and project 0.

## Global Constraints

- Order: command flag > env var > board's saved value > `.thrust/settings.json` > built-in default.
- A run with no mode uses `default` (`auto:8`).
- A missing key keeps today's default (`mode` stays `shared`). `null` counts as missing.
- `autonomy` may be `manual` or `bounded`; `full` is refused.
- Board creation and `thrust run` refuse a malformed file or an invalid value and name the file and key.
- No new crate, hooks never create the DB, LF endings, fmt + clippy `-D warnings` + workspace tests pass.
- Planner sidecar vars and `THRUST_CTX_*` stay as they are until the training freeze ends.

## Review Focus

- `approval: manual` with a syntax error in the file: must refuse, never fall back to automatic landing.
- UTF-8 BOM in the file (Windows editors): must parse.
- `workers: "auto"`, which `setup --write` writes: no choice, so the mode decides.
- Child boards: inherit the parent's saved limits, not the file's current ones.
- `setup --write` on a file with edited `rails`: must keep them.

---

### Task 1: Settings reader

**Files:** Create `crates/thrust/src/service/settings.rs`; modify `service/mod.rs`. Tests inline.

**Produces:** `RepoSettings::read(main: &Path) -> Result<RepoSettings, String>` (missing file is empty), `parse(&str)`, and typed accessors for `mode`, `approval`, `workers`, `run.mode`, `autonomy`, `rails.*` and `experiments.*`, each `Result<Option<T>, String>`.

- [ ] Tests: missing file, BOM, `null`, malformed JSON, wrong type, zero and out-of-range rails, `autonomy: full` refused.
- [ ] Implement; run the module tests.

### Task 2: Board creation

**Files:** Modify `cli/mod.rs` (`board_create`), `service/nest.rs`. Test: `crates/thrust/tests/settings_effect.rs`.

**Produces:** `tree_limits(c, board)`; meta key `tree.limits:<board>`.

- [ ] Tests: settings `worktree` + `manual` apply; flags win; `approval` is ignored for a shared board; malformed file creates no board; saved fix limit, autonomy and tree limits; child copies the parent's.
- [ ] Implement in the same transaction as creation; run the tests.

### Task 3: Run settings

**Files:** Modify `runner/mode.rs`, `runner/mod.rs`. Test: `crates/thrust/tests/run_mode.rs`.

- [ ] Tests: no mode logs `mode default`; `workers` is read with no mode; `rails.turnCap` and `rails.timeout` apply; flags win.
- [ ] Implement; run every test file that starts `thrust run`.

### Task 4: Experiments group

**Files:** Modify `service/verifier.rs`, `service/judge.rs`, `runner/spawn.rs`, `runner/mod.rs`.

- [ ] Tests: `experiments.verifier|judge|adaptiveRoute|subagentHint` apply; env and flag win; the old `verifier.mode` still works; an unsupported state is refused.
- [ ] Implement; run the module tests.

### Task 5: Setup and doctor

**Files:** Modify `service/setup.rs`, `cli/doctor.rs`.

- [ ] Tests: `setup --write` keeps `rails` and `gate`; doctor lists each value with its source; an invalid file is reported, not a crash.
- [ ] Implement; run the tests.

### Task 6: Docs and full check

- [ ] Update `docs/operations.md`, `docs/setup.md`, `README.md`, `docs/help/worktree-merge.md`, `docs/autonomy.md`, and the board and setup skills.
- [ ] `cargo xtask ci --brief`; independent review of the diff.
