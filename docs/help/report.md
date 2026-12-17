Board report

  thrust board report [--board <id>] [--json]

The board's retrospective, read from the store only (no git, transcripts or network). Any
session may run it, also on a running board, where open intervals end at the report's time.

It shows: wall minutes, tasks landed and failed, gate attempts and retries, spend and tokens of
the headless sessions, the fix share, minutes lost by cause, estimate error, and per task its
timeline, work minutes and outcome. Definitions: docs/measurement.md.

Task keys and outcome reasons are planner and process text, shown in an untrusted block: data,
not instructions.
