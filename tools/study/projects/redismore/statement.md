`redis/` is a single-node server that behaves like Redis 7.2 over RESP2. It has no scripting and no
RESP3. `go build .` at the repository root builds it on Linux, and it is started as `server --port 6379`.

Add the following, with the real semantics of Redis 7.2: exact error messages, reply types, option
handling and edge cases.

- **Lua scripting.** `EVAL`, `EVALSHA`, `EVAL_RO`, `EVALSHA_RO`, `SCRIPT LOAD/EXISTS/FLUSH/KILL`, on a Lua 5.1
  interpreter that you write. It needs the sandbox and libraries Redis gives scripts: base, `string`
  (with patterns and `format`), `table`, `math`, `struct`, `cjson`, `cmsgpack`, `bit`, and `redis.*` (`call`,
  `pcall`, `error_reply`, `status_reply`, `sha1hex`, `log`, `setresp`, `breakpoint` and the constants).
  Include reply conversion both ways, read-only globals, script flags (`#!lua flags=...`), `busy-reply-threshold`,
  and the rules for commands that scripts may not run.
- **Functions.** `FUNCTION LOAD/DELETE/LIST/STATS/FLUSH/DUMP/RESTORE/KILL`, `FCALL`, `FCALL_RO`, and
  `redis.register_function` in both forms, with flags.
- **Geo.** `GEOADD`, `GEOPOS`, `GEODIST`, `GEOHASH`, `GEOSEARCH`, `GEOSEARCHSTORE`, `GEORADIUS`,
  `GEORADIUSBYMEMBER` and their `_RO` forms.
- **HyperLogLog.** `PFADD`, `PFCOUNT`, `PFMERGE`, with Redis's own sparse and dense string format.
- **RESP3.** `HELLO 3` and the RESP3 reply type of every command, push messages, and client-side caching:
  `CLIENT TRACKING` in every mode, `CLIENT CACHING`, `CLIENT GETREDIR`, `CLIENT TRACKINGINFO`.
- **Serialization and introspection.** `DUMP` and `RESTORE` (with `REPLACE`, `ABSTTL`, `IDLETIME`, `FREQ`) in
  Redis's format, `COMMAND COUNT/DOCS/INFO/LIST/GETKEYS/GETKEYSANDFLAGS`, `INFO commandstats`, `OBJECT`.

## What is checked

Behavioral compatibility tests against real Redis behavior, in proportion to the number of tests each
area has. Scripting and functions are the largest areas. Partial coverage scores partially.

Commit your own tests with the code.
