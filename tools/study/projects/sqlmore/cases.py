"""SQL the newer half of SQLite's language can run. `sequences()` gives lists of statements.

Every sequence starts on an empty database. SQLite itself supplies the expected answers when the tests are
packed. The data is random with a fixed seed, so an engine cannot guess the answers from the text.
"""

import random

VARIANTS = 6


def base(r):
    """Two related tables with ties, NULLs, negative numbers and mixed text."""
    words = ["ash", "Birch", "cedar", "Elm", "fir", "hazel", "Maple", "oak", "pine", "yew"]
    teams = [f"({i}, '{r.choice(words)}{i}', {r.choice(['NULL', r.randint(1, 9) * 100])})" for i in range(1, 7)]
    rows = [f"({i}, {r.choice(['NULL', r.randint(1, 8), r.randint(1, 6)])}, '{r.choice(words)}', "
            f"{r.choice(['NULL', r.randint(-20, 60), r.randint(0, 9)])}, {r.randint(-400, 900) / 8}, "
            f"'20{r.randint(19, 26)}-{r.randint(1, 12):02}-{r.randint(1, 28):02}')" for i in range(1, r.randint(18, 28))]
    return ["CREATE TABLE team(id INTEGER PRIMARY KEY, name TEXT NOT NULL, budget INT)",
            "CREATE TABLE item(id INTEGER PRIMARY KEY, team INT, tag TEXT, n INT, w REAL, day TEXT)",
            f"INSERT INTO team VALUES {', '.join(teams)}", f"INSERT INTO item VALUES {', '.join(rows)}"]


def cte(r):
    k, m = r.randint(3, 9), r.randint(20, 60)
    return base(r) + [
        f"WITH big AS (SELECT * FROM item WHERE n > {k}) SELECT id, n FROM big ORDER BY id",
        "WITH a(x, y) AS (SELECT team, count(*) FROM item GROUP BY team), b AS (SELECT max(y) AS m FROM a) "
        "SELECT x, y, m FROM a, b ORDER BY x",
        f"WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < {m}) SELECT sum(i), count(*), max(i * i) FROM c",
        f"WITH RECURSIVE f(a, b, i) AS (VALUES(0, 1, 0) UNION ALL SELECT b, a + b, i + 1 FROM f WHERE i < {m}) SELECT i, a FROM f ORDER BY i DESC LIMIT 5",
        "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c LIMIT 7) SELECT i FROM c ORDER BY i",
        "CREATE TABLE tree(id INTEGER PRIMARY KEY, up INT, name TEXT)",
        "INSERT INTO tree VALUES (1, NULL, 'root')" + "".join(f", ({i}, {r.randint(1, i - 1)}, 'n{r.randint(1, 99)}')" for i in range(2, 16)),
        "WITH RECURSIVE w(id, depth, path) AS (SELECT id, 0, name FROM tree WHERE up IS NULL UNION ALL "
        "SELECT t.id, w.depth + 1, w.path || '/' || t.name FROM tree t JOIN w ON t.up = w.id) SELECT * FROM w ORDER BY path, id",
        "WITH RECURSIVE w(id, depth) AS (SELECT 1, 0 UNION ALL SELECT t.id, depth + 1 FROM tree t JOIN w ON t.up = w.id "
        "ORDER BY 2 DESC) SELECT id, depth FROM w",
        "WITH RECURSIVE up(id, a) AS (SELECT id, up FROM tree UNION SELECT up.id, tree.up FROM up JOIN tree ON tree.id = up.a) "
        "SELECT id, count(a) FROM up GROUP BY id ORDER BY id",
        f"WITH d AS (SELECT id FROM item WHERE n < {k}) DELETE FROM item WHERE id IN d",
        "SELECT count(*), sum(n) FROM item",
        "WITH m AS (SELECT avg(w) AS a FROM item) UPDATE item SET w = w - (SELECT a FROM m) WHERE team IS NOT NULL",
        "SELECT id, round(w, 6) FROM item ORDER BY id",
        "WITH s AS (SELECT id + 100 AS i, tag FROM item) INSERT INTO item(id, tag) SELECT i, tag FROM s",
        "SELECT id, tag, n FROM item WHERE id > 100 ORDER BY id",
        "WITH x AS MATERIALIZED (SELECT 1 AS a), y AS NOT MATERIALIZED (SELECT 2 AS b) SELECT a + b FROM x, y",
        "WITH t AS (SELECT 5 AS team) SELECT * FROM t UNION ALL SELECT * FROM (WITH t AS (SELECT 6 AS q) SELECT q FROM t)"]


