"""SQL over real SQLite files, JSON, foreign keys, full-text search and R-trees.

`sequences()` gives lists of steps, each played on a fresh engine in an empty folder. A step is
- a string: a statement for the engine;
- `Make(file, statements)`: SQLite writes this file before the sequence starts;
- `Check(file, query)`: SQLite itself opens the file as the engine left it.
SQLite also supplies the expected answers when the tests are packed. The data is random with a fixed seed.
"""

import random
from typing import NamedTuple

VARIANTS = 8
WORDS = ("ash birch cedar elm fir hazel maple oak pine yew river stone cloud light garden winter summer north south "
         "bridge window running runner runs connect connected connection quick brown lazy jumping jumped").split()
PRAGMAS = [["page_size = 512"], ["page_size = 4096", "auto_vacuum = FULL"], ["page_size = 1024", "encoding = 'UTF-16le'"],
           ["page_size = 65536"], ["page_size = 4096", "journal_mode = WAL"], ["page_size = 2048", "encoding = 'UTF-16be'"],
           ["page_size = 8192", "auto_vacuum = INCREMENTAL"], ["page_size = 1024", "legacy_file_format = ON"]]


class Make(NamedTuple):
    file: str
    statements: list


class Check(NamedTuple):
    file: str
    sql: str


def text(r, n):
    return " ".join(r.choice(WORDS) for _ in range(n))


def encoding(i):
    """An attached file must have the main database's encoding, so the main one takes the file's."""
    return [f"PRAGMA {p}" for p in PRAGMAS[i % len(PRAGMAS)] if p.startswith("encoding")]


def content(r, rows):
    """A schema that uses most of what a file can hold: every serial type, overflow pages, several b-trees."""
    def number():
        return r.choice([0, 1, r.randint(-128, 127), r.randint(-2**15, 2**15), r.randint(-2**23, 2**23), r.randint(-2**31, 2**31),
                         r.randint(-2**47, 2**47), r.randint(-2**62, 2**62), "NULL", r.randint(-9999, 9999) / 16])
    item = [f"INSERT INTO item VALUES ({i * 5 + r.randint(0, 4)}, {number()}, '{text(r, r.choice([1, 3, 9]))} {i}é', {r.randint(-900, 900) / 8}, "
            f"x'{r.randbytes(r.choice([0, 3, 40])).hex()}')" for i in range(1, rows)]
    big = [f"INSERT INTO big VALUES ({i}, '{text(r, r.choice([5, 400, 3000]))}', {i * i})" for i in range(1, 9)]
    pair = [f"INSERT INTO pair VALUES ('{r.choice(WORDS)}', {i}, '{text(r, 4)}')" for i in range(1, rows)]
    return ["CREATE TABLE item(id INTEGER PRIMARY KEY, n, tag TEXT, w REAL, raw BLOB)", "CREATE INDEX item_n ON item(n DESC, tag)",
            "CREATE TABLE big(id INTEGER PRIMARY KEY, body TEXT, sq INT)",
            "CREATE TABLE pair(a TEXT, b INT, c TEXT, PRIMARY KEY(a, b DESC)) WITHOUT ROWID", "BEGIN", *item, *big, *pair, "COMMIT",
            "CREATE UNIQUE INDEX big_sq ON big(sq) WHERE sq > 9", "CREATE VIEW v AS SELECT id, tag FROM item WHERE w > 0",
            f"DELETE FROM item WHERE id % {r.randint(5, 9)} = 0", "ALTER TABLE item ADD COLUMN late TEXT DEFAULT 'later'",
            "INSERT INTO item(id, n, late) VALUES (100000, 5, 'now')"]


LOOK = ["SELECT count(*), sum(id), min(tag), max(tag), sum(w), sum(length(raw)) FROM {0}item",
        "SELECT id, n, typeof(n), tag, w, hex(raw), late FROM {0}item ORDER BY id", "SELECT id, length(body), substr(body, -40), sq FROM {0}big ORDER BY id",
        "SELECT * FROM {0}pair ORDER BY a, b"]
SCHEMA = "SELECT type, name, tbl_name, sql FROM {0}sqlite_schema ORDER BY name"
SOUND = "PRAGMA integrity_check"


