//! Board-level cases of board-lite's `service.test.ts`: create, start, settle, cancel-cascade,
//! edit validation, replan diff and the board resolve order.

mod common;

use common::*;
use serde_json::json;
use thrust_board::service::{BoardMode, Code};
use thrust_core::edit::{EditOp, Update};
use thrust_core::plan::{Criterion, PlanFile, ProblemCode};
use thrust_core::state::{BoardStatus, TaskStatus};

#[test]
fn start_readies_only_dependency_free_tasks() {
    let f = setup();
    let svc = f.svc();
    let v = create(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[]), planned("b", &["a"])],
        Some(&["node", "-e", "0"]),
    );
    assert_eq!(v.board.status, BoardStatus::Draft);
    assert!(v.tasks.iter().all(|t| t.status == TaskStatus::Pending));
    assert_eq!(v.waves, vec![vec!["a".to_string()], vec!["b".to_string()]]);
    assert_eq!(v.board.verify, Some(json!(["node", "-e", "0"])));
    let b = &v.tasks[1];
    assert_eq!(b.depends_on, vec![v.tasks[0].id.clone()]);

    let id = v.board.id.clone();
    let started = svc.start(&id).unwrap();
    assert_eq!(started.board.status, BoardStatus::Running);
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Ready);
    assert_eq!(task_by_key(&svc, &id, "b").status, TaskStatus::Pending);
    assert_eq!(started.counts.get(TaskStatus::Ready), 1);
    assert_eq!(
        event_types(&f.store, &id),
        ["board.created", "board.status", "task.status"]
    );
}

#[test]
fn create_board_ids_title_and_stored_plan() {
    let f = setup();
    let svc = f.svc();
    let mut p = planned("a", &[]);
    p.write_scope = vec!["src\\x\\**".into(), "src/x/**".into()];
    p.extra.insert("tier".into(), json!("cheap"));
    let mut file = plan(vec![p], None);
    file.request = Some("From the request".into());
    let v = svc
        .create_board(
            &repo("/r"),
            &file,
            None,
            "my-plan.json",
            BoardMode::Shared,
            None,
            Some("s-plan"),
        )
        .unwrap();
    assert!(v.board.id.starts_with("b_"), "{}", v.board.id);
    assert!(v.tasks[0].id.starts_with("t_"));
    assert_eq!(v.board.title, "From the request");
    assert_eq!(v.board.verify, None);
    assert_eq!(v.board.created_by_session.as_deref(), Some("s-plan"));
    assert_eq!(v.board.repo_root, "/r");
    // Scopes are normalised and deduplicated on insert; the plan keeps its extra fields.
    assert_eq!(v.tasks[0].write_scope, vec!["src/x/**".to_string()]);
    let stored = v.tasks[0].plan.as_ref().unwrap();
    assert_eq!(stored.extra.get("tier"), Some(&json!("cheap")));
    let ev = &events(&f.store, &v.board.id)[0];
    assert_eq!(ev.1, "board.created");
    assert_eq!(ev.4, json!({"title": "From the request", "tasks": 1}));

    // No --title and no request: the file name without its extension.
    let v = svc
        .create_board(
            &repo("/r"),
            &plan(vec![planned("a", &[])], None),
            None,
            "my.plan.json",
            BoardMode::Shared,
            None,
            None,
        )
        .unwrap();
    assert_eq!(v.board.title, "my.plan");
    assert_eq!(v.board.created_by_session, None);
    // --title wins over the request.
    let v = svc
        .create_board(
            &repo("/r"),
            &file,
            Some("Explicit"),
            "x.json",
            BoardMode::Shared,
            None,
            None,
        )
        .unwrap();
    assert_eq!(v.board.title, "Explicit");
}

