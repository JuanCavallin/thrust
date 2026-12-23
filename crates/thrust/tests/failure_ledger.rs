//! The failure ledger: a gate-red signature seen in two tasks and resolved by a landing is
//! known, shown once to a later task of the chain, and never promoted when its tests are flaky.

mod common;
mod gitrepo;

use common::*;
use gitrepo::{Repo, commit_all, write};
use thrust_board::service::{BoardMode, failures, observations};

const SIG: &str = "test t::x failed: assertion left == right";
/// What the ledger keeps it under.
const KEY: &str = "failing tests: t::x";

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
                ("c", "src/c/**"),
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
    assert_eq!(k.signature, KEY);
    assert_eq!(k.seen_tasks, 2);
    assert_eq!(k.resolutions.len(), 1);
    let r = &k.resolutions[0];
    assert_eq!(r.task_id.as_deref(), Some(w.id("a-fix-1").as_str()));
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
    let at = block.find(KEY).expect("signature shown");
    assert!(open < at && at < close, "{block}");
    assert!(block.contains("src/a/a.txt"), "{block}");
    let again = observations::block(&w.f.svc(), &fix, 8_000).unwrap();
    assert!(!again.contains(KEY), "{again}");
    // Another task of a chain that hit it sees it too, once.
    let other = observations::block(&w.f.svc(), &w.id("a-fix-1"), 8_000).unwrap();
    assert!(other.contains(KEY), "a-fix-1 is in a's chain: {other}");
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

/// Three tasks shown the failure that hit it again end it.
#[test]
fn three_failed_reuses_end_the_known_failure() {
    let w = World::new();
    w.red("a", "m-a");
    w.land_fix("a-fix-1", "a", "fixed\n");
    w.red("b", "m-b");
    assert!(
        observations::block(&w.f.svc(), &w.id("b-fix-1"), 8_000)
            .unwrap()
            .contains(KEY)
    );
    w.f.advance(1000);
    w.red("b-fix-1", "m-bf");
    assert_eq!(w.known()[0].failed_reuse, 1);
    // The root task b is shown it too (it is in its own chain), and fails again.
    assert!(
        observations::block(&w.f.svc(), &w.id("b"), 8_000)
            .unwrap()
            .contains(KEY)
    );
    w.f.advance(1000);
    w.sql(
        "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
         VALUES (?1, 'runner', 'merge', 0, json_object('redSignature', ?2), 'x')",
        &[&w.id("b"), KEY],
    );
    assert_eq!(w.known()[0].failed_reuse, 2);
    // A task is shown the lesson once it has hit the failure itself.
    w.red("c", "m-c");
    assert!(
        observations::block(&w.f.svc(), &w.id("c"), 8_000)
            .unwrap()
            .contains(KEY)
    );
    w.f.advance(1000);
    w.sql(
        "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
         VALUES (?1, 'runner', 'merge', 0, json_object('redSignature', ?2), 'x')",
        &[&w.id("c"), KEY],
    );
    assert!(w.known().is_empty());
}

impl World {
    /// A gate red at `at` with `sig`, as the runner writes it, `tests` failing in item `item`.
    fn red_at(&self, key: &str, item: &str, sig: &str, tests: &[&str], at: &str) {
        let id = self.id(key);
        self.sql(
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, 'runner', 'merge', 0,
                     json_object('redSignature', ?2, 'item', ?3), ?4)",
            &[&id, sig, item, at],
        );
        for t in tests {
            self.result(item, &id, t, "fail", at);
        }
    }

    fn result(&self, item: &str, task: &str, test: &str, outcome: &str, at: &str) {
        self.sql(
            "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt,
               recorded_at) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
            &[item, task, test, outcome, at],
        );
    }

    fn ingest(&self) {
        failures::ingest(&self.f.svc(), &self.key).unwrap();
    }

    fn strings(&self, sql: &str) -> Vec<String> {
        self.f
            .store
            .read(|c| {
                Ok(c.prepare(sql)?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            })
            .unwrap()
    }
}

/// Two unrelated failures whose output says nothing specific must not look like one repeat.
#[test]
fn a_failure_that_says_nothing_specific_is_kept_but_never_known() {
    let w = World::new();
    let generic = "xtask ci: step test failed";
    w.red_at("a", "m-a", generic, &[], "2026-01-01T00:00:00.000Z");
    w.land_fix("a-fix-1", "a", "fixed\n");
    w.red_at("b", "m-b", generic, &[], "2026-01-02T00:00:00.000Z");
    w.ingest();
    assert_eq!(
        w.strings("SELECT signature FROM failure_signatures"),
        ["unclassified", "unclassified"]
    );
    assert!(w.known().is_empty());
    assert!(
        w.strings("SELECT signature FROM failure_resolutions")
            .is_empty()
    );
}