def read(r, i):
    k = r.randint(-50, 50)
    return [Make("in.db", [f"PRAGMA {p}" for p in PRAGMAS[i % len(PRAGMAS)]] + content(r, r.randint(60, 400)))] + encoding(i) + [
        "ATTACH DATABASE 'in.db' AS f", *(q.format("f.") for q in LOOK), SCHEMA.format("f."), "SELECT count(*), max(tag) FROM f.v",
        f"SELECT id FROM f.item WHERE n > {k} ORDER BY n DESC, tag, id LIMIT 20", "SELECT body FROM f.big WHERE sq = 16",
        "SELECT a, count(*) FROM f.pair GROUP BY a ORDER BY a", "CREATE TABLE mine AS SELECT id, tag FROM f.item WHERE w > 10",
        "SELECT count(*) FROM mine JOIN f.item USING (id)", "PRAGMA f.page_size", "PRAGMA f.page_count", "SELECT name, file <> '' FROM pragma_database_list ORDER BY seq",
        "ATTACH 'in.db' AS main", "DETACH f", "SELECT count(*) FROM f.item", "SELECT count(*) FROM mine"]


def change(r, i):
    a, b, m = r.randint(1, 60), r.randint(61, 300), r.randint(2, 6)
    checks = [Check("in.db", q) for q in [SOUND, *(q.format("") for q in LOOK), SCHEMA.format("")]]
    return [Make("in.db", [f"PRAGMA {p}" for p in PRAGMAS[i % len(PRAGMAS)]] + content(r, r.randint(80, 300)))] + encoding(i) + [
        "ATTACH 'in.db' AS f", f"UPDATE f.item SET tag = tag || ' {text(r, 60)}' WHERE id BETWEEN {a} AND {b}", f"DELETE FROM f.item WHERE id % {m} = 1",
        f"DELETE FROM f.big WHERE id < {m}", f"UPDATE f.big SET body = body || body, sq = sq + 1000 WHERE id > {m}",
        *(f"INSERT INTO f.item(id, n, tag, w) VALUES ({200000 + q}, {r.randint(-2**40, 2**40)}, '{text(r, 12)}', {q / 4})" for q in range(40)),
        "INSERT INTO f.pair SELECT a || 'x', b, c FROM f.pair", "DETACH f", *checks,
        "ATTACH 'in.db' AS f", "DROP INDEX f.item_n", "CREATE TABLE f.extra(a INTEGER PRIMARY KEY AUTOINCREMENT, b TEXT UNIQUE)",
        "INSERT INTO f.extra(b) SELECT DISTINCT a FROM f.pair", "DELETE FROM f.extra WHERE a > 3", "INSERT INTO f.extra(b) VALUES ('last')", "DROP VIEW f.v", "DROP TABLE f.big",
        "SELECT * FROM f.extra ORDER BY a", "DETACH f", Check("in.db", SOUND), Check("in.db", SCHEMA.format("")), Check("in.db", "SELECT * FROM extra ORDER BY a"),
        Check("in.db", "SELECT * FROM sqlite_sequence"), Check("in.db", LOOK[1].format("")), Check("in.db", LOOK[3].format(""))]


def create(r, i):
    """A new file from nothing, by ATTACH and by VACUUM INTO."""
    rows, size = r.randint(100, 900), r.choice([512, 1024, 4096, 16384])
    seen = [q for q in (*LOOK, SCHEMA)]
    return encoding(i) + ["ATTACH 'new.db' AS f", f"PRAGMA f.page_size = {size}", "CREATE TABLE f.t(a INTEGER PRIMARY KEY, b TEXT, c REAL)", "CREATE INDEX f.tb ON t(b, c)",
        f"WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < {rows}) INSERT INTO f.t SELECT i, 'row ' || (i * 7919 % 1000), i / 8.0 FROM c",
        "SELECT count(*), sum(c) FROM f.t", Check("new.db", SOUND), Check("new.db", "PRAGMA page_size"), Check("new.db", "SELECT * FROM t ORDER BY a"),
        Check("new.db", "SELECT b, c FROM t INDEXED BY tb WHERE b LIKE 'row 1%' ORDER BY b, c"), Check("new.db", "SELECT type, name, sql FROM sqlite_schema"), Check("new.db", "PRAGMA encoding"),
        *content(r, 120), "PRAGMA user_version = 77", "VACUUM INTO 'copy.db'", Check("copy.db", SOUND), *(Check("copy.db", q.format("")) for q in seen), Check("copy.db", "PRAGMA user_version"),
        "VACUUM INTO 'copy.db'", "VACUUM f INTO 'second.db'", Check("second.db", SOUND), Check("second.db", "SELECT count(*), sum(c) FROM t"), "DELETE FROM item",
        "ATTACH 'copy.db' AS g", *(q.format("g.") for q in seen), "SELECT count(*) FROM item"]


