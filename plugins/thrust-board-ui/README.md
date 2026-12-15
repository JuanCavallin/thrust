# Thrust Board UI

A Claude Code mod for the `thrust-board` plugin. It supervises a board from inside the Claude
terminal: a one-line band above the prompt and a board pane, both drawn from `thrust ui snapshot`
(or `thrust board map --json` on an older binary), run on this machine. Watching the board spends
no tokens and starts no process other than that short read.

## What you get

- **Band** above the prompt: `↗ Thrust 3/6 · 2 running · ⇄ 2 boards · Inbox 2`. Click it to open
  the pane; click `Inbox` to go straight to decisions. Hidden when the repository has no open board.
- **Pane** (`/thrust-board pane`), with four tabs:
  - **Sessions**: one row per active task with its owner, state, wall time, estimated spend (`—`
    when unknown) and last output. Finished work collapses into a count. Select a row for scope,
    branch, last check, dependencies and automatic recovery; `Open chat` switches Claude to a
    native agent, `Main chat` switches back.
  - **Map**: dependency layers with the critical path marked (`▸`).
  - **Inbox**: only what needs you: agent questions, worker proposals, merges awaiting approval
    and failures with no automatic fix running. Automatic recovery is listed apart and never
    counts toward the badge. Every action needs a second press to confirm and is refused if the
    task changed since you looked.
  - **Options**: density, spend estimates, hide, and the board's verification policy.
- **Boards** (`/thrust-board boards`, or `⇄` in the band): every open board in the repository with
  progress, running and attention counts. Switch, pause or resume a board, or start a new one.
- **Messages** (`@ Message`, `/thrust-board message`): `@w2 @h1 text`, `@workers`, `@all`. Native
  agents get the message at once; headless workers get it in their board inbox at their next
  pickup. Each recipient's result is shown and only failed ones stay selected for a retry.
  Without an address the text becomes an editable draft in the main prompt; it never overwrites
  one you are writing.
- **New task** (`n`, `/thrust-board new`): a structured form that checks related work first and
  asks why separate work is needed. A worker session submits a proposal instead.

`/board` with no arguments (or `/thrust-board`) prints the map for you alone; with arguments it
goes to the core plugin's board skill as before.

## What runs where

| Feature | Inside the Claude terminal | Needs another process |
| --- | --- | --- |
| Band, pane, map, inbox, boards, task form | Yes | No (one short `thrust ui` read per refresh) |
| Native subagent activity and chat | Yes (`Open chat`, `Main chat`) | No |
| Message to a headless `thrust run` worker | Yes (board inbox) | No, delivery waits for the worker's next pickup |
| Private decision discussion | Yes (a small model call per question, shown first) | No |
| Second window on an agent or decision | Optional, Windows only (`↗ New window`) | Yes: `thrust ui viewer`, a console the mod opens and owns |

A second window never attaches a second Claude to the same session. Claude Code allows one
interactive attachment per background session (a second `claude attach` takes the session over),
and a second `--resume` of a live transcript can lose history. The viewer is a plain console the
mod pipes sanitized status into; what you type there goes back through the mod to the same agent.
Closing it leaves the agent running.

## Refresh and cost

The pane checks every 2 s while placed, the band every 16 s otherwise, and once 200 ms after an
`Edit`, `Write`, `Bash` or `Agent` tool call. A check first stats the board database and its WAL
file; while both are unchanged it reuses the last read instead of starting `thrust` (at most 16 s
apart), so an idle board costs one short process every 16 s rather than every 2 s. Transcripts load only when you open an agent, the
last 10 rows. Messages to agents, quick task requests and private discussions use tokens; viewing
never does.

If `thrust` is missing the band reads `thrust: not installed (see /plugin)` and `/board` prints the
install line; nothing throws.

## Install

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install thrust-board-ui@thrust-board
```

Install `thrust` and the `thrust-board` plugin first (see `plugins/thrust-board/README.md`). The
`binaryPath` option is an absolute path to `thrust`; left empty, `thrust` is found on `PATH`.

## Develop

`claude plugin validate plugins/thrust-board-ui`, `claude plugin test plugins/thrust-board-ui`, and
`tsc -p plugins/thrust-board-ui` once Claude Code has laid its types in `.claude-plugin/types/`
(git-ignored; it does so when it loads the mod from a `--plugin-dir` folder). To try it against a
local build: `claude --plugin-dir ./plugins/thrust-board-ui` with `binaryPath` set to
`target/release/thrust.exe`.
