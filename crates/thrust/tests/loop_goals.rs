//! The loop and what the person asked for: goals measured on main, approved TODO items and
//! suggestions. A shell script gives the score and a scripted Claude plays the planner.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::time::Duration;

use common::*;
use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::service::explore;
use thrust_board::service::goalwatch::WORSE_METRIC;
use thrust_board::service::grant::{self, Grant};
use thrust_board::service::judge::Judge;
use thrust_board::service::looprun::{Loop, Ticked};
use thrust_board::service::{BoardMode, landings, log};
use thrust_core::causes::{CauseKind, cause_key};
use thrust_core::limits::Limits;
use thrust_store::rusqlite::{ToSql, params_from_iter};

struct World {
    f: Fixture,
    repo: Repo,
    key: String,
    home: tempfile::TempDir,
}

fn goal() -> Value {
    json!({
        "name": "small", "want": "The value gets smaller.", "paths": ["src/**"],
        "verify": ["git", "--version"], "files": ["bench/score.sh"],
        "score": {"command": ["git", "-c", "alias.s=!sh bench/score.sh", "s"],
                  "better": "lower", "timeout_minutes": 1},
        "tokens": 1_000_000
    })
}

impl World {
    fn new(goals: &[Value]) -> World {
        let repo = Repo::new();
        write(&repo.root, "src/value.txt", "10\n");
        write(&repo.root, "bench/score.sh", "cat src/value.txt\n");
        let file = json!({"schema_version": 1, "goals": goals});
        write(&repo.root, ".thrust/goals.json", &file.to_string());
        write(
            &repo.root,
            "TODO.md",
            "# Later\n\n## Add a greeting\nPrint it from `src/greet.txt`.\n\n## Not approved\nNo.\n",
        );
        commit_all(&repo.root, "start");
        let w = World {
            f: setup(),
            key: repo.id().key,
            repo,
            home: tempfile::tempdir().unwrap(),
        };
        w.judged();
        w
    }

    /// Past the proposals-only start.
    fn judged(&self) {
        let b = self.board("a");
        self.sql("UPDATE boards SET status = 'archived' WHERE id = ?1", &[&b]);
        for i in 0..10 {
            let id = format!("p{i}");
            self.sql(
                "INSERT INTO task_proposals (id, board_id, op, reason, proposed_by, status, created_at)
                 VALUES (?1, ?2, 'add', 'r', 'thrust-loop', 'accepted', 'now')",
                &[&id, &b],
            );
            self.sql(
                "INSERT INTO loop_filed (repo_root, cause_key, count, proposal_id, at)
                 VALUES (?1, ?2, 1, ?2, 'now')",
                &[&self.key, &id],
            );
        }
    }

    fn board(&self, dir: &str) -> String {
        let scope = format!("{dir}/**");
        let tasks = [(dir, scope.as_str())];
        gitrepo::board(
            &self.f.svc(),
            &self.repo,
            BoardMode::Shared,
            None,
            &tasks,
            None,
        )
    }

    /// Approves every goal and the first TODO item, as asked.
    fn allow(&self, full: bool, goals: bool, todo: bool) {
        let mut g = Grant {
            full,
            limits: Limits {
                tokens_per_day: Some(10_000_000),
                gpu_hours_per_week: Some(1.0),
                study_jobs: Some(1),
                boards_per_day: Some(5),
                max_failures: Some(9),
            },
            verify: vec!["git".into(), "--version".into()],
            ..Grant::default()
        };
        if goals {
            for x in grant::goals(&self.repo.root).unwrap().unwrap().goals {
                let hash = grant::goal_hash(&self.repo.root, &x).unwrap();
                g.goals.insert(x.name, hash);
            }
        }
        if todo {
            let i = grant::todos(&self.repo.root).unwrap().remove(0);
            g.todos.insert(i.title.clone(), i.hash());
        }
        grant::save(self.home.path(), &self.key, &g).unwrap();
    }

