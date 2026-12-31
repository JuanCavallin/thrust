use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use serde_json::json;
use thrust_store::{EventType, OpenMode, SCHEMA_VERSION, Store, StoreError};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/node-v3.sqlite")
}

fn meta(store: &Store, key: &str) -> Option<String> {
    store
        .read(|c| {
            Ok(
                c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
                    .ok(),
            )
        })
        .unwrap()
}

fn insert_board(store: &Store, id: &str) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
                 VALUES (?1, '/r/.git', 't', 'running', 'x', 'x')",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Every row of `table`, as (column name, value) pairs in rowid order.
fn rows(conn: &rusqlite::Connection, table: &str, cols: &[String]) -> Vec<Vec<SqlValue>> {
    let sql = format!("SELECT {} FROM {table} ORDER BY rowid", cols.join(", "));
    let mut st = conn.prepare(&sql).unwrap();
    st.query_map([], |r| {
        (0..cols.len()).map(|i| r.get::<_, SqlValue>(i)).collect()
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn columns(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut st = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    st.query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

const V3_TABLES: &[&str] = &[
    "boards", "tasks", "events", "sessions", "evidence", "messages",
];

#[test]
fn fresh_db_reaches_the_current_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/dir/board.sqlite");
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(meta(&store, "claim_seq").as_deref(), Some("0"));
    let (jm, fk, bt, sync): (String, i64, i64, i64) = store
        .read(|c| {
            Ok((
                c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?,
                c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?,
                c.query_row("PRAGMA synchronous", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!((jm.as_str(), fk, bt, sync), ("wal", 1, 5000, 1));
    let has: i64 = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'merge_items'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(has, 1);
    drop(store);
    // Reopening an up-to-date file is a no-op.
    let store = Store::open(&path, OpenMode::NoCreate).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn opens_node_v3_db_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    std::fs::copy(fixture(), &path).unwrap();

    let before: Vec<(Vec<String>, Vec<Vec<SqlValue>>)> = {
        let c = rusqlite::Connection::open(&path).unwrap();
        let v: String = c
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(v, "3", "the fixture is a Node v3 file");
        V3_TABLES
            .iter()
            .map(|t| {
                let cols = columns(&c, t);
                let r = rows(&c, t, &cols);
                (cols, r)
            })
            .collect()
    };
    let counts: Vec<usize> = before.iter().map(|(_, r)| r.len()).collect();
    // boards, tasks, events, sessions, evidence, messages as made by make-node-v3.mjs.
    assert_eq!(counts, vec![2, 5, 30, 0, 2, 3]);

    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .read(|c| {
            for (t, (cols, want)) in V3_TABLES.iter().zip(&before) {
                assert_eq!(&rows(c, t, cols), want, "rows of {t} preserved");
            }
            let tokens: Vec<Option<i64>> = c
                .prepare("SELECT claim_token FROM tasks")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            assert_eq!(tokens.len(), 5);
            assert!(
                tokens.iter().all(Option::is_none),
                "existing claim_token NULL"
            );
            let modes: Vec<(String, String)> = c
                .prepare("SELECT mode, merge_approval FROM boards")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            assert!(modes.iter().all(|(m, a)| m == "shared" && a == "auto"));
            Ok(())
        })
        .unwrap();

    // The DDL is byte-for-byte Node's: a fresh Rust file has the same sqlite_master.
    let fresh = dir.path().join("fresh.sqlite");
    let fresh = Store::open(&fresh, OpenMode::ReadWrite).unwrap();
    let master = |s: &Store| -> Vec<(String, String, Option<String>)> {
        s.read(|c| {
            Ok(
                c.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?,
            )
        })
        .unwrap()
    };
    assert_eq!(master(&store), master(&fresh));

    // Appending continues each board's seq after the Node events.
    let board: String = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT board_id FROM events GROUP BY board_id ORDER BY MAX(seq) DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let seq = store
        .write(|tx| tx.append_event(&board, EventType::TaskNote, None, None, json!({})))
        .unwrap();
    assert_eq!(seq, 19);
}

#[test]
fn newer_db_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    drop(Store::open(&path, OpenMode::ReadWrite).unwrap());
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("UPDATE meta SET value = '99' WHERE key = 'version'", [])
            .unwrap();
    }
    for mode in [OpenMode::ReadWrite, OpenMode::NoCreate, OpenMode::ReadOnly] {
        let err = Store::open(&path, mode).err().expect("refused");
        assert!(
            matches!(
                err,
                StoreError::Newer {
                    file: 99,
                    binary: SCHEMA_VERSION
                }
            ),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("board database is newer than this binary"),
            "{err}"
        );
    }
    // Nothing was touched.
    let c = rusqlite::Connection::open(&path).unwrap();
    let v: String = c
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(v, "99");
}

#[test]
fn no_create_mode_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("home/.thrust");
    let path = sub.join("board.sqlite");
    for mode in [OpenMode::NoCreate, OpenMode::ReadOnly] {
        let err = Store::open(&path, mode).err().expect("missing file");
        assert!(matches!(err, StoreError::NotFound(_)), "{err:?}");
    }
    assert!(!path.exists());
    assert!(!sub.exists(), "no parent directory created");
    assert!(!sub.join("board.sqlite-wal").exists());
    assert!(!sub.join("board.sqlite-shm").exists());
}

#[test]
fn seq_contiguous_under_contention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    insert_board(&store, "b1");
    let barrier = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|t| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let s = Store::open(&path, OpenMode::NoCreate).unwrap();
                barrier.wait();
                (0..50)
                    .map(|i| {
                        s.write(|tx| {
                            tx.append_event(
                                "b1",
                                EventType::TaskNote,
                                None,
                                Some(&format!("s{t}")),
                                json!({ "i": i }),
                            )
                        })
                        .unwrap()
                    })
                    .collect::<Vec<i64>>()
            })
        })
        .collect();
    let mut seqs: Vec<i64> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=400).collect::<Vec<i64>>());
    let stored: Vec<i64> = store
        .read(|c| {
            Ok(
                c.prepare("SELECT seq FROM events WHERE board_id = 'b1' ORDER BY seq")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?,
            )
        })
        .unwrap();
    assert_eq!(stored, (1..=400).collect::<Vec<i64>>());
}