#[test]
fn create_records_mode_and_target() {
    let f = setup();
    let svc = f.svc();
    let v = svc
        .create_board(
            &repo("/r"),
            &plan(vec![planned("a", &[])], None),
            Some("W"),
            "p.json",
            BoardMode::Worktree,
            Some("main"),
            None,
        )
        .unwrap();
    assert_eq!(v.board.mode, BoardMode::Worktree);
    assert_eq!(v.board.target_ref.as_deref(), Some("main"));
    assert_eq!(v.board.merge_approval, "auto");
    let again = svc.show(&v.board.id).unwrap();
    assert_eq!(again.board.mode, BoardMode::Worktree);
    assert_eq!(again.board.target_ref.as_deref(), Some("main"));
    let j = serde_json::to_value(&again.board).unwrap();
    assert_eq!(j["mode"], json!("worktree"));
    assert_eq!(j["targetRef"], json!("main"));

    // A shared board prints exactly the Node row's fields.
    let s = create(&svc, "/r", "S", vec![planned("a", &[])], None);
    assert_eq!(s.board.mode, BoardMode::Shared);
    let j = serde_json::to_value(&s.board).unwrap();
    let keys: Vec<&String> = j.as_object().unwrap().keys().collect();
    let mut want = vec![
        "createdAt",
        "createdBySession",
        "id",
        "remote",
        "repoRoot",
        "status",
        "title",
        "updatedAt",
        "verify",
    ];
    want.sort();
    assert_eq!(keys, want);

    // A target only means something in worktree mode.
    let e = expect_err(
        svc.create_board(
            &repo("/r"),
            &plan(vec![planned("a", &[])], None),
            None,
            "p.json",
            BoardMode::Shared,
            Some("main"),
            None,
        ),
        Code::Invalid,
    );
    assert_eq!(e.message, "--target needs --mode worktree");
}

#[test]
fn rejects_an_invalid_plan_with_problems_attached() {
    let f = setup();
    let svc = f.svc();
    let e = expect_err(
        svc.create_board(
            &repo("/r"),
            &plan(vec![planned("a", &["b"]), planned("b", &["a"])], None),
            Some("B"),
            "p.json",
            BoardMode::Shared,
            None,
            None,
        ),
        Code::Invalid,
    );
    assert_eq!(e.problems[0].code, ProblemCode::Cycle);
    assert!(
        e.message.starts_with("invalid plan: dependency cycle"),
        "{}",
        e.message
    );
    let e = expect_err(
        svc.create_board(
            &repo("/r"),
            &plan(vec![], None),
            None,
            "p.json",
            BoardMode::Shared,
            None,
            None,
        ),
        Code::Invalid,
    );
    assert_eq!(e.message, "a board needs at least one task");
    assert_eq!(e.to_string(), "INVALID: a board needs at least one task");
    assert!(svc.list(None).unwrap().is_empty());
}

#[test]
fn board_transitions_are_checked() {
    let f = setup();
    let svc = f.svc();
    let id = create(&svc, "/r", "B", vec![planned("a", &[])], None)
        .board
        .id;
    svc.start(&id).unwrap();
    let e = expect_err(svc.start(&id), Code::Conflict);
    assert_eq!(
        e.to_string(),
        "CONFLICT: board cannot go from running to running"
    );
    svc.pause(&id).unwrap();
    assert_eq!(svc.resume(&id).unwrap().board.status, BoardStatus::Running);
    svc.cancel(&id).unwrap();
    let e = expect_err(svc.resume(&id), Code::Conflict);
    assert_eq!(e.message, "board cannot go from cancelled to running");
    let e = expect_err(svc.start("b_nope"), Code::NotFound);
    assert_eq!(e.to_string(), "NOT_FOUND: no board b_nope");
}

#[test]
fn cancel_board_cancels_every_unsettled_task_but_keeps_failed() {
    let f = setup();
    let svc = f.svc();
    let v = create(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[]), planned("b", &[]), planned("c", &[])],
        None,
    );
    let id = v.board.id.clone();
    svc.start(&id).unwrap();
    force_status(&f.store, &v.tasks[2].id, "failed");
    let after = svc.cancel(&id).unwrap();
    assert_eq!(after.board.status, BoardStatus::Cancelled);
    let st: Vec<TaskStatus> = after.tasks.iter().map(|t| t.status).collect();
    assert_eq!(
        st,
        [
            TaskStatus::Cancelled,
            TaskStatus::Cancelled,
            TaskStatus::Failed
        ]
    );
    // A cancelled board does not settle to done.
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Cancelled);
}

