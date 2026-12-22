# Thrust Board for Codex CLI

Install the same `thrust` binary used by Claude Code and put it on PATH. Run these commands
from this repository, then restart Codex.

```sh
codex plugin marketplace add .
codex plugin add thrust-board-codex@thrust
thrust doctor
```

In Codex, open `/hooks`, review the three Thrust commands and trust them. `PreToolUse` and
`PostToolUse` are the scope gate: workers check their plugin ID, commands and trust state
before sending the task. `SessionStart` (`thrust hook SessionStart`) gives an interactive Codex
session the board, its ready tasks and any usage handoff waiting for your answer; workers run
without it, so leaving it untrusted only hides that summary. If Codex on Windows reports
a read-only sandbox, complete the Windows sandbox setup in Codex before launching workers.
Use the ChatGPT subscription login. An API-key account is refused.

## Watch the board beside Codex

Codex CLI cannot draw a plugin's panel inside its own window, so the board runs in a pane of its
own. From the repository root, in Windows Terminal (`Alt+Shift+Plus` splits the pane), tmux or any
second terminal:

```sh
thrust ui watch
```

It is the Claude Code board pane in Codex CLI's colors: Sessions, Map, Inbox and Options, with a
page for each worker (activity, changes, usage), recovery and task. Arrows select, Enter opens,
Esc goes back, `1`-`4` switch tabs, `q` quits; a left click works too. Approving, rejecting and
stopping ask for a second press. It is read-only when started by a spawned agent, and prints one
plain frame instead when its output is piped (`--once`). `NO_COLOR` turns colors off.

Ask Codex to add a task to the current Thrust board or use the thrust-plan skill. The plugin
starts `thrust mcp` with `THRUST_PROVIDER=codex`. For manual CLI calls, pass `--provider codex`
on creation or set that variable for the creating process. Use `THRUST_CODEX_BIN` to select a
specific Codex executable. Only the chosen worker needs to be installed.

The headless runner uses Codex App Server over stdio and requires account/read,
thread/start, hooks/list and turn/start. It checks the workspace-write sandbox and uses
the existing Thrust gate for every patch target, including both sides of a move. Workers
can submit explicit changed paths to the task_done MCP tool so Git metadata stays outside
the sandbox's write permissions. The normal worktree review and merge checks still apply.