#[test]
fn nested_write_joins_outer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    insert_board(&store, "b1");

    // A nested write sees and commits with the outer one.
    let (a, b, t1, t2) = store
        .write(|tx| {
            let a = tx.append_event("b1", EventType::BoardCreated, None, None, json!({}))?;
            let (b, t1) = store.write(|inner| {
                let b = inner.append_event("b1", EventType::BoardStatus, None, None, json!({}))?;
                Ok((b, inner.next_claim_token()?))
            })?;
            Ok((a, b, t1, tx.next_claim_token()?))
        })
        .unwrap();
    assert_eq!((a, b, t1, t2), (1, 2, 1, 2));
    assert_eq!(meta(&store, "claim_seq").as_deref(), Some("2"));

    // An error in a nested write rolls back the whole outer transaction.
    let r: Result<(), StoreError> = store.write(|tx| {
        tx.append_event("b1", EventType::TaskNote, None, None, json!({}))?;
        tx.next_claim_token()?;
        store.write(|_| Err(StoreError::Invalid("boom".into())))
    });
    assert!(matches!(r, Err(StoreError::Invalid(_))));
    let n: i64 = store
        .read(|c| Ok(c.query_row("SELECT count(*) FROM events", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(meta(&store, "claim_seq").as_deref(), Some("2"));

    // After a failure the store is usable again, outside any transaction.
    let seq = store
        .write(|tx| tx.append_event("b1", EventType::TaskNote, None, None, json!({})))
        .unwrap();
    assert_eq!(seq, 3);
}

#[test]
fn busy_maps_to_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    store.set_busy_timeout(Duration::from_millis(200)).unwrap();

    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();

    let start = Instant::now();
    let r = store.write(|tx| tx.next_claim_token());
    let took = start.elapsed();
    assert!(matches!(r, Err(StoreError::Busy)), "{r:?}");
    assert!(
        took >= Duration::from_millis(150),
        "waited for the timeout: {took:?}"
    );
    assert!(
        took < Duration::from_secs(3),
        "gave up after the timeout: {took:?}"
    );

    other.execute_batch("COMMIT").unwrap();
    assert_eq!(store.write(|tx| tx.next_claim_token()).unwrap(), 1);
}

#[test]
fn read_only_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    drop(Store::open(&path, OpenMode::ReadWrite).unwrap());
    let ro = Store::open(&path, OpenMode::ReadOnly).unwrap();
    assert_eq!(ro.schema_version().unwrap(), SCHEMA_VERSION);
    let r = ro.write(|tx| tx.next_claim_token());
    assert!(matches!(r, Err(StoreError::ReadOnly)), "{r:?}");
}

#[test]
fn event_row_shape() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    insert_board(&store, "b1");
    store
        .write(|tx| {
            tx.append_event(
                "b1",
                EventType::TaskClaimed,
                Some("t1"),
                Some("s1"),
                json!({ "a": 1 }),
            )
        })
        .unwrap();
    let (at, ty, task, sess, data): (String, String, Option<String>, Option<String>, String) =
        store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT at, type, task_id, session_id, data_json FROM events",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })
            .unwrap();
    assert_eq!(ty, "task.claimed");
    assert_eq!((task.as_deref(), sess.as_deref()), (Some("t1"), Some("s1")));
    assert_eq!(data, r#"{"a":1}"#);
    // Same shape as JS `Date.prototype.toISOString()`.
    assert_eq!(at.len(), 24, "{at}");
    assert!(at.ends_with('Z') && at.as_bytes()[19] == b'.', "{at}");
}

