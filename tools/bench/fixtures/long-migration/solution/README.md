# todo

A task list kept in one JSON file (`--file`, default `todo.json`). Run the tests with
`python -m pytest -q`.

## File format (v2)

```json
{
  "version": 2,
  "next_id": 3,
  "tasks": {
    "1": {"title": "Pay rent", "status": "archived", "due": "2024-03-01", "tags": ["home", "money"],
          "priority": 3, "notes": ["first line", "second line"]}
  }
}
```

`status` is `open`, `done` or `archived`; `due` is `YYYY-MM-DD` or null; `tags` are lower-case,
unique and sorted; `priority` is 1 (low), 2 (normal) or 3 (high). Version 1 files (no `version`)
are still read and are migrated by `todo migrate` or by the first command that writes.