def commits(r, i):
    """What is in the files after transactions that end well and badly."""
    n = r.randint(100, 900)
    see = "SELECT * FROM t ORDER BY a"
    return [Make("a.db", [f"PRAGMA page_size = {r.choice([512, 4096])}", "CREATE TABLE t(a INTEGER PRIMARY KEY, b UNIQUE)", f"INSERT INTO t VALUES (1, {n}), (2, {n + 1})"]),
            "ATTACH 'a.db' AS a", "ATTACH 'b.db' AS b", "CREATE TABLE b.t(a INTEGER PRIMARY KEY, b)", "INSERT INTO b.t SELECT * FROM a.t", Check("b.db", see),
            "BEGIN", f"INSERT INTO a.t VALUES (3, {n + 2})", "INSERT INTO b.t VALUES (3, 'x')", Check("a.db", see), "ROLLBACK", Check("a.db", see), Check("b.db", see),
            "BEGIN", f"INSERT INTO a.t VALUES (4, {n + 3})", "SAVEPOINT s", "INSERT INTO a.t VALUES (5, 'gone')", "DELETE FROM b.t", "ROLLBACK TO s", "INSERT INTO b.t VALUES (6, 'kept')", "COMMIT",
            Check("a.db", see), Check("b.db", see), f"INSERT INTO a.t VALUES (7, 'new'), (8, {n})", Check("a.db", see), "SELECT * FROM a.t ORDER BY a",
            f"INSERT OR REPLACE INTO a.t VALUES (9, {n})", Check("a.db", see), "BEGIN", "CREATE TABLE a.u(x)", "DROP TABLE b.t", "ROLLBACK", Check("a.db", SCHEMA.format("")), Check("b.db", SCHEMA.format("")),
            "BEGIN", "DETACH a", "COMMIT", "SELECT t.b FROM a.t JOIN b.t AS q USING (a) ORDER BY 1", "SELECT count(*) FROM t", "CREATE TABLE t(z)", "SELECT count(*) FROM t", "DETACH a", "ATTACH 'a.db' AS other",
            "SELECT * FROM other.t ORDER BY a", "DELETE FROM other.t WHERE a > 4", Check("a.db", see), Check("a.db", SOUND), Check("b.db", SOUND)]


def json_(r, i):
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
            f"SELECT json_array({n[0]}, 2.5, NULL, 'q', json('{{}}')), json_object('k', {n[1]}, 'm', json_array(1, 'z'))"]


def walk(r, i):
    """json_each, json_tree and the aggregates."""
    n = [r.randint(1, 99) for _ in range(6)]
    doc = f'{{"a":{n[0]},"b":[{n[1]},{n[2]},{{"c":null,"d":"x{n[3]}"}}],"e":{{"f":true,"g k":{n[4]}.5}}}}'
    return ["CREATE TABLE d(id INTEGER PRIMARY KEY, j TEXT)", f"INSERT INTO d VALUES (1, '{doc}'), (2, '[{n[0]},[{n[1]},\"s\"],{{}}]'), (3, '{n[5]}')",
            "SELECT d.id, key, value, type, atom, fullkey, path FROM d, json_each(d.j) ORDER BY d.id, fullkey",
            "SELECT d.id, key, value, type, atom, fullkey, path FROM d, json_tree(d.j) ORDER BY d.id, fullkey",
            "SELECT fullkey, atom FROM d, json_tree(d.j, '$.b') WHERE d.id = 1 AND atom IS NOT NULL ORDER BY fullkey",
            f"SELECT sum(value), count(*) FROM json_each('[{n[0]},{n[1]},2,4.5]')", "SELECT value FROM d, json_each(d.j, '$.b') WHERE d.id = 1 ORDER BY key",
            f"SELECT id FROM d WHERE EXISTS (SELECT 1 FROM json_tree(d.j) WHERE atom = {n[1]}) ORDER BY id",
            "SELECT d.id, count(e.key), total(e.value) FROM d LEFT JOIN json_each(d.j) AS e ON e.type = 'integer' GROUP BY d.id ORDER BY d.id",
            "SELECT json_group_array(x) FROM (SELECT column1 AS x FROM (VALUES (1), ('b'), (NULL), (2.5)))",
            "SELECT json_group_object(k, v) FROM (SELECT 'a' AS k, 1 AS v UNION ALL SELECT 'b', 2.5)", "SELECT json_group_array(json(j)) FROM d",
            "UPDATE d SET j = json_set(j, '$.a', (SELECT count(*) FROM json_each(d.j, '$.b'))) WHERE id = 1", "SELECT j FROM d ORDER BY id",
            "SELECT json_each.value FROM json_each('{x')", "SELECT json_valid(j), json_error_position('[1,2'), json_type(j) FROM d ORDER BY id"]


