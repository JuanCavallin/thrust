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
  progress runs out. The board had two workers until 2026-12-24; free memory now decides, up to eight.
- Graded by Tide's hidden suite of 891 tests at 30 minutes, 60 minutes and the end, with fixed code
  checks (build, vet, formatting, own tests, largest file). Session output is searched for signs that
  an agent looked for the grader.
- The arms run one after the other, so they don't compete for memory. The plain agent goes first.
- Anyone can follow a run live: `python tools/study/watch.py --out <run folder>`. It also raises an alert, once,
  for each fault that needs a look, and keeps them in `alerts.jsonl`.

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
of the request and the settings are the same for both. The board has 2 workers, a limit
set from Rust builds that proved too low for Go (see below), while the plain agent chooses how many subagents it starts.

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

Two board tries landed nothing and don't count: one had a broken `bash` and a request cut at 4,000
characters (fixed in `612ed99`), one was held for skipped tests (rule now in the request, `edee50e`).

**Result, one run each (starting code scores 0% on C, 8% on SQL, 15% on JS and about 8% on Redis):**

| | Cost | New | Redis | C | SQL | JS | Kept |
|---|---|---|---|---|---|---|---|
| Plain agent, 30 min | | 88.9% | 93.1 | 93.1 | 71.6 | 97.9 | 95.9% |
| Plain agent, end | about $70 | 96.0% | 93.4 | 93.1 | 99.4 | 98.0 | 95.9% |
| Board, 2 workers, 30 min | | 45.2% | 30.6 | 46.2 | 61.3 | 42.6 | 95.5% |
| Board, 2 workers, end | $23.60 | 92.6% | 86.5 | 92.5 | 99.1 | 92.3 | 95.9% |
| Board, up to 8 workers, 30 min | | 71.3% | 87.7 | 90.2 | 69.4 | 37.8 | 95.8% |
| Board, up to 8 workers, end | $31.21 | 94.9% | 90.0 | 93.1 | 99.4 | 97.1 | 95.9% |
| Board, shared files, stopped at 24 min | $24.65 | 82.1% | 89.4 | 45.5 | 99.4 | 93.9 | 95.9% |

- Level at 60 minutes, far behind at 30. Neither broke existing behaviour.
- The board was held back by the study: its planner asked for 4 workers and the script forced 2, while
  the plain agent ran up to 9 helpers at once. The plain agent's cost is an estimate, and the board's
  leaves out one session that was cut off.
- The rerun `more-b4` used the same request and code with `--workers auto:8`. Apps were closed first,
  so it had more free memory than the plain agent had. Its cost leaves out two cut-off sessions.
- It landed 27 changes with no merge conflict and finished its first 22 tasks in 38 minutes. It is
  level with the plain agent at the end and 18 points behind at 30 minutes, most of it in JS (37.8 against
  97.9). It ran 3 tasks or fewer for more than half the hour while 6.8 to 7.5 GB of memory stayed free,
  so the dependency chains were the limit.
- Its C score at the end was graded again on its own: the first try crashed deleting a finished test
  program (fixed in `f35bbb1`).

- `more-b5` let tasks share files (`--allow-overlap`). One round's error ended it after 24 minutes
  (fixed in `f3862b5`), so it is partial. It was already ahead of `more-b4` at 30 minutes, with up to 8
  sessions at once, 18 landings and 9 conflicts, whose fixes took 12.4 minutes in all. One C conflict fix got
  stuck on a bug outside its files, which holds C at 45.5.
- `more-b6`, the same again, does not count: its first landing broke `main` with a test that read a
  git-ignored file, and the gate had not tested a clean copy (fixed in `171c530`). It cost $17.82 plus about $4
  in cut-off sessions. Four red gates had that one cause and opened four fix tasks. One task was
  blocked and released 17 times over a program that workers may not run.