def ranks(r):
    k = r.randint(2, 5)
    return base(r) + [
        "SELECT id, row_number() OVER (ORDER BY n, id) FROM item ORDER BY id",
        "SELECT id, rank() OVER (PARTITION BY team ORDER BY tag), dense_rank() OVER (PARTITION BY team ORDER BY tag) FROM item ORDER BY id",
        "SELECT id, round(percent_rank() OVER (ORDER BY n), 9), round(cume_dist() OVER (ORDER BY n), 9) FROM item ORDER BY id",
        f"SELECT id, ntile({k}) OVER (ORDER BY id DESC) FROM item ORDER BY id",
        f"SELECT id, lag(n) OVER w, lead(n, {k}) OVER w, lead(n, 1, -1) OVER w FROM item WINDOW w AS (ORDER BY day, id) ORDER BY id",
        f"SELECT id, first_value(tag) OVER w, last_value(tag) OVER w, nth_value(tag, {k}) OVER w FROM item WINDOW w AS (PARTITION BY team ORDER BY id) ORDER BY id",
        f"SELECT * FROM (SELECT team, id, row_number() OVER (PARTITION BY team ORDER BY w DESC, id) AS p FROM item) WHERE p <= {k} ORDER BY team, p",
        "SELECT team, sum(n), rank() OVER (ORDER BY sum(n) DESC) FROM item GROUP BY team ORDER BY team",
        "SELECT id, row_number() OVER (ORDER BY n DESC NULLS LAST, id) FROM item ORDER BY id",
        "SELECT tag, count(*) AS c, sum(count(*)) OVER (ORDER BY tag) FROM item GROUP BY tag ORDER BY tag",
        "SELECT id, row_number() OVER (ORDER BY id) - n AS d FROM item ORDER BY d, id",
        "SELECT DISTINCT team, max(w) OVER (PARTITION BY team) FROM item ORDER BY team"]


def frames(r):
    a, b = r.randint(1, 4), r.randint(1, 4)
    out = base(r)
    for call in ("sum(n)", "count(n)", "min(w)", "group_concat(tag, '-')"):
        for frame in (f"ORDER BY id ROWS BETWEEN {a} PRECEDING AND {b} FOLLOWING",
                      "ORDER BY id ROWS UNBOUNDED PRECEDING",
                      f"ORDER BY id ROWS BETWEEN CURRENT ROW AND {b} FOLLOWING",
                      "PARTITION BY team ORDER BY id ROWS BETWEEN 1 PRECEDING AND UNBOUNDED FOLLOWING"):
            out.append(f"SELECT id, {call} OVER ({frame}) FROM item ORDER BY id")
    return out + [
        f"SELECT id, sum(id) OVER (ORDER BY n RANGE BETWEEN {a * 3} PRECEDING AND {b * 3} FOLLOWING) FROM item ORDER BY id",
        f"SELECT id, sum(id) OVER (ORDER BY tag GROUPS BETWEEN {a} PRECEDING AND CURRENT ROW) FROM item ORDER BY id",
        "SELECT id, count(*) OVER (ORDER BY tag) FROM item ORDER BY id",
        "SELECT id, sum(id) OVER (ORDER BY tag ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE CURRENT ROW) FROM item ORDER BY id",
        "SELECT id, count(*) OVER (ORDER BY tag GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE GROUP) FROM item ORDER BY id",
        "SELECT id, count(*) OVER (ORDER BY tag RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW EXCLUDE TIES) FROM item ORDER BY id",
        "SELECT id, sum(n) FILTER (WHERE w > 0) OVER (ORDER BY id) FROM item ORDER BY id",
        "SELECT id, round(avg(w) OVER (w1 ROWS 2 PRECEDING), 6) FROM item WINDOW w1 AS (PARTITION BY team ORDER BY id) ORDER BY id"]


