# Loop reach: every session, an integration branch, variants and goals

Date: 2026-12-24. Status: draft, waiting for the user's approval.
Extends `2026-12-22-evidence-loop-design.md` ("the loop spec"). Where they differ, this document says so.

## Why

The loop learns only from board tasks, tries one change at a time, only works on failures, and cannot publish what
landed (today an opt-in `publish.remote` pushes only task and checkpoint branches). The user wants the loop to be the base of an agent that suggests and runs its
own work: it should learn from every session, try several directions at once and survive a temporary step
back, propose features, and publish to a branch the user can review.

## Goals

1. Every agent session in a git repository feeds the database and the loop, board or not, and gets back what
   was learned.
2. Work that passes its checks reaches a remote integration branch without the user pushing it.
3. The loop can try several ideas side by side, each in its own worktree. An early setback does not end an
   idea; it gets a few steps to pay off.
4. The loop can suggest features and improvements from goals the user wrote.

## Non-goals

- Best-of-N for design tasks (in `../TODO.md`).
- Running without end. Every run has a budget and stops.
- Reading transcripts, prompts or code into the database.
- Merging the integration branch into `main`.
- Trained-planner promotion, reward changes, or anything else the loop spec reserves for the user.

## Anti-goals

- A session that only wanted help gets slower, blocked, restricted or flooded with advice.
- A variant wins by changing how it is scored.
- A secret from a command line ends up in the database or on a remote.
- Suggestions pile up faster than the user can judge them.

## Constraints

- Hooks never create the database, and `thrust hook` exits 0 interactively. The PreToolUse gate keeps p95 at
  30 ms; nothing here adds work to it.
- Release binary under 6 MB, no new crate.
- Nothing here changes `thrust plan prompt` or `plan score --reward` (training freeze).
- A cloned repository must never be able to grant itself a permission.
- Untrusted text is shown only inside `<untrusted-board-content>`, escaped.
- 16 GB development machine: parallel work waits when memory is short.

## Part 1: every session feeds the loop

### Approaches

| Approach | Trade-off |
|---|---|
| **Hooks record facts (picked)** | No model tokens, nothing read beyond the tool call. Learns only what a command or edit shows |
| A model reads each transcript at the end | Richer lessons, but tokens for every session and it reads everything the user typed |
| Every session gets a hidden task | Reuses all the ledgers, but adds scope rules to sessions that asked for none |

### What is recorded

Only when the database already exists and the session is in a git repository:

| From | Recorded |
|---|---|
| A failed shell command | Program and subcommand (`cargo test`), a hash of the whole command, exit code, failing test names, compiler error codes |
| A test, build or lint run | Program and subcommand, the hash, passed or failed, duration |
| A commit | Sha |
| An edit | Path relative to the repository |

Never recorded: arguments, environment, message text, prompts, file contents. A session's failure signature is
built only from the fields above, because the board normalizer keeps error messages, which can echo a secret. An interrupted or refused call is
not a failure. `"learn": "off"` in `.thrust/settings.json` stops recording for a repository.

### When a failure counts

Ordinary sessions fail on purpose, for example a test written before its fix. So a failure counts only if the
session ends (or goes idle for a day) with that same command (same hash) still failing. A failure followed by
a pass of it in the same session is a **fix candidate**: the paths edited in between. A piped or chained command
never counts as a pass, since its exit code can hide a failure.

A fix candidate becomes a known fix only when a commit touching those paths is on the main branch. Until then
it is shown to nobody.

A session without a task is its own unit of evidence. The loop spec's "2 different tasks" reads "2 different
tasks or sessions". Time lost is measured from the first failure to the pass, or to the last activity, capped
at 30 minutes per failure. No task or board is ever created to hold this.

### What a session gets back

- At start: at most 3 active lessons of this repository, under 1 KB in all.
- On a failure with a known fix: one note naming the paths that fixed it last time.
- Each is shown once per session, and the exposure is stored, so the loop spec's retirement rule (the failure
  returns in 3 units that were shown the lesson) applies.