def keys(r, i):
    act, back = r.choice(["CASCADE", "SET NULL", "SET DEFAULT"]), r.choice(["CASCADE", "SET NULL"])
    see, both = "SELECT * FROM kid ORDER BY id", "SELECT * FROM leaf ORDER BY id"
    return ["PRAGMA foreign_keys = ON", "PRAGMA foreign_keys", "CREATE TABLE dad(id INTEGER PRIMARY KEY, code TEXT UNIQUE)",
            f"CREATE TABLE kid(id INTEGER PRIMARY KEY, dad INT DEFAULT 1 REFERENCES dad ON DELETE {act} ON UPDATE CASCADE, code TEXT REFERENCES dad(code) ON UPDATE {back})",
            "INSERT INTO dad VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd')", "INSERT INTO kid VALUES (10, 2, NULL), (11, 2, NULL), (12, 3, 'c'), (13, 4, 'd')", see,
            "INSERT INTO kid VALUES (14, 99, NULL)", see, "DELETE FROM dad WHERE id = 2", see, "UPDATE dad SET id = 30, code = 'cc' WHERE id = 3", see, "DELETE FROM dad WHERE id = 4", see,
            "SELECT * FROM dad ORDER BY id", "UPDATE kid SET dad = 77 WHERE id = 12", see, "INSERT INTO kid VALUES (15, NULL, 'zz')", see, "INSERT OR IGNORE INTO kid VALUES (17, 98, NULL)", see,
            "CREATE TABLE late(id INT REFERENCES dad(id) DEFERRABLE INITIALLY DEFERRED)", "BEGIN", "INSERT INTO late VALUES (50)", "INSERT INTO dad VALUES (50, 'z')", "COMMIT", "SELECT * FROM late",
            "BEGIN", "INSERT INTO late VALUES (60)", "COMMIT", "SELECT count(*) FROM late", "ROLLBACK", "SELECT * FROM late",
            "CREATE TABLE node(a INT, b INT, up_a INT, up_b INT, PRIMARY KEY(a, b), FOREIGN KEY(up_a, up_b) REFERENCES node(a, b) ON DELETE CASCADE ON UPDATE CASCADE)",
            f"INSERT INTO node VALUES (1, {i}, NULL, NULL), (2, {i}, 1, {i}), (3, {i}, 2, {i}), (4, {i}, 9, NULL), (5, {i}, NULL, NULL)", "SELECT * FROM node ORDER BY a",
            f"UPDATE node SET b = {i + 100} WHERE a = 1", "SELECT * FROM node ORDER BY a", "DELETE FROM node WHERE a = 2", "SELECT * FROM node ORDER BY a", "INSERT INTO node VALUES (6, 6, 7, 7)", "SELECT count(*) FROM node",
            "CREATE TABLE leaf(id INTEGER PRIMARY KEY, k INT REFERENCES kid(id) ON DELETE RESTRICT)", "INSERT INTO leaf VALUES (1, 12)", "DELETE FROM kid WHERE id = 12", see, "DELETE FROM kid WHERE id = 13", see, both,
            "CREATE TRIGGER gone AFTER DELETE ON kid BEGIN INSERT INTO leaf VALUES (old.id + 100, NULL); END", "DELETE FROM kid WHERE id <> 12", both, "DROP TABLE dad", "SELECT count(*) FROM dad",
            "PRAGMA foreign_keys = OFF", "INSERT INTO kid VALUES (16, 99, NULL)", see, "SELECT \"table\", rowid, parent, fkid FROM pragma_foreign_key_check('kid') ORDER BY rowid, fkid",
            "SELECT id, seq, \"table\", \"from\", \"to\", on_update, on_delete, match FROM pragma_foreign_key_list('kid') ORDER BY id, seq"]


