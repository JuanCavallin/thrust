//! Causes from the ledgers: what is counted, what a fix clears, and what counts as coming back.

mod common;
mod gitrepo;

use common::*;
use gitrepo::{Repo, git, write};
use thrust_board::service::{BoardMode, causes};
use thrust_core::causes::{Cause, CauseKind, candidates, cause_key};
use thrust_store::rusqlite::{ToSql, params_from_iter};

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
