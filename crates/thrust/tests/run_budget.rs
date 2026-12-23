//! `thrust run`'s session budget with the fake `claude`: the `--timeout` budget counts active
//! time only (not tool calls, not API retry waits), a wall-clock cap of 3x the budget still
//! kills a hung session, and a task whose calibrated high estimate is over `--timeout` gets the
//! larger budget.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gitrepo::*;
use serde_json::json;
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{
    MAX_TASK_BUDGET, Machine, RunOptions, RunReport, SessionReport, run, task_budget,
};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::plan::PlanFile;
use thrust_core::sim::estimate::Priors;
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

/// The `--timeout` of every run here: short enough to keep the tests quick, long enough that a
/// session's own startup and `task done` stay well inside it.
const BUDGET: Duration = Duration::from_secs(2);

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    /// A started worktree board with task `a`, whose plan carries `estimate` when given.
    fn new(estimate: Option<serde_json::Value>) -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let mut task = task_planned("a", "src/a/**");
        if let Some(e) = estimate {
            task.extra.insert("estimate".into(), e);
        }
        let plan = PlanFile {
            request: None,
            verify: Some(vec!["git".into(), "--version".into()]),
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![task],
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
        Env {
            repo,
            db,
            store,
            board,
        }
    }

    fn task(&self) -> Task {
        Service::new(&self.store, self.repo.id().fold_case)
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap()
    }

    /// Runs the board in process with `script` and `--timeout` [`BUDGET`]; returns the report,
    /// the run log and how long the run took.
    fn run(&self, script: &str) -> (RunReport, String, Duration) {
        self.run_with(BUDGET, script)
    }

    fn run_with(&self, timeout: Duration, script: &str) -> (RunReport, String, Duration) {
        let script_path = self.repo.dir.path().join("script.txt");
        std::fs::write(&script_path, script).unwrap();
        let cfg = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout,
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), script_path.into())],
        };
        let mut o = RunOptions::new(self.board.clone(), cfg, self.repo.root.clone());
        o.connected = |_, _| false;
        o.workers = Workers::Fixed(1);
        // The host's free disk is nobody's business here.
        o.disk = thrust_board::proc::DiskGuard::off();
        o.machine = Machine {
            memory: Arc::new(|| {
                Some(MemInfo {
                    available: 12 << 30,
                    total: 16 << 30,
                })
            }),
            cpus: 8,
        };
        let mut lines = Vec::new();
        let mut log = |l: &str| lines.push(l.to_owned());
        let started = Instant::now();
        let rep = run(&self.store, self.repo.id().fold_case, o, &mut log).unwrap();
        let took = started.elapsed();
        (rep, lines.join("\n"), took)
    }
}

fn only_session(rep: &RunReport, log: &str) -> SessionReport {
    assert_eq!(rep.sessions.len(), 1, "{rep:?}\n{log}");
    rep.sessions[0].clone()
}

#[test]
fn a_tool_call_longer_than_the_budget_does_not_time_out() {
    let env = Env::new(None);
    // Startup and commits count as active time: 8 s leaves a loaded machine room for them. The
    // tool's 9 s is over that and under the 24 s wall cap.
    let (rep, log, took) = env.run_with(
        Duration::from_secs(8),
        "init\ntext building\nslowtool 9000 Bash {\"command\":\"cargo build\"}\ncommit src/a\ndone\nresult\n",
    );
    let s = only_session(&rep, &log);
    assert_eq!(s.outcome, "done", "{s:?}\n{log}");
    assert!(
        took >= Duration::from_secs(9),
        "the tool really ran: {took:?}"
    );
    assert_ne!(env.task().status, TaskStatus::Blocked);
}

#[test]
fn an_api_retry_wait_longer_than_the_budget_does_not_time_out() {
    let env = Env::new(None);
    // Startup and commits count as active time: 8 s leaves a loaded machine room for them.
    let budget = Duration::from_secs(8);
    let (rep, log, _) = env.run_with(
        budget,
        "init\nretry 9000\ntext back\ncommit src/a\ndone\nresult\n",
    );
    let s = only_session(&rep, &log);
    assert_eq!(s.outcome, "done", "{s:?}\n{log}");
}

#[test]
fn model_time_over_the_budget_times_out() {
    let env = Env::new(None);
    // No tool call is out while the fake sleeps: that is the model thinking.
    let (rep, log, took) = env.run("init\ntext thinking\nsleep 30000\ndone\nresult\n");
    let s = only_session(&rep, &log);
    assert_eq!(s.outcome, "TIMEOUT", "{s:?}\n{log}");
    assert!(
        s.detail.starts_with("active budget 2s hit:")
            && s.detail.contains("s active")
            && s.detail.contains("s wall"),
        "{s:?}"
    );
    assert!(
        took < Duration::from_secs(20),
        "killed by the budget: {took:?}"
    );
    let t = env.task();
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(
        t.reason.as_deref().unwrap_or("").starts_with("TIMEOUT"),
        "{t:?}"
    );
}

#[test]
fn a_hung_tool_hits_the_wall_cap() {
    let env = Env::new(None);
    let started = Instant::now();
    let (rep, log, took) = env.run("init\nslowtool hang Bash {\"command\":\"cargo test\"}\n");
    let s = only_session(&rep, &log);
    assert_eq!(s.outcome, "TIMEOUT", "{s:?}\n{log}");
    assert!(s.detail.starts_with("wall-clock cap 6s hit:"), "{s:?}");
    // The tool's time was not active: the active clock stayed under the budget.
    let active: u64 = s
        .detail
        .split(": ")
        .nth(1)
        .and_then(|r| r.split('s').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no active seconds in {:?}", s.detail));
    assert!(active < BUDGET.as_secs(), "{s:?}");
    assert!(
        took >= Duration::from_secs(6) && started.elapsed() < Duration::from_secs(40),
        "{took:?}"
    );
}

#[test]
fn a_high_estimate_over_the_timeout_gets_the_larger_budget() {
    // High estimate 0.2 min = 12 s, over the 2 s `--timeout`.
    let env = Env::new(Some(json!({"low": 0.02, "mode": 0.05, "high": 0.2})));
    assert_eq!(
        task_budget(BUDGET, &env.task(), &Priors::default()),
        Duration::from_secs(12)
    );
    let (rep, log, _) = env.run("init\ntext thinking\nsleep 3500\ncommit src/a\ndone\nresult\n");
    let s = only_session(&rep, &log);
    assert_eq!(s.outcome, "done", "{s:?}\n{log}");
    assert!(log.contains("(budget 12s active, 36s wall)"), "{log}");
}

#[test]
fn the_budget_is_the_larger_of_timeout_and_estimate() {
    let env = Env::new(Some(json!({"low": 1, "mode": 2, "high": 3})));
    let t = env.task();
    let p = Priors::default();
    // Under `--timeout`: the timeout stays.
    assert_eq!(
        task_budget(Duration::from_secs(30 * 60), &t, &p),
        Duration::from_secs(30 * 60)
    );
    // Over it: the estimate's 3 minutes.
    assert_eq!(
        task_budget(Duration::from_secs(60), &t, &p),
        Duration::from_secs(180)
    );
    // No estimate: the timeout.
    let none = Env::new(None);
    assert_eq!(
        task_budget(Duration::from_secs(60), &none.task(), &p),
        Duration::from_secs(60)
    );
    // An absurd estimate is capped.
    let huge = Env::new(Some(json!({"low": 1, "mode": 2, "high": 1e12})));
    assert_eq!(
        task_budget(Duration::from_secs(60), &huge.task(), &p),
        MAX_TASK_BUDGET
    );
}