/// Each red counts the tests of its own merge item, not of the task's earlier ones.
#[test]
fn a_red_is_keyed_by_its_own_items_tests() {
    let w = World::new();
    w.red_at("a", "m-1", SIG, &["t::x"], "2026-01-01T00:00:00.000Z");
    w.red_at("a", "m-2", SIG, &["t::y"], "2026-01-02T00:00:00.000Z");
    w.ingest();
    assert_eq!(
        w.strings("SELECT signature FROM failure_signatures ORDER BY id"),
        ["failing tests: t::x", "failing tests: t::y"]
    );
}

#[test]
fn old_rows_move_to_the_new_key_once() {
    let w = World::new();
    let (a, b) = (w.id("a"), w.id("b"));
    let fix = w.id("a-fix-1");
    let sha = w.land_fix("a-fix-1", "a", "fixed\n");
    for (sig, task, tests) in [
        ("raw one", &a, r#"["t::x"]"#),
        ("raw two", &a, r#"["t::x"]"#),
        ("raw two", &b, r#"["t::x"]"#),
        ("raw one", &b, r#"["t::y"]"#),
    ] {
        w.sql(
            "INSERT INTO failure_signatures (repo_root, kind, signature, task_id, tests_json, at)
             VALUES (?1, 'gate_red', ?2, ?3, ?4, 'x')",
            &[&w.key, sig, task, tests],
        );
    }
    for sig in ["raw one", "raw two"] {
        w.sql(
            "INSERT INTO failure_resolutions
               (repo_root, signature, task_id, commit_sha, paths_json, at)
             VALUES (?1, ?2, ?3, 'c', '[]', 'x')",
            &[&w.key, sig, &fix],
        );
        w.sql(
            "INSERT INTO failure_exposures (task_id, repo_root, signature, at)
             VALUES (?1, ?2, ?3, 'x')",
            &[&a, &w.key, sig],
        );
    }
    w.ingest();
    let rows = "SELECT signature FROM failure_signatures ORDER BY signature, task_id";
    let x = "failing tests: t::x";
    let y = "failing tests: t::y";
    assert_eq!(w.strings(rows), [x, x, y], "a's two rows are one failure");
    assert_eq!(
        w.strings("SELECT signature || ' ' || commit_sha FROM failure_resolutions"),
        [format!("{x} {sha}")],
        "`raw one` was two failures, so what the fix resolved is read again from its landing"
    );
    assert_eq!(
        w.strings("SELECT signature FROM failure_exposures ORDER BY signature"),
        [x, y]
    );
    w.ingest();
    assert_eq!(w.strings(rows).len(), 3);
}

/// `t::x` fails for two tasks, main gets `commits` directly, then `t::x` passes in a gate.
/// Returns the shas and what is known.
fn fixed_directly(
    w: &World,
    commits: &[(&str, &str)],
) -> (Vec<String>, Vec<thrust_core::failures::KnownFailure>) {
    w.ingest();
    thrust_board::service::landings::capture(&w.f.svc(), &w.key).unwrap();
    w.red_at("a", "m-a", SIG, &["t::x"], "2020-01-01T00:00:00.000Z");
    w.red_at("b", "m-b", SIG, &["t::x"], "2020-01-02T00:00:00.000Z");
    let shas = commits
        .iter()
        .map(|(text, msg)| {
            write(&w.repo.root, "src/a/a.txt", text);
            commit_all(&w.repo.root, msg)
        })
        .collect();
    thrust_board::service::landings::capture(&w.f.svc(), &w.key).unwrap();
    // Main was green for the test all along, so another task's pass is no news.
    w.result(
        "m-x",
        &w.id("c"),
        "t::x",
        "pass",
        "2998-01-01T00:00:00.000Z",
    );
    let known = w.known();
    assert!(known.is_empty(), "no task that hit it passed: {known:?}");
    w.result(
        "m-c",
        &w.id("a"),
        "t::x",
        "pass",
        "2999-01-01T00:00:00.000Z",
    );
    (shas, w.known())
}

#[test]
fn a_direct_fix_resolves_a_failure_once_its_tests_pass() {
    let w = World::new();
    let (shas, known) = fixed_directly(&w, &[("1\n", "feat: other"), ("2\n", "fix: x")]);
    assert_eq!(known.len(), 1, "{known:?}");
    let r = &known[0].resolutions[0];
    assert_eq!((r.task_id.as_ref(), &r.commit), (None, &shas[1]));
    assert_eq!(r.paths, ["src/a/a.txt"]);
    assert_eq!(r.tests_flipped, ["t::x"]);
    let text = thrust_core::failures::render_known(&known[0], 2000);
    assert!(text.contains("resolved by commit "), "{text}");
}

#[test]
fn two_direct_fixes_leave_the_failure_unresolved() {
    let w = World::new();
    let (_, known) = fixed_directly(&w, &[("1\n", "fix: x"), ("2\n", "fix: y")]);
    assert!(known.is_empty(), "no telling which one did it: {known:?}");
}
