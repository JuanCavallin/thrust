# One home per fact: docs, live state and change notices

Date: 2026-12-24. Status: approved for building. The doc cleanup is not started.

## Intent

Docs drift: a roadmap exists on one branch only, and two worktrees hold their own copy of one design.
Every fact gets one home, and a running agent hears about a change only when it affects its task.

## Approaches

| Way | Gives | Loses |
|---|---|---|
| **Split by kind (chosen by the user)** | The same live status everywhere; designs stay reviewed | Live status needs a command to read |
| All in git | Simple, reviewable | Worktrees drift until merged |
| All in the database | Same everywhere on one computer | No review, no history, invisible elsewhere |

## Where each fact lives

| Information | Home |
|---|---|
| How thrust works now, and why | Docs in git, read from `main` |
| A design being built | One file in git, changed on the branch that builds it |
| Goals and approved TODO items (loop reach, parts 3 and 4) | Files in git, read from `main`; approval in `~/.thrust` |
| What is running, done, failed or learned | The database, shared by all worktrees |
| Indexes and status pages | Generated, never edited by hand |

A doc change lands with the code it describes, through the merge queue. Agents report progress to the
database, not to shared status files.

## Change notices

When the merge queue lands a task, each other task that is `running` in the same repository is checked
against the paths that landing changed. Its claimant gets one board message if either holds:

- a changed path is inside the task's write scope, or
- the task's own text (title, acceptance or plan) names a changed file under `docs/`.

The message is one line: the landed task's key and short commit, then at most 5 of the affected paths and
a count of the rest. It is delivered by the existing channel, after the worker's next tool call. Code decides; no model is
called. A task with nothing relevant gets nothing, so an unchanged board costs no tokens.

A failed notice is dropped. It never changes or delays a landing.

Paths come from a diff, so they are untrusted: the message is shown like any board message, inside
`<untrusted-board-content>`.

Limits: an idle session hears nothing until it acts. A session without a claimed board task gets no
notice. A commit made on `main` outside the merge queue sends none; the queue's gate still checks work
against current `main`.

## Watching live

`thrust ui snapshot` lists the board's last 5 notices, and `thrust ui watch` shows them under
"Changes on main".

## Docs check

`cargo xtask docs` fails when a relative link in `docs/**/*.md` points at nothing inside the repository, a file in
`docs/superpowers/specs/` has no `Status:` line near its top, or `docs/superpowers/INDEX.md` differs from
what the specs and plans give. `cargo xtask docs --write` writes the index (one line per file: title and
status). `cargo xtask ci` runs the check.

## Not in this change

- Merging finished designs into current docs and archiving old plans. It waits until the open branches are
  merged, because moving files now would conflict.
- Reading goals from `main`: the goals file does not exist yet.
- Notices for sessions without a task: needs the session log of loop reach, part 1.

## Testing

Unit tests for which tasks are told and what the line says; a merge-queue test with two running tasks, one
affected; tests for the three docs-check failures.
