# The `more-b7` bundle

The next full-hour board run carries every pending planner and board change at once, by the
user's request of 2026-12-24. It replaces the one-change-at-a-time order for this run only.
The run shows whether the bundle helps. It cannot show which change did it: later runs turn
single changes off.

Every behaviour change has a switch, so those later runs need no code changes.

| # | Change | Where | Done when |
|---|---|---|---|
| 1 | Shared files, scope requests, clean-copy merge check | committed separately | full checks pass; `more-b5` graded as partial |
| 2a | Checkpoint quality checks: after every few landings, fixed checks (clean-copy tests, vet, format, duplicates) on the target; a short Haiku review of the combined change | merge runner, settings | each kind of finding files one task and never blocks a landing; a finished board leaves them to the next plan |
| 2b | Gap-finding: each part of a plan ends with a task that compares the request with the code, then tests and builds what is missing | planner instructions | the plan holds one per part, depending on that part's tasks |
| 3a | A conflict's fix task may edit the files either side changed, and carries both tasks' goals and tests | `merge/runner.rs` | the `cc-gnu-fix-1` case of `more-b5` can finish |
| 3b | Reds with the same failure share one fix task; the others wait for it and are tried again | `merge/runner.rs` | the four reds of `more-b6` would open one fix |
| 3c | The planner is told which commands the gate refuses to workers | planner instructions | no task's check needs a refused command |
| 3d | The same block is not retried again and again | runner | a repeat of the same reason goes to the planner |
| 4 | The measured worker memory carries over to the next wave (a wave has a new database, so it is lost today) | `tools/study/wave.py` | the first charge equals the last wave's |
| 5 | Conflicts over the same files are fixed by one worker | `merge/runner/batch.rs` | two tasks in conflict over one file give one fix task that lands both |
| 6 | Model routing on the board arm: Haiku `cheap`, Sonnet `standard`, Opus `frontier`; a tier on every task; one retry a tier up after a red test, never after a conflict or a refused permission | `capped_claude.rs`, `wave.py`, `spawn.rs` | the session logs show the tier's model |
| 7 | Scaffold for Go: stubs and skipped placeholder tests from `interfaces.spec` | `thrust-core/src/scaffold/` | a Go fixture compiles after the scaffold commit |
| 8 | Repeat runs, more projects | after `more-b7` | needs runs of its own |

## Order

1. Commit item 1. Grade `more-b5` with no build or paid run going.
2. Item 7 in a worktree of its own: it shares no files with the rest.
3. Items 3 and 5 together, as they change the same functions. Then 2a, then 6 and 4.
4. Fetch `main`, merge what is new, run the full checks, build the release binary.
5. A short paid trial on a tiny project, to see that every switch does something. Then `more-b7`.

## Reporting

- The plain agent stays on Sonnet. With routing on, the board's score and cost include Opus
  and Haiku, so `more-b7` against `more-s2` is not a comparison of equal models.
- Later runs, one at a time: routing off, scaffold off, then repeats and other projects.

- `3d` has no switch: it is a bug fix. A worker's wait for a program or file that is already
  there is now a plain block.
- With routing off, the Haiku review also runs on the wave's model.
- The Go scaffold's skipped tests are not yet exempt in `weaken.rs`, a protected file, as Rust's
  are: removing a placeholder could offset a real skip added in the same file.

- Memory and processor limits are the least that should prevent a crash, by the user's request of
  2026-12-24: a 1 GB reserve (was 2 GB) and no worker cap (was `auto:8`). 1 GB is a judgment, not a
  measured floor; it goes up if the machine or a run dies from memory. Give both settings with every
  result: these runs are not like-for-like with `more-b4` to `more-b6`.

## Limits that stay

No push. Held landings, protected files and raised limits are the user's.
