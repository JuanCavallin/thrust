# Live planner pairs, 2026-12-23

Goal: collect the live evidence the study needs before it may train a planner. Each pair plans one
fixture twice, with the current planner prompt (baseline) and with the optimized one (candidate),
runs both plans with `thrust run`, and grades both with the fixture's hidden tests.

Data: `eval/planner-live-pairs.jsonl` (ten rows), series `pairs-1223-*`, reward
`32747728c68b4edf`. Spend for the day's runs: $12.16 of $50, planning included. One 16 GB Windows
machine, one run per arm. The binary is `52c8579`, which has the lost-rules fix below and none of
the later ones.

## Result

**The training gate stays closed.** It wants at least 6 pairs, a positive rank correlation and a
landed difference of at least 0.

| measure | needed | now |
|---|---|---|
| pairs | 6 | 10 |
| Spearman, predicted delta against speedup | above 0 | -0.02 |
| candidate landed minus baseline landed | 0 or more | -3 |

The baseline landed 10 of 10, the candidate 7 of 10.

| fixture | predicted delta | baseline | candidate | wall s (b / c) | speedup | cost (b / c) |
|---|---|---|---|---|---|---|
| board-w10 (earlier) | +0.24 | landed | landed | 99 / 57 | 1.74 | not listed |
| board-w8 | +0.24 | landed | landed | 56 / 36 | 1.57 | $0.17 / $0.18 |
| board-w4 | +0.24 | landed | landed | 40 / 28 | 1.42 | $0.12 / $0.13 |
| board-w6 | +0.69 | landed | landed | 52 / 39 | 1.33 | $0.16 / $0.18 |
| edge-cp70 | -0.39 | landed | landed | 51 / 42 | 1.22 | $0.13 / $0.17 |
| edge-coupling60 | 0.00 | landed | landed | 27 / 28 | 0.97 | $0.07 / $0.06 |
| trap-slow-build | +0.49 | landed | landed | 137 / 188 | 0.73 | $0.10 / $0.16 |
| trap-shared-file | +0.46 | landed | **failed 0/22** | 40 / 89 | - | $0.11 / $0.26 |
| trap-fanin | -1.42 | landed | **failed 0/10** | 63 / 49 | - | $0.17 / $0.21 |
| long-refactor-a | -0.87 | landed | **failed 106/107** | 134 / 157 | - | $0.44 / $0.53 |

Where the work splits cleanly the candidate's two-task plans are faster, by 1.2 to 1.7 times, for
slightly more money. Where the parts depend on each other they fail. One run per arm is too few to
rank fixtures; read the direction, not the digits.

The correlation counts a failed run's wall time as if it had finished, so trap-fanin's quick failure
scores as a 1.29 times speedup and lowers it. The measure was not changed after seeing the data.

In the nine pairs of `pairs-1223` every baseline plan is one task, so the baseline is already one agent, working
through thrust from a written plan. No pair measures a plain session with the request alone, so
that was run as well.

## Against one plain session

One Claude session per fixture got only the request: no plan and no thrust, with the same hidden
tests. **It landed 10 of 10** for $1.04.

| fixture | plain s | baseline s | candidate s |
|---|---|---|---|
| board-w10 | 36 | 99 | 57 |
| edge-coupling60 | 16 | 27 | 28 |
| trap-shared-file | 21 | 40 | 89 (failed) |
| trap-fanin | 24 | 63 | 49 (failed) |
| long-refactor-a | 82 | 134 | 157 (failed) |
| board-w4 | 26 | 40 | 28 |
| board-w6 | 31 | 52 | 39 |
| board-w8 | 37 | 56 | 36 |
| edge-cp70 | 36 | 51 | 42 |
| trap-slow-build | 56 | 137 | 188 |

- **Speed:** thrust's one-task plan was slower on all ten, 1.9 times by geometric mean (1.4 to 2.7),
  with a median of 20 more seconds. The candidate beat the plain session once, by one second.
