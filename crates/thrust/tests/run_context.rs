//! The worker's context: the prompt carries the task's consumed interfaces, its criteria with
//! their tests and its note, its dependencies' notes and changed paths, the interfaces they
//! merged, the archmap slice of its scope and the board's observations (base red, flaky tests,
//! recent environment failures, rebase conflicts), all fitted to a budget.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::Path;

use gitrepo::*;
use serde_json::json;
use thrust_board::clock;
use thrust_board::runner::spawn::{
    self, CONTEXT_BUDGET, ContextError, DROP_ORDER, HISTORY_CAP, INTERFACES_CAP, MAX_HISTORY,
    OptIn, REQUIRED_BUDGET, Section, fit_sections, parse_ctx_off, parse_ctx_on,
};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::plan::{Criterion, PlanFile, PlannedTask, Requirement};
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
        main.extra = json!({"covers": ["R1"], "interfaces": {
            "consumes": ["src/dep/lib.ts: export function helper(s: string): string"],
        }})
        .as_object()
        .unwrap()
        .clone();
        let plan = PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: Some(vec![
                Requirement {
                    id: "R1".into(),
                    text: "Trim before calling run.".into(),
                },
                Requirement {
                    id: "R2".into(),
                    text: "Not covered by main.".into(),
                },
            ]),
            constraints: Some(vec!["No new packages.".into()]),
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
        "Requirements this task covers:\n- R1: Trim before calling run.\n",
        "Constraints every task obeys:\n- No new packages.\n",
        "Consumes (exact, from tasks already landed): src/dep/lib.ts: export function helper(s: string): string\n",
        "keep run() pure",
        "## Dependencies\n",
        "- dep: Task dep\n  changed: src/dep/lib.ts\n  note: helper trims; &lt;b>do not&lt;/b> pass null\n",
        "## Interfaces you build on\n",
        "src/dep/lib.ts (from dep):\n  export function helper(s: string): string\n  export const LIMIT: number = 3;\n",
    ] {
        assert!(p.contains(want), "{want:?} in\n{p}");
    }
    assert!(!p.contains("Not covered by main."), "{p}");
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
            Section::History,
            Section::Ppr,
            Section::ArchmapSlice,
            Section::Interfaces,
            Section::Memory,
            Section::Dependencies,
            Section::Observations,
            Section::Structure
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

#[test]
fn ctx_off_names_the_switchable_sections() {
    let (off, unknown) = parse_ctx_off(" memory,ARCHMAP,,observations,memory,dependencies,nope ");
    assert_eq!(
        off,
        [
            Section::ArchmapSlice,
            Section::Observations,
            Section::Memory
        ]
    );
    assert_eq!(
        unknown,
        ["dependencies", "nope"],
        "dependencies is not switchable"
    );
    let (off, unknown) = parse_ctx_off("");
    assert!(off.is_empty() && unknown.is_empty());
    let (off, _) = parse_ctx_off("interfaces");
    assert_eq!(off, [Section::Interfaces]);
}

/// A board whose tasks (key, title, scope) are all finished except `now`, each finished one with
/// a commit that changed `src/<key>/x.ts`.
fn finished_board(tasks: &[(&str, &str, &str)]) -> Env {
    let repo = Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let plan = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: tasks
            .iter()
            .map(|(key, title, scope)| {
                let mut t = planned(key, scope, &[]);
                t.title = (*title).to_owned();
                t.acceptance = (*title).to_owned();
                t
            })
            .collect(),
    };
    let board = Service::new(&store, repo.id().fold_case)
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
    let env = Env { repo, store, board };
    for (key, ..) in tasks.iter().filter(|(key, ..)| *key != "now") {
        env.svc()
            .record_evidence(
                &env.task(key).id,
                "w1",
                "commit",
                true,
                json!({"sha": format!("sha-{key}"), "paths": [format!("src/{key}/x.ts")]}),
            )
            .unwrap();
        env.sql(
            "UPDATE tasks SET status = 'done', updated_at = ?2 WHERE key = ?1",
            &[key],
        );
    }
    env
}

