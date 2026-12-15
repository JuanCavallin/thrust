# Live smoke

A real-session proof of the headless runner. It spends plan usage, so the owner approves each
run. It is never part of CI.

## Procedure

1. Make a scratch git repo with a 3-task worktree-mode board. Task A changes an interface. Task
   B's tests assume the old interface (the deliberate cross-task break). Task C is independent.
2. Run `thrust run --workers 2 --turn-cap 30`.
3. Expect:
   - A lands.
   - B's gate goes red, a fix task is created, and B then lands.
   - `thrust db check` reports no errors.
   - No API billing: `apiKeySource` is `none` in the session logs.
4. Record the date, `thrust --version`, the task outcomes and the log excerpts below.

## Results

Not yet run (owner-approved run pending).
