# End-to-end run benchmark

`bench.mjs` runs one fixture through a real `thrust run` board (the `thrust` arm) or through one
native Claude Code session (the `native` arm), then scores the result with hidden tests the run
never sees. It spends plan usage, so it is never part of CI.

```
node tools/bench/bench.mjs --arm thrust|native [--fixture textstats|rpn|kit] [--workers N]
                           [--thrust <exe>] [--out <dir>] [--label <text>]
```

Each run works in a fresh git repo under `--out` (default `<tmp>/thrust-bench`) with its own
`THRUST_BOARD_DB`, and appends one JSON line to `<out>/results.jsonl`: wall seconds, tokens
(input counts cache reads and writes), cost, hidden tests passed, and the errors (tasks not done,
fix tasks, gate retries, gate refusals, sessions that did not end `done`, `db check` errors; for
native, permission denials). The thrust arm also keeps the board DB, the report and the refusals.

## Fixtures

Each `fixtures/<name>/` has `repo/` (the starting tree), `plan.json` (the board), `request.md`
(the same work as one prompt, for the native arm), `hidden/` (copied into `tests/` after the run)
and `fixture.json` (the own-tests and hidden-tests commands, how to parse them, the hidden count).

| Fixture | Stack | Tasks | Waves | Hidden tests |
|---|---|---|---|---|
| `textstats` | Python | 4 | 3 (1, 2, 1) | 32 |
| `rpn` | Rust | 4 | 3 (1, 2, 1) | 11 |
| `kit` | Python | 7 | 2 (6, 1) | 80 |

`kit` is the one that shows parallel workers: run it with `--workers 4` or more.

These five are schema v1. New fixtures use v2 ([FIXTURES.md](FIXTURES.md)): stratum metadata,
an expected route and a reference `solution/`. `node tools/bench/check.mjs` validates every v2
fixture without a model (hidden tests fail on the untouched repo and pass on the solution) and
lists v1 ones as legacy. `cargo xtask eval` reads the v2 fixtures as a corpus; `bench.mjs`
stays for ad hoc runs.

Compare runs with the paired method in [docs/measurement.md](../../docs/measurement.md): one run
is mostly noise.

## Results (2026-12-17, Windows, 16 GB, one run each)

Both arms run with the same isolation (no user plugins, hooks, MCP servers or user CLAUDE.md)
and the same six tools. Final round, after the changes on `fix/dogfood-1`:

| Fixture | Arm | Workers | Wall | Hidden | Errors | Input tokens | Cost |
|---|---|---|---|---|---|---|---|
| kit (7 tasks, 2 waves) | thrust | 6 | 71 s | 80/80 | 0 | 185k | $0.55 |
| kit | native | 1 | 97 s | 80/80 | 0 | 136k | $0.37 |
| textstats (4 tasks, 3 waves) | thrust | 2 | 63 s | 32/32 | 0 | 118k | $0.30 |
| textstats | native | 1 | 58 s | 32/32 | 0 | 83k | $0.25 |
| rpn (4 tasks, 3 waves) | thrust | 2 | 80 s | 11/11 | 0 | 146k | $0.37 |
| rpn | native | 1 | 57 s | 11/11 | 0 | 72k | $0.22 |

Across this session's runs: thrust on kit 54-71 s, native 74-97 s. Before this work, thrust on
textstats took 128 s and 928k input tokens ($1.32).

What the numbers say: parallel workers win on time when a wave holds several tasks (kit). A
chain of small waves (rpn, textstats) runs its sessions one after another, each paying its own
start, so one native session is as fast or faster there. Each worker pays its own context, so
thrust costs about 1.2-1.7x native in tokens; most of it is cache reads, and the shared prompt
prefix is cached across workers.

## Board or one session

`thrust plan route` decides this per plan, and `--arm auto` runs what it decides. The cost
model's defaults are measured values (0.5 min spin-up, 20k tokens); a repo's own runs calibrate
the spin-up and the merge gate. Routed runs, cold repo (no history):

| Fixture | Route | Wall | Hidden | Errors | Cost |
|---|---|---|---|---|---|
| kit | board, 2 workers | 86 s | 80/80 | 0 | $0.55 |
| rpn | one session | 49 s | 11/11 | 0 | $0.20 |
| textstats | one session | 67 s | 32/32 | 0 | $0.30 |

With history from one kit run, `plan route` picks 3 workers for kit; 6 workers ran it in
54-71 s.

## Effort

`--effort <level>` sets it on every plan task (thrust) and on the session (native). kit, one
run each, all 80/80 with 0 errors:

| Effort | Thrust, 6 workers | Native |
|---|---|---|
| default | 54-71 s, $0.55 | 74-97 s, $0.37 |
| medium | 53 s, $0.54 | 81 s, $0.36 |
| low | 45 s, $0.42 | 48 s, $0.23 |

rpn and textstats, thrust with 2 workers, default then low effort, all hidden tests passing:
rpn 80 s / $0.37 then 58 s / $0.27 (native low: 31 s / $0.14); textstats 63 s / $0.30 then
43 s / $0.23 (native low: 35 s / $0.17). These chains route to one session anyway.

The plan format now tells planners to set `low` on small tasks their interfaces and tests pin
down.

## Merge overhead

`bash tools/bench/merge-profile.sh [thrust.exe]` runs a 6+1 task board with the test suite's
fake Claude (no model, no cost) and a near-instant verify, and prints the median merge time:
about 1.1 s on Windows, the per-item checks spec section 5 requires at ~55 ms a git call.
`VERIFY_SLEEP=0.8` gives it a verify as slow as kit's pytest. The checks themselves are at
their floor; the verify is not: the drain now verifies the item queued behind the one merging
ahead of time (`service/merge/prefetch.rs`), and its gate takes the green from the cache.
With a 0.8 s verify the median merge went from 1.9 s to 1.0 s; kit at low effort from 45 s to
40-41 s (4 of 7 gates answered from the prefetch, 80/80, 0 errors; native low: 48 s).

## Where a board's extra cost goes

kit at low effort: thrust $0.42 against native $0.23. Each worker makes the minimum two model
calls (write the code and its tests, then one chained test + commit + `task done`, after which
the session is stopped), about 20.6k input and 1.1-2k output tokens. Workers started at the same
instant already share the cached prompt prefix: two simultaneous `claude -p` sessions with the
worker flags each read 5.6k from cache and wrote 4.0k; one started after them wrote 3.2k.
Staggering starts would save about 0.8k cache-write tokens a worker (~$0.03 a kit run) for
seconds of wall time, so it is not done. The rest is the price of parallel contexts: seven
sessions each read their own prompt twice where one session reads one context throughout.
