//! The worker's context: the prompt carries the task's consumed interfaces, its criteria with
//! their tests and its note, its dependencies' notes and changed paths, the interfaces they
//! merged, the archmap slice of its scope and the board's observations (base red, flaky tests,
//! recent environment failures, rebase conflicts), all fitted to a budget.

mod gitrepo;

use std::path::Path;

use gitrepo::*;
use serde_json::json;
use thrust_board::clock;
use thrust_board::runner::spawn::{
    self, CONTEXT_BUDGET, DROP_ORDER, INTERFACES_CAP, Section, fit_sections,
};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::plan::{Criterion, PlanFile, PlannedTask};
use thrust_store::rusqlite::params;
use thrust_store::{OpenMode, Store};

struct Env {
    repo: Repo,
    store: Store,
    board: String,
}

fn planned(key: &str, scope: &str, deps: &[&str]) -> PlannedTask {
    let mut t = task_planned(key, scope);
    t.depends_on_keys = deps.iter().map(|d| (*d).to_owned()).collect();
    t
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
        write(
            &repo.root,
            "src/dep/lib.ts",
            "export function helper(s: string): string {\n  return s.trim();\n}\n\
             export const LIMIT: number = 3;\n",
        );
        write(
            &repo.root,
            "src/main/app.ts",
            "import { helper } from \"../dep/lib\";\nexport function run(x: string): string {\n  return helper(x);\n}\n",
        );
        write(
            &repo.root,
            "src/main/app.test.ts",
            "import { run } from \"./app\";\nrun(\" a \");\n",
        );
        write(
            &repo.root,
            "src/caller.ts",
            "import { run } from \"./main/app\";\nexport const out = run(\"x\");\n",
        );
        commit_all(&repo.root, "code");
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let mut main = planned("main", "src/main/**", &["dep"]);
        main.criteria = Some(vec![Criterion {
            id: "C1".into(),
            text: "runs".into(),
            test: Some("npm test -- app".into()),
            manual: None,
        }]);
        main.extra = json!({"interfaces": {
            "consumes": ["src/dep/lib.ts: export function helper(s: string): string"],
        }})
        .as_object()
        .unwrap()
        .clone();
        let plan = PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![
                planned("dep", "src/dep/**", &[]),
                planned("other", "src/other/**", &[]),
                main,
            ],
        };
        let board = {
            let svc = Service::new(&store, repo.id().fold_case);
            let id = svc
                .create_board(
                    &repo.id(),
                    &plan,
                    Some("B"),
                    "plan.json",
                    BoardMode::Worktree,
                    Some("main"),
                    Some("planner"),
                )
                .unwrap()
                .board
                .id;
            svc.start(&id).unwrap();
            id
        };
        Env { repo, store, board }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn task(&self, key: &str) -> Task {
        let id: String = self
            .store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT id FROM tasks WHERE board_id = ?1 AND key = ?2",
                    params![self.board, key],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        self.svc().get_task(&id).unwrap().unwrap()
    }

    fn merge_item(&self, id: &str, task: &str, state: &str) {
        let t = self.task(task);
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha,
                       state, updated_at)
                     VALUES (?1, ?2, ?3, 1, 'b', 'h', ?4, ?5)",
                    params![id, self.board, t.id, state, tx.now()],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn sql(&self, sql: &str, p: &[&dyn thrust_store::rusqlite::ToSql]) {
        self.store
            .write(|tx| {
                let mut v: Vec<&dyn thrust_store::rusqlite::ToSql> = p.to_vec();
                let now = tx.now();
                v.push(&now);
                tx.execute(sql, v.as_slice())?;
                Ok(())
            })
            .unwrap();
    }

    fn context(&self, key: &str) -> (Task, String) {
        let t = self.task(key);
        let ctx = spawn::worker_context(&self.svc(), &t, &self.repo.root);
        (t, ctx)
    }
}

fn prompt_of(t: &Task, ctx: &str) -> String {
    spawn::prompt(t, Path::new("/w"), "s1", Path::new("/bin/thrust"), ctx)
}

