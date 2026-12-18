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
| `preflight.session_cap_min` | 133.3 (400 turns at 3 a minute) | 10 | preflight's estimate finding |
| `preflight.context_cap_tokens` | none | 10 | preflight's context findings (`THRUST_PREFLIGHT_CONTEXT_CAP` until wired) |
| `route.cp_share_single` | 0.7 | read-only | `sim` route |
| `route.min_gain` | 0.15 | read-only | `sim` route |
| `route.coupling_single` | 60 | read-only | `sim` route |
| `cost.spinup_tokens` | 20000 | read-only | the cost model |
| `cost.merge_gate_min` | 3.0 | read-only | the cost model |
| `lint.block` | [] | read-only | plan lint; reads `.thrust/lint-policy.json` (`plan backtest --write-policy`) |

The `route.*` and `cost.*` parameters are listed read-only until `sim` takes its thresholds as
input; promoting one is refused. `lint.block` shows the lint policy file; edit it through
`plan backtest --write-policy`.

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

## Caveats

Graders are noisy: a regrade can move up to 3 tests and raters spread about 4 points (tide
docs/BENCHMARKS.md). Tune on some fixtures and hold others out; a run lock and a pass@k
estimator (terminal-bench) keep repeated runs comparable.
