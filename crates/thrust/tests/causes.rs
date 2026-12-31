//! Causes from the ledgers: what is counted, what a fix clears, and what counts as coming back.

mod common;
mod gitrepo;

use common::*;
use gitrepo::{Repo, git, write};
use thrust_board::service::{BoardMode, causes};
use thrust_core::causes::{Cause, CauseKind, candidates, cause_key};
use thrust_store::rusqlite::{ToSql, params_from_iter};
use thrust_store::{OpenMode, Store};

struct World {
    f: Fixture,
    repo: Repo,
    board: String,
    key: String,
}

impl World {
    fn new() -> World {
        let f = setup();
        let repo = Repo::new();
        let key = repo.id().key;
        let tasks = [("a", "src/a/**"), ("b", "src/a/**"), ("c", "src/c/**")];
        let board = gitrepo::board(&f.svc(), &repo, BoardMode::Shared, None, &tasks, None);
        World {
            f,
            repo,
            board,
            key,
        }
    }

    fn id(&self, key: &str) -> String {
        task_by_key(&self.f.svc(), &self.board, key).id
    }

    fn now(&self) -> String {
        self.f.store.now()
    }

    fn sql(&self, sql: &str, args: &[&str]) {
        self.f
            .store
            .write(|tx| {
                tx.execute(sql, params_from_iter(args.iter().map(|a| a as &dyn ToSql)))?;
                Ok(())
            })
            .unwrap();
    }

    fn red(&self, task: &str, signature: &str) {
        self.sql(
            "INSERT INTO failure_signatures (repo_root, signature, kind, task_id, board_id,
               tests_json, flaky, source, at)
             VALUES (?1, ?2, 'gate_red', ?3, ?4, '[]', 0, 'test', ?5)",
            &[
                &self.key,
                signature,
                &self.id(task),
                &self.board,
                &self.now(),
            ],
        );
    }

    fn resolved(&self, signature: &str) {
        self.sql(
            "INSERT INTO failure_resolutions (repo_root, signature, landing_sha, commit_sha, paths_json,
               blobs_json, tests_flipped_json, failed_reuse, at)
             VALUES (?1, ?2, 'abc', 'abc', '[]', '{}', '[]', 0, ?3)",
            &[&self.key, signature, &self.now()],
        );
    }

    fn bad_landing(&self, sha: &str, paths: &str) {
        self.sql(
            "INSERT INTO landings (repo_root, sha, landed_at, subject, paths_json, source,
               reverted_by, recorded_at)
             VALUES (?1, ?2, ?3, 's', ?4, 'direct', 'r', ?3)",
            &[&self.key, sha, &self.now(), paths],
        );
    }

    fn infra(&self, task: &str, kind: &str) {
        self.sql(
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, 'runner', 'merge', 0, json_object('infra', ?2), ?3)",
            &[&self.id(task), kind, &self.now()],
        );
    }

    fn all(&self) -> Vec<Cause> {
        causes::collect(&self.f.svc(), &self.key).unwrap()
    }

    fn back(&self, kind: CauseKind, identity: &str, since: &str) -> Option<u32> {
        causes::recurrences(&self.f.svc(), &self.key, &cause_key(kind, identity), since).unwrap()
    }
}

#[test]
fn a_failure_counts_tasks_and_a_fix_clears_it_until_it_returns() {
    let w = World::new();
    w.red("a", "boom");
    assert_eq!(w.all()[0].count, 1);
    assert!(candidates(w.all()).is_empty());
    w.red("b", "boom");
    let c = candidates(w.all());
    assert_eq!((c.len(), c[0].count, c[0].kind), (1, 2, CauseKind::Failure));
    assert_eq!(c[0].evidence.len(), 2);

    w.f.advance(1000);
    w.resolved("boom");
    assert!(w.all().is_empty());
    let fixed = w.now();
    assert_eq!(w.back(CauseKind::Failure, "boom", &fixed), Some(0));

    w.f.advance(1000);
    w.red("c", "boom");
    assert_eq!(w.all()[0].count, 1, "only what came after the fix");
    assert_eq!(w.back(CauseKind::Failure, "boom", &fixed), Some(1));
}

#[test]
fn old_and_unclassified_failures_are_no_cause() {
    let w = World::new();
    w.red("a", "unclassified");
    w.red("b", "unclassified");
    w.red("a", "boom");
    w.red("b", "boom");
    w.f.advance(15 * 24 * 3_600_000);
    assert!(w.all().is_empty());
}

#[test]
fn a_bad_landing_counts_once_under_the_file_most_of_them_share() {
    let w = World::new();
    for path in ["src/a.rs", "src/b.rs", "src/x.rs"] {
        write(&w.repo.root, path, "x");
    }
    git(&w.repo.root, &["add", "-A"]);
    git(&w.repo.root, &["commit", "-q", "-m", "files"]);
    w.bad_landing("s1", r#"["Cargo.lock","src/a.rs","src/x.rs"]"#);
    w.bad_landing("s2", r#"["Cargo.lock","src/a.rs"]"#);
    w.bad_landing("s3", r#"["Cargo.lock","src/b.rs"]"#);
    let c = candidates(w.all());
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].paths[0].as_str(), c[0].count), ("src/a.rs", 2));
    assert_eq!(w.back(CauseKind::Landing, "src/a.rs", ""), Some(2));
    let now = w.now();
    assert_eq!(w.back(CauseKind::Landing, "src/a.rs", &now), Some(0));
}