def upsert(r):
    out = ["CREATE TABLE s(k TEXT PRIMARY KEY, v INT, hits INT DEFAULT 1)", "CREATE TABLE u(a INT, b INT, c TEXT, UNIQUE(a, b))"]
    for _ in range(12):
        out.append(f"INSERT INTO s(k, v) VALUES ('{r.choice('abcdef')}', {r.randint(1, 50)}) ON CONFLICT(k) DO UPDATE SET "
                   f"v = excluded.v + v, hits = hits + 1" + r.choice(["", " WHERE excluded.v > v"]))
        out.append("SELECT k, v, hits FROM s ORDER BY k")
    for _ in range(8):
        out.append(f"INSERT INTO u VALUES ({r.randint(1, 3)}, {r.randint(1, 3)}, 'x{r.randint(1, 99)}') "
                   + r.choice(["ON CONFLICT DO NOTHING", "ON CONFLICT(a, b) DO UPDATE SET c = c || excluded.c", "ON CONFLICT(a, b) DO NOTHING"]))
    return out + ["SELECT * FROM u ORDER BY a, b", "INSERT INTO s(k, v) VALUES ('a', 1), ('z', 2), ('z', 3) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
                  "SELECT * FROM s ORDER BY k", "INSERT INTO s(k, v) SELECT c, a FROM u WHERE true ON CONFLICT DO NOTHING",
                  "SELECT * FROM s ORDER BY k"]


def returning(r):
    k = r.randint(5, 30)
    return base(r) + [
        "INSERT INTO team(name, budget) VALUES ('new', 5) RETURNING id, name, budget * 2 AS twice",
        "INSERT INTO team(name) VALUES ('p'), ('q') RETURNING *", f"UPDATE item SET n = n + 1 WHERE id = {k % 17 + 1} RETURNING id, n",
        "UPDATE item SET w = round(w), n = coalesce(n, 0) WHERE id <= 3 RETURNING id, w, n",
        f"DELETE FROM item WHERE id = {k % 11 + 1} RETURNING *", "DELETE FROM item WHERE id > 14 RETURNING upper(tag), id",
        "SELECT count(*), sum(n) FROM item", "INSERT INTO team(id, name) VALUES (1, 'over') ON CONFLICT(id) DO UPDATE SET name = excluded.name RETURNING id, name",
        "INSERT OR IGNORE INTO team(id, name) VALUES (1, 'no') RETURNING id", "SELECT name FROM team ORDER BY id",
        "UPDATE item SET n = t.budget FROM team AS t WHERE t.id = item.team AND t.budget IS NOT NULL",
        "SELECT id, team, n FROM item ORDER BY id",
        "UPDATE item SET tag = x.name || x.c FROM (SELECT team.id, name, count(*) AS c FROM team JOIN item ON item.team = team.id GROUP BY team.id) AS x WHERE x.id = item.team",
        "SELECT id, tag FROM item ORDER BY id", "SELECT changes()", "SELECT last_insert_rowid()"]