#[test]
fn event_type_names_match_node() {
    let names: Vec<&str> = EventType::ALL.iter().map(|e| e.as_str()).collect();
    assert_eq!(names.len(), 44);
    assert_eq!(
        &names[41..],
        ["goal.added", "goal.status", "task.start_failed"]
    );
    assert_eq!(names[0], "board.created");
    assert_eq!(names[20], "related.shown");
    assert_eq!(
        &names[21..26],
        [
            "proposal.created",
            "proposal.accepted",
            "proposal.dismissed",
            "proposals.shown",
            "task.unblocked"
        ]
    );
    assert_eq!(
        &names[26..32],
        [
            "decision.raised",
            "decision.answered",
            "subplan.rejected",
            "expansion.degraded",
            "reeval.applied",
            "reeval.error"
        ]
    );
    assert_eq!(
        &names[32..],
        [
            "board.autoedit",
            "board.override",
            "plan.forecast",
            "route.admission",
            "route.merge",
            "session.restart",
            "tune.changed",
            "scaffold.landed",
            "scaffold.failed",
            "goal.added",
            "goal.status",
            "task.start_failed"
        ]
    );
    for e in EventType::ALL {
        assert_eq!(e.as_str().parse::<EventType>().unwrap(), *e);
    }
}

#[test]
fn no_create_refuses_a_file_without_board_schema() {
    let dir = tempfile::tempdir().unwrap();
    // A 0-byte file.
    let empty = dir.path().join("empty.sqlite");
    std::fs::write(&empty, b"").unwrap();
    let err = Store::open(&empty, OpenMode::NoCreate)
        .err()
        .expect("refused");
    assert!(matches!(err, StoreError::NotFound(_)), "{err:?}");
    assert_eq!(std::fs::metadata(&empty).unwrap().len(), 0, "left empty");
    assert!(!dir.path().join("empty.sqlite-wal").exists());

    // A SQLite file of something else (no meta table).
    let other = dir.path().join("other.sqlite");
    {
        let c = rusqlite::Connection::open(&other).unwrap();
        c.execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
    }
    let err = Store::open(&other, OpenMode::NoCreate)
        .err()
        .expect("refused");
    assert!(matches!(err, StoreError::NotFound(_)), "{err:?}");
    let c = rusqlite::Connection::open(&other).unwrap();
    let n: i64 = c
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "no board schema added");
}

#[test]
fn negative_version_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    drop(Store::open(&path, OpenMode::ReadWrite).unwrap());
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("UPDATE meta SET value = '-1' WHERE key = 'version'", [])
            .unwrap();
    }
    for mode in [OpenMode::ReadWrite, OpenMode::NoCreate, OpenMode::ReadOnly] {
        let err = Store::open(&path, mode).err().expect("refused");
        assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");
    }
}

#[test]
fn migrates_v1_to_latest_and_rewrites_repo_root() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(thrust_store::MIGRATIONS[0]).unwrap();
        c.execute("INSERT INTO meta (key, value) VALUES ('version', '1')", [])
            .unwrap();
        c.execute(
            "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
             VALUES ('b1', '/r/', 't', 'running', 'x', 'x')",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let (root, created_by, mode): (String, Option<String>, String) = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT repo_root, created_by_session, mode FROM boards WHERE id = 'b1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!(root, "/r/.git");
    assert_eq!(created_by, None);
    assert_eq!(mode, "shared");
}

