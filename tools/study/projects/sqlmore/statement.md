`sqlengine/` is an in-memory SQL engine that speaks a line protocol on stdin and stdout (one JSON string per
request; `ok <ncols> <nrows>` and typed fields, or `err <message>`). Read its code for the protocol, and keep it.

Add the following, with the semantics and result types of SQLite 3.45. A statement that SQLite refuses must
answer `err` and leave the data as SQLite would.

- **Common table expressions**: `WITH` on every statement, `WITH RECURSIVE` with `UNION` and `UNION ALL`, `ORDER BY` and
  `LIMIT` in the recursive part, `MATERIALIZED`.
- **Window functions**: every built-in one, aggregates over windows, `PARTITION BY`, `ROWS`/`RANGE`/`GROUPS` frames
  with every bound and `EXCLUDE`, `FILTER`, named and chained windows.
- **Writes**: `ON CONFLICT ... DO NOTHING/DO UPDATE`, `RETURNING`, `UPDATE ... FROM`, row-value assignment,
  `OR ROLLBACK/ABORT/FAIL/IGNORE/REPLACE`, `changes()`, `total_changes()`, `last_insert_rowid()`.
- **Transactions**: `BEGIN` in every form, `COMMIT`/`END`, `ROLLBACK`, nested `SAVEPOINT`s, covering schema changes too.
- **JSON**: the whole `json_*` family, `->` and `->>`, `json_each` and `json_tree`, `json_group_array` and `json_group_object`.
- **Dates**: `date`, `time`, `datetime`, `julianday`, `unixepoch`, `strftime`, `timediff` with every modifier.
- **Schema**: `ALTER TABLE` (rename, add, drop), generated columns, `CHECK`, `WITHOUT ROWID`, `STRICT`, `AUTOINCREMENT`,
  `CREATE TABLE AS`, temporary tables, partial and expression indexes, `sqlite_schema`, `pragma_table_info` and the
  other table-valued pragmas.
- **Foreign keys** with `PRAGMA foreign_keys`, every action, and deferred checks.
- **Queries**: `RIGHT` and `FULL JOIN`, row values, `FILTER` and `ORDER BY` in aggregates, `VALUES` as a query, `NULLS FIRST/LAST`,
  `COLLATE`, `IS DISTINCT FROM`.
- **Functions**: the math functions, `printf`/`format`, `concat`, `concat_ws`, `iif`, `quote`, `hex`, `unhex`, `LIKE ... ESCAPE`, `GLOB`,
  `string_agg`, `octet_length`, and SQLite's exact conversion rules.
- **Triggers and views**: `BEFORE`, `AFTER` and `INSTEAD OF`, `UPDATE OF`, `WHEN`, `RAISE`.

A blob result is not tested directly. The areas above weigh the same.

## What is checked

Hidden sequences of statements, each on a fresh engine. Every query's rows are compared with SQLite's,
with types, and in order where the query orders them. A request that takes over 10 seconds, or a crash,
fails the rest of its sequence.

Write your own tests; `go build ./...` and `go test ./...` must pass.