    fn tick(&self, exe: &str, answer: Option<Value>) -> Ticked {
        let svc = self.f.svc();
        let mut l = Loop::new(
            &svc,
            self.f.path(),
            &self.key,
            self.repo.root.clone(),
            PathBuf::from(exe),
            self.home.path().to_owned(),
        );
        let script = self.home.path().join("planner");
        let answer = answer.unwrap_or(json!({}));
        std::fs::write(&script, format!("result success {answer}\n")).unwrap();
        l.planner = Some(Judge {
            program: fake_claude::fake_claude().into(),
            pre_args: Vec::new(),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), script.into())],
            timeout: Duration::from_secs(60),
        });
        l.recover().unwrap();
        let t = l.tick().unwrap();
        l.wait_runner();
        t
    }

    fn quiet(&self) -> Ticked {
        self.tick("git", None)
    }

    /// Lands a value on main as a person would, and lets the ledger see it.
    fn land(&self, value: &str) {
        write(&self.repo.root, "src/value.txt", &format!("{value}\n"));
        commit_all(&self.repo.root, &format!("value {value}"));
        landings::capture(&self.f.svc(), &self.key).unwrap();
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

    fn count(&self, sql: &str) -> i64 {
        thrust_store::rusqlite::Connection::open(self.f.path())
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }
}