def shelf(r, options=""):
    rows = ", ".join(f"({n}, '{text(r, r.randint(1, 4))}', '{text(r, r.randint(4, 40))}')" for n in range(1, 41))
    return [f"CREATE VIRTUAL TABLE s USING fts5(title, body{options})", f"INSERT INTO s(rowid, title, body) VALUES {rows}"]


def search(r, i):
    """Which rows match, for every form of an FTS5 query."""
    a, b, c, d = r.sample(WORDS, 4)
    queries = [a, f"{a} {b}", f"{a} AND {b}", f"{a} OR {b}", f"{a} NOT {b}", f"({a} OR {b}) AND {c}", f'"{a} {b}"', f"{a} + {b}", f"{a[:3]}*", f'"{a} {b[:2]}" *', f"title : {a}", f"body : ({a} OR {c})",
               f"{{title body}} : {b}", f"- title : {d}", f"^{a}", f"title : ^{c}", f"NEAR({a} {b}, 5)", f"NEAR({a} {c} {d}, 12)", a.upper(), f"{a} OR", "none"]
    options = ["", ", tokenize = 'porter ascii'", ", tokenize = 'trigram'", ", prefix = '2 3'"][i % 4]
    return shelf(r, options) + [f"SELECT rowid FROM s WHERE s MATCH '{q}' ORDER BY rowid" for q in queries] + [
        f"SELECT count(*) FROM s('{a}')", f"SELECT rowid FROM s WHERE title MATCH '{b}' ORDER BY rowid", f"SELECT rowid FROM s WHERE s = '{c}' AND rowid > 10 ORDER BY rowid DESC", "SELECT rowid, title FROM s WHERE rowid IN (3, 5)",
        f"UPDATE s SET body = 'changed {d} words' WHERE rowid < 8", f"SELECT rowid FROM s('{d}') ORDER BY rowid", "DELETE FROM s WHERE rowid % 3 = 0", f"SELECT rowid FROM s('{a} OR {d}') ORDER BY rowid",
        "BEGIN", "INSERT INTO s VALUES ('Zebra crossing', 'CAFÉ at night')", "ROLLBACK", "SELECT count(*) FROM s('zebra')", "INSERT INTO s VALUES ('Zebra crossing', 'CAFÉ at night')", "SELECT title, body FROM s('cafe')", "SELECT title FROM s('zebra')",
        "INSERT INTO s(s) VALUES ('optimize')", "INSERT INTO s(s) VALUES ('integrity-check')", "SELECT count(*), sum(length(body)) FROM s", "CREATE TABLE more(id INTEGER PRIMARY KEY, w TEXT)", f"INSERT INTO more VALUES (1, '{a}'), (2, '{b}')",
        "SELECT more.id, count(s.rowid) FROM more JOIN s ON s MATCH more.w GROUP BY more.id ORDER BY 1"]


