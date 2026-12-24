# Roadmap: self-improvement loop and board generation

Status: approved on 2026-12-23. B1 started the same day.

Two tracks share one body of evidence:

- **Board generation (B):** decide whether a request needs a board, and write a good one when it does.
- **Self-improvement (R, "RSI"):** thrust finds its own problems, plans and builds fixes, measures
  them, and runs the studies that improve the planner.

## Where things stand

| Fact | Source |
| ---- | ------ |
| On ten small tasks the plain agent landed 10 of 10, the current planner 10 of 10, the new prompt 7 of 10 | `eval/planner-live-pairs.jsonl` |
| The current planner's boards, one task each, took a median 1.7 times the plain agent's time (1.4 to 2.7) | same |
| Of the new prompt's 7 landed boards, one was faster than the plain agent, by 3% | same |
| The corrected plan reward predicts boards at 0.84 of the plain agent's time on average; the real figure is 1.78 | rescore of 17 landed boards |
| The reward's ranking of plans has almost no relation to live speed (rank correlation 0.01; 0.11 on landed pairs) | same rescore |
| Prompt optimization found no gain | earlier GEPA run |
| Loop projects 0 to 5 are built; the loop has not run unattended yet | `2026-12-22-evidence-loop.md` |

So **training now would teach the wrong thing**. The reward has to predict live results first. The
rescored pairs were seen while the reward was being fixed, so they cannot serve as its proof.

No large-task comparison exists yet. A board should pay off there, but that is still a guess.

## Money

The user lifted every spending cap for agents and boards for the week of 2026-12-23. Costs are still
recorded. The caps below are the plan from before that and apply again afterwards. Before B1, $12.16
of the first $50 was spent. GPU time on HiPerGator has no dollar cost here.

| Stage | Cap | Covered by the $50 |
| ----- | --- | ------------------ |
| B1: first large wave | $18 ($9 per arm) | yes |
| B2: overhead; B3: fitting the reward; B4: training | $0 for models, up to 72 GPU hours | yes |
| B3: first fresh pair | $19 | yes, this uses the rest |
| B3: other five fresh pairs | about $135 | **no, needs new money** |
| B5: live test of a trained planner | about $162 | **no, asked for only if B4 passes** |
| B6: a 100,000-line project | not priced; B1 gives a first cost per line | **no, needs new money** |

`tools/study/capped_claude.rs` enforces each cap across every session of a run: planner, workers and
verifier. Without a cap it only records the cost. A session can pass its limit by at most one turn.

## Track B: board generation

### B1. First large wave: a C compiler in Go

- Two arms: the plain agent, and a thrust board with the current planner. Both get the same request,
  model (Sonnet) and 60 minutes, without a spending cap, and keep going in rounds until time or
  progress runs out. The board has two workers, the most this machine's memory allows.
- Graded by Tide's hidden suite of 891 tests at 30 minutes, 60 minutes and the end, with fixed code
  checks (build, vet, formatting, own tests, largest file). Session output is searched for signs that
  an agent looked for the grader.
- The arms run one after the other, so they don't compete for memory. The plain agent goes first.
- Anyone can follow a run live: `python tools/study/watch.py <run folder>`.

| Result | What happens next |
| ------ | ----------------- |
| Plain agent passes over 90% | Too easy. Stop before paying for the board and switch to the SQL engine |
| Arms within 10 points | Call it a tie. One run each cannot separate them |
| Board ahead by more than 10 points | Repeat on the next project before claiming boards win at this size |
| Agent ahead by more than 10 points | Find where the board lost time or money first (B2), then repeat |

This wave will not produce 100,000 lines: writing that many once costs at least $24. It tests the
setup and gives a first price for B6.

**Result, 2026-12-24:** the plain agent passed 98.5% of the C compiler's hidden tests, and already
98.4% at 30 minutes, for $3.53 recorded (its second session was cut off by the time limit, so its cost
is missing). It wrote 8,686 lines of Go but only 117 lines of tests. It searched this computer for C
test collections once and found none. Over 90%, so no board was paid for and the wave moves to the
SQL engine, with the same rules.

**SQL engine, 2026-12-24:** the plain agent passed 100% of the hidden tests, and its first commit, 14
minutes in, already did. The run cost $6.90 recorded, plus one session cut off by the time limit, for
11,477 lines of Go and 135 lines of tests. At 25 to 28 minutes it stopped every `python.exe` on the
computer to clear a hung test, which also stopped the run controller. A timer took over, and the run
was resumed after its first session with about 30 seconds lost.

