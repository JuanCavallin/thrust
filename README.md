# thrust-board

A lean Rust binary, `thrust`, plus Claude Code and Codex CLI plugins: a task board, a scope gate, a zero-token
board UI, a worktree merge queue and a headless runner. Work in progress.

Design: [docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md](docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md).
Plan: [docs/superpowers/plans/2026-12-14-thrust-board-rust.md](docs/superpowers/plans/2026-12-14-thrust-board-rust.md).

## Install

Each release publishes archives for Linux (musl), macOS and Windows on x86_64 and aarch64, a
`SHA256SUMS` file, and installers pinned to that release. The installers verify the archive's
SHA-256 against `SHA256SUMS` and install nothing on a mismatch.

```sh
# Linux / macOS: installs to ~/.local/bin
curl -fsSL -o install.sh https://github.com/JuanCavallin/thrust/releases/latest/download/install.sh
sh install.sh
```

```powershell
# Windows: installs to %LOCALAPPDATA%\thrust\bin
Invoke-WebRequest https://github.com/JuanCavallin/thrust/releases/latest/download/install.ps1 -OutFile install.ps1
./install.ps1
```

Then run `thrust doctor`. Coming from the Node plugin: [docs/migrating-from-node-plugin.md](docs/migrating-from-node-plugin.md).

## Build

```sh
cargo build --release
./target/release/thrust --version
```

## Using Codex and Claude Code together

Install the [Codex plugin](plugins/thrust-board-codex/README.md) and the Claude Code plugin
against the same `thrust` binary. Both use `THRUST_BOARD_DB` or the default `~/.thrust/board.sqlite`.
Upgrade the binary for both clients before opening a shared database. Schema 17 assigns existing
tasks to Claude. Each plugin identifies its own CLI when creating tasks.

```sh
thrust task add --provider codex --title "Build search" --acceptance "Search tests pass" --scope "src/search/**"
thrust task update <task-id> --executor claude
thrust board show
thrust run --board <board-id> --workers 2
```

The creator stays fixed when you change the executor. A plan task can set `"executor": "codex"`
or `"executor": "claude"`. The CLI defaults to Claude without a provider. To preserve the original
JSON contract, omitted `createdBy` and `executor` fields mean Claude. On mixed boards the human
summary shows the creator and assignment. Execution records identify the CLI for each attempt.

At 95% reported usage or a confirmed limit, the runner pauses new work for that CLI.
Other eligible work continues. With another connected CLI, answer the terminal prompt or
use `thrust handoff list` and `thrust handoff answer <id> accept` or `decline` on the same board.
The switch applies to this board until reset. Without a reported reset the runner retries after
five minutes. No answer leaves the original assignment in place.

To decide ahead of time, set `"usage": {"onLimit": "switch"}` in `.thrust/settings.json` or pass
`thrust run --on-usage-limit switch|wait|ask`. `switch` approves the handoff for you whenever the
other CLI is logged in and not limited itself; `wait` keeps those tasks waiting for the reset;
`ask` (the default) prompts as above. A login problem never switches. `thrust handoff list`
marks policy decisions `(usage.onLimit)`. Worker sessions can neither pass the flag nor answer.
While a handoff waits for you, `thrust board wait` exits 3 (needs a person) and names it.

Ready tasks waiting on usage show `paused_usage` as their display status. An interrupted task
retains its ID and dependencies. The next worker receives the existing handoff and any saved Git
checkpoint in a fresh session. Running work stays on its current CLI when the window resets.

## Board modes

- **shared** (default): workers commit on the checked-out branch or in Claude Code
  `isolation: "worktree"` checkouts. `thrust task done <id>` moves a task to review and
  `thrust task verify <id>` runs the board's verify command where it was done; green is done.
- **worktree** (`thrust board create plan.json --mode worktree [--target <branch>]
  [--approval auto|manual]`): each task gets its own worktree and a merge queue lands it.
  - `thrust task start <id>` claims the task and creates its worktree (`.thrust/worktrees/<board>-<key>`,
    on branch `thrust/<board>/<key>` from the target's tip). Work and commit there, then run
    `thrust task done <id>` from inside it: that enqueues a merge item. `task done` in the main
    checkout is refused, since the queue commits, rebases and resets the recorded worktree.
  - `thrust merge run [--board <id>] [--once] [--force | --merged]` drains the queue: rebase onto the target,
    run the board's verify, then fast-forward the target. Conflicts and red verifies become fix
    tasks. `TaskCompleted` and `Stop` hooks start it in the background; it is safe to run by hand.
    A board you paused with `board pause` keeps its items queued until `board resume`; `--force`
    gates them anyway, for draining the queue by hand. `--merged` only records items you already
    merged into the target yourself, and notes that no check ran.
  - `thrust merge check --board <id> --related '["cmd","{files}"]'` checks each merge with that
    command on its changed files, and runs the full verify once, on the board's last merge;
    `--full` turns it off.
  - `thrust merge status` lists items. With `--approval manual`, a green item waits for
    `thrust merge approve <taskId>` (or `thrust merge reject <taskId> <reason>`).
  - `task verify` does not apply: the merge queue's verify is the gate.
- **`thrust run --board <id> [--workers N|auto|auto:N|unlimited] [--reserve <size>] [--turn-cap N] [--timeout 30m] [--mode default|overnight|thrifty|turbo] [--on-usage-limit ask|switch|wait] [--unattended --request <file> [--minutes N] [--at-least N]]`** works a worktree-mode
  board unattended: it starts headless Claude Code or Codex CLI sessions (up to 8 by default, 30 minutes
  each), one task worktree per session, and drains the merge queue as tasks finish. It spends
  the assigned CLI’s subscription through its local login and never uses an API key: a session that
  reports API-key billing is killed and its task blocked. Exit 0 when the run ends, 1 when it
  is refused or aborted, 2 on a usage error. `--unattended` keeps one board going from a request until
  its goals are met, with nobody to ask; see [unattended runs](docs/operations.md#unattended-runs). The `default` mode uses `auto:8`, and `turbo` scales to ready tasks and available memory with no worker-count cap. See [execution modes](docs/operations.md#execution-modes).
- **`thrust gate refusals [--since 7d] [--json]`** lists what the scope gate denied or could not
  decide, grouped by program and reason with the latest example. Headless sessions are refused
  anything the gate does not explicitly allow (`cd src && ls`, for one), so this is where to
  look when a worker stalls on a refused command. The record is `gate-refusals.jsonl` next to
  the DB.

## Plugins

The repo is its own Claude Code marketplace (`.claude-plugin/marketplace.json`):

- [`plugins/thrust-board`](plugins/thrust-board/README.md): skills, commands and hooks. Text only;
  every hook calls the `thrust` binary through `hooks/run.sh`, and stays silent when the binary is
  missing or the wrong version.
- [`plugins/thrust-board-ui`](plugins/thrust-board-ui/README.md): a mod that draws `/board`, a
  board pane and a counts band from `thrust board map --json`, with no tokens spent.

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install thrust-board@thrust-board
claude plugin install thrust-board-ui@thrust-board
```

`cargo xtask sync-skills` copies the plan-format block of `docs/plan-format.md` into the plan
skill (`plugins/thrust-board/skills/plan/SKILL.md`); `--check` (and `cargo test --workspace`)
fails on drift.

License: MIT.