#[test]
fn settle_completes_the_board_when_every_task_is_settled() {
    let f = setup();
    let svc = f.svc();
    let v = create(
        &svc,
        "/r",
        "B",
        vec![planned("a", &[]), planned("b", &["a"])],
        None,
    );
    let id = v.board.id.clone();
    // Settling a draft board does nothing.
    settle(&f.store, &id);
    assert_eq!(task_by_key(&svc, &id, "a").status, TaskStatus::Pending);
    svc.start(&id).unwrap();
    force_status(&f.store, &v.tasks[0].id, "done");
    settle(&f.store, &id);
    assert_eq!(task_by_key(&svc, &id, "b").status, TaskStatus::Ready);
    force_status(&f.store, &v.tasks[1].id, "cancelled");
    settle(&f.store, &id);
    assert_eq!(svc.show(&id).unwrap().board.status, BoardStatus::Done);
}

fn settle(store: &thrust_store::Store, id: &str) {
    store
        .write(|tx| {
            thrust_board::service::Service::settle(tx, id)
                .map_err(|e| thrust_store::StoreError::Invalid(e.to_string()))
        })
        .unwrap();
}

// ---- edits

fn started(keys: &[(&str, &[&str])]) -> (Fixture, String) {
    let f = setup();
    let id = {
        let svc = f.svc();
        let tasks = keys.iter().map(|(k, d)| planned(k, d)).collect();
        let id = create(&svc, "/r", "B", tasks, None).board.id;
        svc.start(&id).unwrap();
        id
    };
    (f, id)
}

fn update(task_id: &str) -> Update {
    Update {
        task_id: task_id.into(),
        ..Default::default()
    }
}

#[test]
fn edit_add_update_remove_and_whole_plan_recheck() {
    let (f, id) = started(&[("a", &[]), ("b", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    force_status(&f.store, &a.id, "running");
    expect_err(
        svc.edit(
            &id,
            &[EditOp::Remove {
                task_id: a.id.clone(),
            }],
        ),
        Code::Conflict,
    );

    let b = task_by_key(&svc, &id, "b");
    let after = svc
        .edit(
            &id,
            &[
                EditOp::Add {
                    tasks: vec![planned("c", &["a"])],
                },
                EditOp::Update(Update {
                    title: Some("Renamed".into()),
                    ..update(&b.id)
                }),
            ],
        )
        .unwrap();
    let mut keys: Vec<&str> = after.tasks.iter().map(|t| t.key.as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["a", "b", "c"]);
    assert_eq!(task_by_key(&svc, &id, "b").title, "Renamed");
    let c = task_by_key(&svc, &id, "c");
    assert_eq!(c.status, TaskStatus::Pending);
    assert_eq!(c.depends_on, vec![a.id.clone()]);
    let ev = events(&f.store, &id);
    let edited = ev.iter().find(|e| e.1 == "board.edited").unwrap();
    assert_eq!(
        edited.4,
        json!({"added": ["c"], "removed": [], "updated": ["b"]})
    );

    let removed = svc
        .edit(
            &id,
            &[EditOp::Remove {
                task_id: b.id.clone(),
            }],
        )
        .unwrap();
    let mut keys: Vec<&str> = removed.tasks.iter().map(|t| t.key.as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["a", "c"]);
    // The result is re-validated as a whole plan.
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Add {
                tasks: vec![planned("d", &["nope"])],
            }],
        ),
        Code::Invalid,
    );
    assert!(!e.problems.is_empty());
}

#[test]
fn scope_or_update_on_a_running_task_is_conflict() {
    let (f, id) = started(&[("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    force_status(&f.store, &a.id, "running");
    let msg = format!(
        "Task {} is running; only pending or ready tasks can be edited",
        a.id
    );
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Scope {
                task_id: a.id.clone(),
                write_scope: vec!["src/z/**".into()],
            }],
        ),
        Code::Conflict,
    );
    assert_eq!(e.message, msg);
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                title: Some("x".into()),
                ..update(&a.id)
            })],
        ),
        Code::Conflict,
    );
    assert_eq!(e.message, msg);
}