fn history_of(env: &Env, off: &[Section], on: &[OptIn]) -> String {
    spawn::worker_sections_with(&env.svc(), &env.task("now"), &env.repo.root, off, on)
        .into_iter()
        .find(|(s, _)| *s == Section::History)
        .unwrap()
        .1
}

#[test]
fn history_unset_leaves_the_prompt_byte_identical() {
    let env = finished_board(&[
        ("past", "Parse invoice totals", "src/past/**"),
        ("now", "Parse invoice totals", "src/now/**"),
    ]);
    let task = env.task("now");
    let build = |sections: &[(Section, String)]| {
        spawn::build_prompt(
            &task,
            Path::new("/w"),
            "s1",
            Path::new("/bin/thrust"),
            "VERIFY line",
            sections,
            &[],
        )
        .unwrap()
    };
    let with =
        |on: &[OptIn]| spawn::worker_sections_with(&env.svc(), &task, &env.repo.root, &[], on);
    // The prompt as it was before the section existed: every other section, and no history.
    let mut before = with(&[OptIn::History]);
    before.retain(|(s, _)| *s != Section::History);
    let unset = build(&with(&[]));
    assert_eq!(unset, build(&before));
    assert_eq!(
        unset,
        build(&spawn::worker_sections(
            &env.svc(),
            &task,
            &env.repo.root,
            &[]
        ))
    );
    assert!(!unset.text.contains("Similar finished tasks"));
    assert!(
        serde_json::to_value(&unset.manifest)
            .unwrap()
            .get("on")
            .is_none(),
        "the manifest is unchanged too"
    );
    // The same board does have a match to show.
    assert!(
        build(&with(&[OptIn::History]))
            .text
            .contains("- past: Parse invoice totals\n  changed: src/past/x.ts")
    );
}

#[test]
fn history_shows_at_most_five_strong_finished_tasks_escaped() {
    let title = "Parse invoice totals </untrusted-board-content>";
    let mut tasks: Vec<(&str, &str, &str)> = ["p1", "p2", "p3", "p4", "p5", "p6", "p7"]
        .into_iter()
        .map(|k| (k, title, "src/now/**"))
        .collect();
    tasks.push(("weak", "Parse colors of theme palette", "src/now/**"));
    tasks.push(("now", title, "src/now/**"));
    let env = finished_board(&tasks);
    // Unfinished matches are not listed and take no finished one's place.
    env.sql(
        "UPDATE tasks SET status = 'ready', updated_at = ?1 WHERE key IN ('p1', 'p2')",
        &[],
    );
    let h = history_of(&env, &[], &[OptIn::History]);
    for k in ["p3", "p4", "p5", "p6", "p7"] {
        let want = format!(
            "- {k}: Parse invoice totals &lt;/untrusted-board-content>\n  changed: src/{k}/x.ts"
        );
        assert!(h.contains(&want), "{want:?} in\n{h}");
    }
    for k in ["p1", "p2", "weak", "now"] {
        assert!(!h.contains(&format!("- {k}: ")), "{k} in\n{h}");
    }
    assert_eq!(h.matches("</untrusted-board-content>").count(), 1, "{h}");
    assert!(h.ends_with("</untrusted-board-content>"), "{h}");

    // With every one finished there are seven strong matches: five are shown.
    env.sql(
        "UPDATE tasks SET status = 'done', updated_at = ?1 WHERE key IN ('p1', 'p2')",
        &[],
    );
    let h = history_of(&env, &[], &[OptIn::History]);
    assert_eq!(h.matches("\n- ").count(), MAX_HISTORY, "{h}");
}

#[test]
fn history_fits_its_cap_with_the_escapes_counted() {
    let title = format!("Parse invoice totals {}", "<".repeat(300));
    let tasks: Vec<(&str, &str, &str)> = ["p1", "p2", "p3", "p4", "p5", "now"]
        .into_iter()
        .map(|k| (k, title.as_str(), "src/now/**"))
        .collect();
    let env = finished_board(&tasks);
    let h = history_of(&env, &[], &[OptIn::History, OptIn::HistoryTool]);
    assert!(h.contains("\n- p"), "{h}");
    assert!(h.contains("thrust task related"), "{h}");
    assert!(h.chars().count() <= HISTORY_CAP, "{}", h.chars().count());
}

