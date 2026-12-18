//! `thrust stats export`: anonymized outcomes, repo-specific and general findings apart.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::*;
use serde_json::{Value, json};
use thrust_core::plan::PlannedTask;
use thrust_store::rusqlite;

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        // Any proxy would be used by a network call; the export makes none.
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .output()
        .unwrap()
}

fn ok(o: &Output) -> String {
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    out
}

/// Three landed tasks (`b` on its second gate attempt) and one failed, all with secret-looking
/// titles and scopes.
fn seeded(f: &Fixture) {
    let tasks: Vec<PlannedTask> = ["a", "b", "c", "d"]
        .iter()
        .map(|k| {
            let mut t = planned_in(k, &[], &format!("secretdir{k}"));
            t.title = format!("TOP SECRET TITLE {k}");
            t.extra.insert("tier".into(), json!("cheap"));
            t
        })
        .collect();
    let board = create(&f.svc(), "repo", "SECRET BOARD", tasks, None)
        .board
        .id;
    let view = f.svc().show(&board).unwrap();
    f.store
        .write(|tx| {
            for t in &view.tasks {
                let (outcome, attempts) = match t.key.as_str() {
                    "b" => ("landed", 2),
                    "d" => ("failed", 1),
                    _ => ("landed", 1),
                };
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts,
                       tokens_in, tokens_out, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 100, 10, ?6)",
                    rusqlite::params![t.id, board, t.key, outcome, attempts, T0],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn export_is_anonymized_and_split() {
    let f = setup();
    seeded(&f);
    let out = ok(&thrust(f.dir.path(), &f.path(), &["stats", "export"]));
    for secret in ["SECRET", "secretdir", "src/", "task-", "\"a\""] {
        assert!(!out.contains(secret), "{secret} leaked: {out}");
    }
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["version"], 1);
    let rows = v["repoSpecific"]["outcomes"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{v}");
    for r in rows {
        let scope = r["scope"].as_array().unwrap();
        assert_eq!(scope.len(), 1);
        assert_eq!(scope[0].as_str().unwrap().len(), 16, "hashed: {r}");
        assert_eq!(r["tokensIn"], 100);
    }
    let g = &v["general"];
    assert_eq!(
        (g["tasks"].as_u64(), g["landed"].as_u64()),
        (Some(4), Some(3))
    );
    assert_eq!(g["firstTry"]["tasks"], 4);
    assert_eq!(g["firstTry"]["firstTry"], 2);
    assert_eq!(g["firstTry"]["firstTryRate"], 0.5);
    assert_eq!(g["byTier"]["cheap"]["tasks"], 4);
    assert_eq!(g["fixTaskShare"], 0.0);
    // The two paths whose tasks went red or retried are the hot ones.
    let hot = v["repoSpecific"]["hotPaths"].as_array().unwrap();
    assert_eq!(hot.len(), 2, "{v}");
    assert!(hot.iter().all(|h| h["bad"] == 1));

    // --out writes the file and prints a summary.
    let file = f.dir.path().join("export.json");
    let o = thrust(
        f.dir.path(),
        &f.path(),
        &["stats", "export", "--out", "export.json", "--json"],
    );
    let s: Value = serde_json::from_str(ok(&o).trim()).unwrap();
    assert_eq!(s["tasks"], 4);
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["general"]["tasks"], 4);
    assert!(!std::fs::read_to_string(&file).unwrap().contains("SECRET"));
}

#[test]
fn export_without_a_db_never_creates_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("board.sqlite");
    let o = thrust(dir.path(), &db, &["stats", "export"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(!db.exists());
}