#[test]
fn running_task_scope_may_only_widen_and_the_event_says_so() {
    let (f, id) = started(&[("a", &[]), ("b", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    force_status(&f.store, &a.id, "running");
    let widen = |scope: &[&str]| {
        svc.edit(
            &id,
            &[EditOp::Scope {
                task_id: a.id.clone(),
                write_scope: scope.iter().map(|s| (*s).to_owned()).collect(),
            }],
        )
    };
    let v = widen(&["src/a/**", "tests/**"]).unwrap();
    let t = v.tasks.iter().find(|t| t.key == "a").unwrap();
    assert_eq!(t.write_scope, ["src/a/**", "tests/**"]);
    assert_eq!(t.status, TaskStatus::Running);
    let ev = events(&f.store, &id);
    let last = ev.iter().rev().find(|e| e.1 == "board.edited").unwrap();
    assert_eq!(
        last.4["widened"],
        json!([{ "task": "a", "added": ["tests/**"] }])
    );
    // Dropping a glob is still a refusal, and so is overlapping a running task.
    expect_err(widen(&["tests/**"]), Code::Conflict);
    let b = task_by_key(&svc, &id, "b");
    force_status(&f.store, &b.id, "running");
    let e = expect_err(
        widen(&["src/a/**", "tests/**", "src/b/x/**"]),
        Code::Conflict,
    );
    assert!(e.message.contains(&b.id), "{}", e.message);
}

#[test]
fn edit_unknown_task_is_not_found() {
    let (f, id) = started(&[("a", &[])]);
    let e = expect_err(
        f.svc().edit(
            &id,
            &[EditOp::Remove {
                task_id: "t_nope".into(),
            }],
        ),
        Code::NotFound,
    );
    assert_eq!(e.message, "Task t_nope not found");
}

#[test]
fn edit_remove_allows_cancelled() {
    let (f, id) = started(&[("a", &[]), ("b", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    force_status(&f.store, &a.id, "cancelled");
    let v = svc.edit(&id, &[EditOp::Remove { task_id: a.id }]).unwrap();
    let keys: Vec<&str> = v.tasks.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, ["b"]);
}

#[test]
fn update_depends_on_rewires_and_re_pends_a_ready_task() {
    let (f, id) = started(&[("a", &[]), ("b", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    assert_eq!(b.status, TaskStatus::Ready);
    let v = svc
        .edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec![a.id.clone()]),
                ..update(&b.id)
            })],
        )
        .unwrap();
    let nb = v.tasks.iter().find(|t| t.key == "b").unwrap();
    assert_eq!(nb.depends_on, vec![a.id.clone()]);
    assert_eq!(nb.status, TaskStatus::Pending);
    assert_eq!(
        nb.plan.as_ref().unwrap().depends_on_keys,
        vec!["a".to_string()]
    );
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec!["t_zz".into()]),
                ..update(&b.id)
            })],
        ),
        Code::Invalid,
    );
    assert_eq!(e.message, "unknown dependency t_zz");
    // A task may not depend on itself.
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec![a.id.clone()]),
                ..update(&a.id)
            })],
        ),
        Code::Invalid,
    );
    assert_eq!(e.message, format!("unknown dependency {}", a.id));
}

#[test]
fn update_depends_on_accepts_plan_keys_like_add() {
    let (f, id) = started(&[("a", &[]), ("b", &[]), ("c", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    let c = task_by_key(&svc, &id, "c");
    // A key and an id in the same list both resolve to ids.
    let v = svc
        .edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec!["a".into(), b.id.clone()]),
                ..update(&c.id)
            })],
        )
        .unwrap();
    let nc = v.tasks.iter().find(|t| t.key == "c").unwrap();
    assert_eq!(nc.depends_on, vec![a.id.clone(), b.id.clone()]);
    assert_eq!(nc.status, TaskStatus::Pending);
    assert_eq!(
        nc.plan.as_ref().unwrap().depends_on_keys,
        vec!["a".to_string(), "b".to_string()]
    );
    // An unknown key is still refused, by the name it was given.
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec!["nope".into()]),
                ..update(&b.id)
            })],
        ),
        Code::Invalid,
    );
    assert_eq!(e.message, "unknown dependency nope");
    // Its own key is a self-dependency.
    expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                depends_on: Some(vec!["b".into()]),
                ..update(&b.id)
            })],
        ),
        Code::Invalid,
    );
}

