---
name: design-adr
description: Use before an architecture decision that is not UI, API, data or CLI specific (a library or framework choice, a process or service boundary, concurrency, caching, a build or deploy change, a security model), or to write any decision down as an ADR, when planning for the Thrust board or working a task. Covers context, options with trade-offs, decision and consequences, then turns it into board tasks with EARS criteria and an ADR.
---

# Design: ADR

Load this when a choice shapes more than the file in front of you and none of the other design skills fits (`design-ui`, `design-api-contract`, `design-data-model`, `design-cli-ux`). The output is an Architecture Decision Record, board tasks with runnable criteria, and the criteria that prove the decision holds.

Most choices do not need an ADR. Write one when the decision is expensive to reverse, crosses tasks or owners, or a later reader will ask "why was it done this way".

## Checklist

1. **Context.** The problem in two or three sentences: what forces a decision now, the constraints (performance target, platform, budget, existing code, rules in the repo's CLAUDE.md), and what is out of scope.
2. **Options.** Two to four real options, always including the simplest one and "keep what we have". For each: how it works in one line, what it costs (time, dependencies, binary size, complexity), what it risks, and what it rules out later.
3. **Evidence.** What you checked rather than assumed: a measurement, a spike, the code that already does it, the docs of the library. Name it, so the reader can repeat it.
4. **Decision.** One sentence: the option chosen and the main reason. Say what would make you revisit it (a load level, a new platform, a dependency's end of life).
5. **Consequences.** What gets easier, what gets harder, what follow-up work it creates, and how to undo it if wrong. Include the cost if wrong.
6. **Checks.** The tests or measurements that show the decision is working: a benchmark threshold, an integration test, a size check. A decision with no check is a guess.

## Into board tasks

- **Decision first.** When the decision shapes a shared contract, a first-wave task records it and writes the contract (`interfaces.produces`); the tasks that follow it consume that contract verbatim and depend on it.
- **Spike when unsure.** If the evidence is missing, plan a small time-boxed spike task whose criterion is a measurement, and make the real work depend on it.
- **Disjoint scopes.** Split the follow-up work by module, each with its own files. A cross-cutting change (build config, shared dependency) belongs to one task.
- **Criteria with test commands.** Each check above becomes a criterion whose `test` is a command: a benchmark with a threshold, an integration test, a size or lint check.

## Decide or raise

Decide yourself when the choice is reversible and local to your task, and record it as a task note: `task note <id> "ADR: <what> | why: <why> | cost if wrong: <cost>"`.

Raise with `thrust decision raise --task <id> --question <q> --option <a> --option <b> --default <a>` when the choice crosses tasks or is open in the plan; with `--reversible no` when it is one-way: a new dependency, a public contract, a schema or migration, a security or trust boundary, a platform dropped. Code decides: a default becomes an `ADR (proposed)` note and you proceed; a one-way flag goes to the planner and blocks only your task. Planners put plan-time choices in the plan's `decisions` with options and a default.

## Template: EARS criteria

Copy and fill one line per check; each becomes a task criterion with a `test` command.

    WHEN the cache holds an entry older than its time to live THE SYSTEM SHALL fetch a fresh value before answering.
    WHEN the service receives 100 requests per second THE SYSTEM SHALL answer 95 percent of them within 50 ms.
    WHEN the new dependency is added THE SYSTEM SHALL keep the release binary under its size limit.
    WHILE the worker pool is full THE SYSTEM SHALL queue new jobs and never drop one.
    IF the chosen library is unavailable on a supported platform THEN THE SYSTEM SHALL fail the build with a clear message.

## Template: ADR

    ADR <number>: <title of the decision>
    Status: proposed | accepted | superseded by <number>
    Date: <yyyy-mm-dd>
    Context: the problem, what forces a decision now, the constraints.
    Options:
      A: how it works; cost; risk; what it rules out.
      B: how it works; cost; risk; what it rules out.
    Evidence: what was measured or checked, and how to repeat it.
    Decision: the option chosen and the main reason; what would make us revisit it.
    Consequences: easier, harder, follow-up work, how to undo it, cost if wrong.
    Checks: the criteria (by id) that prove the decision holds.
