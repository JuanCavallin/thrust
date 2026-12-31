# One continuous, unattended board

Date: 2026-12-29. Status: approved by the user on 2026-12-29 ("Implement everything e2e"), with the
planning scope in section 6 changed as they asked.

## Why

The first browser board run (`browser-b1`, 10 h 18 min) used 43 boards. When nothing on a board could start, the
study script cancelled it and had a new planner start over from the request and the merged code.

| Seen in the run | Consequence |
|---|---|
| 24 worker proposals left open, none accepted | One was "Land one JavaScript engine on main" |
| 5 merges held for size, 2 for weakened tests | Three JavaScript engines written, none merged |
| 53 of 77 messages were scope requests, all addressed to nobody in particular | Finished work stuck on one line in another file |
| 23 worktree folder clashes | 20 of the 43 boards had one, including all 12 that never started a worker |
| 19 of 20 scaffolds failed, 14 with "signature has a body" | Hardly any shared interfaces landed up front |
| 0.86 workers running on average | None at all for 45% of the time |

The planner was called only between boards, so it never answered anything that happened during one.

## Goals

1. One board lasts for the whole run. Tasks are added at its leaves until the request is met or time runs out.
2. Nothing in an unattended run waits for a person.
3. The planner works these problems out from the board's state, not from hints in its prompt.
4. What a worker discovers about other work is never lost.

## Non-goals and anti-goals

- No change for boards that don't ask for it: they still wait for the user.
- No browser-specific advice, and no list of past mistakes, in any prompt. The request stays the same as run 1's.
- Builds, tests and the test-weakening detector stay as they are. Only what happens after a hold changes.
- The RSI loop's permission and limits don't change, and its own work still waits for the user.
- A board that grows without converging is a failure, even if it stays busy.

## Approaches

- **A. Keep many boards and hand over better notes.** Smallest change, but every restart still drops live state and
  stops all workers.
- **B. One board where workers add tasks directly.** Fast, but parallel workers can add the same task twice, claim the
  same files or create cycles.
- **C. One board where workers propose and a planner decides (chosen).** Clear, safe proposals go in without a planner
  call. It costs some planner calls, and one component has to be reliable.

## Design

### 1. An `unattended` run

A person turns it on with an option when starting a run. `.thrust/settings.json` refuses it, as it refuses `full`
today, because any session can edit that file. It is separate from `full`, which stays reserved for the RSI loop.
Everything below applies only to such a run, except section 8. The study script passes the option for its own board.

In an unattended run the planner also answers what would otherwise wait for a person: one-way decisions and
re-evaluation escalations. Each answer is recorded with its reason. This is acceptable because the study repository is
a private throwaway copy: an unattended run refuses to start if publishing is on, and never pushes or deploys.

### 2. The planner wakes during the run

The runner starts one short planner session when something needs a decision. It gets the request, the merged code to
read, and the board's facts: tasks, blocks, proposals, findings, held work, unmerged branches and recent merges. It
replies with board edits. These go through the existing edit path, so plan, scope and cycle checks still apply.

| Wakes when | It can |
|---|---|
| A proposal or finding isn't clear-cut | accept, change, merge with another, or dismiss it with a reason |
| A task blocks | widen its scope, add the missing task first, split it, or drop it |
| A review fails twice | split the work or choose another approach, starting from the existing branch |
| The goal reviewer reports open goals (section 6) | plan every open goal that can now be planned well |

- One planner session at a time. Events that arrive together are handled together.
- Workers keep running meanwhile. If the planner fails, it is retried; the board doesn't stop.
- Before planning new work, it must decide what happens to each unmerged branch: finish, split or drop.
- Board text is untrusted: it is shown as data and can't change the planner's rules.

### 3. Tasks added at the leaves

A proposal is accepted without a planner call only if all of these hold:

- it adds a task, and passes the normal plan checks;
- it depends on existing tasks, and no existing task has to change;
- its files overlap no unfinished task, unless it depends on that task;
- the duplicate check finds nothing similar.