#[test]
fn v4_db_migrates_to_v5() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..4] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '4');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
             INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
               updated_at) VALUES ('m1', 'b1', 't1', 1, 'thrust/a', 'abc', 'queued', 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .read(|c| {
            assert_eq!(
                columns(c, "runs"),
                [
                    "id",
                    "board_id",
                    "pid",
                    "started_at",
                    "ended_at",
                    "workers",
                    "adaptive_route"
                ]
            );
            assert_eq!(
                columns(c, "run_sessions"),
                [
                    "id",
                    "run_id",
                    "task_id",
                    "pid",
                    "worktree",
                    "started_at",
                    "ended_at",
                    "outcome",
                    "interruptions",
                    "plan_limit_requeues",
                    "tokens_in",
                    "tokens_out",
                    "cost_usd",
                    "last_text",
                    "cache_read_tokens",
                    "cache_creation_tokens",
                    "peak_ctx_tokens",
                    "turns",
                    "ctx_series_json",
                    "prompt_prefix_hash",
                    "executor",
                    "handoff_json"
                ]
            );
            let mode: String =
                c.query_row("SELECT mode FROM boards WHERE id = 'b1'", [], |r| r.get(0))?;
            assert_eq!(mode, "worktree", "v4 rows preserved");
            let items: i64 = c.query_row("SELECT count(*) FROM merge_items", [], |r| r.get(0))?;
            assert_eq!(items, 1);
            Ok(())
        })
        .unwrap();

    // A run and a session insert with the counters defaulting to 0, and go with their board.
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', 'b1', 42, 'x', 2)",
                [],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at)
                 VALUES ('s1', 'r1', 't1', 43, '/w', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let counters: (i64, i64) = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT interruptions, plan_limit_requeues FROM run_sessions WHERE id = 's1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(counters, (0, 0));
    store
        .write(|tx| {
            tx.execute("DELETE FROM boards WHERE id = 'b1'", [])?;
            Ok(())
        })
        .unwrap();
    let left: (i64, i64) = store
        .read(|c| {
            Ok((
                c.query_row("SELECT count(*) FROM runs", [], |r| r.get(0))?,
                c.query_row("SELECT count(*) FROM run_sessions", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(
        left,
        (0, 0),
        "runs and their sessions cascade with the board"
    );
}

#[test]
fn v6_tables_exist_and_fts_syncs() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("board.sqlite"), OpenMode::ReadWrite).unwrap();
    let fts_hits = |c: &rusqlite::Connection, term: &str| -> i64 {
        c.query_row(
            "SELECT count(*) FROM memory_fts WHERE memory_fts MATCH ?1",
            [term],
            |r| r.get(0),
        )
        .unwrap()
    };
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO memory_items (id, repo_root, origin_board_id, origin_task_id, kind,
                   title, body, proposed_by, created_at, updated_at)
                 VALUES ('m1', '/r/.git', 'b1', 't1', 'fact', 'Lexer', 'uses a tokenizer pass',
                   's1', 'x', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    store
        .read(|c| {
            let rowid: i64 = c.query_row(
                "SELECT rowid FROM memory_fts WHERE memory_fts MATCH 'tokenizer'",
                [],
                |r| r.get(0),
            )?;
            let item: i64 =
                c.query_row("SELECT rowid FROM memory_items WHERE id = 'm1'", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(rowid, item);
            let status: String =
                c.query_row("SELECT status FROM memory_items WHERE id = 'm1'", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(status, "quarantined", "default status");
            Ok(())
        })
        .unwrap();
    store
        .write(|tx| {
            tx.execute(
                "UPDATE memory_items SET body = 'uses a scanner pass' WHERE id = 'm1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    store
        .read(|c| {
            assert_eq!(fts_hits(c, "tokenizer"), 0, "old term gone after update");
            assert_eq!(fts_hits(c, "scanner"), 1);
            Ok(())
        })
        .unwrap();
    store
        .write(|tx| {
            tx.execute("DELETE FROM memory_items WHERE id = 'm1'", [])?;
            Ok(())
        })
        .unwrap();
    store
        .read(|c| {
            assert_eq!(fts_hits(c, "scanner"), 0, "gone after delete");
            for t in ["task_proposals", "memory_citations", "memory_exposures"] {
                c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| {
                    r.get::<_, i64>(0)
                })?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn v5_db_migrates_to_latest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..5] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '5');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
             INSERT INTO runs (id, board_id, pid, started_at, workers)
               VALUES ('r1', 'b1', 42, 'x', 2);",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .read(|c| {
            let runs: i64 = c.query_row("SELECT count(*) FROM runs", [], |r| r.get(0))?;
            assert_eq!(runs, 1, "v5 rows preserved");
            let route: String =
                c.query_row("SELECT adaptive_route FROM runs WHERE id='r1'", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(route, "off");
            let mode: String =
                c.query_row("SELECT mode FROM boards WHERE id = 'b1'", [], |r| r.get(0))?;
            assert_eq!(mode, "worktree");
            assert_eq!(
                columns(c, "memory_citations"),
                ["item_id", "path", "blob_sha"]
            );
            Ok(())
        })
        .unwrap();
}

/// The planner migration (v9, the spec's "schema v8") on a v7 and a v8 file: rows kept, boards
/// get the nesting columns with their defaults, and the new tables are usable.
#[test]
fn v7_and_v8_dbs_migrate_to_the_planner_schema() {
    for from in [7usize, 8] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.sqlite");
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            for sql in &thrust_store::MIGRATIONS[..from] {
                c.execute_batch(sql).unwrap();
            }
            c.execute_batch(&format!(
                "INSERT INTO meta (key, value) VALUES ('version', '{from}');
                 INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
                   VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
                 INSERT INTO tasks (id, board_id, key, title, acceptance, write_scope_json,
                   depends_on_json, status, created_at, updated_at, unblock_when)
                   VALUES ('t1', 'b1', 'k', 'T', 'a', '[]', '[]', 'blocked', 'x', 'x',
                   'needs:uv');"
            ))
            .unwrap();
        }
        let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
        assert_eq!(
            store.schema_version().unwrap(),
            SCHEMA_VERSION,
            "from v{from}"
        );
        store
            .write(|tx| {
                let (parent, depth, generation): (Option<String>, i64, i64) = tx.query_row(
                    "SELECT parent_task_id, depth, reeval_generation FROM boards WHERE id = 'b1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!((parent, depth, generation), (None, 0, 0));
                let until: String =
                    tx.query_row("SELECT unblock_when FROM tasks WHERE id = 't1'", [], |r| {
                        r.get(0)
                    })?;
                assert_eq!(until, "needs:uv", "v{from} rows preserved");
                assert_eq!(
                    columns(tx, "arch_cache"),
                    ["repo_key", "tree", "json", "created_at"]
                );
                assert_eq!(
                    columns(tx, "decisions"),
                    [
                        "id",
                        "board_id",
                        "task_id",
                        "question",
                        "options",
                        "default_choice",
                        "verdict",
                        "one_way",
                        "status",
                        "answer",
                        "why",
                        "created_at",
                        "answered_at"
                    ]
                );
                tx.execute(
                    "INSERT INTO arch_cache (repo_key, tree, json, created_at)
                     VALUES ('/r/.git', 'abc', '{}', 'x')",
                    [],
                )?;
                // One map per repo and tree.
                assert!(
                    tx.execute(
                        "INSERT INTO arch_cache (repo_key, tree, json, created_at)
                         VALUES ('/r/.git', 'abc', '{}', 'y')",
                        [],
                    )
                    .is_err()
                );
                tx.execute(
                    "INSERT INTO decisions (id, board_id, task_id, question, options, verdict,
                       one_way, status, created_at)
                     VALUES ('d_1', 'b1', 't1', 'q', '[\"a\"]', 'flag', 1, 'open', 'x')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);
        assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
        assert_eq!(
            version_of(&thrust_store::backup_path(&path, from as i64)),
            from.to_string(),
            "the pre-upgrade copy is kept"
        );
    }
}

/// v10 on a v9 file: rows kept, boards get `check_json` (NULL), and the outcome, verify-cache
/// and gate-step tables take rows with their keys enforced.
#[test]
fn v9_db_migrates_to_outcomes_and_gate_steps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..9] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '9');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
             INSERT INTO tasks (id, board_id, key, title, acceptance, write_scope_json,
               depends_on_json, status, created_at, updated_at)
               VALUES ('t1', 'b1', 'k', 'T', 'a', '[]', '[]', 'review', 'x', 'x');
             INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha,
               state, updated_at)
               VALUES ('m1', 'b1', 't1', 1, 'thrust/k', 'abc', 'running', 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let sql = "SELECT check_json FROM boards WHERE id = 'b1'";
            let check: Option<String> = tx.query_row(sql, [], |r| r.get(0))?;
            assert_eq!(check, None);
            assert_eq!(
                columns(tx, "task_outcomes"),
                [
                    "task_id",
                    "board_id",
                    "key",
                    "outcome",
                    "attempts",
                    "fix_of",
                    "gate_sha",
                    "reason",
                    "tokens_in",
                    "tokens_out",
                    "cost_usd",
                    "started_at",
                    "at"
                ]
            );
            assert_eq!(
                columns(tx, "verify_cache"),
                ["repo_key", "tree", "argv_json", "ok", "ms", "at"]
            );
            assert_eq!(
                columns(tx, "gate_steps"),
                [
                    "id", "item_id", "step", "ok", "ms", "cached", "detail", "at"
                ]
            );
            tx.execute(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, at)
                 VALUES ('t1', 'b1', 'k', 'landed', 'x')",
                [],
            )?;
            // One outcome per task, and only a known one.
            assert!(
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, at)
                     VALUES ('t1', 'b1', 'k', 'failed', 'y')",
                    [],
                )
                .is_err()
            );
            assert!(
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, at)
                     VALUES ('t2', 'b1', 'k2', 'red', 'y')",
                    [],
                )
                .is_err()
            );
            tx.execute(
                "INSERT INTO verify_cache (repo_key, tree, argv_json, ok, ms, at)
                 VALUES ('/r/.git', 'tree1', '[\"cargo\",\"test\"]', 1, 1200, 'x')",
                [],
            )?;
            assert!(
                tx.execute(
                    "INSERT INTO verify_cache (repo_key, tree, argv_json, ok, ms, at)
                     VALUES ('/r/.git', 'tree1', '[\"cargo\",\"test\"]', 0, 1, 'y')",
                    [],
                )
                .is_err()
            );
            tx.execute(
                "INSERT INTO gate_steps (item_id, step, ok, ms, at)
                 VALUES ('m1', 'verify', 1, 900, 'x')",
                [],
            )?;
            // Deleting the board takes its outcomes and its items' gate steps with it.
            tx.execute("DELETE FROM boards WHERE id = 'b1'", [])?;
            let left: i64 = tx.query_row(
                "SELECT (SELECT count(*) FROM task_outcomes) + (SELECT count(*) FROM gate_steps)",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(left, 0);
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
}

/// v11 on a v10 file: rows kept, and the gate-rule, gate-run, test-result and checkpoint tables
/// take rows with their keys enforced.
#[test]
fn v10_db_migrates_to_gate_rules_tests_and_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..10] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '10');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode,
               check_json)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree', '[\"cargo\"]');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let check: Option<String> =
                tx.query_row("SELECT check_json FROM boards WHERE id = 'b1'", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(check.as_deref(), Some("[\"cargo\"]"), "v10 rows preserved");
            assert_eq!(
                columns(tx, "gate_rules"),
                [
                    "id",
                    "repo_key",
                    "shape",
                    "verdict",
                    "source",
                    "clean_runs",
                    "tasks",
                    "strikes",
                    "provenance_json",
                    "created_at",
                    "revoked_at"
                ]
            );
            assert_eq!(
                columns(tx, "gate_runs"),
                [
                    "id",
                    "repo_key",
                    "shape",
                    "tier",
                    "outcome",
                    "task_id",
                    "session_id",
                    "detail_json",
                    "at"
                ]
            );
            assert_eq!(
                columns(tx, "test_results"),
                [
                    "merge_item",
                    "task_id",
                    "test_id",
                    "outcome",
                    "attempt",
                    "duration_ms",
                    "recorded_at"
                ]
            );
            assert_eq!(
                columns(tx, "checkpoints"),
                [
                    "task_id",
                    "attempt",
                    "ref_name",
                    "sha",
                    "reason",
                    "note_json",
                    "created_at"
                ]
            );
            let rule = "INSERT INTO gate_rules (repo_key, shape, verdict, source, provenance_json,
                          created_at) VALUES ('/r/.git', 'cargo test', 'allow', 'learned', '{}', ?1)";
            tx.execute(rule, ["x"])?;
            let (clean, tasks, strikes, revoked): (i64, i64, i64, Option<String>) = tx.query_row(
                "SELECT clean_runs, tasks, strikes, revoked_at FROM gate_rules",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!((clean, tasks, strikes, revoked), (0, 0, 0, None));
            // One rule per repo and shape.
            assert!(tx.execute(rule, ["y"]).is_err());
            tx.execute(
                "INSERT INTO gate_runs (repo_key, shape, tier, outcome, task_id, session_id,
                   detail_json, at)
                 VALUES ('/r/.git', 'cargo test', 'rule', 'allowed', 't1', 's1', '{}', 'x')",
                [],
            )?;
            let result = "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt,
                            duration_ms, recorded_at) VALUES ('m1', 't1', 'a::b', ?1, 1, NULL, 'x')";
            tx.execute(result, ["passed"])?;
            // A test may be recorded again (a rerun, another attempt).
            tx.execute(result, ["failed"])?;
            let cp = "INSERT INTO checkpoints (task_id, attempt, ref_name, sha, reason, note_json,
                        created_at)
                      VALUES ('t1', 1, 'refs/thrust/checkpoints/t1/1', 'abc', 'retry', '{}', 'x')";
            tx.execute(cp, [])?;
            // One checkpoint per task and attempt.
            assert!(tx.execute(cp, []).is_err());
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
    assert_eq!(
        version_of(&thrust_store::backup_path(&path, 10)),
        "10",
        "the pre-upgrade copy is kept"
    );
}

