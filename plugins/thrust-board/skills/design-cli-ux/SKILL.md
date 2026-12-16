---
name: design-cli-ux
description: Use before designing or changing a command-line interface (new commands, subcommands, flags, output or exit codes), when planning such work for the Thrust board or starting it as a worker. Covers commands and flags, exit codes, --json output, help text, errors on stderr and Windows behavior, then turns the design into board tasks with EARS criteria and an ADR.
---

# Design: CLI UX

Load this before you fix how a command is called or what it prints. The output is the command shape (usage, flags, output, exit codes), board tasks with runnable criteria, and an ADR for the choice that is hardest to undo. Scripts depend on a CLI's flags, exit codes and `--json`: those are a contract.

Reuse the repo's argument parser, command layout, output helpers and error type. Match the existing commands' naming and flag style.

## Checklist

1. **Commands and flags.** Write the usage line for each command: `tool noun verb <required> [--flag <value>]`. Verbs consistent with the existing commands; long flags spelled out, short flags only for the common ones; no positional arguments whose order is easy to confuse. Defaults stated.
2. **Exit codes.** 0 success, 1 a failure the user can fix (bad input, check failed), 2 usage error. Name any other code and what it means. A check command exits non-zero when the check fails, so scripts can rely on it.
3. **Output.** Human output on stdout, short, stable order. `--json` on every command that prints data: one JSON value, documented fields, no extra text on stdout; new fields may be added, existing ones never change meaning.
4. **Errors.** Every error and warning goes to stderr, says what failed and what to do next, and names the input at fault. No stack traces for user errors. Untrusted text in output is escaped or quoted.
5. **Help text.** `--help` on every command with the usage line, each flag in one line and one example. Help is tested, so it cannot drift from the parser.
6. **Safety.** Destructive commands ask for confirmation or take `--yes`, offer a dry run or preview, and say what they changed. Non-interactive runs (no TTY, CI) never prompt.
7. **Windows.** Paths with spaces and backslashes, CRLF input accepted, LF written, no shell used to run user text, colors only on a terminal that supports them, and process trees cleaned up on Ctrl-C.
8. **Tests.** Run the real binary: each command's output, `--json` shape, exit codes for success, failure and usage errors, and stderr for errors.

## Into board tasks

- **Contract first.** A first-wave task writes the command and flag definitions and the `--json` shapes and lists them in `interfaces.produces`. Tasks that implement or call the commands copy them verbatim and depend on it.
- **Disjoint scopes.** One task per command or command group, each with its own module and test file. The shared parser or command table belongs to the contract task.
- **Criteria with test commands.** Each exit code, the `--json` shape and each error path is a criterion whose `test` is a command that runs the binary and checks stdout, stderr and the exit status.
- **One new flag stays one task.**

## Decide or raise

Decide yourself and record `task note <id> "ADR: <what> | why: <why> | cost if wrong: <cost>"` for choices scripts cannot see: wording of human output, help examples, internal module layout.

Raise with `thrust decision raise --reversible no` for what scripts depend on once released: renaming or removing a command or flag, changing an exit code, changing or removing a `--json` field, changing a default that alters behavior. Give options and a default; a one-way flag blocks only your task.

## Template: EARS criteria

Copy and fill one line per behavior; each becomes a task criterion with a `test` command.

    WHEN the command succeeds THE SYSTEM SHALL exit 0 and print the result on stdout.
    WHEN an argument is missing or unknown THE SYSTEM SHALL exit 2 and print the usage line on stderr.
    WHEN the command runs with --json THE SYSTEM SHALL print exactly one JSON value on stdout and nothing else.
    WHEN the operation fails THE SYSTEM SHALL exit 1 and print what failed and what to do on stderr.
    WHEN a path argument contains spaces on Windows THE SYSTEM SHALL handle it like any other path.
    WHEN a destructive command runs without --yes and no terminal THE SYSTEM SHALL change nothing and say how to confirm.

## Template: ADR

    ADR: <title of the CLI decision>
    Status: proposed | accepted
    Context: who runs the command (people, scripts, CI), what must stay compatible, the constraint that forces a choice.
    Options: A (trade-off), B (trade-off), C (trade-off).
    Decision: the option chosen, in one sentence.
    Consequences: what scripts must change, what becomes breaking, the deprecation path.
    Checks: the criteria (by id) that prove the command behaves.
