# thrust-board

A lean Rust binary, `thrust`, plus Claude Code plugins: a task board, a scope gate, a zero-token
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

## Board modes

- **shared** (default): workers commit on the checked-out branch or in Claude Code
  `isolation: "worktree"` checkouts. `thrust task done <id>` moves a task to review and
  `thrust task verify <id>` runs the board's verify command where it was done; green is done.
- **worktree** (`thrust board create plan.json --mode worktree [--target <branch>]
  [--approval auto|manual]`): each task gets its own worktree and a merge queue lands it.
  - `thrust task start <id>` claims the task and creates its worktree (`.thrust/worktrees/<key>`, on
    branch `thrust/<board>/<key>` from the target's tip). Work and commit there, then run
    `thrust task done <id>` from inside it: that enqueues a merge item. `task done` in the main
    checkout is refused, since the queue commits, rebases and resets the recorded worktree.
  - `thrust merge run [--board <id>] [--once] [--force]` drains the queue: rebase onto the target,
    run the board's verify, then fast-forward the target. Conflicts and red verifies become fix
    tasks. `TaskCompleted` and `Stop` hooks start it in the background; it is safe to run by hand.
    A board you paused with `board pause` keeps its items queued until `board resume`; `--force`
    gates them anyway, for draining the queue by hand.
  - `thrust merge status` lists items. With `--approval manual`, a green item waits for
    `thrust merge approve <taskId>` (or `thrust merge reject <taskId> <reason>`).
  - `task verify` does not apply: the merge queue's verify is the gate.
- **`thrust run --board <id> [--workers N|auto|auto:N] [--reserve <size>] [--turn-cap N] [--timeout 30m] [--mode sprint|overnight]`** works a worktree-mode
  board unattended: it starts headless `claude -p` sessions (default 2 workers, 30 minutes
  each), one task worktree per session, and drains the merge queue as tasks finish. It spends
  your own Claude plan through your `claude` login and never uses an API key: a session that
  reports API-key billing is killed and its task blocked. Exit 0 when the run ends, 1 when it
  is refused or aborted, 2 on a usage error.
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
