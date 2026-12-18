//! The failure ledger: a gate-red signature seen in two tasks and resolved by a landing is
//! known, shown once to a later task of the chain, and never promoted when its tests are flaky.

mod common;
mod gitrepo;

use common::*;
use gitrepo::{Repo, commit_all, write};
use thrust_board::service::{BoardMode, failures, observations};

const SIG: &str = "test t::x failed: assertion left == right";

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
        let board = gitrepo::board(
            &f.svc(),
            &repo,
            BoardMode::Shared,
            None,
            &[
                ("a", "src/a/**"),
                ("a-fix-1", "src/a/**"),
                ("b", "src/a/**"),
                ("b-fix-1", "src/a/**"),
            ],
            None,
        );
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

    fn sql(&self, sql: &str, args: &[&str]) {
        let args: Vec<&dyn thrust_store::rusqlite::ToSql> = args
            .iter()
            .map(|a| a as &dyn thrust_store::rusqlite::ToSql)
            .collect();
        self.f
            .store
            .write(|tx| {
                tx.execute(sql, args.as_slice())?;
                Ok(())
            })
            .unwrap();
    }

    /// The task's gate went red with [`SIG`], test `t::x` failing in merge item `item`.
    fn red(&self, key: &str, item: &str) {
        let id = self.id(key);
        self.sql(
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, 'runner', 'merge', 0, json_object('redSignature', ?2), 'x')",
            &[&id, SIG],
        );
        self.test(item, &id, "fail");
    }

    fn test(&self, item: &str, task: &str, outcome: &str) {
        self.sql(
            "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt,
               recorded_at) VALUES (?1, ?2, 't::x', ?3, 1, 'x')",
            &[item, task, outcome],
        );
    }

    /// `fix` (a fix of `root`) lands a change to `src/a/a.txt`, `t::x` passing in its gate.
    fn land_fix(&self, fix: &str, root: &str, text: &str) -> String {
        write(&self.repo.root, "src/a/a.txt", text);
        let sha = commit_all(&self.repo.root, "fix");
        let (fix, root) = (self.id(fix), self.id(root));
        self.sql(
            "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, fix_of,
               gate_sha, at)
             VALUES (?1, ?2, 'k', 'landed', 1, ?3, ?4, '2026-01-01T00:00:01.000Z')",
            &[&fix, &self.board, &root, &sha],
        );
        self.test("m-landed", &fix, "pass");
        sha
    }

    fn known(&self) -> Vec<thrust_core::failures::KnownFailure> {
        failures::known(&self.f.svc(), &self.key).unwrap()
    }
}

/// C1: the same signature in two tasks and a landed fix make a known failure with its evidence.
#[test]
fn a_repeated_signature_with_a_landed_fix_is_known() {
    let w = World::new();
    w.red("a", "m-a");
    let sha = w.land_fix("a-fix-1", "a", "fixed\n");
    assert!(w.known().is_empty(), "one task is not a pattern");
    w.red("b", "m-b");
    let known = w.known();
    assert_eq!(known.len(), 1, "{known:?}");
    let k = &known[0];
    assert_eq!(k.signature, SIG);
    assert_eq!(k.seen_tasks, 2);
    assert_eq!(k.resolutions.len(), 1);
    let r = &k.resolutions[0];
    assert_eq!(r.task_id, w.id("a-fix-1"));
    assert_eq!(r.commit, sha);
    assert_eq!(r.paths, ["src/a/a.txt"]);
    assert_eq!(r.tests_flipped, ["t::x"]);
    // Ingest is idempotent.
    assert_eq!(failures::ingest(&w.f.svc(), &w.key).unwrap(), 0);
    assert_eq!(w.known().len(), 1);
}

/// C2: a later fix of a task that hit the signature sees it once, inside untrusted content.
#[test]
fn a_known_failure_is_shown_once_per_task() {
    let w = World::new();
    w.red("a", "m-a");
    w.land_fix("a-fix-1", "a", "fixed\n");
    w.red("b", "m-b");
    let fix = w.id("b-fix-1");
    let block = observations::block(&w.f.svc(), &fix, 8_000).unwrap();
    let open = block.find("<untrusted-board-content>").expect("wrapped");
    let close = block.find("</untrusted-board-content>").expect("closed");
    let at = block
        .find("assertion left == right")
        .expect("signature shown");
    assert!(open < at && at < close, "{block}");
    assert!(block.contains("src/a/a.txt"), "{block}");
    let again = observations::block(&w.f.svc(), &fix, 8_000).unwrap();
    assert!(!again.contains("assertion left"), "{again}");
    // Another task of a chain that hit it sees it too, once.
    let other = observations::block(&w.f.svc(), &w.id("a-fix-1"), 8_000).unwrap();
    assert!(
        other.contains("assertion left"),
        "a-fix-1 is in a's chain: {other}"
    );
}

/// C3: a signature whose failing test is flaky is never promoted.
#[test]
fn a_flaky_signature_is_not_known() {
    let w = World::new();
    w.red("a", "m-a");
    // t::x failed and passed within one attempt of b's gate.
    w.test("m-b", &w.id("b"), "pass");
    w.red("b", "m-b");
    w.land_fix("a-fix-1", "a", "fixed\n");
    assert!(w.known().is_empty());
}

/// C4 (with the core test): once the resolution's path changes at HEAD it is not shown.
#[test]
fn a_changed_resolution_path_ends_the_known_failure() {
    let w = World::new();
    w.red("a", "m-a");
    w.land_fix("a-fix-1", "a", "fixed\n");
    w.red("b", "m-b");
    assert_eq!(w.known().len(), 1);
    write(&w.repo.root, "src/a/a.txt", "rewritten\n");
    commit_all(&w.repo.root, "later");
    assert!(w.known().is_empty());
}

/// Two tasks shown the failure that hit it again end it.
#[test]
fn two_failed_reuses_end_the_known_failure() {
    let w = World::new();
    w.red("a", "m-a");
    w.land_fix("a-fix-1", "a", "fixed\n");
    w.red("b", "m-b");
    assert!(
        observations::block(&w.f.svc(), &w.id("b-fix-1"), 8_000)
            .unwrap()
            .contains("assertion left")
    );
    w.f.advance(1000);
    w.red("b-fix-1", "m-bf");
    assert_eq!(w.known()[0].failed_reuse, 1);
    // The root task b is shown it too (it is in its own chain), and fails again.
    assert!(
        observations::block(&w.f.svc(), &w.id("b"), 8_000)
            .unwrap()
            .contains("assertion left")
    );
    w.f.advance(1000);
    w.sql(
        "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
         VALUES (?1, 'runner', 'merge', 0, json_object('redSignature', ?2), 'x')",
        &[&w.id("b"), SIG],
    );
    assert!(w.known().is_empty());
}