/// v12 on a v11 file: rows kept, and the scaffold and judge-shadow tables take rows.
#[test]
fn v11_db_migrates_to_scaffolds_and_judge_shadow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..11] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '11');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            assert_eq!(
                columns(tx, "scaffolds"),
                [
                    "id",
                    "board_id",
                    "plan_hash",
                    "ops_json",
                    "frozen_json",
                    "status",
                    "created_at",
                    "landed_at"
                ]
            );
            assert_eq!(
                columns(tx, "judge_shadow"),
                [
                    "id",
                    "board_id",
                    "task_id",
                    "subject",
                    "judged",
                    "actual",
                    "detail_json",
                    "at"
                ]
            );
            tx.execute(
                "INSERT INTO scaffolds (board_id, plan_hash, ops_json, frozen_json, status,
                   created_at) VALUES ('b1', 'h', '[]', '[]', 'planned', 'x')",
                [],
            )?;
            tx.execute(
                "INSERT INTO judge_shadow (board_id, task_id, subject, judged, actual,
                   detail_json, at) VALUES ('b1', 't1', 's', 'allow', 'allow', '{}', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
    assert_eq!(version_of(&thrust_store::backup_path(&path, 11)), "11");
}

/// v13 on a v12 file: session rows kept, the context columns added as NULL (unknown, not 0),
/// and the pre-upgrade copy kept.
#[test]
fn v12_db_migrates_to_session_context_columns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..12] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '12');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
             INSERT INTO runs (id, board_id, pid, started_at, workers)
               VALUES ('r1', 'b1', 1, 'x', 1);
             INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, tokens_in)
               VALUES ('s1', 'r1', 't1', '/w', 'x', 7);",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let cols = columns(tx, "run_sessions");
            assert_eq!(
                // The v12 columns, in order; later migrations append after them.
                &cols[cols.iter().position(|c| c == "cache_read_tokens").unwrap()..][..5],
                [
                    "cache_read_tokens",
                    "cache_creation_tokens",
                    "peak_ctx_tokens",
                    "turns",
                    "ctx_series_json"
                ]
            );
            let (tokens_in, nulls): (i64, i64) = tx.query_row(
                "SELECT tokens_in, (cache_read_tokens IS NULL) + (cache_creation_tokens IS NULL)
                   + (peak_ctx_tokens IS NULL) + (turns IS NULL) + (ctx_series_json IS NULL)
                 FROM run_sessions WHERE id = 's1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(tokens_in, 7, "v12 rows preserved");
            assert_eq!(nulls, 5, "unknown is NULL, never 0");
            tx.execute(
                "UPDATE run_sessions SET cache_read_tokens = 100, cache_creation_tokens = 20,
                   peak_ctx_tokens = 130, turns = 3, ctx_series_json = '[10,130,90]'
                 WHERE id = 's1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
    assert_eq!(version_of(&thrust_store::backup_path(&path, 12)), "12");
}

/// v15 on a v14 file: the `(repo_key, shape)` index on `gate_runs`, rows kept, and the gate's
/// per-shape totals read through it.
#[test]
fn v14_db_gains_the_gate_runs_shape_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..14] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '14');
             INSERT INTO gate_runs (repo_key, shape, tier, outcome, task_id, session_id,
                                    detail_json, at)
               VALUES ('/r/.git', 'cargo test', 'T2', 'clean', 't1', 's1', '{}', 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .read(|c| {
            let rows: i64 = c.query_row("SELECT count(*) FROM gate_runs", [], |r| r.get(0))?;
            assert_eq!(rows, 1, "v14 rows preserved");
            let cols: String = c.query_row(
                "SELECT group_concat(name) FROM pragma_index_info('gate_runs_shape')",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(cols, "repo_key,shape");
            // The query `observe()` runs after every contained call.
            let plan: String = c.query_row(
                "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM gate_runs
                  WHERE repo_key = '/r/.git' AND shape = 'cargo test' AND tier = 'T2'",
                [],
                |r| r.get(3),
            )?;
            assert!(plan.contains("gate_runs_shape"), "{plan}");
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
    assert_eq!(version_of(&thrust_store::backup_path(&path, 14)), "14");
}

/// v16 on a v15 file: sessions keep their rows and get a NULL prompt prefix hash (unrecorded,
/// never an empty string), and the column takes a value.
#[test]
fn v15_db_gains_the_prompt_prefix_hash_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..15] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '15');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at, mode)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x', 'worktree');
             INSERT INTO runs (id, board_id, pid, started_at, workers)
               VALUES ('r1', 'b1', 1, 'x', 1);
             INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, tokens_in)
               VALUES ('s1', 'r1', 't1', '/w', 'x', 7);",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            // Later migrations append after it.
            assert!(columns(tx, "run_sessions").contains(&"prompt_prefix_hash".to_owned()));
            let (tokens_in, hash): (i64, Option<String>) = tx.query_row(
                "SELECT tokens_in, prompt_prefix_hash FROM run_sessions WHERE id = 's1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(
                (tokens_in, hash),
                (7, None),
                "v15 rows preserved, unrecorded"
            );
            tx.execute(
                "UPDATE run_sessions SET prompt_prefix_hash = 'abc' WHERE id = 's1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    drop(store);
    assert_eq!(version_of(&path), SCHEMA_VERSION.to_string());
    assert_eq!(version_of(&thrust_store::backup_path(&path, 15)), "15");
}