def ranking(r, i):
    """bm25(), highlight(), snippet() and the order they give."""
    a, b, c = r.sample(WORDS, 3)
    q = [a, f"{a} OR {b}", f'"{a}" OR {c[:3]}*']
    return shelf(r, ["", ", tokenize = 'porter unicode61'"][i % 2]) + [s for m in q for s in (
        f"SELECT rowid, bm25(s) FROM s WHERE s MATCH '{m}' ORDER BY rowid", f"SELECT rowid, rank FROM s WHERE s MATCH '{m}' ORDER BY rank, rowid LIMIT 10",
        f"SELECT rowid, bm25(s, 10.0, 0.5) AS x FROM s WHERE s MATCH '{m}' ORDER BY x, rowid LIMIT 10", f"SELECT rowid, highlight(s, 1, '<b>', '</b>') FROM s WHERE s MATCH '{m}' ORDER BY rowid",
        f"SELECT rowid, snippet(s, 1, '[', ']', '...', {r.randint(4, 12)}) FROM s WHERE s MATCH '{m}' ORDER BY rowid", f"SELECT rowid, snippet(s, -1, '<', '>', '~', 6) FROM s('{m}') ORDER BY rowid")] + [
        f"SELECT rowid, highlight(s, 0, '*', '*') FROM s('title : {a}') ORDER BY rowid", "INSERT INTO s(s, rank) VALUES ('rank', 'bm25(5.0, 1.0)')", f"SELECT rowid, rank FROM s('{b}') ORDER BY rank, rowid",
        "CREATE TABLE src(id INTEGER PRIMARY KEY, title, body)", "INSERT INTO src SELECT rowid, title, body FROM s", "CREATE VIRTUAL TABLE x USING fts5(title, body, content = 'src', content_rowid = 'id')",
        f"SELECT count(*) FROM x('{a}')", "INSERT INTO x(x) VALUES ('rebuild')", f"SELECT rowid, highlight(x, 1, '<', '>') FROM x('{a}') ORDER BY rowid",
        "CREATE VIRTUAL TABLE voc USING fts5vocab(s, 'row')", "SELECT term, doc, cnt FROM voc ORDER BY term", "CREATE VIRTUAL TABLE col USING fts5vocab(s, 'col')", f"SELECT term, col, doc, cnt FROM col WHERE term >= '{b[:2]}' ORDER BY term, col LIMIT 12"]


def boxes(r, i):
    def box():
        x, y = r.randint(-400, 400) / 8, r.randint(-400, 400) / 8
        return x, x + r.randint(0, 80) / 8, y, y + r.randint(0, 80) / 8
    rows = ", ".join(f"({n}, {', '.join(map(str, box()))}, 'n{n}')" for n in range(1, 151))
    asks = [box() for _ in range(6)]
    return ["CREATE VIRTUAL TABLE m USING rtree(id, x0, x1, y0, y1, +name TEXT)", f"INSERT INTO m VALUES {rows}",
            *(f"SELECT id, name FROM m WHERE x1 >= {a - 9} AND x0 <= {b + 9} AND y1 >= {c - 9} AND y0 <= {d + 9} ORDER BY id" for a, b, c, d in asks),
            *(f"SELECT id FROM m WHERE x0 >= {a - 20} AND x1 <= {b + 20} AND y0 >= {c - 20} AND y1 <= {d + 20} ORDER BY id" for a, b, c, d in asks),
            "SELECT * FROM m WHERE id = 7", "INSERT INTO m VALUES (500, 5, 1, 0, 1, 'bad')", "SELECT count(*) FROM m", "INSERT INTO m VALUES (7, 0, 1, 0, 1, 'twice')", "INSERT OR REPLACE INTO m VALUES (7, 0, 1, 0, 1, 'new')", "SELECT * FROM m WHERE id = 7",
            "UPDATE m SET x1 = x1 + 100 WHERE id < 20", "SELECT id, x0, x1 FROM m WHERE x1 > 90 ORDER BY id", "DELETE FROM m WHERE y0 < 0", "SELECT count(*), min(x0), max(y1) FROM m", "SELECT rtreecheck('m')",
            "CREATE VIRTUAL TABLE k USING rtree_i32(id, a, b)", "INSERT INTO k VALUES (NULL, 1.9, 5.2), (NULL, -3, 4)", "SELECT id, a, typeof(a), b FROM k ORDER BY id",
            "SELECT m.id, k.id FROM m JOIN k ON m.x0 >= k.a AND m.x1 <= k.b ORDER BY 1, 2", "CREATE VIRTUAL TABLE z USING rtree(id, a)", "DROP TABLE m", "SELECT count(*) FROM m"]


GROUPS = {"read": read, "change": change, "create": create, "commits": commits, "json": json_, "walk": walk, "keys": keys, "search": search, "ranking": ranking,
          "boxes": boxes}


def sequences(seed):
    return [(f"{name}-{i}", make(random.Random(f"{seed}-{name}-{i}"), i)) for name, make in GROUPS.items() for i in range(VARIANTS)]
