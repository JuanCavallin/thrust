# The tuning registry

Thresholds that came from research or a first guess live in one registry,
`.thrust/tuning.json` in the repo, and change only on paired evidence over a frozen analysis
manifest. `thrust tune ls` lists them, `tune show <param>` shows one with its evidence,
`tune promote <param> --evidence <file>` changes one, `tune revert <param>` puts it back, and
`tune manifest [--board <a,b>]` prints the manifest an evidence file must carry.

## Parameters (v1)

| Parameter | Default | Threshold | Consumer |
| --- | --- | --- | --- |
| `restart.knee_tokens` | none | 30 pairs | the restart policy (docs/continuation.md); a `meta` knee wins |
| `restart.knee_tokens.<model>` | none | 30 pairs | the restart policy for sessions on that model (see below) |
| `preflight.session_cap_min` | 133.3 (400 turns at 3 a minute) | 10 | preflight's estimate finding |
| `preflight.context_cap_tokens` | none | 10 | preflight's context findings (`THRUST_PREFLIGHT_CONTEXT_CAP` until wired) |
| `route.cp_share_single` | 0.7 | 10 | `plan route`: one session when the critical path carries more than this share of the work (0 to 1) |
| `route.min_gain` | 0.15 | 10 | `plan route`: the best board must beat one session's P50 by this share (0 to 1) |
| `route.coupling_single` | 60 | 10 | `plan route`: one session at or above this scope coupling (1 or more) |
| `cost.spinup_tokens` | 20000 | 10 | `plan route`'s cost model; replaces the history-calibrated spin-up tokens |
| `cost.merge_gate_min` | 3.0 | 10 | `plan route`'s cost model; replaces the history-calibrated merge gate (0 or more) |
| `lint.block` | [] | read-only | plan lint; reads `.thrust/lint-policy.json` (`plan backtest --write-policy`) |

`sim::route` takes the `route.*` thresholds as input (`RouteThresholds`), and `plan route`,
`plan apply` and the MCP `plan_route` tool read them here, so they can be promoted. Each is read
only while active; inactive, the default above is used and the route is what it always was.
`cost.*` replaces the value the repo's own runs calibrated (`Priors::cost_model`) only while
active; inactive, the calibrated value (or the default, without history) stays. Promoting a value
the parameter cannot take (a share over 1, a negative gate, a string) is refused, so a promotion
is never silently ignored. When a route used any, `plan route --json` lists them under `tuned`.
An unreadable `.thrust/tuning.json` changes nothing for the route; `tune ls` reports it.
`lint.block` is read-only: it shows the lint policy file; edit it through
`plan backtest --write-policy`.

`restart.knee_tokens.<model>` is the one open family: `<model>` is a model id (1 to 128 chars of
`A-Za-z0-9._:/@[]-`, spelled as a session's `system/init` line reports it; each session's model is
the `activity.model:<session>` row in `meta`, and a `session.restart` event carries it). It is not
listed until it is promoted (`tune show restart.knee_tokens.<model>` shows its default first),
takes a positive token count only, and is promoted, reverted and fingerprinted like any other;
reverting removes it from the file. A session on that model restarts at its knee instead of
`restart.knee_tokens`; a model without one uses the global knee. Like every parameter it is read
only while active.

Each parameter has a `default`, a `value`, a `source` (`research` or `measured`), the
`evidence` its value was promoted on (`kind`, `n`, `interval`, `manifestHash`) and `active`.
A parameter is active only when its evidence has at least its threshold of pairs; until then
consumers get the default, whatever the value says.

## Promotion

An evidence file is JSON:

```json
{
  "value": 80000,
  "kind": "paired",
  "pairs": [[0.61, 0.70], [0.55, 0.62]],
  "landedBaseline": 12,
  "landedCandidate": 12,
  "manifest": {"boards": [{"boardId": "...", "throughSeq": 120}],
               "configFingerprint": "...", "outcomeSourceHash": "..."},
  "manifestHash": "..."
}
```

Each pair is one fixture's score under the current value and under the candidate, higher is
better (docs/measurement.md, paired method). `promote` refuses unless:

- there are at least 6 pairs;
- the 95 percent interval of the mean paired difference (Student's t) lies above zero; the
  exact sign-flip permutation p-value, floored at 2^-n, is reported beside it (nanoeval);
- landed tasks did not fall under the candidate;
- the manifest hash matches both the manifest in the file and the manifest recomputed now:
  the same boards' events through each frozen sequence, the task outcomes recorded by then, and
  the registry's current config fingerprint (atel's frozen analysis manifest).

A promotion writes the registry, records a `tune.changed` event (on the manifest's first board;
a revert on `--board` or the repo's board) and changes the config fingerprint: the active
parameters' hash is part of the outcome ledger's profile hash, so evidence measured under the
old config no longer matches.

`tune promote <param> --recorded` takes no file: the pairs come from the parameter's last eval run
in the ledger, which a study's `collect` recorded. Two rules are stricter there. The k-th candidate
tried for a parameter needs an interval of 1 - 0.05/k above zero, failed tries included, and the
run must have used the values in force now. A fixture that screened a candidate is no evidence for
it. This is the only way `thrust loop` promotes; it logs a prediction, and if tasks then land less
often it puts the previous value back.

## Caveats

Graders are noisy: a regrade can move up to 3 tests and raters spread about 4 points (tide
docs/BENCHMARKS.md). Tune on some fixtures and hold others out; a run lock and a pass@k
estimator (terminal-bench) keep repeated runs comparable.