fn version_of(path: &Path) -> String {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Upgrading an existing file first copies it to `<db>.v<old>.bak`, since from v4 on the Node
/// plugin refuses the upgraded file and the copy is the only way back.
#[test]
fn upgrade_backs_up_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    std::fs::copy(fixture(), &path).unwrap();

    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    drop(store);

    let bak = thrust_store::backup_path(&path, 3);
    assert_eq!(bak, dir.path().join("board.sqlite.v3.bak"));
    assert_eq!(version_of(&bak), "3", "the backup is the pre-upgrade file");
    let c = rusqlite::Connection::open(&bak).unwrap();
    let tasks: i64 = c
        .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tasks, 5, "the backup holds the board's rows");
    drop(c);

    // Only the backup is left beside the database: no temp snapshot.
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
        .collect();
    names.sort();
    assert_eq!(names, ["board.sqlite", "board.sqlite.v3.bak"]);
}

/// A new file has nothing to keep, and an existing backup is never overwritten.
#[test]
fn backup_skips_fresh_files_and_keeps_an_existing_copy() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh.sqlite");
    drop(Store::open(&fresh, OpenMode::ReadWrite).unwrap());
    assert!(!thrust_store::backup_path(&fresh, 0).exists());

    let path = dir.path().join("board.sqlite");
    std::fs::copy(fixture(), &path).unwrap();
    let bak = thrust_store::backup_path(&path, 3);
    std::fs::write(&bak, b"earlier backup").unwrap();
    drop(Store::open(&path, OpenMode::ReadWrite).unwrap());
    assert_eq!(std::fs::read(&bak).unwrap(), b"earlier backup");
}