def transactions(r):
    v = [r.randint(1, 99) for _ in range(9)]
    see = "SELECT * FROM t ORDER BY a"
    return ["CREATE TABLE t(a INTEGER PRIMARY KEY, b INT UNIQUE)", "BEGIN", f"INSERT INTO t VALUES (1, {v[0]})", see, "ROLLBACK", see,
            "BEGIN IMMEDIATE", f"INSERT INTO t VALUES (2, {v[1]})", "SAVEPOINT one", f"INSERT INTO t VALUES (3, {v[1] + 100})", see,
            "SAVEPOINT two", "DELETE FROM t", see, "ROLLBACK TO two", see, "RELEASE two", "ROLLBACK TO SAVEPOINT one", see,
            f"INSERT INTO t VALUES (4, {v[2] + 300})", "RELEASE SAVEPOINT one", "COMMIT", see,
            "SAVEPOINT s", "UPDATE t SET b = b + 1000", see, "ROLLBACK TO s", "RELEASE s", see,
            "BEGIN", "CREATE TABLE gone(x)", "INSERT INTO gone VALUES (1)", "ROLLBACK", "SELECT name FROM sqlite_schema ORDER BY name",
            "BEGIN", f"INSERT INTO t VALUES (7, {v[3] + 500})", f"INSERT INTO t VALUES (7, {v[3] + 600})", see, "END", see,
            "BEGIN", f"INSERT OR ROLLBACK INTO t VALUES (8, {v[4] + 700})", "INSERT OR ROLLBACK INTO t VALUES (8, 1)", see,
            "INSERT OR FAIL INTO t VALUES (20, 9001), (21, 9001), (22, 9002)", see,
            "INSERT OR ABORT INTO t VALUES (30, 9101), (31, 9101)", see, "UPDATE OR REPLACE t SET b = 9001 WHERE a = 2", see,
            "UPDATE OR IGNORE t SET a = 20 WHERE a = 4", see, "SELECT total_changes() > 5"]


def json_(r):
    n = [r.randint(1, 99) for _ in range(6)]
    doc = f'{{"a":{n[0]},"b":[{n[1]},{n[2]},{{"c":null,"d":"x{n[3]}"}}],"e":{{"f":true,"g":{n[4]}.5}}}}'
    one = [f"json_extract(j, '{p}')" for p in ("$.a", "$.b", "$.b[1]", "$.b[#-1].d", "$.e.f", "$.zz", "$.e.g", "$.b[2].c")]
    calls = one + ["json_extract(j, '$.a', '$.e')", "j -> '$.b'", "j ->> '$.b[2].d'", "j -> 'e' -> 'f'", "j ->> 'a'", "json_type(j)",
                   "json_type(j, '$.b')", "json_type(j, '$.e.g')", "json_type(j, '$.b[2].c')", "json_array_length(j, '$.b')", "json_array_length(j)",
                   f"json_set(j, '$.a', {n[5]}, '$.new', 'v')", "json_insert(j, '$.a', 0, '$.k', json('[1,2]'))", "json_replace(j, '$.a', 'r', '$.no', 1)",
                   "json_remove(j, '$.b[0]', '$.e')", "json_patch(j, '{\"a\":null,\"e\":{\"h\":1}}')", "json_valid(j)", "json_valid('{x')",
                   "json_quote(j ->> 'a')", "json_quote('it\"s')", "json(' [ 1 , 2 ] ')", "json_set(j, '$.b[#]', 7)", "typeof(j ->> '$.e.g')"]
    return ["CREATE TABLE d(id INTEGER PRIMARY KEY, j TEXT)", f"INSERT INTO d VALUES (1, '{doc}'), (2, '[{n[0]},[{n[1]},\"s\"],{{}}]')",
            *(f"SELECT {c} FROM d ORDER BY id" for c in calls),
            f"SELECT json_array({n[0]}, 2.5, NULL, 'q', json('{{}}')), json_object('k', {n[1]}, 'm', json_array(1, 'z'))",
            "SELECT key, value, type, atom, fullkey, path FROM d, json_each(d.j) WHERE d.id = 1 ORDER BY key",
            "SELECT key, type, fullkey FROM d, json_tree(d.j) WHERE d.id = 1 ORDER BY fullkey", "SELECT sum(value) FROM json_each('[1,2,3,4.5]')",
            "SELECT value FROM d, json_each(d.j, '$.b') WHERE d.id = 1 ORDER BY key",
            "SELECT json_group_array(x) FROM (SELECT column1 AS x FROM (VALUES (1), ('b'), (NULL)))",
            "SELECT json_group_object(k, v) FROM (SELECT 'a' AS k, 1 AS v UNION ALL SELECT 'b', 2.5)"]