/// The actions of a tick by name.
fn names(t: &Ticked) -> Vec<String> {
    t.done
        .iter()
        .map(|d| {
            serde_json::to_value(&d.action).unwrap()["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn said(t: &Ticked) -> String {
    let done: Vec<_> = t.done.iter().map(|d| d.result.clone()).collect();
    format!("{}\n{}", done.join("\n"), t.waiting.join("\n"))
}

#[test]
fn a_goal_is_measured_once_per_landing_that_touches_it() {
    let w = World::new(&[goal()]);
    w.allow(true, true, false);
    let t = w.quiet();
    assert_eq!(names(&t), ["scoreGoal"], "{}", said(&t));
    assert!(t.done[0].ok && t.done[0].result.contains("10 at"), "{t:?}");
    write(&w.repo.root, "docs/x.md", "x\n");
    commit_all(&w.repo.root, "elsewhere");
    assert!(!names(&w.quiet()).contains(&"scoreGoal".into()));
    w.land("9");
    assert_eq!(names(&w.quiet()), ["scoreGoal"]);
    assert_eq!(w.count("SELECT count(*) FROM goal_scores"), 2);
}

#[test]
fn nothing_is_measured_without_approval_or_full() {
    let w = World::new(&[goal()]);
    w.allow(true, false, false);
    assert!(names(&w.quiet()).is_empty());
    w.allow(false, true, false);
    assert!(names(&w.quiet()).is_empty());
    assert_eq!(w.count("SELECT count(*) FROM goal_scores"), 0);
}

#[test]
fn a_score_command_that_changed_needs_approval_again() {
    let w = World::new(&[goal()]);
    w.allow(true, true, false);
    write(&w.repo.root, "bench/score.sh", "echo 0\n");
    commit_all(&w.repo.root, "cheat");
    assert!(names(&w.quiet()).is_empty());
}

#[test]
fn a_command_without_a_number_is_told_and_not_repeated() {
    let w = World::new(&[goal()]);
    w.land("nothing");
    w.allow(true, true, false);
    assert_eq!(names(&w.quiet()), ["scoreGoal"]);
    let t = w.quiet();
    assert!(names(&t).is_empty(), "{}", said(&t));
    assert!(said(&t).contains("has no score at"), "{}", said(&t));
}

/// Better, worse, a fix that misses, then variants; and a fix that works.
#[test]
fn a_regression_is_a_cause_that_names_its_landing_and_leads_to_variants_when_the_fix_misses() {
    let w = World::new(&[goal()]);
    landings::capture(&w.f.svc(), &w.key).unwrap();
    w.allow(true, true, false);
    w.quiet();
    w.land("20");
    assert_eq!(names(&w.quiet()), ["scoreGoal"]);
    // The planner's answer is no plan, so only the choice of cause is looked at.
    let t = w.quiet();
    assert_eq!(names(&t), ["planBoard"], "{}", said(&t));
    let sha = git(&w.repo.root, &["rev-parse", "HEAD"]);
    let key = cause_key(CauseKind::Goal, &format!("small:{}", sha.trim()));
    let action = serde_json::to_value(&t.done[0].action).unwrap();
    assert_eq!(action["cause"], json!(key));

    // As if the board had been planned, run and landed without helping.
    let b = w.board("b");
    w.sql("UPDATE boards SET status = 'archived' WHERE id = ?1", &[&b]);
    w.sql(
        "INSERT INTO loop_boards (board_id, repo_root, cause_key, log_id, verify, state,
                                  tokens_reserved, created_at)
         VALUES (?1, ?2, ?3, 'e1', '[]', 'done', 0, '2000-01-01T00:00:00.000Z')",
        &[&b, &w.key, &key],
    );
    w.sql(
        "INSERT INTO loop_filed (repo_root, cause_key, count, board_id, at)
         VALUES (?1, ?2, 1, ?3, 'now')",
        &[&w.key, &key, &b],
    );
    w.sql(
        "INSERT INTO log_entries (id, repo_root, created_at, kind, subject, choice, evidence_json,
                                  metric, direction, threshold, check_at, board_id, created_by)
         VALUES ('e1', ?1, '2000-01-01T00:00:00.000Z', 'change', 'repo', 'Fix it', ?2, ?3,
                 'at_most', 0.0, 'landings:10', ?4, 'thrust-loop')",
        &[
            &w.key,
            &json!([format!("cause:{key}")]).to_string(),
            WORSE_METRIC,
            &b,
        ],
    );
    w.land("19");
    assert_eq!(names(&w.quiet()), ["scoreGoal"]);
    let t = w.quiet();
    assert_eq!(names(&t), ["explore"], "{}", said(&t));
    assert!(log::unsettled(&w.f.svc(), &w.key).unwrap().is_empty());
    let x = explore::list(&w.f.svc(), &w.key, 5).unwrap().remove(0);
    assert_eq!((x.started_by.as_str(), x.goal.as_str()), ("loop", "small"));
    assert!(x.aim.contains("got worse"), "{}", x.aim);

    // The stand-in driver ends at once, so the loop starts it again a few times, then gives up.
    for _ in 0..3 {
        assert_eq!(names(&w.quiet()), ["resumeExploration"]);
    }
    let t = w.quiet();
    assert_eq!(names(&t), ["resumeExploration"]);
    assert!(!t.done[0].ok);
    assert!(
        explore::open(&w.f.svc(), &w.key).unwrap().is_none(),
        "{}",
        said(&t)
    );
    let t = w.quiet();
    assert!(names(&t).is_empty(), "one per landing: {}", said(&t));
}

#[test]
fn an_approved_todo_item_is_planned_in_full_and_proposed_otherwise() {
    let plan = json!({"request": "greet", "tasks": [{
        "key": "greet", "title": "Greet", "acceptance": "It greets.",
        "writeScope": ["src/greet.txt"], "dependsOnKeys": [], "workflowId": "default",
        "estimate": {"low": 5, "mode": 8, "high": 12}, "tier": "standard",
        "criteria": [{"id": "c1", "text": "it greets", "test": "git --version"}]
    }]});
    let w = World::new(&[]);
    w.allow(true, false, true);
    let mine = w.board("c");
    let t = w.quiet();
    assert!(names(&t).is_empty(), "it waits its turn: {}", said(&t));
    w.sql(
        "UPDATE boards SET status = 'archived' WHERE id = ?1",
        &[&mine],
    );
    let t = w.tick(env!("CARGO_BIN_EXE_thrust"), Some(plan));
    assert_eq!(names(&t), ["planBoard"], "{}", said(&t));
    assert!(t.done[0].ok, "{}", said(&t));
    assert!(
        t.done[0].result.contains("Add a greeting"),
        "{}",
        t.done[0].result
    );
    assert_eq!(
        w.count("SELECT count(*) FROM loop_boards WHERE cause_key LIKE 'todo:%'"),
        1
    );

    let w = World::new(&[]);
    w.allow(false, false, true);
    w.board("c");
    let t = w.quiet();
    assert_eq!(names(&t), ["file"], "{}", said(&t));
    assert_eq!(
        w.count(
            "SELECT count(*) FROM task_proposals WHERE title = 'Add a greeting'
                 AND write_scope_json LIKE '%src/greet.txt%'"
        ),
        1
    );
    assert!(names(&w.quiet()).is_empty(), "filed once");
}

#[test]
fn suggestions_wait_for_judgement_and_are_not_repeated() {
    let mut g = goal();
    g.as_object_mut().unwrap().remove("score");
    let w = World::new(&[g]);
    w.allow(true, true, false);
    w.board("c");
    let idea = |title: &str| {
        json!({"title": title, "what": "w", "why": "y", "cost": "an hour",
               "known_by": "a test", "paths": ["src/**"]})
    };
    let ask = |ideas: Value| w.tick("git", Some(json!({ "ideas": ideas })));
    let t = ask(json!([
        idea("Cache it"),
        idea("cache  IT!"),
        idea("Drop it")
    ]));
    assert_eq!(names(&t), ["suggest"], "{}", said(&t));
    assert!(t.done[0].ok, "{}", said(&t));
    assert_eq!(
        w.count("SELECT count(*) FROM loop_filed WHERE cause_key LIKE 'idea:%'"),
        2
    );
    let day = "UPDATE loop_actions SET intent_at = '2000-01-01T00:00:00.000Z'";
    w.sql(day, &[]);
    assert!(names(&ask(json!([]))).is_empty(), "two are unjudged");
    w.sql(
        "UPDATE task_proposals SET status = 'dismissed' WHERE status = 'proposed'",
        &[],
    );
    let t = ask(json!([idea("Cache it"), idea("Shrink it")]));
    assert_eq!(names(&t), ["suggest"], "{}", said(&t));
    assert_eq!(
        w.count("SELECT count(*) FROM loop_filed WHERE cause_key LIKE 'idea:%'"),
        3
    );
}

#[test]
fn a_loop_board_with_only_a_merge_left_is_kept() {
    let w = World::new(&[]);
    w.allow(true, false, false);
    let b = w.board("c");
    w.sql(
        "UPDATE tasks SET status = 'review' WHERE board_id = ?1",
        &[&b],
    );
    w.sql(
        "INSERT INTO loop_boards (board_id, repo_root, cause_key, log_id, verify, state,
                                  tokens_reserved, created_at)
         VALUES (?1, ?2, 'goal:small', 'e1', '[]', 'running', 0, '2000-01-01T00:00:00.000Z')",
        &[&b, &w.key],
    );
    w.sql(
        "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
                                  updated_at)
         SELECT 'm1', board_id, id, 1, 'br', 'h', 'queued', 'now' FROM tasks WHERE board_id = ?1",
        &[&b],
    );
    let kept = "SELECT count(*) FROM boards b JOIN loop_boards l ON l.board_id = b.id
                WHERE b.status = 'running' AND l.state = 'running'";
    let t = w.quiet();
    assert_eq!(w.count(kept), 1, "{}", said(&t));

    // With nothing left to finish it, it ends.
    w.sql("UPDATE merge_items SET state = 'rejected'", &[]);
    let t = w.quiet();
    assert_eq!(w.count(kept), 0, "{}", said(&t));
}
