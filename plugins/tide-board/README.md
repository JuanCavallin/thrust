# Tide Board

A local task board for Claude Code sessions. Plan work as tasks with acceptance criteria, let
sessions and subagents claim them, and mark a task done only after its verify command passes.
Hooks record evidence (commands run, exit codes, subagent starts and stops) and gate edits to the
claimed task's write scope, so progress comes from what happened, not from what an agent says.
No server and no resident process: tasks live in a local SQLite file and every worktree of a
repository shares one board.

This plugin is text only. Its hooks call the `tide` binary, which you install once.

## Install

1. Install the binary: `install.sh` (macOS, Linux) or `install.ps1` (Windows) from the
   releases, or `cargo install tide-board`. Check with `tide --version`.
2. Install the plugin:

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install tide-board@tide-board
```

The optional `tide-board-ui` mod from the same marketplace draws `/board` without spending tokens.

## Use

- `/tide-board:board`: show, plan, edit, run or work the board for this repository
  (`show`, `add`, `update`, `rm`, `replan`, `new`, `plan`, `run`, `work`).
- `/tide-board:claim`: claim a ready task, optionally by id.
- `/tide-board:inbox`: read messages left for this session.

The `board` and `board-worker` skills teach Claude the plan format and the claim, note, done and
verify loop, and on worktree-mode boards the `task start`, `task done` and merge-queue loop
(`tide merge run | status | approve | reject`). `tide run` works a worktree-mode board with
headless `claude` sessions on your own plan (never an API key); see the repository README.

In a `tide run` session (`TIDE_HEADLESS=1`) the plugin's hooks exit at once: the runner
installs the same hooks itself.

## How the hooks find `tide`

Every hook runs `sh "${CLAUDE_PLUGIN_ROOT}/hooks/run.sh" <Event>`. Claude Code runs a hook
command through `sh -c` on macOS and Linux and through Git Bash on Windows (PowerShell only when
Git Bash is not installed, in which case these hooks do not run; install Git for Windows). The
shim looks for the binary in this order:

1. `$TIDE_BIN`;
2. the plugin's `binaryPath` option. Claude Code exports each `userConfig` value to hook
   processes as `CLAUDE_PLUGIN_OPTION_<KEY>` with the key uppercased, so this is
   `$CLAUDE_PLUGIN_OPTION_BINARYPATH`. Set it with `/config` or
   `claude plugin configure tide-board`;
3. `tide` on `PATH`.

If no binary is found, or its `tide --version` is outside the range in `hooks/required-version`,
every hook exits 0 without output except SessionStart, which adds one line to the session's
context with the install or upgrade hint. A missing binary never blocks a session. The version
is checked at each SessionStart and cached in `~/.tide/version-check` (`$TIDE_HOME` overrides
`~/.tide`); other events reuse the cache unless the binary changed since.

## Data and privacy

The board is stored in `~/.tide/board.sqlite` (override with `TIDE_BOARD_DB`). Hooks never
create it and make no network requests; only `board push` and `board show` on a pushed board
contact the server you choose. See [docs/PRIVACY.md](../../docs/PRIVACY.md).

## Source

The skills' plan-format block is copied from `docs/plan-format.md` by `cargo xtask sync-skills`;
CI fails when the copy differs. License: MIT.