#[test]
fn new_acceptance_drops_criteria_same_acceptance_or_title_keeps_them() {
    let f = setup();
    let svc = f.svc();
    let criteria = vec![Criterion {
        id: "c1".into(),
        text: "works".into(),
        test: Some("src/x.test.ts".into()),
        manual: None,
    }];
    let with = |k: &str| {
        let mut p = planned(k, &[]);
        p.criteria = Some(criteria.clone());
        p
    };
    let id = create(&svc, "/r", "b", vec![with("a"), with("b"), with("c")], None)
        .board
        .id;
    let (a, b, c) = (
        task_by_key(&svc, &id, "a").id,
        task_by_key(&svc, &id, "b").id,
        task_by_key(&svc, &id, "c").id,
    );
    let v = svc
        .edit(
            &id,
            &[
                EditOp::Update(Update {
                    acceptance: Some("a now does more".into()),
                    ..update(&a)
                }),
                EditOp::Update(Update {
                    acceptance: Some("do b".into()),
                    ..update(&b)
                }),
                EditOp::Update(Update {
                    title: Some("c renamed".into()),
                    ..update(&c)
                }),
            ],
        )
        .unwrap();
    let plan_of = |v: &thrust_board::service::BoardView, k: &str| {
        v.tasks
            .iter()
            .find(|t| t.key == k)
            .unwrap()
            .plan
            .clone()
            .unwrap()
    };
    assert_eq!(plan_of(&v, "a").acceptance, "a now does more");
    assert_eq!(plan_of(&v, "a").criteria, None);
    assert_eq!(plan_of(&v, "b").criteria, Some(criteria.clone()));
    assert_eq!(plan_of(&v, "c").criteria, Some(criteria.clone()));

    let next = vec![Criterion {
        id: "c2".into(),
        text: "more".into(),
        test: Some("src/y.test.ts".into()),
        manual: None,
    }];
    let w = svc
        .edit(
            &id,
            &[
                EditOp::Update(Update {
                    criteria: Some(Some(next.clone())),
                    ..update(&a)
                }),
                EditOp::Update(Update {
                    criteria: Some(None),
                    ..update(&b)
                }),
            ],
        )
        .unwrap();
    assert_eq!(plan_of(&w, "a").criteria, Some(next));
    assert_eq!(plan_of(&w, "b").criteria, None);
}

#[test]
fn add_may_depend_on_an_existing_task_id() {
    let (f, id) = started(&[("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let v = svc
        .edit(
            &id,
            &[EditOp::Add {
                tasks: vec![planned("c", &[&a.id])],
            }],
        )
        .unwrap();
    let c = v.tasks.iter().find(|t| t.key == "c").unwrap();
    assert_eq!(c.depends_on, vec![a.id.clone()]);
    assert_eq!(c.status, TaskStatus::Pending);
}

#[test]
fn remove_of_a_needed_task_is_conflict_unless_deps_change_in_the_batch() {
    let (f, id) = started(&[("a", &[]), ("b", &["a"])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let b = task_by_key(&svc, &id, "b");
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Remove {
                task_id: a.id.clone(),
            }],
        ),
        Code::Conflict,
    );
    assert!(e.message.contains(&b.id), "{}", e.message);
    let v = svc
        .edit(
            &id,
            &[
                EditOp::Remove {
                    task_id: a.id.clone(),
                },
                EditOp::Update(Update {
                    depends_on: Some(vec![]),
                    ..update(&b.id)
                }),
            ],
        )
        .unwrap();
    assert_eq!(v.tasks.len(), 1);
    assert_eq!(v.tasks[0].key, "b");
    assert_eq!(v.tasks[0].status, TaskStatus::Ready);
}

#[test]
fn an_edit_that_breaks_the_schema_is_invalid_and_changes_nothing() {
    let (f, id) = started(&[("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Update(Update {
                title: Some("x".repeat(250)),
                ..update(&a.id)
            })],
        ),
        Code::Invalid,
    );
    assert!(
        e.message.starts_with("task a is invalid: title"),
        "{}",
        e.message
    );
    assert_eq!(task_by_key(&svc, &id, "a").title, "Task a");
}