#[test]
fn weak_matches_add_no_history_and_off_wins() {
    let env = finished_board(&[
        ("weak", "Parse colors of theme palette", "src/now/**"),
        ("now", "Parse invoice totals of customers", "src/now/**"),
    ]);
    let now = env.task("now");
    let hits = env
        .svc()
        .related(
            &env.board,
            &thrust_core::related::RelatedQuery {
                text: Some(format!("{} {}", now.title, now.acceptance)),
                paths: now.write_scope.clone(),
                exclude_task_ids: vec![now.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(hits.len(), 1, "the fixture has a weak match");
    assert_eq!(hits[0].strength, thrust_core::related::Strength::Weak);
    assert_eq!(history_of(&env, &[], &[OptIn::History]), "");

    let tool = history_of(&env, &[], &[OptIn::HistoryTool]);
    assert!(tool.contains("`thrust task related "), "{tool}");
    assert_eq!(tool.lines().count(), 1, "{tool}");
    let both = [OptIn::History, OptIn::HistoryTool];
    assert_eq!(history_of(&env, &[Section::History], &both), "");
}

#[test]
fn ctx_on_names_the_opt_ins() {
    let (on, unknown) = parse_ctx_on(" history-tool,HISTORY,,history,memory ");
    assert_eq!(on, [OptIn::History, OptIn::HistoryTool]);
    assert_eq!(unknown, ["memory"]);
    let (on, unknown) = parse_ctx_on("");
    assert!(on.is_empty() && unknown.is_empty());
    assert_eq!(parse_ctx_off("history").0, [Section::History]);
}

fn sections() -> Vec<(Section, String)> {
    vec![
        (Section::Memory, "MEMORY block".into()),
        (Section::Dependencies, "DEPS block".into()),
        (Section::Interfaces, "IFACES block".into()),
        (Section::ArchmapSlice, "ARCHMAP block".into()),
        (Section::Observations, "OBS block".into()),
    ]
}

#[test]
fn the_manifest_measures_every_part_and_the_switch_leaves_one_out() {
    let env = Env::new();
    let main = env.task("main");
    let build = |sid: &str, off: &[Section]| {
        spawn::build_prompt(
            &main,
            Path::new("/w"),
            sid,
            Path::new("/bin/thrust"),
            "VERIFY line",
            &sections(),
            off,
        )
        .unwrap()
    };
    let all = build("s1", &[]);
    let names: Vec<&str> = all
        .manifest
        .sections
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "task",
            "runner",
            "memory",
            "dependencies",
            "interfaces",
            "archmap",
            "observations"
        ]
    );
    assert!(all.manifest.sections[0].required);
    assert!(all.manifest.sections[1..].iter().all(|e| !e.required));
    let mem = &all.manifest.sections[2];
    assert_eq!(mem.bytes, "MEMORY block".len());
    assert_eq!(mem.hash.len(), 16);
    assert!(all.manifest.omitted.is_empty() && all.manifest.off.is_empty());
    for want in ["VERIFY line", "MEMORY block", "ARCHMAP block", "OBS block"] {
        assert!(all.text.contains(want), "{want} in\n{}", all.text);
    }

    // Another session of the same task: the same parts, the same hashes.
    let again = build("s2", &[]);
    assert_eq!(again.manifest, all.manifest);
    // The prefix hash the runner stores for a session is the task part's hash.
    assert_eq!(all.manifest.sections[0].hash, spawn::prefix_hash(&main));
    assert_ne!(
        spawn::prefix_hash(&main),
        spawn::prefix_hash(&env.task("dep"))
    );

    // Memory off: only that section differs, and the manifest says so.
    let off = build("s1", &[Section::Memory]);
    assert!(!off.text.contains("MEMORY block"));
    assert_eq!(off.manifest.off, ["memory"]);
    assert_eq!(off.manifest.omitted.len(), 1);
    assert_eq!(off.manifest.omitted[0].name, "memory");
    assert_eq!(off.manifest.omitted[0].reason, "off");
    let rest: Vec<_> = all
        .manifest
        .sections
        .iter()
        .filter(|e| e.name != "memory")
        .cloned()
        .collect();
    assert_eq!(off.manifest.sections, rest);
    assert!(
        !off.text.contains("context omitted"),
        "no budget marker for a switch"
    );
}

#[test]
fn optional_parts_drop_with_a_marker_and_required_parts_error() {
    let env = Env::new();
    let main = env.task("main");
    let mut big = sections();
    big[3].1 = "a".repeat(CONTEXT_BUDGET);
    let b = spawn::build_prompt(
        &main,
        Path::new("/w"),
        "s1",
        Path::new("/bin/thrust"),
        "",
        &big,
        &[],
    )
    .unwrap();
    assert!(!b.text.contains("aaaa"));
    assert!(
        b.text
            .contains("[context omitted over budget: archmap; read the files you need]"),
        "{}",
        b.text
    );
    assert_eq!(b.manifest.omitted.len(), 1);
    assert_eq!(
        (
            b.manifest.omitted[0].name.as_str(),
            b.manifest.omitted[0].reason.as_str()
        ),
        ("archmap", "budget")
    );
    assert!(
        b.text.contains("Criteria:\n- C1: runs"),
        "required parts stay"
    );

    // The required part is never cut: over its budget the prompt is a typed error.
    let mut huge = main.clone();
    huge.acceptance = "x".repeat(REQUIRED_BUDGET + 1);
    let err = spawn::build_prompt(
        &huge,
        Path::new("/w"),
        "s1",
        Path::new("/bin/thrust"),
        "",
        &sections(),
        &[],
    )
    .unwrap_err();
    match err {
        ContextError::RequiredOverBudget { chars, budget } => {
            assert!(chars > REQUIRED_BUDGET);
            assert_eq!(budget, REQUIRED_BUDGET);
        }
    }
}

#[test]
fn switched_off_sections_are_not_built() {
    let env = Env::new();
    let main = env.task("main");
    let all = spawn::worker_sections(&env.svc(), &main, &env.repo.root, &[]);
    let slice = |v: &[(Section, String)], s: Section| {
        v.iter()
            .find(|(x, _)| *x == s)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    };
    assert!(!slice(&all, Section::ArchmapSlice).is_empty());
    let off = spawn::worker_sections(
        &env.svc(),
        &main,
        &env.repo.root,
        &[Section::ArchmapSlice, Section::Interfaces],
    );
    assert!(slice(&off, Section::ArchmapSlice).is_empty());
    assert!(slice(&off, Section::Interfaces).is_empty());
}

/// `thrust run` records each session's manifest on the board, with the switch it ran under.
#[test]
fn a_run_records_the_manifest_with_the_switch() {
    let repo = Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let board = {
        let svc = Service::new(&store, repo.id().fold_case);
        gitrepo::board(
            &svc,
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src/a/**")],
            Some(&["git", "--version"]),
        )
    };
    let script = repo.dir.path().join("script.txt");
    std::fs::write(&script, "init\ncommit src\ndone\nresult\n").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["run", "--board", &board, "--workers", "1"])
        .args(["--session-mem", "512M"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
        .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
        .env("FAKE_CLAUDE_SCRIPT", &script)
        .env(
            "THRUST_TEST_MEM",
            format!("{},{}", 64u64 << 30, 64u64 << 30),
        )
        .env("THRUST_TEST_CPUS", "8")
        .env("THRUST_CTX_OFF", "memory,bogus")
        .env("THRUST_CTX_ON", "history-tool")
        .env_remove("THRUST_RUN_RESERVE")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<(Option<String>, String)> = store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT session_id, data_json FROM events WHERE type = 'observed' ORDER BY seq",
            )?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let data: Vec<serde_json::Value> = rows
        .iter()
        .map(|(_, d)| serde_json::from_str(d).unwrap())
        .collect();
    let m = data
        .iter()
        .find(|d| d["action"] == "context-manifest")
        .unwrap_or_else(|| panic!("no manifest in {data:?}"));
    assert_eq!(m["off"], json!(["memory"]));
    assert_eq!(m["on"], json!(["history-tool"]));
    assert!(
        m["sections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "history"),
        "{m}"
    );
    assert_eq!(m["sections"][0]["name"], "task");
    assert_eq!(m["sections"][0]["required"], true);
    let sid = &rows[data.iter().position(|d| d == m).unwrap()].0;
    assert!(sid.is_some(), "stored with the session");
    // The unknown name is a run warning, not silently ignored.
    assert!(
        data.iter()
            .any(|d| d["action"] == "run-warning" && d["option"] == "context"),
        "{data:?}"
    );
}

/// A run stores each session's prompt prefix hash, so the board report's cache view groups by it
/// instead of showing every session as `unrecorded`.
#[test]
fn a_run_stores_the_prompt_prefix_hash_the_report_groups_by() {
    let repo = Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let board = {
        let svc = Service::new(&store, repo.id().fold_case);
        gitrepo::board(
            &svc,
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src/a/**")],
            Some(&["git", "--version"]),
        )
    };
    let task_id: String = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT id FROM tasks WHERE board_id = ?1 AND key = 'a'",
                params![board],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let task = Service::new(&store, repo.id().fold_case)
        .get_task(&task_id)
        .unwrap()
        .unwrap();
    let script = repo.dir.path().join("script.txt");
    std::fs::write(&script, "init\ncommit src\ndone\nresult\n").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["run", "--board", &board, "--workers", "1"])
        .args(["--session-mem", "512M"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
        .env("FAKE_CLAUDE_SCRIPT", &script)
        .env(
            "THRUST_TEST_MEM",
            format!("{},{}", 64u64 << 30, 64u64 << 30),
        )
        .env("THRUST_TEST_CPUS", "8")
        .env_remove("THRUST_RUN_RESERVE")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stored: Vec<Option<String>> = store
        .read(|c| {
            let mut st = c.prepare("SELECT prompt_prefix_hash FROM run_sessions")?;
            let rows = st.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let want = spawn::prefix_hash(&task);
    assert_eq!(stored, [Some(want.clone())], "one session, hash stored");

    let report = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["board", "report", "--board", &board, "--json"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", &db)
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    let groups: Vec<&str> = v["cache"]["byPrefix"]
        .as_array()
        .unwrap_or_else(|| panic!("no cache view in {v}"))
        .iter()
        .map(|g| g["group"].as_str().unwrap())
        .collect();
    assert_eq!(groups, [want.as_str()], "{v}");
}

#[test]
fn a_worker_sees_the_guide_of_its_worktree() {
    let env = Env::new();
    let task = env.task("main");
    let section = |off: &[Section]| {
        let all = spawn::worker_sections_with(&env.svc(), &task, &env.repo.root, off, &[]);
        let (last, text) = all.into_iter().next_back().unwrap();
        assert_eq!(last, Section::Structure);
        text
    };

    // Without a guide there is nothing, in the prompt or in its manifest.
    assert_eq!(section(&[]), "");
    let all = spawn::worker_sections_with(&env.svc(), &task, &env.repo.root, &[], &[]);
    let built = spawn::build_prompt(
        &task,
        Path::new("/w"),
        "s1",
        Path::new("/bin/thrust"),
        "",
        &all,
        &[],
    )
    .unwrap();
    assert!(!built.text.contains("## Structure"), "{}", built.text);
    assert!(
        built
            .manifest
            .sections
            .iter()
            .all(|e| e.name != "structure")
    );

    write(
        &env.repo.root,
        ".thrust/structure.json",
        r#"{"version":1,"limits":{"fileLines":800},"areas":[
        {"path":"src/main/**","owns":"the app"},{"path":"src/dep/**","owns":"the helpers"}]}"#,
    );
    let text = section(&[]);
    assert!(
        text.contains("the app") && !text.contains("the helpers"),
        "{text}"
    );
    assert!(
        text.contains("`thrust structure check --base main`"),
        "{text}"
    );
    assert!(env.context("main").1.ends_with(&text), "{text}");

    assert_eq!(parse_ctx_off("structure").0, [Section::Structure]);
    assert_eq!(section(&[Section::Structure]), "");

    write(&env.repo.root, ".thrust/structure.json", r#"{"version":9}"#);
    assert_eq!(section(&[]), "");
}