- **Money:** over the nine pairs of the day, $0.93 plain, $1.47 baseline, $1.88 candidate. Planning
  is not in those numbers: writing both plans cost another $0.22 to $0.81 per fixture.
- **Meaning:** the plain session did these tasks in 16 to 82 seconds, too short for a split to
  repay its overhead. The set can show that a planner should not split. It cannot show when a
  split pays; that needs tasks long enough to fill several sessions.

One run each, and the plain runs came later in the day, when the machine was quieter. That may
explain part of the gap; its direction was the same on all ten.

The training gate now also needs six pairs with a plain run, and a candidate that lands at least as
many of them (`live_single_delta`, now -3).

## The three losses

- **trap-fanin, trap-shared-file: a missing dependency.** The candidate split one module from the
  code that imports it and did not say that one waits for the other. In trap-fanin the second worker
  started without the validators, then blocked 17 seconds after they had landed, with
  `--until needs:validator-modules`. `needs:` means a program on PATH, so that could never clear.
  `plan lint` had reported `INTERFACE_MISMATCH` for this plan and nothing acted on it.
- **long-refactor-a: a reading of the request.** The candidate's `Money.from_legacy` rejects an int.
  The request and both plans say "float or str"; one hidden test passes `3`. The
  baseline and the plain session both accepted it, so the loss is the candidate's, though its plan
  did not ask for the mistake.

## What thrust got wrong

| finding | state |
|---|---|
| Workers never saw the plan's `requirements` and `constraints`; both first losses (board-w4, board-w6) came from it | fixed, `52c8579` |
| A run hung forever when its merges waited on a red target | fixed, `a8f711b` |
| `plan repair` did not add a dependency the plan's own interfaces prove | fixed with this report |
| `plan repair` deleted a needed `needs: compile` dependency in a Python plan; the stubs meant to replace it are Rust only | fixed with this report |
| A worker that blocked on an out-of-date branch was never retried after the missing work landed | fixed with this report: one more session, rebased |
| The wait help did not say that `needs:` is a program, not a task | fixed with this report |
| For a Rust plan with stubs, repair still drops a `needs: compile` dependency although `plan apply` leaves the scaffold off by default | open |
| Replanning does not update an existing task's extra fields | open |
| The gate refuses compound commands with `mktemp`, `cp` or `export` because it cannot tell which files they write | open |
| `eval.py` overwrites the planner's raw reply with the repaired plan, which hides whose mistake a fault was | open |

trap-shared-file declares no interfaces, so repair cannot help it; only the retry could. Neither
loss was run again with the fixes, so whether they turn these losses into landings is not known.

## Runs that do not count

- **board-w4, board-w6 on the old binary:** the candidate failed both (38/40, 0/60) because of the
  lost rules. Run again on `52c8579` with the same plans.
- **board-w8, edge-cp70, first runs:** both arms landed, but low memory held the second session for
  most of the run, so nothing ran in parallel (candidate 72 s and 79 s, against 58 s and 49 s). Run
  again because of the hold. trap-shared-file was held as well, but its loss came from the missing
  dependency, so it stands and was not repeated.
- **trap-slow-build, first run:** the output was inside this repository, so cargo took the fixture
  for a member of our workspace and both arms failed. My setup mistake. Run again outside it.
- **kit:** its fixture has an old schema that `cargo xtask eval` skips. My mistake; $0.38 of
  planning, no pair.

The trap-fanin runs overlapped a full test suite on the same machine, so their wall times may be
high.

## Next

1. Fix the candidate prompt, or its choice of when to split, before more pairs: the losses are
   splits of coupled work. More pairs of the same prompt would not open the gate.
2. Decide before the next series whether a failed run may count as a speedup in the correlation.
3. Change the reward before the freeze. It pays for parallel work by the planner's own estimates (5
   to 7 minutes for baseline tasks that took 0.5 to 2.3), and has no term for how one agent would
   do. The change starts a new reward version; the saved plans can be scored again without new runs.
4. Take the study to real repositories: [the port study plan](2026-12-23-port-study-plan.md).