#[test]
fn edit_refuses_backslash_scopes() {
    let (f, id) = started(&[("a", &[])]);
    let svc = f.svc();
    let a = task_by_key(&svc, &id, "a");
    let e = expect_err(
        svc.edit(
            &id,
            &[EditOp::Scope {
                task_id: a.id,
                write_scope: vec!["src\\a.ts".into()],
            }],
        ),
        Code::Invalid,
    );
    assert_eq!(e.to_string(), "INVALID: use forward slashes: src\\a.ts");
}

#[test]
fn edit_on_a_finished_board_is_conflict() {
    let (f, id) = started(&[("a", &[])]);
    let svc = f.svc();
    svc.cancel(&id).unwrap();
    let a = task_by_key(&svc, &id, "a");
    let e = expect_err(
        svc.edit(&id, &[EditOp::Remove { task_id: a.id }]),
        Code::Conflict,
    );
    assert_eq!(e.message, "board is cancelled");
}

// ---- replan

#[test]
fn replan_diff_dry_run_then_apply() {
    let (f, id) = started(&[("a", &[]), ("b", &[])]);
    let svc = f.svc();
    let b = task_by_key(&svc, &id, "b");
    force_status(&f.store, &task_by_key(&svc, &id, "a").id, "running");
    let mut nb = planned("b", &[]);
    nb.title = "B renamed".into();
    // `a` is started work: dropping it from the plan leaves it alone.
    let revised = vec![nb, planned("c", &["b"])];

    let dry = svc.replan(&id, &revised, true).unwrap();
    assert!(dry.dry_run);
    assert!(dry.board.is_none());
    assert_eq!(dry.diff.not_in_plan.len(), 1);
    assert_eq!(dry.diff.not_in_plan[0].key.as_deref(), Some("a"));
    assert!(
        dry.diff
            .ops
            .iter()
            .any(|o| matches!(o, EditOp::Add { tasks } if tasks[0].key == "c"))
    );
    assert!(
        dry.diff
            .ops
            .iter()
            .any(|o| matches!(o, EditOp::Update(u) if u.task_id == b.id))
    );
    assert_eq!(task_by_key(&svc, &id, "b").title, "Task b");

    let wet = svc.replan(&id, &revised, false).unwrap();
    let board = wet.board.unwrap();
    assert_eq!(board.tasks.len(), 3);
    assert_eq!(task_by_key(&svc, &id, "b").title, "B renamed");
    assert_eq!(task_by_key(&svc, &id, "c").depends_on, vec![b.id.clone()]);
    // Nothing left to change: no ops, no edit.
    let again = svc
        .replan(
            &id,
            &[planned_named("b", "B renamed"), planned("c", &["b"])],
            false,
        )
        .unwrap();
    assert!(again.diff.ops.is_empty());
    assert!(again.board.is_none());
}

fn planned_named(key: &str, title: &str) -> thrust_core::plan::PlannedTask {
    let mut p = planned(key, &[]);
    p.title = title.into();
    p
}

// ---- resolve order

#[test]
fn board_for_repo_returns_the_newest_open_board() {
    let f = setup();
    let svc = f.svc();
    let one = create(&svc, "/r", "1", vec![planned("a", &[])], None);
    svc.cancel(&one.board.id).unwrap();
    assert!(svc.board_for_repo("/r").unwrap().is_none());
    f.advance(1000);
    let two = create(&svc, "/r", "2", vec![planned("a", &[])], None);
    assert_eq!(
        svc.board_for_repo("/r").unwrap().unwrap().board.id,
        two.board.id
    );
    assert!(svc.board_for_repo("/other").unwrap().is_none());
}

#[test]
fn board_for_repo_prefers_running_then_paused_then_draft() {
    let f = setup();
    let svc = f.svc();
    let mk = |title: &str| {
        f.advance(1000);
        create(&svc, "/r", title, vec![planned("a", &[])], None)
            .board
            .id
    };
    let paused = mk("paused");
    svc.start(&paused).unwrap();
    svc.pause(&paused).unwrap();
    let running = mk("running");
    svc.start(&running).unwrap();
    mk("draft");
    let top = || svc.board_for_repo("/r").unwrap().unwrap().board;
    assert_eq!(top().id, running);
    svc.pause(&running).unwrap();
    // Two paused: the newer wins over the older and over the newer draft.
    assert_eq!(top().id, running);
    svc.cancel(&running).unwrap();
    assert_eq!(top().id, paused);
    svc.cancel(&paused).unwrap();
    assert_eq!(top().title, "draft");
}