#[test]
fn infra_needs_three_in_a_week_and_an_unknown_cause_has_no_count() {
    let w = World::new();
    w.infra("a", "out of memory");
    w.f.advance(8 * 24 * 3_600_000);
    w.infra("a", "out of memory");
    w.infra("b", "out of memory");
    assert!(candidates(w.all()).is_empty());
    w.infra("b", "out of memory");
    let c = candidates(w.all());
    assert_eq!((c.len(), c[0].count), (1, 3));
    assert_eq!(w.back(CauseKind::Tuned, "gate.x", ""), None);
}

/// A finished study in a database of its own, with a board of tasks `a`, `b` and `c`.
fn study() -> (
    World,
    impl Fn(&World) -> thrust_board::service::Result<(usize, usize)>,
) {
    let study = World::new();
    let path = study.f.store.path().to_path_buf();
    let import = move |w: &World| {
        let from = Store::open(&path, OpenMode::ReadOnly).unwrap();
        w.f.svc()
            .import_failures(&from, &w.key)
            .map(|n| (n.found, n.added))
    };
    (study, import)
}

impl World {
    fn event(&self, task: Option<&str>, ty: &str, data: &str) {
        let id = task.map(|t| self.id(t));
        self.sql(
            "INSERT INTO events (board_id, seq, at, type, task_id, data_json)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, ?2, ?3, NULLIF(?4, ''), ?5
             FROM events WHERE board_id = ?1",
            &[
                &self.board,
                &self.now(),
                ty,
                id.as_deref().unwrap_or(""),
                data,
            ],
        );
    }

    fn blocked(&self, task: &str, reason: &str) {
        let data = serde_json::json!({"from": "running", "to": "blocked", "reason": reason});
        self.event(Some(task), "task.status", &data.to_string());
    }

    fn answered(&self, task: &str, how: &str) {
        let data = serde_json::json!({"how": how, "why": "it needs src/lib.rs"});
        self.event(Some(task), "task.unblocked", &data.to_string());
    }

    fn details(&self) -> Vec<serde_json::Value> {
        self.f
            .store
            .read(|c| {
                let mut st = c.prepare("SELECT detail FROM imported_failures ORDER BY task_key")?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, thrust_store::StoreError>(rows)
            })
            .unwrap()
            .iter()
            .map(|d| serde_json::from_str(d).unwrap())
            .collect()
    }
}

#[test]
fn two_imported_tasks_with_one_cause_are_a_candidate_and_one_is_not() {
    let (s, import) = study();
    let w = World::new();
    s.blocked("a", "src/lib.rs is not mine");
    s.answered("a", "widen");
    assert_eq!(import(&w).unwrap(), (1, 1));
    assert_eq!(w.all().len(), 1, "kept as evidence");
    assert!(candidates(w.all()).is_empty());

    s.blocked("b", "cannot edit Cargo.toml");
    s.answered("b", "widen");
    assert_eq!(import(&w).unwrap(), (2, 1), "only the new one");
    let c = candidates(w.all());
    assert_eq!((c.len(), c[0].count, c[0].kind), (1, 2, CauseKind::Board));
    assert!(c[0].summary.contains("without files"), "{}", c[0].summary);

    assert_eq!(import(&w).unwrap(), (2, 0));
    assert_eq!(
        candidates(w.all())[0].count,
        2,
        "a second import adds nothing"
    );
    let d = &w.details()[0];
    assert_eq!(d["reason"], "src/lib.rs is not mine");
    assert_eq!(d["fixed"], "it needs src/lib.rs");
}

#[test]
fn one_mechanical_failure_of_a_study_is_enough() {
    let (s, import) = study();
    let w = World::new();
    s.red("a", "boom");
    let failed = r#"{"stage":"generate","tail":"signature has a body"}"#;
    s.event(None, "scaffold.failed", failed);
    for at in ["C:\\x\\1", "C:\\x\\2"] {
        let data = serde_json::json!({ "error": format!("worktree {at} is taken") });
        s.event(Some("a"), "task.start_failed", &data.to_string());
    }
    import(&w).unwrap();
    let c = candidates(w.all());
    assert_eq!(c.len(), 2, "not the one red review: {c:?}");
    assert!(c.iter().all(|c| c.kind == CauseKind::Mechanical));
    assert!(c.iter().any(|c| c.summary.contains("signature has a body")));
    assert!(c.iter().any(|c| c.summary.contains("worktree _ is taken")));
    // Two tries of one task on two folders are one cause of one task.
    assert!(c.iter().all(|c| c.count == 1));
}

#[test]
fn a_running_study_and_another_schema_are_refused_and_the_study_is_only_read() {
    let (s, import) = study();
    let w = World::new();
    s.blocked("a", "no");
    let run = |pid: String| {
        s.sql(
            "INSERT OR REPLACE INTO runs (id, board_id, pid, started_at, workers)
             VALUES ('r', ?1, CAST(?2 AS INTEGER), ?3, 1)",
            &[&s.board, &pid, &s.now()],
        );
    };
    run(std::process::id().to_string());
    let e = import(&w).unwrap_err().to_string();
    assert!(e.contains("still running"), "{e}");
    assert!(w.details().is_empty());
    // A run that died without a word is over.
    run(i32::MAX.to_string());
    assert_eq!(import(&w).unwrap(), (1, 1));
    assert_eq!(w.details()[0]["fixed"], serde_json::Value::Null);
    assert!(s.details().is_empty());

    s.sql("UPDATE meta SET value = '3' WHERE key = 'version'", &[]);
    assert!(Store::open(s.f.store.path(), OpenMode::ReadOnly).is_err());
}
