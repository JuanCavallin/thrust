Migrate the `todo` package in this repo (source in `src/todo/`, tests in `tests/`, run with
`python -m pytest -q`) from its version 1 board file to a version 2 format, with a migration,
a versioned reader, and every consumer moved to the new model. Standard library only. The v1
format is described in `README.md`; update it to describe v2. Read-only commands keep their
output on a v1 file and never write it.

v2 file: `{"version": 2, "next_id": N, "tasks": {"<id>": {"title", "status", "due", "tags",
"priority", "notes"}}}`, written with `json.dumps(data, indent=2, sort_keys=True) + "\n"`.
`status` is `open`, `done` or `archived` (v1 `done` plus the `archived` id list); `due` is ISO
`YYYY-MM-DD` or null (v1 `MM/DD/YYYY` is converted); `tags` is a list, lower-case, stripped,
unique, sorted, empty ones dropped (v1 is a comma string); `priority` is 1, 2 or 3 (v1 `low`,
`normal`, `high`, default `normal`); `notes` is a list of the non-blank lines of the v1 string.

1. `todo/errors.py`: `StoreError(ValueError)`; `UnsupportedVersionError(StoreError)` with
   `.version`, text `unsupported version <repr>`; `MigrationError(StoreError)` with `.task_id`,
   text `task <id>: <reason>` (just the reason when the id is None).
2. `todo/model.py`: `PRIORITIES = {"low": 1, "normal": 2, "high": 3}`,
   `STATUSES = ("open", "done", "archived")`, `priority_value(p)` (a name or an int 1..3, else
   `ValueError`; a bool or `"3"` is an error), `priority_name(n)`, `normalize_tags(tags)`.
   `Task(id, title, status="open", due: date | None = None, tags=[], priority=2, notes=[])` with
   `is_open`; `Board(tasks: dict[int, Task] = {}, next_id=1)` with `get(id)` (`ValueError
   "no task N"`). The v1 fields (`done`, string tags, string priority) and `Board.archived` go.
3. `todo/migrate.py`: `CURRENT = 2`; `detect_version(data)` (no `version` key or 1 means 1; 2 is
   2; anything else `UnsupportedVersionError`; a non-dict `StoreError`); `migrate_v1_to_v2(data)`
   returns a new dict and leaves `data` unchanged; `MigrationError` reasons: `bad id` (not a
   positive int), `duplicate id`, `missing title` (blank), `bad priority '<p>'`,
   `bad due date '<d>'`, `archived but not done`, `archived but missing`, and
   `not a version 1 file` (id None) when given v2. `next_id` is kept unless missing or not above
   every id, then the max id + 1. `upgrade(data)` returns current-version data.
   `upgrade_file(path, backup=True) -> bool`: False when already v2; else writes the original
   bytes to `<name>.v1.bak` (when `backup`) and replaces the file atomically (temp file then
   `os.replace`), True. A missing file or bad JSON is a `StoreError`; a failed migration leaves
   no new files and the file untouched.
4. `todo/store.py`: `load` reads v1 and v2 (v1 migrated in memory; a missing file is an empty
   `Board`; other versions raise); `board_from_dict`, `board_to_dict` (v2, tasks in id order);
   `save` always writes v2.
5. `todo/service.py`: `add(board, title, due=None, tags=(), priority="normal")` (priority a name
   or int; tags normalized), `complete` (open to done; done or archived unchanged), `reopen`
   (archived is an error), `archive` (an open task is an error), `tag` / `untag` (lower-cased),
   `add_note` (appends), `set_priority`. Errors stay `ValueError` with the same texts.
6. `todo/query.py`, `todo/report.py`, `todo/export.py`: same functions and output on the v2 model
   (`status` replaces the old `query.status` helper; `sorted_tasks` takes any iterable of tasks).
7. `todo/cli.py`: same commands and output; a new `migrate [--no-backup]` prints
   `migrated to v2` or `already v2`; any command that writes saves v2.
