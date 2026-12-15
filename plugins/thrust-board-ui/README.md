# Thrust Board UI

A Claude Code mod for the `thrust-board` plugin. It draws the board without spending tokens: every
view comes from `thrust board map --json`, run on this machine, and nothing it shows is sent in a
request.

- `/board` with no arguments (or `/thrust-board`): the board map, drawn for you alone. With
  arguments, `/board <request>` goes to the core plugin's board skill as before.
- `/thrust-board pane`: a Board pane, one row of status chips per layer, refreshed every 2 s while
  the pane is placed and after `Edit`, `Write`, `Bash` and `Agent` tool calls.
- The band above the prompt: `board 4/9 · 2 running · 1 queued · 1 blocked`, hidden when the
  repository has no open board.

If `thrust` is missing the band reads `thrust: not installed (see /plugin)` and `/board` prints the
install line; nothing throws.

## Install

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install thrust-board-ui@thrust-board
```

Install `thrust` and the `thrust-board` plugin first (see `plugins/thrust-board/README.md`). The
`binaryPath` option is an absolute path to `thrust`; left empty, `thrust` is found on `PATH`.

UNVERIFIED — owner check: that a live session hands the short `/board` to this mod (the core
command is `thrust-board:board`; the mod answers both), and that `/board` leaves the token counter
unchanged.

## Develop

`claude plugin validate plugins/thrust-board-ui`, `claude plugin test plugins/thrust-board-ui`, and
`tsc -p plugins/thrust-board-ui` once Claude Code has laid its types in `.claude-plugin/types/`
(git-ignored; it does so when it loads the mod from a `--plugin-dir` folder).