A session may also write a finding with `thrust memory propose` without a task. It stays quarantined until the
paths it names land or the user approves it. Landing shows the code was accepted, not that the sentence is
true, so these stay marked as agent-written.

## Part 2: push to an integration branch

**Changes the loop spec:** "pushing is always the user's" becomes "pushing is the user's, except to the one
branch the user named".

### Approaches

| Approach | Trade-off |
|---|---|
| **Push each landed commit of `main` to the named branch (picked)** | Smallest change. The branch carries everything on local `main`, including the user's own unpushed commits |
| The loop lands on a local integration branch and leaves `main` alone | Keeps the user's work apart, but later work does not build on the loop's work until the user merges |
| One branch and pull request per task | Easy review, but dependent tasks give stacked pull requests |

### Behavior

- Granted by `thrust loop allow --push <remote>/<branch>` at a terminal, stored in
  `~/.thrust/autonomy.json`. No repository file can set it. The command says that local `main`, with the
  user's own commits, will be published there.
- Refused for `main`, `master` and the remote's default branch.
- After a merge queue landing, thrust pushes that commit. Shared-mode tasks and direct commits pass no thrust
  check and trigger nothing; they go along with the next queue landing.
- Never forced, never hooks. The existing push code forces and accepts only `thrust/` refs, so this is its own
  path. The existing `publish.remote` setting stays as it is.
- A landing held for approval is not pushed until approved.
- A rejected push (the remote moved) or a timeout never fails the task. `loop status` names it, and the next
  landing tries again. Thrust does not rebase or force to get through.
- Merge the branch into the remote's `main` with a merge commit; a squash makes later pull requests repeat
  old commits.
- The project rule "no network except push and show on a pushed board, and the installer" gains this case.

## Part 3: explorations

An **exploration** asks one question ("make the gate faster") with a fixed score, and tries several answers.

### Approaches

| Approach | Trade-off |
|---|---|
| **Own driver that reuses the runner's worker spawn, gate and limits (picked)** | New code, but nothing can reach `main` early |
| One board per variant, each with its own target branch | Less code, but the loop and the board screens assume one board at a time |
| Only extend studies and `tune` | Cannot change code, which is what was asked |

### Shape

```
start commit ──┬── variant A: step 1 (worse) → step 2 → step 3 (does what it said) → step 4 (best)
               ├── variant B: step 1 → step 2 → two missed expectations, stopped
               └── variant C: step 1 → same route as A, asked for another → step 2
                                  |
                     best step of the best variant
                                  |
                 confirm once on the untouched check ── no ──> nothing lands
                                  | yes
                             merge queue
```

The winner is filed as a one-task board marked as loop-made, holding the variant's branch, and lands through
the merge queue like any other; it waits while another board is open. If `main` moved since the start, the
queue's `verify` on the merged result is enough and the score is not run again.

- Defaults: 3 variants. A planner session writes 3 different ideas first, so they do not start as copies.
- Each step is one worker session that sees the variant's earlier steps and scores, then commits.
- Variants run side by side when memory and job limits allow, otherwise in turn.

### When a variant goes on

- Every variant gets 2 steps, whatever it scores.
- To get another, it names its next step and one thing code can check afterwards: the score passes a named
  value, or a named test that fails now passes.
- It stops after two missed expectations in a row, when it has nothing new to try, when its checks cannot run
  twice in a row, when the budget ends, or at 6 steps.
- A worse score alone never stops it. An easy expectation only costs budget: landing still needs a better
  result than the start.

### Routes: keeping variants apart

A **route** is one or two sentences saying what a variant is trying. Each variant claims its route in the
exploration's own records.

- No two variants of an exploration hold the same route. A next step that changes the route is a new claim.
- A planner session judges whether a claim repeats another. If so, the later or weaker variant is asked for a
  different one, and stops if it has none.
