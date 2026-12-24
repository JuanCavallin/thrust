`sqlengine/` is an in-memory SQL engine that speaks a line protocol on stdin and stdout (one JSON string per
request; `ok <ncols> <nrows>` and typed fields, or `err <message>`). Read its code for the protocol, and keep it.

Add the following, with the semantics and result types of SQLite 3.45. A statement that SQLite refuses must
answer `err` and leave the data and the files as SQLite would.

- **Database files** in the SQLite 3 file format, read and written byte-compatibly, so that SQLite itself can open what the
  engine wrote and the engine can open what SQLite wrote. The main database stays in memory. Relative names are
  relative to the current folder.
  - `ATTACH [DATABASE] 'file' AS name` (a missing file is a new, empty database), `DETACH`, `VACUUM INTO 'file'` and
    `VACUUM name INTO 'file'`, and `name.table` everywhere a table, index or view can be named, with SQLite's search order for names
    without a prefix. Every statement works on attached files, including joins across files.
  - Every page size from 512 to 65,536, all three text encodings (`PRAGMA encoding`; an attached file must match the main database),
    every serial type, overflow pages, free pages, `auto_vacuum` files, `WITHOUT ROWID` tables, rows shorter than the table after
    `ADD COLUMN`, descending, partial, unique and automatic indexes, `AUTOINCREMENT` with `sqlite_sequence`, views, and files in WAL mode that
    were closed cleanly.
  - When a statement outside a transaction, or `COMMIT`, has answered, the file holds the change, and `PRAGMA integrity_check` in SQLite says
    `ok`. Inside a transaction, and after `ROLLBACK`, `ROLLBACK TO` or a failed statement, other readers of the file see none of it. A transaction can span
    several files and can hold schema changes.
  - `page_size`, `page_count`, `encoding`, `user_version` and `pragma_database_list`; `sqlite_schema` of each database, with SQLite's exact `sql` text.
- **JSON**: the whole `json_*` family with paths, `->` and `->>`, `json_each` and `json_tree` as tables with every column, `json_group_array` and
  `json_group_object`, `json_error_position`.
- **Foreign keys** with `PRAGMA foreign_keys`: every action for `DELETE` and `UPDATE`, composite and self-referencing keys, deferred checks,
  `DROP TABLE`, triggers fired by actions, `pragma_foreign_key_list` and `pragma_foreign_key_check`.
- **Full-text search**: `CREATE VIRTUAL TABLE ... USING fts5(...)` with the `unicode61`, `ascii`, `porter` and `trigram` tokenizers, `prefix`, and external
  `content` tables; the whole query language (phrases, prefixes, `NEAR`, column filters, `^`, `AND`/`OR`/`NOT`); `MATCH`, `=` and the
  table-function form; `bm25()` with weights, `rank`, `highlight()`, `snippet()`; the special `INSERT` commands (`optimize`, `rebuild`,
  `integrity-check`, `rank`); and `fts5vocab`. In the main database only.
- **R-trees**: `rtree` and `rtree_i32` virtual tables with auxiliary columns, their rounding to 32-bit values, constraints, and `rtreecheck`. In the
  main database only.

A blob result is not tested directly.

## What is checked

Hidden sequences of statements, each on a fresh engine in a folder of its own, some with files that SQLite wrote. Every query's
rows are compared with SQLite's, with types, and in order where the query orders them. Between statements SQLite opens the files your engine wrote and
runs `integrity_check` and queries on them. The areas are: reading files, changing files, new files and `VACUUM INTO`,
transactions on files, JSON functions, JSON tables, foreign keys, full-text matching, full-text ranking, and R-trees. They weigh the same.
A request that takes over 10 seconds, or a crash, fails the rest of its sequence.

Write your own tests; `go build ./...` and `go test ./...` must pass.
