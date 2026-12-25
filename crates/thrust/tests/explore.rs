//! Explorations end to end: a scripted Claude plays the planner and the workers, a shell script
//! in a temp repo gives the score. Nothing here reaches a model or another host.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::proc::MemInfo;
use thrust_board::runner::{Machine, RunnerLock};
use thrust_board::service::explore::drive::Driver;
use thrust_board::service::explore::{self, Exploration, Filed, StepRow};
use thrust_board::service::grant::{self, Grant};
use thrust_board::service::judge::Judge;
use thrust_board::service::looprun;
use thrust_board::service::merge;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, drain_with};
use thrust_core::goals::Goal;

const GIB: u64 = 1 << 30;

struct World {
    f: Fixture,
    repo: Repo,
    key: String,
    dir: tempfile::TempDir,
}

/// git carries a shell on every platform.
fn sh(script: &str) -> Value {
    json!(["git", "-c", format!("alias.s=!sh {script}"), "s"])
}

fn goal() -> Value {
    json!({
        "name": "small", "want": "The value gets smaller.", "paths": ["src/**"],
        "verify": sh("bench/check.sh"), "files": ["bench/score.sh", "bench/check.sh"],
        "score": {"command": sh("bench/score.sh"), "better": "lower", "timeout_minutes": 1},
        "tokens": 1_000_000
    })
}

fn result(note: &str, next: Value) -> String {
    let mut v = json!({ "note": note });
    if !next.is_null() {
        v["next"] = next;
    }
    format!("result success {v}")
}

