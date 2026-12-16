# Thrust Board

A local task board for Claude Code sessions. Plan work as tasks with acceptance criteria, let
sessions and subagents claim them, and mark a task done only after its verify command passes.
Hooks record evidence (commands run, exit codes, subagent starts and stops) and gate edits to the
claimed task's write scope, so progress comes from what happened, not from what an agent says.
No server and no resident process: tasks live in a local SQLite file and every worktree of a
repository shares one board.

This plugin is text only. Its hooks call the `thrust` binary, which you install once.

## Install

1. Install the binary: `install.sh` (macOS, Linux) or `install.ps1` (Windows) from the
   releases, or `cargo install thrust-board`. Check with `thrust --version`.
2. Install the plugin:

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install thrust-board@thrust-board
```

The optional `thrust-board-ui` mod from the same marketplace draws `/board` without spending tokens.

## Use

- `/thrust-board:board`: show, plan, edit, run or work the board for this repository
  (`show`, `add`, `update`, `rm`, `replan`, `new`, `plan`, `run`, `work`).
- `/thrust-board:plan`: plan work as a checked plan and put it on the right board (an existing
  related board before a new one), or as one task when a board would not be faster.
- `/thrust-board:claim`: claim a ready task, optionally by id.
- `/thrust-board:inbox`: read messages left for this session.

## Skills

- `board`: the router for any large request or board question (show, plan, edit, run, work).
- `board-worker`: the worker loop for one task: scope, notes, done and verify.
- `plan`: the plan format and the planning loop, from brief to `plan apply`.
- `setup`: set thrust up in a repo: a skippable three-question intake, the `thrust setup`
  report, plugin installs the person confirms one by one, then `thrust setup --write`.
- `design-ui`: screens, states, accessibility and UI tests before building an interface.
- `design-api-contract`: endpoints, schemas, errors and versioning before an API changes.
- `design-data-model`: entities, constraints, migrations and indexes before a schema changes.
- `design-cli-ux`: commands, flags, exit codes and `--json` before a CLI changes.
- `design-adr`: any other architecture decision (a library, a boundary, caching, security),
  written down as an ADR with EARS criteria.

`thrust setup [--json] [--write]` reports the repo's stack, verify command and recommended
plugins and writes `.thrust/settings.json` (it never installs a plugin itself); `thrust skill
lint <path>...` checks a skill's frontmatter, size and quoting of repo text. See
[docs/setup.md](../../docs/setup.md).

The `plan` skill teaches the plan format and the planning loop: `thrust plan prompt` (the brief:
triage, rules, architecture map, related work, intake questions), `plan repair --write`, `plan
check`, `plan lint`, `plan route` (one session against a board of N workers, with optimizer
suggestions) and `plan apply` (preview, then `--yes`). `thrust map arch` prints the cached
architecture map. `thrust decision raise | answer | ls` records open choices: code decides whether
to proceed with the default (an ADR note), flag the planner or ask. `thrust plan subplan` expands
a deferred task into a child board, and `thrust plan reeval` re-evaluates a board after a task
lands, fails, blocks or stalls. The same commands are MCP tools (`map_arch`, `plan_prompt`,
`plan_lint`, `plan_repair`, `plan_route`, `plan_apply`, `plan_reeval`, `plan_subplan`,
`decision_raise`, `decision_answer`, `decision_ls`) in `thrust mcp`.

The `board` and `board-worker` skills teach Claude the claim, note, done and verify loop, and on worktree-mode boards the `task start`, `task done` and merge-queue loop
(`thrust merge run | status | approve | reject`). `thrust run` works a worktree-mode board with
headless `claude` sessions on your own plan (never an API key); see the repository README.
`--workers auto[:max]` sizes concurrency from free memory, CPUs and ready tasks, and
`--reserve <size>` (default 2G) keeps memory free: below it no session starts, and when memory
gets critically low the newest session is stopped and its task requeued. Free memory with
`thrust board pause`, never by killing `thrust run`. `thrust task block <id> <reason> --until
needs:<prog>|mem:<size>|file:<path>|after:<time>` blocks a task until that condition holds; the
runner and `board show` release it.

In a `thrust run` session (`THRUST_HEADLESS=1`) the plugin's hooks exit at once: the runner
installs the same hooks itself.

## How the hooks find `thrust`

Every hook runs `sh "${CLAUDE_PLUGIN_ROOT}/hooks/run.sh" <Event>`. Claude Code runs a hook
command through `sh -c` on macOS and Linux and through Git Bash on Windows (PowerShell only when
Git Bash is not installed, in which case these hooks do not run; install Git for Windows). The
shim looks for the binary in this order:

1. `$THRUST_BIN`;
2. the plugin's `binaryPath` option. Claude Code exports each `userConfig` value to hook
   processes as `CLAUDE_PLUGIN_OPTION_<KEY>` with the key uppercased, so this is
   `$CLAUDE_PLUGIN_OPTION_BINARYPATH`. Set it with `/config` or
   `claude plugin configure thrust-board`;
3. `thrust` on `PATH`.

If no binary is found, or its `thrust --version` is outside the range in `hooks/required-version`,
every hook exits 0 without output except SessionStart, which adds one line to the session's
context with the install or upgrade hint. A missing binary never blocks a session. The version
is checked at each SessionStart and cached in `~/.thrust/version-check` (`$THRUST_HOME` overrides
`~/.thrust`); other events reuse the cache unless the binary changed since.

## Data and privacy

The board is stored in `~/.thrust/board.sqlite` (override with `THRUST_BOARD_DB`). Hooks never
create it and make no network requests; only `board push` and `board show` on a pushed board
contact the server you choose. See [docs/PRIVACY.md](../../docs/PRIVACY.md).

## Source

The plan skill's plan-format block is copied from `docs/plan-format.md` by `cargo xtask sync-skills`;
CI fails when the copy differs. License: MIT.
