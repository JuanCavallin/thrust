# Privacy

No data leaves your machine except when you run `board push` (or `board show` on a pushed board),
and during installation. There is no telemetry. Board data lives in a local SQLite file
(`THRUST_BOARD_DB`, default `~/.thrust/board.sqlite`).
Next to it are `board-hook.log` (hook errors) and `gate-refusals.jsonl` (each call the scope gate
refused: the tool, the first 400 characters of the command or path, and the reason). Both are
local and never sent anywhere. A refused command keeps whatever text it contained, so delete the
file if a worker was refused a command carrying a secret.