- `calc-b` and `calc-b2`, short trials of the `more-b7` bundle on a tiny Go calculator. `calc-b` ($0.23)
  died in planning: the planner wrote a struct field's key as `type`, not `ty`. In `calc-b2` the first
  board landed all 4 tasks and 1 fix for $1.68, but its scaffold was dropped without a word: one entry gave
  both a struct body and `fields`, which `plan check` accepts. The wave now tries each plan's scaffold on
  a branch of its own while the planner can still correct it, and allows two corrections, not one.
- So conflicts were cheap. Finished work that got stuck, and one cause fixed several times, cost more.
  `more-b7` carries the answers to both: see `2026-12-24-more-b7-bundle.md`.
- `more-b7` (2026-12-24, unlimited workers, 1 GB reserve, one run) scored 96.2 on new work at 60 minutes and
  55.7 at 30, and kept 95.9 of the existing checks. It cost $64.06 plus one cut-off session. At 60 minutes it is
  level with the plain agent (96.0, about $70) and `more-b4` (94.9, $31.21); within 10 points is a tie. At 30
  minutes it is behind both (88.9 and 71.3).
  - It tested 7 of the 8 features. No scaffold landed: the planner put the shared items in the plan's top-level
    `interfaces.spec`, which thrust ignores without an error. The wave now asks for a correction.
  - Opus was $39.41 of the cost, Sonnet $23.33 and Haiku $1.32. The attach task took 21 minutes and $7.46,
    against 8 minutes and $1.87 in `more-b4`. Attach, dates and the C linker all landed after minute 30.
  - Merge checks took 30.7 minutes over 30 checks, against 39.0 over 22. Five conflicts took five short fix
    sessions, $0.64 in all.
  - Three checkup tasks about copied code ended as NO_PROGRESS: the worker judged the finding wrong, and `task done`
    refuses a branch with no change. A worker needs a way to dismiss a finding.
  - It mixes models, so it is not a like-for-like comparison with the plain agent, and it is the board's
    seventh try against the plain agent's first.
- `more-b8` (2026-12-25, `--off routing`, so all Sonnet; unlimited workers, 1 GB reserve, one run) scored 93.7 on
  new work at 60 minutes and 72.1 at 30, and kept 95.9 of the existing checks. It cost $42.48 plus four cut-off
  sessions, all from a second round that had just begun. Its scaffold landed before any task started.
  - At 60 minutes it ties with `more-b7`, `more-b4` and the plain agent. At 30 it is 16 points above `more-b7`, level
    with `more-b4` and 17 below the plain agent. It differs from `more-b7` in routing and in the scaffold, so
    neither gets the credit alone.
  - Eight conflicts and four red gates: fix sessions cost $4.00. Verify took 34.9 minutes, reruns 5.0.
  - Checkup tasks about copied code stalled again, for the same reason as in `more-b7`.
- `more-b9` (2026-12-25, all eight features, so `more-b8` plus routing; same binary, one run) scored 84.1 on new work
  at 60 minutes and 47.9 at 30, and kept 95.8 of the existing checks. It cost $77.52 plus one cut-off session.
  - Redis stayed at 41.4 from minute 30 on. Its Lua interpreter task came to 5,473 changed lines, over the 5,000-line
    limit for merging unseen, so it was held for a person and three tasks behind it never started. No earlier
    `more-*` board was held. The other three projects averaged 98.3 (97.8 in `more-b8`).
  - Without Redis, the 30-minute score is 50.1 here and 53.7 in `more-b7`, both with routing, against 75.8 in
    `more-b8` without it. Routing also cost more both times ($77.52 and $64.06 against $42.48). One run each, but
    nothing so far speaks for routing on this project.
  - Two conflicts and one red gate, three fix tasks.
- `more-b10` (2026-12-25, `more-b8` plus `join-running` and `fold-ready`, on the newer binary `9c770d5`; one run)
  scored 96.6 on new work at 60 minutes and 86.0 at 30, and kept 95.9 of the existing checks. It cost $47.92 plus two
  cut-off sessions, over three rounds.
  - It ties with the plain agent at both marks (96.0 and 88.9), and 86.0 is the best 30-minute score of a `more-*`
    board. At 30 minutes the C compiler had 90.4, the SQL engine 99.4 and the JS engine 97.5; Redis had 56.6, as slow
    as on the other boards, and ended at 92.5.
  - The two new features cannot take the credit. `fold-ready` acted twice, both on SQL tasks. `join-running` never did:
    all six conflicts got a fix task. The binary and the plan differ from `more-b8` too.
  - Round one ended at minute 38 on a deadlock. `cc-types` asked for four files owned only by `cc-final`, which waited
    on `cc-types`; the request went to a planner, which a headless run lacks. Round two closed the gap.
  - Docker and the grader ran beside round two for under two minutes, by mistake. One task started about 45 seconds
    late. The 30-minute score is from before that.