**JavaScript engine, 2026-12-24:** the plain agent passed 98.7% of 2,000 test262 tests, and 98.8% of
2,000 others outside that sample. Its first commit came at 24 minutes, and its build at 30 minutes
already scored 98.7%. The run cost $7.29 recorded, plus one session cut off by the time limit, for
27,651 lines of Go and 99 lines of tests. Its code imports only the standard library, and its commands
show no sign of looking for the tests. Node 25 scores 89.6% on the same tests, or 98.1% without
Temporal, which it lacks.

So the board was not run on any of the three. Tide's Redis project is the same: 95 to 99% for a plain
agent. One-hour projects with a clear statement leave nothing for a board to improve in correctness.

**Approved 2026-12-24, one paid hour per arm:** the C compiler, SQL engine, JavaScript engine and Redis
server go in one repository as one request, and each part is graded with the grader it already has at
30 and 60 minutes. The first three took about 73 minutes in a row to reach their scores, so this tests
speed, which is where a board could still win. The plain agent is told it may use subagents; the rest
of the request and the settings are the same for both. The board has 2 workers because of the 16 GB
limit, while the plain agent chooses how many subagents it starts.

**Result, one run each, so no winner is proven:**

| | Time | Cost | Mean | C | SQL | Redis | JS |
|---|---|---|---|---|---|---|---|
| Plain agent, 30 min | 30 min | | 97.9% | 99.1 | 100 | 94.3 | 98.4 |
| Plain agent, end | 60 min | about $34 | 95.4% | 88.0 | 100 | 94.3 | 99.2 |
| Board, as run | 38 min | $10.65 | 0% | | | | |
| Board, finished code merged by hand | 38 min | $10.65 | 96.8% | 98.3 | 98.7 | 92.7 | 97.4 |

- The board landed nothing. First a bug in thrust stopped every merge where git refuses bare
  repositories (fixed in `1fa7f20`). Then the size guard held all four branches: 6,932 to 23,168
  changed lines against a limit of 5,000. The hand merge has no gate or merge time in it.
- On quality the two are level (within 10 points). The board's cost was about a third.
- The plain agent broke its own C compiler in the second half hour (98.9 to 88.0%) without noticing.
- About $11 of the plain agent's cost is estimated, because its last session was cut off.
- Not equal: the plain hour shared the computer with builds and tests for 17 minutes and with a stray
  search all hour; the board had 2 workers and the plain agent chose 9 or more helpers; the board ran
  after fixes that its rehearsals led to.

**Next pair (`fourmore`), started from the plain agent's result (`82a2217`, about 57,000 lines):** one hard
addition per program, because existing programs show what a board should be good at: adding without
breaking. The additions are native code without gcc, real SQLite files with full-text search, Intl, and
the rest of Redis. Each part has a score on new hidden tests and a "kept" score on the old ones. Both
requests name the 5,000-line landing limit. The planner itself still does not know that limit.

### B2. Cut the overhead of a board task (free)

- A one-task board does the same work as the plain agent and takes 1.7 times as long. The saved
  session records show where the extra time goes: start-up reading, notes, verification or the merge gate.
- **Found (17 saved one-task runs, 2026-12-23).** Both arms take about the same number of turns. The
  board's worker writes 1.3 to 2.6 times as many tokens, and writing them is most of the extra time.
  Median share of the extra text:

  | Extra text | Share |
  | ---------- | ----- |
  | The full folder path, repeated for every file written | 53% |
  | More test code, which the plans ask for | 29% |
  | Quoting around each file | 14% |
  | Commands, board calls included | 13% |
  | More source text | 10% |
  | Less commentary than the plain agent | -15% |

  The medians are per row, so they don't add up to 100%.
- Part of the path cost comes from the study: its run folders sit very deep. New runs use a short
  folder. The plain agent avoids the cost by writing many files in one shell command, which the
  worker's gate denies.
- Fixes to try, in order: short run folders, shorter worktree paths, then plans that don't ask for
  tests beyond the request. These are one-task runs only: on Tide's large boards verification was
  about 60% of the cost, and B1 measures that at this size.
- **Done when** one-task boards take at most 1.25 times the plain agent's time on the ten small
  tasks, with no fall in landed work. That recheck costs a few dollars and gets its own request.
- Anything that changes the planner prompt or the reward lands before the B4 freeze.