#[test]
fn the_prompt_carries_interfaces_criteria_and_dependency_notes() {
    let env = Env::new();
    let svc = env.svc();
    let dep = env.task("dep");
    let main = env.task("main");
    svc.note(&dep.id, "w1", "helper trims; <b>do not</b> pass null")
        .unwrap();
    svc.note(&main.id, "planner", "keep run() pure").unwrap();
    svc.record_evidence(
        &dep.id,
        "w1",
        "commit",
        true,
        json!({"sha": "abc", "paths": ["src/dep/lib.ts"]}),
    )
    .unwrap();

    let (main, ctx) = env.context("main");
    let p = prompt_of(&main, &ctx);
    for want in [
        "Criteria:\n- C1: runs (test: npm test -- app)\n",
        "Consumes (exact, from tasks already landed): src/dep/lib.ts: export function helper(s: string): string\n",
        "keep run() pure",
        "## Dependencies\n",
        "- dep: Task dep\n  changed: src/dep/lib.ts\n  note: helper trims; &lt;b>do not&lt;/b> pass null\n",
        "## Interfaces you build on\n",
        "src/dep/lib.ts (from dep):\n  export function helper(s: string): string\n  export const LIMIT: number = 3;\n",
    ] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
    // Dependency text sits inside an untrusted block.
    let at = p.find("note: helper trims").unwrap();
    let open = p[..at].rfind("<untrusted-board-content>").unwrap();
    assert!(!p[open..at].contains("</untrusted-board-content>"), "{p}");
    assert!(ctx.chars().count() <= CONTEXT_BUDGET);
}

#[test]
fn the_prompt_carries_the_scope_slice_and_observations() {
    let env = Env::new();
    let svc = env.svc();
    let other = env.task("other");
    // A base red: the target was red, with the test that failed there.
    env.merge_item("m1", "other", "red");
    env.sql(
        "INSERT INTO gate_steps (item_id, step, ok, ms, cached, detail, at)
         VALUES ('m1', 'base', 0, 5, 0, '{\"sha\":\"0123456789abcdef\"}', ?1)",
        &[],
    );
    env.sql(
        "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt, recorded_at)
         VALUES ('m1', ?1, 'net::ping_works', 'fail', 1, ?2)",
        &[&other.id],
    );
    // A flaky test: failed, then passed in the same gate attempt.
    for outcome in ["fail", "pass"] {
        env.sql(
            "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt, recorded_at)
             VALUES ('m1', ?1, 'io::timing', ?2, 1, ?3)",
            &[&other.id, &outcome],
        );
    }
    // A recent environment failure, and an old one past the window.
    svc.record_evidence(
        &other.id,
        "w2",
        "test",
        false,
        json!({"command": "npm test", "output": "Error: listen EADDRINUSE: address already in use :::3000"}),
    )
    .unwrap();
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
                 VALUES (?1, 'w2', 'test', 0, ?2, '2000-01-01T00:00:00.000Z')",
                params![
                    other.id,
                    json!({"output": "Error: EBUSY: resource busy"}).to_string()
                ],
            )?;
            Ok(())
        })
        .unwrap();
    // A rebase conflict.
    env.merge_item("m2", "dep", "conflict");

    let (main, ctx) = env.context("main");
    let p = prompt_of(&main, &ctx);
    for want in [
        "## Your scope in the architecture map\n",
        "- src/main/app.ts; exports: run",
        "callers: src/caller.ts",
        "src/main/app.test.ts",
        "## Board observations\n",
        "Red tests that were not this task's fault:\n- base red: the target was already red at 0123456789ab",
        "failing there: io::timing, net::ping_works",
        "- flaky: io::timing",
        "- a port already in use (1x, tasks other;",
        "EADDRINUSE: address already in use",
        "Rebase conflicts on this board:\n- dep hit a rebase conflict",
    ] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
    assert!(
        !p.contains("EBUSY"),
        "an env failure past 30 min is dropped:\n{p}"
    );
    let obs = &p[p.find("## Board observations").unwrap()..];
    assert!(obs.contains("<untrusted-board-content>\n"), "{obs}");
    // A task without dependencies gets no dependency sections.
    let (_, ctx) = env.context("other");
    assert!(!ctx.contains("## Dependencies") && !ctx.contains("## Interfaces you build on"));
}

#[test]
fn sections_drop_in_a_fixed_order_over_budget() {
    let s = |c: char, n: usize| c.to_string().repeat(n);
    let sections = vec![
        (Section::Dependencies, s('d', 100)),
        (Section::Interfaces, s('i', 100)),
        (Section::ArchmapSlice, s('a', 100)),
        (Section::Observations, s('o', 100)),
    ];
    assert_eq!(
        DROP_ORDER,
        [
            Section::ArchmapSlice,
            Section::Interfaces,
            Section::Dependencies,
            Section::Observations
        ]
    );
    let all = fit_sections(&sections, 10_000);
    assert!(all.contains('d') && all.contains('i') && all.contains('a') && all.contains('o'));
    let three = fit_sections(&sections, 330);
    assert!(!three.contains('a') && three.contains('i'), "{three}");
    let two = fit_sections(&sections, 210);
    assert!(!two.contains('i') && two.contains('d') && two.contains('o'));
    let one = fit_sections(&sections, 110);
    assert_eq!(one, s('o', 100));
    assert_eq!(fit_sections(&sections, 10), "");
    assert_eq!(INTERFACES_CAP, 16_000);
}