#[test]
fn open_boards_lists_running_before_draft_newest_first() {
    let f = setup();
    let svc = f.svc();
    let mut ids = Vec::new();
    for i in 0..7 {
        f.advance(1000);
        let id = create(&svc, "/r", &format!("b{i}"), vec![planned("a", &[])], None)
            .board
            .id;
        svc.start(&id).unwrap();
        ids.push(id);
    }
    f.advance(1000);
    create(&svc, "/r", "draft", vec![planned("a", &[])], None);
    create(&svc, "/other", "o", vec![planned("a", &[])], None);
    let open = svc.open_boards("/r").unwrap();
    assert_eq!(open.len(), 8);
    let got: Vec<&str> = open[..7].iter().map(|v| v.board.id.as_str()).collect();
    let want: Vec<&str> = ids.iter().rev().map(String::as_str).collect();
    assert_eq!(got, want);
    assert_eq!(open[7].board.title, "draft");
    assert!(svc.open_boards("/none").unwrap().is_empty());
}

#[test]
fn resolve_board_order() {
    let f = setup();
    let svc = f.svc();
    let e = expect_err(svc.resolve_board("/r", None), Code::NotFound);
    assert_eq!(e.to_string(), "NOT_FOUND: no board for this repository");
    let one = create(&svc, "/r", "1", vec![planned("a", &[])], None)
        .board
        .id;
    f.advance(1000);
    let two = create(&svc, "/r", "2", vec![planned("a", &[])], None)
        .board
        .id;
    // The open board wins; among open ones, the newest draft.
    assert_eq!(svc.resolve_board("/r", None).unwrap().id, two);
    svc.start(&one).unwrap();
    assert_eq!(svc.resolve_board("/r", None).unwrap().id, one);
    // With nothing open, the newest finished board, so `board show` still reports it.
    svc.cancel(&one).unwrap();
    svc.cancel(&two).unwrap();
    assert_eq!(svc.resolve_board("/r", None).unwrap().id, two);
    // An explicit id is used as given, from any repo.
    assert_eq!(svc.resolve_board("/elsewhere", Some(&one)).unwrap().id, one);
    let e = expect_err(svc.resolve_board("/r", Some("b_nope")), Code::NotFound);
    assert_eq!(e.message, "no board b_nope");
}

#[test]
fn list_boards_by_repo_or_all() {
    let f = setup();
    let svc = f.svc();
    create(&svc, "/r", "1", vec![planned("a", &[])], None);
    f.advance(1000);
    create(&svc, "/o", "2", vec![planned("a", &[])], None);
    let titles =
        |v: Vec<thrust_board::service::Board>| v.into_iter().map(|b| b.title).collect::<Vec<_>>();
    assert_eq!(titles(svc.list(Some("/r")).unwrap()), ["1"]);
    assert_eq!(titles(svc.list(None).unwrap()), ["1", "2"]);
}

#[test]
fn board_view_json_shape() {
    let f = setup();
    let svc = f.svc();
    let v = create(&svc, "/r", "B", vec![planned("a", &[])], None);
    let j = serde_json::to_value(&v).unwrap();
    let counts: Vec<&String> = j["counts"].as_object().unwrap().keys().collect();
    assert_eq!(counts.len(), 9);
    assert_eq!(j["counts"]["pending"], json!(1));
    let text = serde_json::to_string(&v.counts).unwrap();
    assert!(
        text.starts_with(r#"{"pending":1,"ready":0,"queued":0,"running":0"#),
        "{text}"
    );
    let task = serde_json::to_string(&v.tasks[0]).unwrap();
    assert!(task.starts_with(r#"{"id":""#), "{task}");
    assert!(!task.contains("claimToken"));
    let _ = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![],
    };
}
