`thrust loop` learns from the repository's history and acts on it. Every few minutes it reads
what landed and what failed, settles the predictions in `thrust log`, ranks the causes that cost
the most time, and does what its mode allows.

Modes (`autonomy` in `.thrust/settings.json`, except `full`):

- `manual` and `bounded`: it files proposals on your open board. You accept or dismiss them. That takes a
  terminal: `thrust task accept <id>` or `thrust task dismiss <id>`.
- `full`: it also plans boards of its own, runs them, lands them on the local main branch, runs
  approved studies, and puts a tuned parameter back when tasks land less often. Until you have
  judged 10 of its proposals and accepted 7, it only files proposals.

`full` starts with `thrust loop allow`, typed by you at a terminal. Set every limit once:

    thrust loop allow --tokens-per-day 5000000 --gpu-hours 0 --study-jobs 0 \
      --boards-per-day 2 --max-failures 3 --verify "cargo xtask ci"

Cache reads count a tenth. At a limit it waits; after that many failures in a row it stops until
`thrust loop resume`. The loop's boards always use the verify command you gave.

It also learns from your own sessions, with or without a board: which commands failed, what fixed them
and how long that took (`thrust help memory`). `"learn": "off"` in `.thrust/settings.json` stops it.

Landed work can go to one remote branch, never `main`: `thrust loop allow --push origin/integration`.
After each landing local `main` is pushed there, your own commits included, never by force. A failed
push stops nothing; `loop status` names it and the next landing tries again. Bring that branch into the
remote's `main` with a merge commit, not a squash, or the next push finds two histories.

Always yours: any other push, raising a limit, changes to protected files, one-way decisions, approving
a held landing of the loop, and the login of a study's cluster.

- `thrust loop --once`: one look, then waits for the board it started.
- `thrust loop status`: mode, use against limits, what it waits for, the last actions.
- `thrust loop stop`: nothing new starts; what runs finishes. Anyone may do this.
- `thrust loop allow --off`: back to proposals only.

Studies are experiments in `.thrust/studies.json`: a metric, hypotheses with a threshold, a
budget, and four commands (`facts`, `launch`, `status`, `collect`). Each prints one JSON object
as its last line. Exit 75 means no capacity and 77 means you must log in; both are waits. Approve
one with `thrust loop allow --study <name> [--ssh-host <host>]`. The approval ends when its entry
or one of its scripts changes. `thrust study ls` and `thrust study show <name>` print the runs.
A run whose state was lost, or whose study is gone, is named in `loop status`: look at the job, then
`thrust loop resume` asks again and `thrust study close <run-key>` ends the run without a result.

A hypothesis may list `variants`, at most 8 full commit ids. Each runs as its own job, side by side
within the job and GPU limits. The approved scripts run as they are; `launch` gets the commit in
`THRUST_RUN_COMMIT` and must make the job run that code. A commit that changes the study file or a script
never runs. This needs `thrust loop allow --study <name> --code-variants`: agent-written code then runs
on the cluster unattended. A hypothesis retires after two tries in which every variant missed.

Goals say what should get better, in `.thrust/goals.json`:

    {"schema_version": 1, "goals": [{"name": "gate", "want": "The gate answers faster",
      "paths": ["src/gate/**"], "verify": ["cargo", "test"], "files": ["bench/gate.py"],
      "score": {"command": ["python", "bench/gate.py"], "better": "lower", "timeout_minutes": 5}}]}

The score's last line is a number; `files` is what it reads, put back before each measurement. Optional:
`confirm` (a last check on other data), `land` (`hold`, or `auto` with a `confirm`), `variants` (3), `steps`
(6), `tokens`, `combine`. Approve one with `thrust loop allow --goal <name>`, until it or its files change.

- `thrust explore start <goal>`, typed by you, in any mode: tries several ideas side by side, each
  in its own worktree, and files the best one if it beats the start. It waits for you unless the goal says `auto`.
- `thrust explore ls`, `show [<id>]`, `stop [<id>]`: the steps, scores and spend. Every attempt is kept at
  `refs/thrust/attempts/<id>/<variant>`.
- `full` measures approved goals after landings, while the day has tokens left. A measurement uses this
  computer's time and no tokens. A worse score gets one fix, then an exploration if the fix misses. A flat one is explored when nothing else waits.
- With nothing to fix, it may suggest up to 3 ideas for a goal. They never land without your yes.

The loop also takes up items of `TODO.md` (or the file `{"loop": {"todo": "docs/TODO.md"}}` names), one `##`
heading each: `thrust loop allow --todo "<title>"` approves that exact text. In `full` it builds the item
and holds the landing for you; otherwise it files a proposal. An item that failed is tried again only after
you change its text and approve it.

Protected files are held for you even when the loop's checks pass: its own rules and limits, the
gate, CI, settings, study and goal files. Add your own in `.thrust/settings.json`:

    {"loop": {"protected": ["migrations/", "docs/adr/"]}}

The list can only grow; the built-in ones cannot be taken off. `thrust doctor` shows the loop's
mode and limits and where they come from.