Everything else goes to the planner. There is one exception to "no existing task has to change": a blocking finding
(section 4) makes its reporter's task wait for it, if that creates no cycle. The pieces of a large task go on the same board, not a child board.

### 4. What a worker does with a discovery

**The board keeps the record; a message only delivers it.** Messages alone don't work: a session that has ended, or
hasn't started, never reads them. Adding a review step for everything would be slow for small fixes. So the worker
reports a finding once, with the problem, the files, the evidence and, if it has one, a patch. The board routes it:

| The files belong to | What happens |
|---|---|
| The worker's own task | It fixes the problem itself. No finding needed. |
| A running task | It is attached to that task and sent to its worker, who must take it or decline it with a reason before finishing. |
| A task that hasn't started | It is attached to that task, so its worker sees it at the start. |
| Finished work, or nobody | It becomes a leaf task. With a patch, that task is only "review, test and merge this patch". |

- A finding goes to the planner instead when its files have several owners, or it conflicts with the request.
- A patch is never applied to someone else's worktree. It goes through the same merge gate as other work.
- If a running task ends without answering a finding, the finding becomes a leaf task.
- Small patch reviews that touch the same files are grouped into one task.
- A finding that blocks its reporter goes to the front, and the reporter's task waits for it.
- Similar findings are joined, and each reporter is kept as evidence.

### 5. Held work gets a reviewer, not a wait

**Held because of its content** (size, weakened tests, an unfinished tip, reverted landed work, a new dependency
source): a fresh read-only session that didn't write the code gets the diff, the task's criteria and the reason for the
hold. It answers with one of:

- **merge:** that one hold is cleared for that exact change. Other holds still apply, and the normal gate must pass.
  If `main` moves, the clearance survives only if the rebased change is identical; otherwise it is reviewed again.
- **fix:** a fix task continues on the same branch, with the reviewer's reasons.

A new dependency source can be cleared only if it is the public crates.io registry. Any other source is always a fix.

**Held for a mechanical reason** (failed rebase, environment failure, missing target): retried twice, then the planner
gets it. If `main` itself fails its checks, repairing it becomes the first task and other merges wait for it. If
nothing can continue, the run stops with the reason recorded.

After two failed reviews, the planner decides. A diff too large for one review is read in parts by file group, and
every part must pass. Each automatic release is recorded with its reason, so the user can audit it later.

**Protected files.** This needs edits in files on the protected list: the merge code (`service/merge/`), proposals,
decisions, the board's state, settings and autonomy. It also needs small edits to roles, the command line, and the
list of failure causes that the RSI import feeds. That list limits the RSI loop's own work, and the loop still can't
touch them. Approving this design approves those edits, for unattended runs only. `weaken.rs`, the reward files and the
evaluation files are not touched.

### 6. Goals, planning scope and when the board ends

**The goal list.** Before adding tasks, the planner turns the request into a list of goals, stored with the board.

- Each goal quotes the part of the request it comes from, and says how to see that it works.
- The goal reviewer compares the list with the request each time it runs, and adds what was missed.
- Goals can be added or split later, but never deleted or weakened. Only goals that come from the request are allowed.
- They are called request goals and kept in the board's database, not in the RSI loop's `.thrust/goals.json`. That file
  is the person's own list, approved by its hash: each update by the run would void the approval and need a merge, and
  workers could edit their own goals.

**How much to plan at once.** There is no fixed wave size. The planner plans every goal it can plan well now, which may
be all of them.

- A goal is planned now if its tasks can name their files, their interfaces and a check that proves them, using merged
  code or interfaces that this same plan defines. The plan checks must pass for them.
- A goal that depends on something not yet known stays on the list, with what it is waiting for.
- Among the goals it can plan, order follows what unblocks the most, then importance in the request.

**The goal reviewer.** A fresh read-only session that wrote none of the code. It runs after
tasks finish: when work has finished since its last look, no task is ready, and free memory allows another worker. One
slow task therefore doesn't leave the others idle. It runs at most every 10 minutes, or at once if nothing is left to do.
Then the planner plans again, tasks finish, and it repeats.