- A stopped variant's route stays recorded with its result, so nobody tries it again by accident.

This borrows the idea of a task lease and **none of its code**. A lease lets one session hold a task, and a
claim also refuses a task whose write scope overlaps running work, which would block variants that must edit
the same files. Board claims, leases and scopes stay exactly as they are.

### What variants tell each other

- Nothing during their first 2 steps, so they do not drift to the same idea.
- After that, each step is shown the others' routes, scores, dead ends and short notes. No code. Notes are
  untrusted text.
- No variant can stop another.
- Optionally one last variant sees everything and combines the best parts, under the same checks.

### Scoring

- The score is a command the user approved, with a direction (higher or lower is better) and a time limit.
- The goal lists the score's `files` (scripts, fixtures, data). Approval covers their hash. Before scoring,
  thrust restores them from the start commit in the variant's worktree, and they are protected paths.
- A variant must also pass the goal's approved `verify` command to win, in every mode.
- The winner is checked once with the **confirm** command (data the steps never saw). It lands only if it
  beats the start there, under the loop spec's rules for noisy measurements (at least 6 pairs, and a stricter
  interval each time the same question is confirmed again).
- A score that returns the same number every time needs one confirm run, not six.
- **The winner is held for the user** unless the approved goal says `"land": "auto"` and has a confirm
  command. A score cannot tell an improvement from an unwanted new feature, so this is the user's call per goal.
- A worker can read anything committed. Confirm data is unseen only if it lives outside the repository.
- Variants that tie: the smaller diff wins. A change that only deletes code and scores the same on a
  repeatable score also lands.

### Records

Every step is one row: exploration, variant, step, commit, score, tokens, minutes, and why it was kept or
dropped. Every variant, winner or not, is kept at `refs/thrust/attempts/<id>/<variant>` (the loop spec
describes this; it is not built yet). The exploration itself is one log entry with a prediction.

### In studies

A study may let a hypothesis have code variants: each launches from its own commit, and the run key includes
the commit. **Changes the loop spec:** one open run per study becomes one per variant, within the job and
GPU-hour limits, and the two-misses rule counts whole explorations, not steps. This runs agent-written code
on the cluster unattended, so it needs its own grant: `thrust loop allow --study <name> --code-variants`.

### When the loop uses variants

One attempt is the default, since 3 variants cost about 3 times as much. The loop starts an exploration only
for an approved goal with a score whose budget covers it, and only if:

- a single attempt missed its prediction, or the same failure came back after a fix, or
- a planner can name at least 2 materially different routes.

It does not explore a bug with a known cause, or work with no score.

### Finding runtime improvements

From measurements, not from an agent reading code and guessing:

| What the loop notices | What it does |
|---|---|
| A goal's score got worse after a landing, beyond normal noise | One fix attempt aimed at that landing, then variants if it misses |
| A goal's score is flat and nothing more urgent is waiting | An exploration, at most one per goal until a landing changes the goal's `paths` |
| A command or check with no goal takes much of the time (part 1 and gate steps record durations) | Suggests a goal with a score command, for the user to approve |

The score is measured on `main` after a landing that touches the goal's `paths`. That run counts against the
limits, and a noisy score needs repeated runs before "worse" is believed. Nothing is optimized that the user
has not named in a goal.

### Who starts one

