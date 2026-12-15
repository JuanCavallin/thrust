# Hook payloads

Real Claude Code hook inputs, captured on 2026-12-14 with Claude Code 2.1.346 on Windows 11
(Task 13 spike). A scratch repo's `.claude/settings.json` ran `thrust hook <Event>` with
`THRUST_HOOK_DUMP=<dir>` for PreToolUse, PostToolUse, SubagentStart and SubagentStop. One
`claude -p --model haiku` run dispatched an Agent call with `isolation: "worktree"`, and the
subagent wrote one file.

The only edits: the scratch directory became `C:\work\spike`, the user's home became
`C:\Users\dev`, and model text (`last_assistant_message`, the Agent `tool_response`) became
`(elided)`.

| File | Event | Fired by |
|---|---|---|
| `pretooluse-agent-worktree.json` | PreToolUse, `tool_name: Agent` | the main session |
| `subagentstart-worktree.json` | SubagentStart | the subagent, in its worktree |
| `pretooluse-write-in-subagent.json` | PreToolUse, `tool_name: Write` | the subagent |
| `posttooluse-write-in-subagent.json` | PostToolUse, `tool_name: Write` | the subagent |
| `posttooluse-agent.json` | PostToolUse, `tool_name: Agent` | the main session (the agent ran in the background, so this came first) |
| `subagentstop-worktree.json` | SubagentStop | the subagent |

What they show (spec §6, "which task a call belongs to"):

- A subagent's tool calls carry the **parent's** `session_id`, plus `agent_id` and
  `agent_type`. The main session's calls have neither.
- `cwd` of every subagent event is its worktree, `<repo>/.claude/worktrees/agent-<agent_id>`.
  `tool_input.file_path` is absolute, inside that worktree.
- SubagentStart has `agent_id`, `agent_type`, `cwd` and `prompt_id`, but not the Agent call's
  prompt or `tool_use_id`, so nothing ties it to a `[thrust-task:<id>]` tag directly. thrust
  binds them by order: the Agent PreToolUse records the tag, and the next SubagentStart in
  that session takes it when exactly one tagged Agent call is waiting.
- SubagentStop's `background_tasks[].description` repeats the Agent call's `description`.

`crates/thrust/tests/gate.rs` (`subagent_calls_judged_against_bound_task`) replays these files
against a test repo.