- It checks the goals whose work merged since its last look, by reading merged `main` and the results of its checks.
- A goal is crossed out only with evidence: the commit, and a check that ran and shows it working. "The task is done" is
  not evidence, and neither is a stub.
- A partly met goal stays open, with what is missing. A crossed-out goal that stops working is opened again.
- It gives the open goals and gaps to the planner, which plans the next goals it can. The reviewer never adds tasks itself.
- A goal that fails 3 times is parked while others continue, and tried again another way later. It is never crossed out.

**The end.** When every goal is crossed out, the reviewer rechecks the whole list against the request and `main`. This
happens before the board is marked done, because a done board takes no more tasks.

- Gaps become new goals, and planning continues.
- With no gaps, the board closes, unless the script's minimum time hasn't passed. Then it looks for deeper gaps: edge
  cases, failure handling and speed in what the request already asks for.
- For the last 30 minutes no new task starts. Running work, reviews and merges finish, and whatever is still unmerged
  at the end is recorded with its reason.
- The time limit always ends the run. Agents are never told the minimum or maximum time. The final report lists every
  goal as met, partly met, parked or not started.

### 7. Limits

Starting values, to be tuned in the trial:

- at most 60 unfinished tasks; past that, only blocking findings are added. Others are kept as "deferred", which
  counts as decided, and are looked at again when there is room;
- at most 3 attempts at the same problem, then it needs a different approach or is dropped with a reason;
- no merge for 90 minutes while workers run: the planner must re-plan the blocked part.

Planner, reviewer and goal reviewer sessions count towards the run's cost and memory, like workers.

### 8. Faults fixed for every board

- **Folder clash:** a task's worktree folder includes its board's ID. Old folders are left alone.
- **Stub signatures:** structs and enums with fields are accepted. Function bodies are still refused.

### 9. The study script

- It starts one board and one run, and no longer cancels and replans.
- The planning advice it adds today is removed. Rules every worker needs move into Thrust.
- Unchanged from the first board run: the model, routing, the run's length, the number of workers and the memory reserve.

### 10. Watching the run

A separate window checks the board every minute and records an alert for: a run that ends early, a folder clash, a hold
without a reviewer, a proposal or finding undecided for 15 minutes, a failed scaffold, no merge for 45 minutes, or
under one worker on average for 30 minutes. The run is stopped only for a mechanical fault, never for weak code, and
every stop is reported with the results.

### 11. What reaches the RSI loop

Repeated review failures, blocks, folder clashes, failed scaffolds and dismissed findings are recorded on the board with
their reasons, attempts, cost and what fixed them. When the run has ended, they are imported into the loop's database.

- The loop never runs, and Thrust never changes, during a study run.
- A cause becomes a proposal if it hit at least two tasks or is clearly mechanical. Otherwise it is only evidence.
- Fixes go into Thrust's code or planning rules with a test that reproduces the failure, never as hints in a prompt.

## How we'll know it works

Tests for each rule above, then a trial of about an hour on a small project that deliberately causes a folder clash (with a
folder left over from another board), an oversized change, a red `main`, a missing scope, a duplicate proposal, and a finding for each row in section 4. It passes if:

- one board is used from start to finish and nothing waits for a person;
- every proposal, finding and hold is decided;
- one goal can't be planned until others finish, and it is planned later without a person;
- a goal whose task is done but whose code is a stub is not crossed out;
- no finished work is left unmerged without a recorded reason.

Only then does the second browser run start, from zero, in a new folder.

**Limit of the evidence:** these changes come from watching the browser project, so a better score there doesn't show
that the planner is better in general. Both board runs are reported, and a different project is the fairer later test.

## Build order

1. Folder clash and stub signatures.
2. `unattended`, and reviewers for held work.
3. The planner waking during a run, and leaf tasks.
4. The goal list, the goal reviewer and repeated planning.
5. Findings.
6. The study script, the watch and the trial.
7. The import into the RSI loop.

## Left to the implementation plan

Command names, stored fields, the exact planner reply format, and how much of the existing scope grants, re-evaluation,
checkups and shadow reviewer can be reused.
