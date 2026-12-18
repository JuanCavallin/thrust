//! Learning contracts (schema v14): the failure ledger tables and the memory evidence columns
//! migrate onto an older DB, and `thrust failures ls` / `thrust plan recall` run on an empty
//! one.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use thrust_board::service::{Service, failures, recall};
use thrust_core::failures::{FailureEvent, FailureKind};
use thrust_store::{OpenMode, SCHEMA_VERSION, Store, rusqlite};

fn columns(c: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut st = c
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
        .unwrap();
    st.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A DB at the previous version, with one agent memory item, upgrades: the item keeps its row
/// and reads as source 'agent', not superseded, no downvotes; the ledger tables exist.
#[test]
fn previous_version_db_migrates_to_the_learning_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let prev = SCHEMA_VERSION - 1;
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in &thrust_store::MIGRATIONS[..prev as usize] {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(&format!(
            "INSERT INTO meta (key, value) VALUES ('version', '{prev}');
             INSERT INTO memory_items (id, repo_root, origin_board_id, origin_task_id, kind,
               title, body, proposed_by, created_at, updated_at)
               VALUES ('m1', '/r/.git', 'b1', 't1', 'fact', 'a title', 'a body', 's', 'x', 'x');"
        ))
        .unwrap();
    }
    let store = Store::open(&path, OpenMode::ReadWrite).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .write(|tx| {
            let cols = columns(tx, "memory_items");
            assert_eq!(
                &cols[cols.len() - 3..],
                ["source", "superseded_by", "downvotes"]
            );
            let row: (String, Option<String>, i64) = tx.query_row(
                "SELECT source, superseded_by, downvotes FROM memory_items WHERE id = 'm1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(row, ("agent".to_owned(), None, 0));
            // The tier is checked.
            assert!(
                tx.execute(
                    "UPDATE memory_items SET source = 'guess' WHERE id = 'm1'",
                    []
                )
                .is_err()
            );
            tx.execute(
                "UPDATE memory_items SET source = 'failure' WHERE id = 'm1'",
                [],
            )?;
            for t in [
                "failure_signatures",
                "failure_resolutions",
                "failure_exposures",
            ] {
                assert!(!columns(tx, t).is_empty(), "{t} exists");
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    assert!(thrust_store::backup_path(&path, prev).exists());
}

#[test]
fn record_failure_is_idempotent_per_task_and_merges_tests() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, false);
    let mut ev = FailureEvent {
        repo_root: "/r/.git".into(),
        kind: FailureKind::GateRed,
        signature: "test a failed".into(),
        task_id: "t1".into(),
        tests: vec!["a".into()],
        flaky: false,
    };
    failures::record_failure(&svc, &ev).unwrap();
    ev.tests = vec!["b".into(), "a".into()];
    ev.flaky = true;
    failures::record_failure(&svc, &ev).unwrap();
    ev.flaky = false;
    failures::record_failure(&svc, &ev).unwrap();
    let (n, tests, flaky): (i64, String, i64) = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*), max(tests_json), max(flaky) FROM failure_signatures",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert_eq!((n, tests.as_str(), flaky), (1, r#"["a","b"]"#, 1));
    // Stubs answer empty until their tasks land.
    assert!(
        recall::recall(&svc, "/r/.git", "x", None, 3)
            .unwrap()
            .is_empty()
    );
}

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

fn json_ok(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"))
}

#[test]
fn failures_ls_and_plan_recall_run_on_an_empty_db() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    drop(Store::open(&db, OpenMode::ReadWrite).unwrap());
    let v = json_ok(&thrust(dir.path(), &db, &["failures", "ls", "--json"]));
    assert_eq!(v["known"], serde_json::json!([]), "{v}");
    let v = json_ok(&thrust(dir.path(), &db, &["plan", "recall", "x", "--json"]));
    assert_eq!(v["cards"], serde_json::json!([]), "{v}");
    let o = thrust(dir.path(), &db, &["failures", "ls"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("no known failures"));
    // No DB: still empty, and none is created.
    let none = dir.path().join("none.sqlite");
    let v = json_ok(&thrust(dir.path(), &none, &["failures", "ls", "--json"]));
    assert_eq!(v["known"], serde_json::json!([]));
    assert!(!none.exists());
    // Recall needs text.
    let o = thrust(dir.path(), &db, &["plan", "recall", "--json"]);
    assert_eq!(o.status.code(), Some(2));
}
