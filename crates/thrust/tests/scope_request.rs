//! Scope requests routed L1-L5 in code (thrust_core::scoperoute) and acted on by the service,
//! and `sibling_diff` over the board's commit evidence.

mod common;

use std::path::Path;
use std::process::Command;

use common::*;
use serde_json::{Value, json};
use thrust_board::service::scope::{scope_request, sibling_diff};
use thrust_board::service::{Code, Service};
use thrust_core::plan::PlannedTask;
use thrust_core::state::TaskStatus;

fn task(key: &str, scope: &[&str]) -> PlannedTask {
    let mut t = planned(key, &[]);
    t.write_scope = scope.iter().map(|s| (*s).to_owned()).collect();
    t
}

/// A started board of `tasks` on repo `repo_key`, created by `planner`, with `a` claimed by `w1`.
fn board(svc: &Service<'_>, repo_key: &str, tasks: Vec<PlannedTask>) -> (String, String) {
    let b = create_by(svc, repo_key, "B", tasks, Some(&["check"]), Some("planner"))
        .board
        .id;
    svc.start(&b).unwrap();
    let a = task_by_key(svc, &b, "a").id;
    svc.claim(&b, "w1", Some(&a), None).unwrap().unwrap();
    (b, a)
}

fn claim(svc: &Service<'_>, b: &str, key: &str, session: &str) -> String {
    let id = task_by_key(svc, b, key).id;
    svc.claim(b, session, Some(&id), None).unwrap().unwrap();
    id
}

fn autoedits(svc: &Service<'_>, b: &str) -> Vec<Value> {
    events(svc.store(), b)
        .into_iter()
        .filter(|e| e.1 == "board.autoedit")
        .map(|e| e.4)
        .collect()
}

#[test]
fn additive_to_an_unowned_file_widens_notes_and_audits() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    let v = scope_request(&svc, &a, "src/new/x.rs", "additive", "new helper").unwrap();
    assert_eq!(v["level"], "L2", "{v}");
    assert_eq!(v["outcome"], "granted");
    let t = svc.get_task(&a).unwrap().unwrap();
    assert!(t.write_scope.contains(&"src/new/x.rs".to_owned()));
    assert!(t.note.unwrap().contains("widened with src/new/x.rs"));
    let ev = autoedits(&svc, &b);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["edit"]["kind"], "widenScope");
    assert_eq!(ev[0]["scopeRequest"]["level"], "L2");
    assert!(ev[0].get("generation").is_some() && ev[0].get("autonomy").is_some());
    // Asking again is answered from the scope.
    let v = scope_request(&svc, &a, "src/new/x.rs", "additive", "again").unwrap();
    assert_eq!(v["outcome"], "inScope");
}

#[test]
fn a_linked_test_and_a_file_the_gate_failure_names_are_granted_for_modifying_changes() {
    let f = setup();
    let svc = f.svc();
    let mut a = task("a", &["crates/x/src/**"]);
    a.acceptance = "fix the gate: Diff in crates/y/src/z.rs at line 3:".into();
    let (_, a) = board(&svc, "/r", vec![a, task("b", &["docs/**"])]);
    let v = scope_request(&svc, &a, "crates/x/tests/it.rs", "modifying", "pin").unwrap();
    assert_eq!(v["level"], "L2", "{v}");
    assert_eq!(v["class"], "test");
    let v = scope_request(&svc, &a, "crates/y/src/z.rs", "modifying", "fmt tail").unwrap();
    assert_eq!(v["level"], "L2", "{v}");
    // An unlinked test file of another crate is a normal file: modifying goes to the planner.
    let v = scope_request(&svc, &a, "crates/w/tests/it.rs", "modifying", "x").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
}

#[test]
fn mechanical_is_l1_even_on_a_hot_file_but_additive_hot_goes_to_the_planner() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    let v = scope_request(&svc, &a, "Cargo.toml", "additive", "a dep").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    assert_eq!(v["class"], "hot");
    let v = scope_request(&svc, &a, "Cargo.lock", "mechanical", "lock refresh").unwrap();
    assert_eq!(v["level"], "L1", "{v}");
    assert_eq!(autoedits(&svc, &b)[0]["scopeRequest"]["level"], "L1");
}

#[test]
fn additive_overlap_with_a_pending_task_amends_it_and_a_repeat_goes_to_the_planner() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    let bid = task_by_key(&svc, &b, "b").id;
    let v = scope_request(&svc, &a, "src/b/y.rs", "additive", "needs a hook").unwrap();
    assert_eq!(v["level"], "L3", "{v}");
    assert_eq!(v["deferredTo"], json!(bid));
    let owner = svc.get_task(&bid).unwrap().unwrap();
    assert!(owner.note.unwrap().contains("scope request from task a"));
    assert!(
        !svc.get_task(&a)
            .unwrap()
            .unwrap()
            .write_scope
            .iter()
            .any(|g| g == "src/b/y.rs")
    );
    let ev = autoedits(&svc, &b);
    assert_eq!(ev[0]["edit"]["kind"], "amendPending");

    let v = scope_request(&svc, &a, "src/b/y.rs", "additive", "still needed").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    assert_eq!(v["reason"], "asked before");
}