### B3. A reward that predicts live results

- Add the missing costs: overhead per task, merge gate and planning. Fit them on the ten old pairs
  and Tide's five saved boards.
- Add "one plain session" as an answer the planner can give, scored against the measured single
  agent. Accuracy counts first: a plan that doesn't land earns nothing for speed.
- Prove it on **at least six fresh pairs**. Each has a plain agent, the current planner and a new
  plan, at up to $27. They come from three projects that already have graders (C compiler, SQL
  engine, Raft store), two different slices each. The first pair is smaller, to fit the $19 left.
- **Done when** the reward ranks the fresh pairs in the right direction, its time forecast is within
  30% on average, and it picks the right side (agent or board) on at least five of six.
- **Stop when** two reworked rewards miss. Then ship simple routing rules and drop the training.

### B4. Freeze and train

- Freeze the prompt, reward and data, then run the three training steps on one GPU for up to 72 hours.
- First find out why cluster job 56265686 failed.
- Thrust, auto-apply and world-compiler stay out of the training data.
- **Done when** the held-out reward beats the untrained planner by at least 0.02, more than 95% of
  plans are valid and none are cut off.

### B5. Live test and promotion

- At least six fresh pairs, trained planner against current. Promote only if the 95% interval of the
  gain is above zero and no less work lands. The user approves the promotion.

### B6. Large projects in waves

- Split one 100,000-line project into waves of about an hour, across lanes that own separate parts.
  Grade each wave, and plan the next from what failed.
- Starts after B2, once B1 has given a price. Candidates are in
  `docs/dogfood/2026-12-23-port-study-plan.md`.
- Compare code quality with two blind Haiku reviews per build, after checking Haiku against Tide's 16
  saved reviews.

## Track R: self-improvement

### R1. Bounded loop on this repository

- Install a binary that has the loop fixes and is under 6 MB. It upgrades the board database from
  version 19 to 23, so back that up first.
- The user turns the loop on with `thrust loop allow` and daily limits. Suggested: 5 million tokens,
  2 boards, 3 failures, no GPU.
- **Done when** ten of its proposals have been judged and at least seven accepted, with nothing
  landed that had to be reverted.

### R2. Goals from a direction

- Today the loop reacts to failures. Nothing turns "work towards X" into goals. Add a short goals
  file that the user owns, from which the loop proposes one board at a time, each with a measurable
  result.
- World-compiler is the first other repository, once the other agent has finished there. Likely first
  goals: varied training scenes with a real held-out set, then the 3D-to-text encoder.
- **Done when** three goal boards in a row land and move their own measure.

### R3. The loop runs studies

- The loop collects evidence, starts training when the gate opens, reads the result and picks the
  next setting. B4 is its first real job.
- Two failed attempts retire an idea. The user still does the cluster login.
- **Done when** one study goes from start to a recorded decision with no manual step but the login.

### R4. Full mode

- After R1 to R3, the loop accepts its own proposals within its limits. It undoes a change by itself
  when results get worse.

## Order

1. B1, with B2's free analysis beside it.
2. R1, as soon as the user allows it. It doesn't depend on B1.
3. B3, then B4 as the loop's first study (R3). R2 runs beside them.
4. B5, B6 and R4.

## What is reused instead of retested

- Tide's Redis results: a plain agent cost $39 on average, the best board $46 in 64 minutes. Redis is
  too easy to separate good setups.
- An hour is enough to tell a working build from a broken one, not to rank good ones.
- Step times repeat within about 13%, so plan shapes can be simulated for free. Lines added predict
  time better than file count.
- Verification was about 60% of board cost, so B2 looks there first.

## Decisions that stay with the user

- Any money beyond the $50.
- Turning the loop on, higher limits, replacing the installed binary, pushing and the cluster login.
- One edit to `.thrust/studies.json`, which is protected: also require `live_single_pairs >= 6` and
  `live_single_delta >= 0` before training. `study.py` checks both already; the manifest does not
  list them.
- Promoting a trained planner.

## Risks

- **One run per arm is weak evidence.** B1 can expose a problem or price later stages. It can't prove
  a winner.
- **The model may already know these projects.** All arms share that advantage, so compare arms, not
  absolute scores.
- **16 GB of memory** limits boards to two workers, so results understate what a larger machine gains.
- **$9 may be too little** to get far into the compiler. If both arms score under 10%, raise the cap
  or shrink the scope before another pair.