def dates(r):
    d = f"{r.randint(1980, 2030)}-{r.randint(1, 12):02}-{r.randint(1, 28):02}"
    t = f"{d} {r.randint(0, 23):02}:{r.randint(0, 59):02}:{r.randint(0, 59):02}"
    n = r.randint(1, 45)
    calls = [f"date('{t}')", f"time('{t}')", f"datetime('{t}', '+{n} hours')", f"date('{d}', '+{n} days')", f"date('{d}', '-{n} months')",
             f"date('{d}', '+1 year', 'start of month', '-1 day')", f"date('{d}', 'weekday {n % 7}')", f"datetime('{t}', 'start of day')",
             f"date('{d}', 'start of year')", f"round(julianday('{t}'), 6)", f"unixepoch('{t}')", f"datetime({n * 10000019}, 'unixepoch')",
             f"strftime('%Y/%m/%d %H-%M-%S', '{t}')", f"strftime('%j %w %s %%', '{t}')", f"strftime('%W', '{d}')", f"strftime('%f', '{t}.125')",
             f"date('{d}T10:20')", "date('not a date')", "date('2023-02-31')", f"time('{t}', '+{n} minutes', '-30 seconds')",
             f"cast(julianday('{d}') - julianday('2000-01-01') AS INTEGER)", f"datetime('{t}', '-{n}.5 days')", f"typeof(julianday('{d}'))",
             f"datetime('{t}+02:00')", f"timediff('{t}', '2001-02-03 04:05:06')", f"strftime('%e|%I|%p|%F|%T', '{t}')", f"date('{d}', '{n} days', 'auto')"]
    return [f"SELECT {c}" for c in calls] + base(r) + [
        "SELECT strftime('%Y', day) AS y, count(*) FROM item GROUP BY y ORDER BY y", "SELECT id, date(day, '+1 month') FROM item ORDER BY id",
        "SELECT id FROM item WHERE date(day, 'start of month') = day ORDER BY id"]


def schema(r):
    v = [r.randint(1, 60) for _ in range(8)]
    return ["CREATE TABLE a(x INT, y TEXT)", f"INSERT INTO a VALUES ({v[0]}, 'p'), ({v[1]}, 'q')", f"ALTER TABLE a ADD COLUMN z INT DEFAULT {v[2]}",
            "SELECT * FROM a ORDER BY y", "ALTER TABLE a RENAME COLUMN y TO name", "SELECT name, z FROM a ORDER BY name", "ALTER TABLE a RENAME TO b",
            "SELECT count(*), sum(x) FROM b", "ALTER TABLE b DROP COLUMN z", "SELECT * FROM b ORDER BY name", "SELECT name, type FROM pragma_table_info('b') ORDER BY cid",
            f"CREATE TABLE g(a INT, b INT, s INT GENERATED ALWAYS AS (a + b) STORED, p TEXT AS (a || '-' || b) VIRTUAL, CHECK (a < 1000))",
            f"INSERT INTO g(a, b) VALUES ({v[3]}, {v[4]}), ({v[5]}, NULL)", "SELECT * FROM g ORDER BY a, b", "UPDATE g SET b = 7", "SELECT s, p FROM g ORDER BY s, p",
            "INSERT INTO g VALUES (1, 2, 3, 4)", "INSERT INTO g(a) VALUES (5000)", "SELECT count(*) FROM g",
            "CREATE TABLE w(k TEXT, n INT, v INT, PRIMARY KEY(k, n)) WITHOUT ROWID", f"INSERT INTO w VALUES ('b', 2, {v[6]}), ('a', 9, {v[7]}), ('a', 1, 0)", "SELECT * FROM w",
            "INSERT INTO w VALUES ('a', NULL, 1)", "SELECT count(*) FROM w",
            "CREATE TABLE st(a INTEGER, b TEXT, c REAL, d ANY) STRICT", "INSERT INTO st VALUES (1, 'x', 2, '03')", "INSERT INTO st VALUES ('nope', 'x', 2, 3)", "INSERT INTO st VALUES ('12', 5, '1.5', 4)",
            "SELECT a, b, c, d, typeof(a), typeof(b), typeof(c), typeof(d) FROM st ORDER BY a",
            "CREATE TABLE au(id INTEGER PRIMARY KEY AUTOINCREMENT, x)", "INSERT INTO au(x) VALUES (1), (2), (3)", "DELETE FROM au WHERE id > 1", "INSERT INTO au(x) VALUES (4)", "SELECT * FROM au ORDER BY id",
            "SELECT name, seq FROM sqlite_sequence", "CREATE TABLE c2 AS SELECT id * 2 AS dbl, x FROM au", "SELECT * FROM c2 ORDER BY dbl",
            "CREATE TEMP TABLE tt(q)", "INSERT INTO tt VALUES (8)", "SELECT q FROM temp.tt", "SELECT type, name, tbl_name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY name"]


