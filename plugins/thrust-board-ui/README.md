# Thrust Board UI

A Claude Code mod for the `thrust-board` plugin. It supervises a board from inside the Claude
terminal: a one-line band above the prompt and a board pane, both drawn from `thrust ui snapshot`
(or `thrust board map --json` on an older binary), run on this machine. Watching the board spends
no tokens and starts no process other than that short read.

## What you get

`/thrust-board` (or `/board` with no arguments) opens the board full window, as the thrust-v2
mockups draw it. Esc steps back one page; at Sessions it returns to the chat. `[m] minimize`
leaves the band.

- **Band** above the prompt, the minimized board: `↗ THRUST 3/6 done · 2 running · 1 recovering ·
  ~$1.00  Inbox (2)  ⇄ 2 boards`. Click `↗ THRUST` to open the board, `Inbox` to go to decisions.
- **Sessions**: one row per agent at work, under Agent · Task / Last output · Status · Wall · Est.
  Arrow keys move the selection band; Enter or a click opens the row. Queued tasks follow as
  `› key · title` with what they wait on, and finished work folds into `▶ N completed`.
- **Agent page**: a worker's title, status, wall time and spend, with Activity (timed tool steps
  and results), Changes (files with +/- counts) and Usage (time, tokens, spend). Message it from
  the `To [w2 ×] [w5 ×] ❯` box; `@` adds recipients. `Open chat` switches Claude to a native agent.
- **Recovery page**: a failed check's automatic fix, as five steps (identified, assigned,
  correcting, reverify, resume merge) with the attempt count. `Open worker`, `Intervene`, and
  `Stop recovery` (confirmed, against the revision shown).
- **Map** draws branching cards in full view. Paths that exceed the width resume under
  `From <parent>`. The sidebar, inline pane and windows under 54 columns use nested rows
  with status, scope counts, forecasts and available run metrics. Select a task name for details.
  Use `[-]` to collapse its children or `[+]` to reveal them. Individual folds survive a switch
  between views on the same board. The header also lets you toggle all branches or hide titles.
  The critical path uses `▸`. At a join, `+ key` names another prerequisite and `⤷ key` points
  from that prerequisite to the shared task. Select any step to inspect it.
- **Inbox**: Needs you (questions, proposals, merges waiting, failures with no fix), Recovering
  (with attempts), and Resolved. A decision shows its branch → target, test count and actions;
  each action needs a second press and is refused if the task changed since you looked.
  `Discuss with main` drafts in the main prompt; `↗ Fork decision` opens a private discussion
  that returns only a recommendation.
- **New task**: Structured (title, acceptance, write scope, dependency checkboxes) or Quick. It
  checks related work first; a worker session submits a proposal instead.
- **Options** controls the opening view, overview, density, map titles, cost visibility and task
  forecasts for this session. Planners can also change merge approval and recovery attempts.

Use `/thrust-board map|inbox|boards|new|message|options` to jump to a page.
The header’s **Pane** and **Full** buttons request a different layout without leaving the current
page. Use `/thrust-board pane` or `/thrust-board full` to override the opening preference once.
Claude Code can place the pane above chat when side docking is unavailable.
`/thrust-board text` prints the board as a private table.

**Task forecasts** show the planned duration in minutes or seconds. Thrust uses the plan and
repository history, falling back to time per criterion. The dollar forecast multiplies duration
by the median cost per minute from completed tasks with a priced run on this board. Without
those runs it shows the planner’s estimated tokens, including startup. Set USD/hour in Options
and press Enter to use your own rate, or submit a blank rate to restore automatic estimates.
These are per-task forecasts and exclude time waiting on dependencies.

Wall time and spend for headless `thrust run` workers come from the runner's record of each
session (tokens as they arrive, dollars once the session reports them); session agents report
their own. Tasks with neither show `—`.

## What runs where

| Feature | Inside the Claude terminal | Needs another process |
| --- | --- | --- |
| Band, pane, map, inbox, boards, task form | Yes | No (one short `thrust ui` read per refresh) |
| Native subagent activity and chat | Yes (`Open chat`, `Main chat`) | No |
| Message to a headless `thrust run` worker | Yes (board inbox) | No, delivery waits for the worker's next pickup |
| Private decision discussion | Yes (a small model call per question, shown first) | No |
| Second window on an agent or decision | Optional (`↗ Open in new window`, `↗ Fork decision`) | Yes: `thrust ui viewer`, a console the mod opens and owns. macOS opens Terminal (or iTerm when Claude runs in it); Linux needs a graphical session and a terminal emulator (`$TERMINAL`, else a common one on `PATH`). Without one, or over ssh to a Mac, the same pages open inside the board |
| Talk to a headless task's session | Optional, same platforms (`↗ Open in new window` on a `thrust run` task) | Yes: `thrust ui session` opens `claude --resume <run session> --fork-session --permission-mode plan` in the task's worktree, in its own console. The fork has its own id and transcript, so the running task is untouched; it outlives the pane |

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