**Why more workers alone won't be enough.** The plan gave every SQL task `sqlengine/**` and every JS task
`jsengine/**`, so they ran one after another although the features barely need each other. Replaying
the first round with its real task times gives 47 minutes with 2 workers, 33 with 4 and 28 with 6 or 8.
Without those chains it would be 26 with 4 and 18 with 8.

The plain agent had 9 helpers working within a few minutes, one per feature, in the same folders and
with no order between them. SQL helpers changed 11 to 13 of the same files and git merged nearly all of
it. It ended with 3 helpers looking for gaps in the finished code.

Claiming doesn't block overlapping tasks within one board. The order comes only from the planner's
instruction (`cli/plan/prompt.rs`) and from `order_conflicts` in `repair.rs`, which adds the dependency.
Planned changes, each tested on its own after the rerun:

1. Warn when a run is given fewer workers than its plan asks for. **Built.**
2. Let feature tasks in one folder run at once and leave overlap to the merge queue and its checks. Keep
   a dependency where one task needs another's working code. **Built, off by default:**
   `--allow-overlap` on `plan prompt`, `plan repair` and `wave.py run`.  (`wave.py` lost it on 2026-12-29, when the board arm became one unattended board.) The next paid hour uses it as
   its only planned change. Count conflicts, fix time and broken merges before adding exclusive file
   leases, fuller fix tasks or ordering after repeated conflicts.
3. Plan a last round that looks for gaps in what landed.
4. Compare the same plan with and without scaffolding first (ADR 0002). It is Rust only so far.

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

### B7. Three new large projects

The user chose these on 2026-12-25, to be built in this order. They widen the mix, which is mostly
compilers, databases and servers. Each counts as one project towards the 20 to 40 (the user now says
10 to 20). None has a statement or a grader yet, and none is priced or scheduled.

1. **Global economy simulator and forecaster**, with interactive visuals. Runs offline on frozen data.
   Proposed grade: simulation engine 35% (expected outputs from `SDXorg/test-models`), world trade and
   production model 30% (an independent solver, and accounts that must balance), forecasting 15% (exact
   results on synthetic data, a small score against simple baselines), visuals 20% (browser checks).
   Real-world forecast accuracy is too noisy to carry the grade.
2. **WebAssembly runtime**, graded with the official scripts in `WebAssembly/testsuite` (297 files).
3. **Full browser with its own search engine**, more visual customization and tab management than
   Chrome, and faster than Chrome. This is several projects, so split it into parts and waves (B6):
   page engine, browser window and tabs, customization, search engine.
   - Proposed speed test: the same fixed offline pages in both browsers on this machine, counting only
     pages that render correctly. Search is graded on a frozen set of pages.
   - Open, for the user: write the page engine from scratch or build on an existing one. On Chromium,
     pages would load about as fast as in Chrome, so any gain has to come from the rest of the browser.
     From scratch, many real sites won't work.

For each one: the user approves a design, then the grader must pass a correct sample and fail a broken
one, then it gets paid runs. Check licences before copying any outside tests into the kit.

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
5. B7, in its listed order. Its designs and graders are free to prepare earlier; when its paid runs fit
   around the repeats and the next `more-*` run is still to be agreed.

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
- **16 GB of memory** limits how many workers fit: about 0.65 GB per Sonnet session on Go code, several
  GB on Rust builds. Results understate what a larger machine gains.
- **$9 may be too little** to get far into the compiler. If both arms score under 10%, raise the cap
  or shrink the scope before another pair.
