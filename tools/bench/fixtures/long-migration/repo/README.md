# todo

A task list kept in one JSON file (`--file`, default `todo.json`). Run the tests with
`python -m pytest -q`.

## File format (v1)

```json
{
  "next_id": 3,
  "archived": [1],
  "tasks": [
    {"id": 1, "title": "Pay rent", "done": true, "due": "2024-03-01", "tags": "home,money",
     "priority": "high", "notes": "first line\nsecond line"}
  ]
}
```

`due` is `YYYY-MM-DD`, or `MM/DD/YYYY` in files written by old versions, or null. `tags` is a
comma-separated string. `priority` is `low`, `normal` or `high`. Only done tasks are archived.
