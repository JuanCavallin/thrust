//! What an unattended board does with proposals, decisions and stuck tasks while nobody is there.

mod gitrepo;

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::decision::{DecisionStatus, NewDecision};
use thrust_board::service::unattended::MAX_UNFINISHED;
use thrust_board::service::unattended::stuck::Stuck;
use thrust_board::service::{
    BoardMode, Code, NewProposal, ProposalOp, ProposalStatus, Service, Task,
};
use thrust_core::plan::PlanFile;
use thrust_core::reeval::{Action, Trigger};
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

struct Env {
    _repo: Repo,
    store: Store,
    board: String,
}

/// A board with tasks a (`src/a`) and b (`src/b`).
fn env(unattended: bool) -> Env {
    let repo = Repo::new();
    let mut store =
        Store::open(&repo.dir.path().join("board.sqlite"), OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let svc = Service::new(&store, repo.id().fold_case);
    let two = [("a", "src/a/**"), ("b", "src/b/**")];
    let board = board(&svc, &repo, BoardMode::Worktree, Some("main"), &two, None);
    if unattended {
        svc.start_unattended(&board, "Build it.").unwrap();
    }
    Env {
        _repo: repo,
        store,
        board,
    }
}

impl Env {
    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, true)
    }

    fn task(&self, key: &str) -> Task {
        let all = self.svc().show(&self.board).unwrap().tasks;
        all.into_iter().find(|t| t.key == key).unwrap()
    }

    fn propose(&self, title: &str, scope: &str, deps: &[&str]) -> ProposalStatus {
        // Unlike each other, so that only what a test makes alike looks alike.
        let acceptance = match title {
            "gizmo" => "WHEN a page scrolls, it SHALL repaint only the exposed strip",
            "sprocket" => "WHEN a cookie expires, it SHALL be deleted from storage",
            "flange" => "WHEN two fonts tie, it SHALL pick the heavier weight",
            "widget" => "WHEN DNS times out, it SHALL retry with another resolver",
            "part one" => "WHEN an image is animated, it SHALL decode one frame ahead",
            _ => "WHEN the config file is malformed, it SHALL name the bad line",
        };
        let p = NewProposal {
            op: ProposalOp::Add,
            task_id: None,
            title: Some(title.into()),
            acceptance: Some(acceptance.into()),
            write_scope: Some(vec![scope.into()]),
            depends_on_keys: deps.iter().map(|d| (*d).into()).collect(),
            reason: "found while working".into(),
        };
        self.svc()
            .propose(&self.board, "w1", None, &p)
            .unwrap()
            .status
    }

    fn block(&self, key: &str) -> String {
        let id = self.task(key).id;
        self.svc().block(&id, "a file is missing").unwrap();
        id
    }
}

#[test]
fn a_clear_leaf_is_taken_and_anything_else_waits_for_the_planner() {
    use ProposalStatus::{Accepted, Proposed};
    let e = env(true);
    assert_eq!(e.propose("gizmo", "src/c/**", &[]), Accepted);
    assert_eq!(e.task("gizmo").status, TaskStatus::Ready);
    assert_eq!(e.propose("flange", "src/a/x.rs", &["a"]), Accepted);
    assert_eq!(e.task("flange").status, TaskStatus::Pending);
    // It waits for `a` too, through `flange`.
    assert_eq!(e.propose("widget", "src/a/x.rs", &["flange"]), Accepted);
    assert_eq!(
        e.propose("sprocket", "src/a/x.rs", &[]),
        Proposed,
        "overlap"
    );

    let ordinary = env(false);
    assert_eq!(ordinary.propose("gizmo", "src/c/**", &[]), Proposed);
}