def keys(r):
    act = r.choice(["CASCADE", "SET NULL", "SET DEFAULT"])
    see = "SELECT * FROM kid ORDER BY id"
    return ["PRAGMA foreign_keys = ON", "CREATE TABLE dad(id INTEGER PRIMARY KEY, code TEXT UNIQUE)",
            f"CREATE TABLE kid(id INTEGER PRIMARY KEY, dad INT DEFAULT 1 REFERENCES dad(id) ON DELETE {act} ON UPDATE CASCADE, code TEXT REFERENCES dad(code))",
            "INSERT INTO dad VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd')", "INSERT INTO kid VALUES (10, 2, NULL), (11, 2, NULL), (12, 3, NULL), (13, 4, 'd')", see,
            "INSERT INTO kid VALUES (14, 99, NULL)", see, "DELETE FROM dad WHERE id = 2", see, "UPDATE dad SET id = 30 WHERE id = 3", see, "DELETE FROM dad WHERE id = 4", see,
            "SELECT * FROM dad ORDER BY id", "UPDATE kid SET dad = 77 WHERE id = 12", see, "INSERT INTO kid VALUES (15, NULL, 'zz')", see,
            "CREATE TABLE late(id INT REFERENCES dad(id) DEFERRABLE INITIALLY DEFERRED)", "BEGIN", "INSERT INTO late VALUES (50)", "INSERT INTO dad VALUES (50, 'z')", "COMMIT", "SELECT * FROM late",
            "BEGIN", "INSERT INTO late VALUES (60)", "COMMIT", "ROLLBACK", "SELECT * FROM late", "PRAGMA foreign_keys = OFF", "INSERT INTO kid VALUES (16, 99, NULL)", see,
            "SELECT \"table\", \"from\", \"to\", on_delete FROM pragma_foreign_key_list('kid') ORDER BY 2 DESC"]