- The user: `thrust explore start <goal>`, in any mode, for an approved goal (part 4's file). `approval:
  manual` still holds the landing whatever the goal says.
- The loop: in `full` mode only, for a goal the user approved, within the daily limits.

`thrust explore ls|show|stop` reads and ends them; `thrust loop status` lists the running ones with spend.

**Changes the loop spec:** it ruled out evolutionary search over thrust's source. An exploration in thrust's
own repository is a small, bounded form of it. Protected paths still apply.

## Part 4: goals and suggestions

### Approaches

| Approach | Trade-off |
|---|---|
| **A goals file the user approves (picked)** | The user says what matters once; ideas stay on topic |
| The model invents features from the repository alone | No setup, but many ideas nobody wanted |
| Goals typed only at the command line | Safe, but nothing runs unless the user is there |

### Goals

`.thrust/goals.json`, approved with `thrust loop allow --goal <name>`; the approval ends when the entry or
its score files change (as for studies). The file is a protected path.

| Field | Meaning |
|---|---|
| `name`, `want` | What should get better, in a sentence |
| `paths` | What may be edited |
| `verify` | The checks a winner must pass |
| `files` | What the score and confirm commands read |
| `land` | `hold` (default) or `auto` |
| `score` | Optional: command, direction, time limit |
| `confirm` | Optional: the untouched check |
| `variants`, `steps`, `tokens` | Budget of one exploration (`steps` is the most one variant may take) |

### Suggestions

- When no cause is waiting, the loop may ask a planner for ideas serving a goal: at most 3 open suggestions
  per repository, each saying what, why, what it would cost and how one would know it worked.
- They are ordinary proposals. Dismissed ones are remembered and not suggested again. New ones wait until old
  ones are judged.
- In `full` mode the loop may build a prototype of a suggestion on its own branch. **A new feature never
  lands without the user's yes**, because no score can say it was wanted.
- A goal with a score may be explored and landed as in part 3. What started as a suggestion is always held.
- Order of spending: causes first, then approved TODO items, then approved explorations, then suggestions,
  which get at most a fifth of the daily tokens.

### TODO items

A TODO is done once; a goal is a standing direction. So the list stays its own file (`TODO.md`, or the path in
`loop.todo`), one `##` heading per item.

- The loop picks up only items approved with `thrust loop allow --todo "<title>"`. Approval covers the item's
  exact text, so an agent cannot add or reword work for itself.
- An item starts when no other board is open. A study running on the cluster does not block it.
- In `manual` and `bounded` it is filed as a proposal. In `full` it is planned and run within the daily
  limits, and a new feature still waits for the user's yes before landing.
- An item that still needs a design is not approved. The loop never brainstorms one unattended.

## Taken from autoresearch, and not

Taken: a fixed scorer the agent cannot edit, a log of every attempt including discarded ones, simpler wins
ties, a time limit per attempt, and goals written by the person. Not taken: keeping a change only when it
improves at once (part 3 allows a step back), running forever, and judging by a single noisy run.

## Testing

- Table tests for the new pure rules: when a failure counts, when a variant stops, who wins, what may push.
- Hook tests: no database, no recording; arguments and environment never stored; `learn: off`.
- A push test against a local bare repository: fast-forward, rejected, refused branch names.
- An exploration test with fake workers and a fake score, including a variant that edits the score file and
  one that gets worse and then wins.
- A crash between steps resumes from the recorded steps.
- No test contacts a remote host or the cluster.

## Order of work

1. Sessions feed the loop (part 1). Useful alone, in `manual` mode.
2. Integration branch (part 2). Small.
3. The goals file and its approval, and explorations the user starts (part 3).
4. TODO items and suggestions (part 4).
5. Code variants in studies.

Unattended use of 3 to 5 needs `full` mode, which still needs its limits and 10 judged proposals.

## Calls made by the author, not the user

- The integration branch is a new branch on the remote, fed from local `main`.
- Recording is on by default, stores no arguments or output, and counts a failure only if left unfixed.
- 3 lessons at start, 30-minute cap on time lost.
- 3 variants; 2 guaranteed steps, at most 6.
- Routes are compared by a model, and variants first hear of each other after step 2.
- When the loop explores instead of trying once, and how it spots runtime regressions.
- A winner waits for the user unless the goal allows landing by itself.
- Only merge queue landings push.
- A new feature never lands by itself; suggestions are capped at 3 and a fifth of the tokens.
- Code variants on the cluster need a separate grant.
- The order of work.

## Left to the builder

Table and column names, migration numbers, how session failures are stored beside task failures, command
output, and which hooks the Codex plugin has for the same facts.