#[test]
fn a_similar_task_or_a_full_board_waits_for_the_planner() {
    use ProposalStatus::{Accepted, Proposed};
    let e = env(true);
    assert_eq!(
        e.propose("parse the config file", "src/c/**", &[]),
        Accepted
    );
    assert_ne!(
        e.propose("parse the config header", "src/d/**", &[]),
        Accepted
    );
    let have = e.svc().show(&e.board).unwrap().tasks.len();
    e.store
        .write(|tx| {
            for i in have..MAX_UNFINISHED {
                tx.execute(
                    "INSERT INTO tasks (id, board_id, key, title, acceptance, write_scope_json,
                       depends_on_json, status, created_at, updated_at)
                     VALUES (?1, ?2, ?1, 'x', 'y', '[\"docs/none.md\"]', '[]', 'pending', 'n', 'n')",
                    [&format!("fill{i}"), &e.board],
                )?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(e.propose("gizmo", "src/z/**", &[]), Proposed, "the 61st");
}

#[test]
fn only_the_runs_planner_answers_and_only_with_a_reason() {
    for unattended in [true, false] {
        let e = env(unattended);
        let svc = e.svc();
        let a = e.task("a");
        svc.claim(&e.board, "w1", Some(&a.id), None).unwrap();
        svc.decision_raise(
            "w1",
            &NewDecision {
                task_id: a.id.clone(),
                question: "Which file format is stored for good?".into(),
                options: vec!["json".into(), "binary".into()],
                default: None,
                touches: vec!["migrations/001_format.sql".into()],
                reversible: Some(false),
            },
        )
        .unwrap();
        let d = svc.decisions(&e.board, None).unwrap().remove(0);
        assert_eq!(e.task("a").status, TaskStatus::Blocked);
        let refused = svc
            .decision_answer("w1", &d.id, "json", Some("mine"))
            .unwrap_err();
        assert_eq!(refused.code, Code::Forbidden);
        if !unattended {
            let refused = svc.planner_answers(&d.id, "json", "readable").unwrap_err();
            assert_eq!(refused.code, Code::Forbidden);
            continue;
        }
        let refused = svc.planner_answers(&d.id, "json", " ").unwrap_err();
        assert_eq!(refused.code, Code::Invalid);
        let d = svc.planner_answers(&d.id, "json", "readable").unwrap();
        assert_eq!(d.status, DecisionStatus::Answered);
        assert_eq!(e.task("a").status, TaskStatus::Ready);
        let by: String = e
            .store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT json_extract(data_json, '$.by') FROM events
                     WHERE type = 'decision.answered'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(by, "planner");
    }
}

#[test]
fn a_blocked_task_goes_on_with_more_files_or_after_another_task() {
    let e = env(true);
    let svc = e.svc();
    let a = e.block("a");
    assert_eq!(
        svc.resolve_stuck(&a, Stuck::Drop, "").unwrap_err().code,
        Code::Invalid
    );
    let t = svc
        .resolve_stuck(
            &a,
            Stuck::Widen(vec!["src/lib.rs".into()]),
            "it adds a module",
        )
        .unwrap();
    assert_eq!(t.status, TaskStatus::Ready);
    assert_eq!(t.write_scope, ["src/a/**", "src/lib.rs"]);
    assert!(t.note.unwrap().contains("it adds a module"));

    e.block("a");
    let t = svc
        .resolve_stuck(&a, Stuck::After(vec!["b".into()]), "b writes the type")
        .unwrap();
    assert_eq!(t.status, TaskStatus::Pending);
    assert_eq!(t.depends_on, [e.task("b").id]);

    let b = e.block("b");
    let cycle = svc
        .resolve_stuck(&b, Stuck::After(vec!["a".into()]), "x")
        .unwrap_err();
    assert_eq!(cycle.code, Code::Conflict);
    assert_eq!(
        e.task("b").status,
        TaskStatus::Blocked,
        "nothing was changed"
    );

    // The fourth try needs another approach.
    e.block("a");
    svc.resolve_stuck(&a, Stuck::Widen(vec![]), "try again")
        .unwrap();
    e.block("a");
    let last = svc
        .resolve_stuck(&a, Stuck::Widen(vec![]), "again")
        .unwrap_err();
    assert!(
        last.message.contains("another approach"),
        "{}",
        last.message
    );

    let ordinary = env(false);
    let a = ordinary.block("a");
    let refused = ordinary
        .svc()
        .resolve_stuck(&a, Stuck::Drop, "x")
        .unwrap_err();
    assert_eq!(refused.code, Code::Forbidden);
}

#[test]
fn a_replaced_task_hands_over_what_waited_for_it() {
    let e = env(true);
    let svc = e.svc();
    e.propose("gizmo", "src/a/x.rs", &["a"]);
    e.propose("part one", "src/c/**", &[]);
    let a = e.block("a");
    let refused = svc
        .resolve_stuck(&a, Stuck::Drop, "not needed")
        .unwrap_err();
    assert!(refused.message.contains("gizmo"), "{}", refused.message);
    let one = e.task("part-one");
    svc.resolve_stuck(
        &a,
        Stuck::Replace(vec![one.key.clone()]),
        "it was too large",
    )
    .unwrap();
    assert_eq!(e.task("a").status, TaskStatus::Cancelled);
    assert_eq!(e.task("gizmo").depends_on, [one.id]);
    let note = e.task("part-one").note.unwrap();
    assert!(
        note.contains("too large") && note.contains("thrust/"),
        "{note}"
    );

    let b = e.block("b");
    svc.resolve_stuck(&b, Stuck::Drop, "the request does not ask for it")
        .unwrap();
    assert_eq!(e.task("b").status, TaskStatus::Cancelled);
}

#[test]
fn an_escalation_becomes_a_question_the_planner_answers() {
    let e = env(true);
    let svc = e.svc();
    let a = e.block("a");
    // Two red checks at the generation cap: the policy has nothing left to try.
    e.store
        .write(|tx| {
            for _ in 0..2 {
                tx.execute(
                    "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
                     VALUES (?1, 'w', 'verify', 0, '{}', '2026-01-01T00:00:00.000Z')",
                    [&a],
                )?;
            }
            tx.execute("UPDATE boards SET reeval_generation = 5", [])?;
            Ok(())
        })
        .unwrap();
    let red = Trigger::Red { task: a.clone() };
    let did = svc.reeval_after(&e.board, &red);
    assert!(matches!(did[..], [Action::Escalate { .. }]), "{did:?}");
    let d = svc
        .decisions(&e.board, Some(DecisionStatus::Open))
        .unwrap()
        .remove(0);
    assert_eq!(d.task_id.as_deref(), Some(&*a));
    assert!(d.question.contains("at the cap"));
    svc.planner_answers(&d.id, "replace it", "too large")
        .unwrap();
}

#[test]
fn an_unattended_board_has_no_child_boards() {
    for unattended in [true, false] {
        let e = env(unattended);
        let svc = e.svc();
        let a = e.task("a");
        svc.claim(&e.board, "w1", Some(&a.id), None).unwrap();
        let plan = PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![task_planned("part", "src/a/part/**")],
        };
        let made =
            svc.create_child_board(&e._repo.id(), &plan, None, "part.plan.json", &a.id, "w1");
        if !unattended {
            made.unwrap();
            continue;
        }
        let refused = [
            made.unwrap_err(),
            svc.submit_subplan(&e._repo.id(), "w1", &a.id, &plan)
                .unwrap_err(),
        ];
        for r in refused {
            assert_eq!(r.code, Code::Conflict, "{}", r.message);
            assert!(r.message.contains("task propose"), "{}", r.message);
        }
    }
}

#[test]
fn a_task_that_cannot_be_started_three_times_goes_to_the_planner() {
    let e = env(true);
    let id = e.task("a").id;
    for status in [TaskStatus::Ready, TaskStatus::Ready, TaskStatus::Blocked] {
        assert!(e.svc().start_failed(&id, "the folder is taken").unwrap());
        assert_eq!(e.task("a").status, status);
    }
    assert!(e.task("a").reason.unwrap().contains("the folder is taken"));

    // An answer gives it new tries.
    let scope = Stuck::Widen(vec![]);
    e.svc()
        .resolve_stuck(&id, scope, "the folder is free again")
        .unwrap();
    assert!(e.svc().start_failed(&id, "again").unwrap());
    assert_eq!(e.task("a").status, TaskStatus::Ready);

    // Elsewhere the run leaves the task alone, and nothing is recorded on it.
    let e = env(false);
    let id = e.task("a").id;
    assert!(!e.svc().start_failed(&id, "taken").unwrap());
    assert_eq!(e.task("a").status, TaskStatus::Ready);
}