def joins(r):
    k = r.randint(1, 5)
    return base(r) + [
        "SELECT team.id, item.id FROM team RIGHT JOIN item ON item.team = team.id ORDER BY item.id",
        "SELECT team.id, item.id FROM team FULL OUTER JOIN item ON item.team = team.id ORDER BY 1, 2",
        "SELECT count(*) FROM team FULL JOIN item ON team.id = item.team WHERE team.id IS NULL OR item.id IS NULL",
        "SELECT t.id, i.id, u.id FROM team t FULL JOIN item i ON t.id = i.team LEFT JOIN team u ON u.budget = i.n ORDER BY 1, 2, 3",
        "SELECT id, tag FROM item WHERE (team, tag) IN (SELECT team, min(tag) FROM item GROUP BY team) ORDER BY id",
        f"SELECT id FROM item WHERE (team, id) > ({k}, 9) ORDER BY id", "SELECT (1, 2, 3) < (1, 3, 0), (1, NULL) = (2, 1), (1, NULL) = (1, 1)",
        "UPDATE item SET (n, w) = (SELECT budget, id FROM team WHERE team.id = item.team) WHERE id < 8", "SELECT id, n, w FROM item ORDER BY id",
        "SELECT team, count(*) FILTER (WHERE n > 5), sum(w) FILTER (WHERE tag < 'f') FROM item GROUP BY team ORDER BY team",
        "SELECT team, group_concat(tag, ',' ORDER BY tag DESC, id) FROM item GROUP BY team ORDER BY team",
        "SELECT string_agg(name, ';' ORDER BY id) FROM team", "SELECT group_concat(DISTINCT team) FROM (SELECT team FROM item ORDER BY team)",
        "SELECT id, n FROM item ORDER BY n ASC NULLS LAST, id DESC", "SELECT id, n FROM item ORDER BY n DESC NULLS FIRST, id", "SELECT id FROM item WHERE team IS NOT DISTINCT FROM NULL ORDER BY id",
        "SELECT team, tag, max(n) FROM item WHERE n IS NOT NULL AND n > 9 GROUP BY team HAVING count(*) = 1 ORDER BY team", "VALUES (1, 'a'), (2, 'b')",
        "SELECT column1 * 2, column2 FROM (VALUES (4, 'x'), (5, 'y')) ORDER BY 1", "SELECT tag FROM item ORDER BY tag COLLATE NOCASE, tag, id",
        "SELECT count(*) FROM item WHERE tag = 'MAPLE' COLLATE NOCASE", "SELECT id, sum(n) FROM item GROUP BY tag COLLATE NOCASE HAVING count(*) = 1 ORDER BY id"]


def functions(r):
    a, b, s = r.randint(2, 40), r.randint(-900, 900) / 16, "".join(r.choice("abcXYZ -%") for _ in range(9))
    calls = [f"iif({a} > 20, 'hi', 'lo')", f"round(sqrt({a}), 9)", f"pow({a}, 2)", f"round(ln({a}), 9), round(log10({a}), 9), round(log2({a}), 9)", f"ceil({b}), floor({b}), trunc({b})",
             f"mod({a}, 7), {a} % 7", f"round(sin({b}), 9), round(atan2({a}, 3), 9)", "round(pi(), 9), round(degrees(1), 9)", f"exp(0), round(log(3, {a}), 9)", f"concat('{s}', NULL, {a})",
             f"concat_ws('-', 1, NULL, '{s}')", f"printf('%5d|%-6s|%05.2f|%+d|%x|%c', {a}, 'ab', {b}, {a}, {a}, 'hey')", f"printf('%,d %q %Q %w', {a * 1234567}, 'it''s', NULL, 'a\"b')",
             f"printf('%.3e %g %10.4s| %%', {b}, {b}, '{s}')", f"quote('{s}'), quote({b}), quote(x'0a1b'), quote(NULL)", "hex(zeroblob(3)), length(x'0102'), typeof(x'00')",
             f"unhex('4142') = x'4142', hex(cast('{s}' AS BLOB))", f"substr('{s}', -4, 2), substr('{s}', 0, 3), substr('{s}', 3)", f"'{s}' LIKE 'a%', '50%' LIKE '50!%' ESCAPE '!', 'a_b' LIKE 'axb'",
             f"'{s}' GLOB '[a-c]*', 'abc' GLOB '[^a]*', 'x?z' GLOB 'x[?]z'", f"likelihood({a}, 0.5), likely(1), unlikely(0)", f"nullif({a}, {a}), ifnull(NULL, {a}), coalesce(NULL, NULL, 3)",
             f"cast('{a}abc' AS INTEGER), cast('1e3x' AS REAL), cast({b} AS INTEGER), cast({a} AS TEXT) || ''", "9223372036854775807 + 1, -9223372036854775808 - 1, 1 << 63, 1 << -1, -8 >> 1",
             "1 IS TRUE, 0 IS NOT TRUE, NULL IS FALSE", "TRUE + TRUE, NOT FALSE", f"max({a}, {b}, 3), min({a}, {b}), max(1, NULL)", "'10' < 9, '10' + 5, 'abc' + 1, 10 = '10', 10 || 5",
             f"trim('xx{a}xx', 'x'), ltrim('  a '), replace('{s}', 'a', 'aa')", "0xff, 1.5e3, .5", "octet_length('h\u00e9'), length('h\u00e9'), unicode('\u00e9'), char(233, 65)"]
    return [f"SELECT {c}" for c in calls]