fn after(key: &str, deps: &[&str], scope: &[&str]) -> PlannedTask {
    let mut t = task(key, scope);
    t.depends_on_keys = deps.iter().map(|d| (*d).to_owned()).collect();
    t
}

#[test]
fn a_file_owned_only_by_tasks_waiting_on_the_asker_is_granted() {
    let f = setup();
    let svc = f.svc();
    // `c` waits on `a` through `b`, and both own the file: nobody else can write it before `a`.
    let (b, a) = board(
        &svc,
        "/r",
        vec![
            task("a", &["src/a/**"]),
            after("b", &["a"], &["src/gen/**"]),
            after("c", &["b"], &["src/gen/call.go"]),
        ],
    );
    let v = scope_request(&svc, &a, "src/gen/call.go", "modifying", "new types").unwrap();
    assert_eq!(v["level"], "L2", "{v}");
    assert_eq!(v["outcome"], "granted");
    assert_eq!(v["owner"]["kind"], "waiting");
    let v = scope_request(&svc, &a, "src/gen/expr.go", "additive", "new types").unwrap();
    assert_eq!(v["level"], "L2", "{v}");
    let t = svc.get_task(&a).unwrap().unwrap();
    assert!(t.write_scope.contains(&"src/gen/call.go".to_owned()));
    assert_eq!(autoedits(&svc, &b)[0]["edit"]["kind"], "widenScope");
}

#[test]
fn one_owner_that_does_not_wait_on_the_asker_keeps_the_file() {
    // Whichever of the two owners the board lists first.
    for (first, second) in [("b", "c"), ("c", "b")] {
        let f = setup();
        let svc = f.svc();
        let owner = |key| match key {
            "b" => after("b", &["a"], &["src/gen/**"]),
            _ => task("c", &["src/gen/**"]),
        };
        let (b, a) = board(
            &svc,
            "/r",
            vec![task("a", &["src/a/**"]), owner(first), owner(second)],
        );
        let v = scope_request(&svc, &a, "src/gen/x.go", "modifying", "x").unwrap();
        assert_eq!(v["level"], "L4", "{v}");
        let c = task_by_key(&svc, &b, "c").id;
        assert_eq!(v["owner"], json!({ "kind": "pending", "taskId": c }));
    }
}

#[test]
fn a_running_owner_keeps_the_file_beside_a_waiting_one() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![
            task("a", &["src/a/**"]),
            after("b", &["a"], &["src/gen/**"]),
            task("c", &["src/gen/x.go"]),
        ],
    );
    claim(&svc, &b, "c", "w2");
    let v = scope_request(&svc, &a, "src/gen/x.go", "modifying", "x").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    assert_eq!(v["owner"]["kind"], "running");
}

#[test]
fn a_hot_file_of_a_waiting_owner_is_not_granted() {
    let f = setup();
    let svc = f.svc();
    let (_, a) = board(
        &svc,
        "/r",
        vec![
            task("a", &["src/a/**"]),
            after("b", &["a"], &["Cargo.toml", "Cargo.lock"]),
        ],
    );
    let v = scope_request(&svc, &a, "Cargo.toml", "modifying", "x").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    let v = scope_request(&svc, &a, "Cargo.lock", "additive", "x").unwrap();
    assert_eq!(v["outcome"], "deferred", "{v}");
}

#[test]
fn grants_of_waiting_owners_files_stay_inside_the_envelope() {
    let f = setup();
    let svc = f.svc();
    let (_, a) = board(
        &svc,
        "/r",
        vec![
            task("a", &["src/a/**"]),
            after("b", &["a"], &["src/gen/**"]),
        ],
    );
    let max = thrust_core::treecaps::Envelope::default().max_added_per_generation;
    for i in 0..=max {
        let v = scope_request(&svc, &a, &format!("src/gen/{i}.go"), "modifying", "x").unwrap();
        assert_eq!(v["level"], if i < max { "L2" } else { "L4" }, "{v}");
    }
}

#[test]
fn overlap_with_a_running_task_messages_the_planner_and_the_worker_continues() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    claim(&svc, &b, "b", "w2");
    let v = scope_request(&svc, &a, "src/b/y.rs", "additive", "shared type").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    assert_eq!(v["outcome"], "planner");
    let inbox = svc.inbox("planner", &b).unwrap();
    assert!(
        inbox
            .iter()
            .any(|m| m.body.contains("Scope request from task a")),
        "{inbox:?}"
    );
    assert_eq!(
        svc.get_task(&a).unwrap().unwrap().status,
        TaskStatus::Running
    );
    assert!(autoedits(&svc, &b).is_empty());
}