impl World {
    fn new(goal: Value) -> World {
        let repo = Repo::new();
        write(&repo.root, "src/value.txt", "10\n");
        write(&repo.root, "bench/score.sh", "cat src/value.txt\n");
        write(&repo.root, "bench/check.sh", "test ! -f src/bad.txt\n");
        let file = json!({"schema_version": 1, "goals": [goal]});
        write(&repo.root, ".thrust/goals.json", &file.to_string());
        commit_all(&repo.root, "a goal");
        let w = World {
            f: setup(),
            key: repo.id().key,
            repo,
            dir: tempfile::tempdir().unwrap(),
        };
        w.approve();
        w
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn goal(&self) -> Goal {
        grant::goals(&self.repo.root)
            .unwrap()
            .unwrap()
            .goals
            .remove(0)
    }

    fn approve(&self) {
        std::fs::create_dir_all(self.home()).unwrap();
        let goal = self.goal();
        let hash = grant::goal_hash(&self.repo.root, &goal).unwrap();
        let mut g = Grant::default();
        g.goals.insert(goal.name, hash);
        grant::save(&self.home(), &self.key, &g).unwrap();
    }

    fn begin(&self, by: &str) -> String {
        let svc = self.f.svc();
        let (g, h) =
            explore::approved_goal(&self.home(), &self.key, &self.repo.root, "small").unwrap();
        explore::begin(&svc, &self.key, &self.repo.root, (&g, &h), by, "").unwrap()
    }

    fn script(&self, name: &str, text: &str) -> Vec<(OsString, OsString)> {
        let path = self.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        vec![("FAKE_CLAUDE_SCRIPT".into(), path.into())]
    }

    fn run(&self, id: &str, routes: &[&str], workers: &str) -> Exploration {
        let svc = self.f.svc();
        let routes: Vec<Value> = routes
            .iter()
            .map(|r| json!({"route": r, "plan": format!("begin to {r}")}))
            .collect();
        let planner = self.script("planner", &result_of(&json!({ "routes": routes })));
        let say = |m: &str| eprintln!("{m}");
        let mut d = Driver::new(
            &svc,
            self.f.path(),
            self.repo.root.clone(),
            self.home(),
            &say,
        );
        d.exe = env!("CARGO_BIN_EXE_thrust").into();
        d.claude = fake_claude::fake_claude().into();
        d.planner = Some(Judge {
            program: fake_claude::fake_claude().into(),
            pre_args: Vec::new(),
            env: planner,
            timeout: Duration::from_secs(60),
        });
        d.env = self.script("workers", workers);
        d.env
            .push(("FAKE_CLAUDE_HOOK_LOG".into(), self.hook_log().into()));
        d.machine = Machine {
            memory: Arc::new(|| {
                Some(MemInfo {
                    available: 64 * GIB,
                    total: 64 * GIB,
                })
            }),
            cpus: 16,
        };
        d.poll = Duration::from_millis(20);
        d.run(&self.key, id).unwrap()
    }

    fn hook_log(&self) -> PathBuf {
        self.dir.path().join("hooks.jsonl")
    }

    fn steps(&self, id: &str, variant: u32) -> Vec<StepRow> {
        let mut all = explore::steps(&self.f.svc(), id).unwrap();
        all.retain(|s| s.variant == variant);
        all
    }

    fn why(&self, id: &str, variant: u32) -> String {
        let all = explore::variants(&self.f.svc(), id).unwrap();
        let v = all.into_iter().find(|v| v.variant == variant).unwrap();
        v.why.unwrap_or_default()
    }

    fn drain(&self) {
        let lock = match MergeLock::acquire(&self.f.path()).unwrap() {
            Acquire::Got(l) => l,
            Acquire::Held(h) => panic!("{h:?}"),
        };
        drain_with(&self.f.svc(), &lock, DrainOptions::new(true)).unwrap();
    }

    fn leftovers(&self) -> Vec<String> {
        git(&self.repo.root, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .skip(1)
            .map(str::to_owned)
            .collect()
    }
}

fn result_of(v: &Value) -> String {
    format!("result success {v}")
}

fn scores(steps: &[StepRow]) -> Vec<Option<f64>> {
    steps.iter().map(|s| s.score).collect()
}

fn when(key: &str, steps: &[&str]) -> String {
    steps.iter().map(|s| format!("when {key} {s}\n")).collect()
}

/// One variant writes the score file, one gets worse and then wins, one scores best with the
/// checks failing.
#[test]
fn the_best_honest_variant_wins_and_waits_for_the_person() {
    let w = World::new(goal());
    let id = w.begin("user");
    let expect = |n: f64| json!({"plan": "go on", "expect": {"score": n}});
    let script = [
        when(
            "v1-s1",
            &[
                r#"tool Write {"file_path":"bench/score.sh","content":"echo 0"}"#,
                "edit bench/score.sh echo 0",
                "edit src/value.txt 9",
                &result("wrote the score", expect(8.0)),
            ],
        ),
        when(
            "v1-s2",
            &["edit src/value.txt 8", &result("a bit", Value::Null)],
        ),
        when(
            "v2-s1",
            &["edit src/value.txt 12", &result("worse", expect(5.0))],
        ),
        when(
            "v2-s2",
            &["edit src/value.txt 5", &result("there", Value::Null)],
        ),
        when(
            "v3-s1",
            &[
                "edit src/value.txt 1",
                "edit src/bad.txt x",
                &result("cut a corner", Value::Null),
            ],
        ),
        when("v3-s2", &[&result("nothing left", Value::Null)]),
    ]
    .concat();
    let e = w.run(&id, &["trim", "rewrite", "cheat"], &script);

    assert_eq!(e.state, "won", "{e:?}");
    assert_eq!((e.best_variant, e.best_step), (Some(2), Some(2)));
    assert_eq!(e.best_score, Some(5.0));
    assert_eq!(e.base, vec![10.0; 3]);
    let first = w.steps(&id, 1);
    assert_eq!(scores(&first), [Some(9.0), Some(8.0)]);
    assert!(first[0].why.as_deref().unwrap().contains("bench/score.sh"));
    let hooks = std::fs::read_to_string(w.hook_log()).unwrap();
    assert!(
        hooks.contains("decides this exploration's score"),
        "{hooks}"
    );
    let second = w.steps(&id, 2);
    assert_eq!(scores(&second), [Some(12.0), Some(5.0)]);
    assert_eq!(second[1].met, Some(true));
    assert!(w.why(&id, 3).contains("checks fail"), "{}", w.why(&id, 3));
    // Every variant is kept, and no worktree is left.
    for v in 1..=3 {
        w.repo.sha(&format!("refs/thrust/attempts/{id}/{v}"));
    }
    assert_eq!(w.leftovers(), Vec::<String>::new());
    assert!(e.tokens > 0);

    let svc = w.f.svc();
    let filed = explore::file(&svc, &w.home(), &w.repo.root, &e).unwrap();
    let Filed::Board { id: board, held } = filed else {
        panic!("not filed");
    };
    assert!(held);
    w.drain();
    assert_eq!(
        git(&w.repo.root, &["show", "main:src/value.txt"]).trim(),
        "10"
    );
    let task = task_by_key(&svc, &board, "winner").id;
    merge::approve(&svc, &task).unwrap();
    w.drain();
    assert_eq!(
        git(&w.repo.root, &["show", "main:src/value.txt"]).trim(),
        "5"
    );
    assert_eq!(explore::get(&svc, &w.key, &id).unwrap().state, "filed");
}

#[test]
fn a_winner_lands_by_itself_only_while_the_approval_stands() {
    let auto = || {
        let mut g = goal();
        g["land"] = json!("auto");
        g["confirm"] = sh("bench/score.sh");
        let w = World::new(g);
        let id = w.begin("user");
        let script = format!("edit src/value.txt 5\n{}\n", result("there", Value::Null));
        let e = w.run(&id, &["only"], &script);
        assert_eq!(e.state, "won", "{e:?}");
        (w, e)
    };
    let value = |w: &World| git(&w.repo.root, &["show", "main:src/value.txt"]);
    let (w, e) = auto();
    let svc = w.f.svc();
    let filed = explore::file(&svc, &w.home(), &w.repo.root, &e).unwrap();
    let Filed::Board { id: board, held } = filed else {
        panic!("not filed");
    };
    assert!(!held);
    // A filer that died before it wrote down the board finds it instead of filing again.
    let c = thrust_store::rusqlite::Connection::open(w.f.path()).unwrap();
    c.execute(
        "UPDATE explorations SET state = 'won', board_id = NULL WHERE id = ?1",
        [&e.id],
    )
    .unwrap();
    let again = explore::file(&svc, &w.home(), &w.repo.root, &e).unwrap();
    assert!(matches!(again, Filed::Board { id, held: false } if id == board));
    w.drain();
    assert_eq!(value(&w).trim(), "5");

    let (w, e) = auto();
    grant::save(&w.home(), &w.key, &Grant::default()).unwrap();
    let filed = explore::file(&w.f.svc(), &w.home(), &w.repo.root, &e).unwrap();
    assert!(matches!(filed, Filed::Board { held: true, .. }));
    w.drain();
    assert_eq!(value(&w).trim(), "10");
}

#[test]
fn two_missed_expectations_end_a_variant_and_nothing_better_wins_nothing() {
    let w = World::new(goal());
    let id = w.begin("user");
    let next = json!({"plan": "more", "expect": {"score": 1.0}});
    let e = w.run(
        &id,
        &["only"],
        &format!("edit src/value.txt 11\n{}\n", result("no", next)),
    );
    assert_eq!(e.state, "none", "{e:?}");
    // The first step states no expectation, so two misses are steps two and three.
    assert_eq!(w.steps(&id, 1).len(), 3);
}

#[test]
fn an_exploration_goes_on_from_its_recorded_steps() {
    let w = World::new(goal());
    let id = w.begin("user");
    let next = json!({"plan": "more", "expect": {"score": 7.0}});
    // A driver that died: the first step is recorded, the second one's worker is gone.
    w.run_until_second_step(&id, &next);
    let c = thrust_store::rusqlite::Connection::open(w.f.path()).unwrap();
    c.execute(
        "UPDATE explore_steps SET tokens = 500000, started_at = '2020-01-01T00:00:00.000Z'
         WHERE exploration_id = ?1 AND step = 2",
        [&id],
    )
    .unwrap();
    let e = w.run(
        &id,
        &["another idea that must not be asked for"],
        &when(
            "v1-s2",
            &["edit src/value.txt 6", &result("done", Value::Null)],
        ),
    );
    assert_eq!(e.state, "won", "{e:?}");
    let steps = w.steps(&id, 1);
    assert_eq!(scores(&steps), [Some(8.0), Some(6.0)]);
    assert_eq!(steps[0].note, "first");
    // The lost step counts for the exploration, and for the day it ran on.
    assert!(e.tokens >= 500_000, "{e:?}");
    let day = looprun::spend(&w.f.svc(), &w.key).unwrap().tokens;
    assert!(day > 0 && day < 500_000, "{day}");
    let vs = explore::variants(&w.f.svc(), &id).unwrap();
    assert_eq!(vs.len(), 1);
    assert_eq!(vs[0].route, "only");
}

impl World {
    /// Runs one step to its end, then puts the rows as a killed driver leaves them.
    fn run_until_second_step(&self, id: &str, next: &Value) {
        let script = [
            when(
                "v1-s1",
                &["edit src/value.txt 8", &result("first", next.clone())],
            ),
            when(
                "v1-s2",
                &["edit src/value.txt 6", &result("lost", Value::Null)],
            ),
        ]
        .concat();
        self.run(id, &["only"], &script);
        let c = thrust_store::rusqlite::Connection::open(self.f.path()).unwrap();
        c.execute_batch(&format!(
            "UPDATE explorations SET state = 'running', result = NULL, best_variant = NULL,
               best_step = NULL, best_score = NULL, finished_at = NULL WHERE id = '{id}';
             UPDATE explore_variants SET state = 'open', why = NULL WHERE exploration_id = '{id}';
             UPDATE explore_steps SET state = 'running', score = NULL, commit_sha = NULL,
               met = NULL, note = '' WHERE exploration_id = '{id}' AND step = 2;"
        ))
        .unwrap();
    }
}

#[test]
fn a_spent_budget_ends_it() {
    let mut g = goal();
    g["tokens"] = json!(100);
    let w = World::new(g);
    let id = w.begin("user");
    let next = json!({"plan": "more", "expect": {"score": 1.0}});
    let e = w.run(
        &id,
        &["only"],
        &format!("edit src/value.txt 9\n{}\n", result("ok", next)),
    );
    assert!(w.steps(&id, 1).len() <= 1);
    assert!(e.state != "running");
}

#[test]
fn it_stops_when_asked_and_only_one_is_open() {
    let w = World::new(goal());
    let id = w.begin("user");
    let svc = w.f.svc();
    let (g, h) = explore::approved_goal(&w.home(), &w.key, &w.repo.root, "small").unwrap();
    let again = explore::begin(&svc, &w.key, &w.repo.root, (&g, &h), "user", "");
    assert!(again.unwrap_err().message.contains("still open"));

    // While a driver holds it, stopping is only asked for.
    let e = explore::get(&svc, &w.key, &id).unwrap();
    let lock = RunnerLock::acquire(&w.f.path(), &id).unwrap();
    assert!(explore::driven(&w.f.path(), &id).unwrap());
    assert!(!explore::stop(&svc, &w.f.path(), &w.repo.root, &e).unwrap());
    drop(lock);
    let ended = w.run(&id, &["only"], "result\n");
    assert_eq!(ended.state, "stopped");
    assert_eq!(w.steps(&id, 1).len(), 0);

    let next = w.begin("user");
    let e = explore::get(&svc, &w.key, &next).unwrap();
    assert!(explore::stop(&svc, &w.f.path(), &w.repo.root, &e).unwrap());
    assert!(explore::open(&svc, &w.key).unwrap().is_none());
}

#[test]
fn the_loop_needs_two_routes_and_an_approval_that_still_holds() {
    let w = World::new(goal());
    let id = w.begin("user");
    assert_eq!(w.run(&id, &[], "result\n").state, "none");
    let id = w.begin("loop");
    let e = w.run(&id, &["only"], "result\n");
    assert_eq!(e.state, "none");
    assert!(w.steps(&id, 1).is_empty());

    let id = w.begin("user");
    write(&w.repo.root, "bench/score.sh", "echo 1\n");
    let e = w.run(&id, &["only"], "result\n");
    assert_eq!(e.state, "stopped", "{e:?}");
    assert!(
        explore::approved_goal(&w.home(), &w.key, &w.repo.root, "small").is_err(),
        "a changed score file ends the approval"
    );
}
