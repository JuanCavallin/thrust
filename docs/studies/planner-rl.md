# The planner-rl study

`.thrust/studies.json` holds one study: does training the planner (SFT, DPO, GRPO) raise held-out
plan reward by at least 0.02 over the untrained planner? Its commands are
`tools/planner-rl/study.py facts|launch|status|collect`. `thrust help loop` describes studies and
how you approve one.

`study.py launch` does not read `THRUST_RUN_COMMIT` yet, so this study must not list code `variants`: every
one would train the same code.

## When it launches

Only with a `full` grant, your approval of the study, budget left, and all of:

- 6 or more live pairs, whose reward ranks them the way their real speedup does (Spearman above 0)
  and where the candidate lands at least as many tasks;
- the frozen inputs on the cluster pass `freeze.py check`;
- the inputs, the hypothesis or the parameters differ from every earlier run.

Too many invalid or cut-off plans block the next launch until the data changes. A held-out pass
also blocks it: the next step is the live gate, and promoting a trained planner stays yours.
Each later try on the same held-out set needs a wider interval (1 - 0.05/k for the k-th).

## Live pairs

`eval/planner-live-pairs.jsonl`, one object a line, from running one request with both planners:

    {"id": "t1", "reward": "<reward version>", "tier2_delta": 0.12,
     "baseline": {"wall_sec": 5400, "landed": true},
     "candidate": {"wall_sec": 4100, "landed": true}}

`reward` is the version that scored the pair, so pairs from before a change to the reward do not
count. Print the current one from `tools/planner-rl`:

    python -c "import study; print(study.reward_version())"

After a live run finishes, `eval.py live-pairs --cells <cells.jsonl> --deltas
<live-inputs folder>/tier2-deltas.json --series <name>` appends its rows. It refuses a series
recorded before, and deltas that another reward version scored.

Each pair also needs one plain Claude session on the same request, the `native` arm of `cargo xtask
eval`. `eval.py live-single --cells <cells.jsonl>` adds those runs to the recorded pairs as
`"single": {"wall_sec": 3000, "landed": true}`. Training waits until six pairs have one and the
candidate landed at least as many of them as the single agent did (`live_single_pairs`,
`live_single_delta`). Correctness is gated, not speed: small tasks favor one agent.

## On the cluster, once

`~/.config/thrust-rl.env`, which you write:

    THRUST_RL_ROOT=<folder with the frozen inputs, freeze.json and venv>
    THRUST_RL_CODE=<checkout of tools/planner-rl>
    SLURM_ACCOUNT=<account>
    SLURM_QOS=<qos>
    # optional: THRUST_RL_DRIVER_QOS, THRUST_RL_DRIVER_PARTITION

The checkout needs `freeze.py` and an `eval.py` that writes `try` into its comparisons; an older
one is refused at `collect`. The machine that runs the loop needs `python` on PATH and an open SSH
connection to the host given with `--ssh-host`. The adapter never logs in: without a session it
exits 77 and the loop waits for you. Each run writes only in `$THRUST_RL_ROOT/studies/<run key>`. An attempt's
job is `thrust-<run key>-<attempt>`, so a retry never reads the state of the job before it.