#[test]
fn a_breaking_change_raises_a_decision_and_blocks_the_task() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    let v = scope_request(&svc, &a, "src/api.rs", "breaking", "rename").unwrap();
    assert_eq!(v["level"], "L5", "{v}");
    let id = v["decisionId"].as_str().unwrap().to_owned();
    let t = svc.get_task(&a).unwrap().unwrap();
    assert_eq!(t.status, TaskStatus::Blocked);
    assert_eq!(
        svc.unblock_when(&a).unwrap(),
        Some(format!("decision:{id}"))
    );
    let open: i64 = svc
        .store()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM decisions WHERE id = ?1 AND status = 'open' AND one_way = 1",
                [&id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(open, 1);
    assert!(
        svc.inbox("planner", &b)
            .unwrap()
            .iter()
            .any(|m| m.body.contains(&id))
    );
}

#[test]
fn automatic_widens_stay_inside_the_envelope() {
    let f = setup();
    let svc = f.svc();
    let (_, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    for i in 0..8 {
        let v = scope_request(&svc, &a, &format!("src/n{i}.rs"), "additive", "x").unwrap();
        assert_eq!(v["level"], "L2", "{i}: {v}");
    }
    let v = scope_request(&svc, &a, "src/n8.rs", "additive", "x").unwrap();
    assert_eq!(v["level"], "L4", "{v}");
    // Mechanical changes are not counted against it.
    let v = scope_request(&svc, &a, "src/n9.rs", "mechanical", "x").unwrap();
    assert_eq!(v["level"], "L1", "{v}");
}

#[test]
fn bad_requests_are_refused() {
    let f = setup();
    let svc = f.svc();
    let (b, a) = board(
        &svc,
        "/r",
        vec![task("a", &["src/a/**"]), task("b", &["src/b/**"])],
    );
    let bid = task_by_key(&svc, &b, "b").id;
    expect_err(
        scope_request(&svc, &a, "src/x.rs", "huge", "w"),
        Code::Invalid,
    );
    expect_err(
        scope_request(&svc, &a, "src/x.rs", "additive", " "),
        Code::Invalid,
    );
    expect_err(
        scope_request(&svc, &a, "src/**", "additive", "w"),
        Code::Invalid,
    );
    expect_err(
        scope_request(&svc, &a, "../x.rs", "additive", "w"),
        Code::Invalid,
    );
    expect_err(
        scope_request(&svc, &bid, "src/x.rs", "additive", "w"),
        Code::Conflict,
    );
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {o:?}");
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

#[test]
fn sibling_diff_lists_scope_commits_and_shows_one_files_board_diff() {
    let f = setup();
    let svc = f.svc();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(root.join("src/a")).unwrap();
    std::fs::write(root.join("src/a/x.rs"), "fn x() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "init"]);
    std::fs::write(root.join("src/a/x.rs"), "fn x() {}\nfn sibling() {}\n").unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/d.md"), "d\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "b work"]);
    let sha = git(root, &["rev-parse", "HEAD"]);

    let key = format!("{}/.git", root.display().to_string().replace('\\', "/"));
    let (b, a) = board(
        &svc,
        &key,
        vec![task("a", &["src/a/**"]), task("b", &["docs/**"])],
    );
    let bid = claim(&svc, &b, "b", "w2");
    svc.record_evidence(
        &bid,
        "w2",
        "commit",
        true,
        json!({ "sha": sha, "paths": ["src/a/x.rs", "docs/d.md"] }),
    )
    .unwrap();
    svc.record_evidence(
        &bid,
        "w2",
        "commit",
        true,
        json!({ "sha": "abc", "paths": ["docs/e.md"] }),
    )
    .unwrap();

    let v = sibling_diff(&svc, &a, None).unwrap();
    let commits = v["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 1, "{v}");
    assert_eq!(commits[0]["paths"], json!(["src/a/x.rs"]));
    assert!(
        commits[0]["line"]
            .as_str()
            .unwrap()
            .contains("b: src/a/x.rs")
    );

    let v = sibling_diff(&svc, &a, Some("src/a/x.rs")).unwrap();
    let diff = v["diff"].as_str().unwrap();
    assert!(diff.contains("+fn sibling() {}"), "{v}");
    assert!(!diff.contains("docs/d.md"), "{v}");
    // A task's own commits are not its siblings'.
    let v = sibling_diff(&svc, &bid, None).unwrap();
    assert!(v["commits"].as_array().unwrap().is_empty(), "{v}");
}
