# Privacy

No data leaves your machine except when you run `board push` (or `board show` on a pushed board),
and during installation. There is no telemetry. Board data lives in a local SQLite file
(`THRUST_BOARD_DB`, default `~/.thrust/board.sqlite`).
Next to it are `board-hook.log` (hook errors) and `gate-refusals.jsonl` (each call the scope gate
refused: the tool, the first 400 characters of the command or path, and the reason). Both are
local and never sent anywhere. A refused command keeps whatever text it contained, so delete the
file if a worker was refused a command carrying a secret.

Every session in a git repository also adds to the board database, if it exists: for a failed shell
command its program and subcommand, a hash of the whole command, the exit code, failing test names
and compiler error codes; for a test, build or lint run whether it passed and how long it took; the
paths edited while something failed; and commit ids. Arguments, environment variables, messages,
prompts and file contents are not kept. `"learn": "off"` in `.thrust/settings.json` stops it for a
repository. The records of a session are deleted after 30 days; the failures it left or fixed stay.

Explorations and goals add to the same database: each step's route, note, commit, score and tokens, and a
goal's score per commit. The commits of every attempt stay in the repository under `refs/thrust/attempts/`.
Nothing of it is sent anywhere, except to the agent sessions that do the work.