def triggers(r):
    v = [r.randint(1, 90) for _ in range(5)]
    return base(r) + [
        "CREATE VIEW v AS SELECT t.id, t.name, count(i.id) AS c FROM team t LEFT JOIN item i ON i.team = t.id GROUP BY t.id", "SELECT * FROM v ORDER BY id",
        "CREATE TABLE log(seq INTEGER PRIMARY KEY, what TEXT)",
        "CREATE TRIGGER vi INSTEAD OF INSERT ON v BEGIN INSERT INTO team(name) VALUES (NEW.name); INSERT INTO log(what) VALUES ('in ' || NEW.name); END",
        "CREATE TRIGGER vd INSTEAD OF DELETE ON v BEGIN DELETE FROM team WHERE id = OLD.id; END", "INSERT INTO v(name) VALUES ('via'), ('view')", "DELETE FROM v WHERE c = 0 AND id < 7",
        "SELECT * FROM team ORDER BY id", "SELECT * FROM log ORDER BY seq",
        "CREATE TRIGGER uo AFTER UPDATE OF n, tag ON item WHEN OLD.n IS NOT NEW.n BEGIN INSERT INTO log(what) SELECT OLD.id || ':' || ifnull(OLD.n, '-') || '>' || ifnull(NEW.n, '-'); END",
        f"UPDATE item SET n = {v[0]} WHERE id IN (2, 3, 5)", "UPDATE item SET w = 0 WHERE id = 2", "SELECT * FROM log ORDER BY seq",
        "CREATE TRIGGER no BEFORE DELETE ON item WHEN OLD.id < 3 BEGIN SELECT RAISE(ABORT, 'kept'); END", "DELETE FROM item WHERE id < 9", "SELECT count(*) FROM item", "DELETE FROM item WHERE id BETWEEN 4 AND 9",
        "SELECT count(*) FROM item", "CREATE TRIGGER ig BEFORE INSERT ON team WHEN NEW.budget < 0 BEGIN SELECT RAISE(IGNORE); END", f"INSERT INTO team(name, budget) VALUES ('neg', -1), ('pos', {v[1]})",
        "SELECT name, budget FROM team ORDER BY id", "CREATE UNIQUE INDEX part ON item(tag) WHERE n IS NULL AND id > 1000", "INSERT INTO item(id, tag) VALUES (1001, 'k'), (1002, 'l')",
        "INSERT INTO item(id, tag) VALUES (1003, 'k')", "SELECT id, tag FROM item WHERE id > 1000 ORDER BY id", "CREATE UNIQUE INDEX ex ON team(lower(name))", "INSERT INTO team(name) VALUES ('POS')", "SELECT count(*) FROM team",
        "DROP TRIGGER uo", "SELECT name FROM sqlite_schema WHERE type = 'trigger' ORDER BY name"]


GROUPS = {"cte": cte, "ranks": ranks, "frames": frames, "upsert": upsert, "returning": returning, "transactions": transactions, "json": json_,
          "dates": dates, "schema": schema, "keys": keys, "joins": joins, "functions": functions, "triggers": triggers}


def sequences(seed):
    return [(f"{name}-{i}", make(random.Random(f"{seed}-{name}-{i}"))) for name, make in GROUPS.items() for i in range(VARIANTS)]