#[test]
fn v16_db_migrates_existing_tasks_to_claude() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..16] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '16');
             INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
               VALUES ('b1', '/r/.git', 't', 'running', 'x', 'x');
             INSERT INTO tasks (id, board_id, key, title, acceptance, write_scope_json,
               depends_on_json, status, created_at, updated_at)
               VALUES ('t1', 'b1', 'a', 'A', 'ok', '[]', '[]', 'ready', 'x', 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let (by, ex): (String, String) = tx.query_row(
                "SELECT created_by, executor FROM tasks WHERE id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!((by.as_str(), ex.as_str()), ("claude", "claude"));
            assert!(
                tx.execute("UPDATE tasks SET executor = 'gemini' WHERE id = 't1'", [])
                    .is_err()
            );
            let pause = "INSERT INTO usage_pauses (board_id, provider, until_at, reason, decision)
                         VALUES ('b1', 'codex', 'z', ?1, 'pending')";
            tx.execute(pause, ["usage_limit"])?;
            assert!(tx.execute(pause, ["quota"]).is_err());
            Ok(())
        })
        .unwrap();
}

/// v20 rebuilds `failure_resolutions` so a landing can stand in for the task.
#[test]
fn v19_db_keeps_its_resolutions_and_takes_landings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..19] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO meta (key, value) VALUES ('version', '19');
             INSERT INTO failure_resolutions (id, repo_root, signature, task_id, commit_sha,
               paths_json, blobs_json, tests_flipped_json, failed_reuse, at)
               VALUES (7, '/r', 's', 't1', 'c', '[\"a\"]', '{\"a\":\"b\"}', '[\"t\"]', 1, 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let kept: String = tx.query_row(
                "SELECT id || repo_root || signature || task_id || commit_sha || paths_json
                   || blobs_json || tests_flipped_json || failed_reuse || at
                   || coalesce(landing_sha, '-') FROM failure_resolutions",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(kept, r#"7/rst1c["a"]{"a":"b"}["t"]1x-"#);
            let add = "INSERT INTO failure_resolutions
                         (repo_root, signature, task_id, landing_sha, commit_sha, paths_json, at)
                       VALUES ('/r', 's', ?1, ?2, 'd', '[]', 'x')";
            tx.execute(add, (None::<&str>, Some("d")))?;
            assert!(tx.execute(add, (None::<&str>, Some("d"))).is_err());
            assert!(tx.execute(add, (None::<&str>, None::<&str>)).is_err());
            Ok(())
        })
        .unwrap();
}

#[test]
fn v24_db_keeps_its_merges_and_takes_an_unattended_board() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..24] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO meta (key, value) VALUES ('version', '24');
             INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
               updated_at) VALUES ('5', 'b', 't', 1, 'thrust/x', 'h', 'queued', 'x');",
        )
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .read(|c| {
            let kept: String = c.query_row(
                "SELECT id || task_id || branch || state || coalesce(hold_kind, '-')
                   FROM merge_items",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(kept, "5tthrust/xqueued-");
            for table in [
                "request_goals",
                "findings",
                "hold_reviews",
                "controller_calls",
                "imported_failures",
            ] {
                let n: i64 =
                    c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
                assert_eq!(n, 0, "{table}");
            }
            Ok(())
        })
        .unwrap();
}
