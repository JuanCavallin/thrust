//! `thrust run`'s session limits with the fake `claude`: the turn cap from the estimate and its
//! one extension for a progressing task, the token and tool-call caps, relaunching a session
//! that died before any model output, the wind-down message and the plan-window admission gate,
//! and the longest-chain-first start order.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gitrepo::*;
use serde_json::json;
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::{self, ChainTask, Workers};
use thrust_board::runner::limits::SessionCaps;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{
    LAUNCH_FAILED, Machine, RUN_SENDER, RunOptions, RunReport, TURNS_EXTENDED, run,
};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::plan::PlanFile;
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

/// Commits work and lands the task.
const FINISH: &str = "commit src\ndone\nresult\n";

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

/// One planned task: key, dependencies (keys), estimate's mode and high in minutes.
type Spec<'a> = (&'a str, &'a [&'a str], Option<(f64, f64)>);

impl Env {
    fn new(tasks: &[Spec<'_>]) -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let tasks = tasks
            .iter()
            .map(|(key, deps, est)| {
                let mut t = task_planned(key, &format!("src/{key}/**"));
                t.depends_on_keys = deps.iter().map(|d| (*d).to_owned()).collect();
                if let Some((mode, high)) = est {
                    t.extra.insert(
                        "estimate".into(),
                        json!({"low": mode / 2.0, "mode": mode, "high": high}),
                    );
                }
                t
            })
            .collect();
        let plan = PlanFile {
            request: None,
            verify: Some(vec!["git".into(), "--version".into()]),
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks,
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

    fn path(&self, name: &str) -> String {
        self.repo
            .dir
            .path()
            .join(name)
            .display()
            .to_string()
            .replace('\\', "/")
    }

    fn task(&self, key: &str) -> Task {
        Service::new(&self.store, self.repo.id().fold_case)
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == key)
            .unwrap()
    }

    /// Runs the board in process on one worker with `script`; `tune` adjusts the options.
    fn run_with(&self, script: &str, tune: impl FnOnce(&mut RunOptions)) -> (RunReport, String) {
        let script_path = self.repo.dir.path().join("script.txt");
        std::fs::write(&script_path, script).unwrap();
        let cfg = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), script_path.into())],
        };
        let mut o = RunOptions::new(self.board.clone(), cfg, self.repo.root.clone());
        o.workers = Workers::Fixed(1);
        // The host's free disk is nobody's business here.
        o.disk = thrust_board::proc::DiskGuard::off();
        // Never probe the developer's own CLI logins.
        o.connected = |_, _| false;
        o.machine = Machine {
            memory: Arc::new(|| {
                Some(MemInfo {
                    available: 12 << 30,
                    total: 16 << 30,
                })
            }),
            cpus: 8,
        };
        tune(&mut o);
        let mut lines = Vec::new();
        let mut log = |l: &str| lines.push(l.to_owned());
        let rep = run(&self.store, self.repo.id().fold_case, o, &mut log).unwrap();
        (rep, lines.join("\n"))
    }

    fn run(&self, script: &str) -> (RunReport, String) {
        self.run_with(script, |_| {})
    }

    /// `(session id, task key, started_at)` of every session, in start order.
    fn started(&self) -> Vec<(String, String, String)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT s.id, t.key, s.started_at FROM run_sessions s
                       JOIN tasks t ON t.id = s.task_id ORDER BY s.started_at, s.rowid",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }

    /// `(from, body)` of the messages addressed to session `to`.
    fn messages_to(&self, to: &str) -> Vec<(String, String)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT from_session, body FROM messages WHERE to_session = ?1 ORDER BY id",
                )?;
                let rows = st
                    .query_map([to], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

fn outcomes(rep: &RunReport) -> Vec<String> {
    rep.sessions.iter().map(|s| s.outcome.clone()).collect()
}

fn rate_limit_line(utilization: f64, resets_at: i64) -> String {
    json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed_warning",
        "rateLimitType": "five_hour", "utilization": utilization, "resetsAt": resets_at}})
    .to_string()
}

// ---- C1: the turn cap and the hard caps

#[test]
fn a_progressing_task_gets_its_turn_cap_extended_once() {
    // High estimate 10 minutes: 30 turns, plus 2 spare for the stop check's blocks.
    let env = Env::new(&[("a", &[], Some((5.0, 10.0)))]);
    let args = env.path("args.json");
    let first = env.path("first");
    let (rep, log) = env.run(&format!(
        "init\nargs {args}\ncommit src/a\nfirst {first} result error_max_turns\ndone\nresult\n"
    ));
    assert_eq!(outcomes(&rep), [TURNS_EXTENDED, "done"], "{log}");
    assert!(
        rep.sessions[0].detail.contains("new commits"),
        "{:?}",
        rep.sessions[0]
    );
    assert!(log.contains(", turn cap 32"), "{log}");
    let argv: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&args).unwrap()).unwrap();
    let at = argv.iter().position(|a| a == "--max-turns").unwrap();
    assert_eq!(argv[at + 1], "32", "{argv:?}");
    assert_ne!(env.task("a").status, TaskStatus::Blocked);
}

#[test]
fn the_turn_cap_is_extended_only_once() {
    let env = Env::new(&[("a", &[], Some((5.0, 10.0)))]);
    let (rep, log) = env.run("init\ncommit src/a\nresult error_max_turns\n");
    assert_eq!(outcomes(&rep), [TURNS_EXTENDED, "MAX_TURNS"], "{log}");
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(t.reason.unwrap_or_default().starts_with("MAX_TURNS"));
}

#[test]
fn a_task_out_of_turns_without_progress_is_blocked() {
    let env = Env::new(&[("a", &[], Some((5.0, 10.0)))]);
    let (rep, log) = env.run("init\ntext thinking\nresult error_max_turns\n");
    assert_eq!(outcomes(&rep), ["MAX_TURNS"], "{log}");
    assert_eq!(env.task("a").status, TaskStatus::Blocked);
}

#[test]
fn a_better_test_tally_counts_as_progress() {
    let env = Env::new(&[("a", &[], Some((5.0, 10.0)))]);
    let tally = |id: &str, text: &str| {
        json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result",
            "tool_use_id": id, "is_error": true, "content": text}]}})
        .to_string()
    };
    let first = env.path("first");
    let (rep, log) = env.run(&format!(
        "init\nraw {}\nraw {}\nfirst {first} result error_max_turns\n{FINISH}",
        tally(
            "t1",
            "Exit code 101\ntest result: FAILED. 3 passed; 2 failed"
        ),
        tally(
            "t2",
            "Exit code 101\ntest result: FAILED. 4 passed; 1 failed"
        ),
    ));
    assert_eq!(outcomes(&rep), [TURNS_EXTENDED, "done"], "{log}");
    assert!(
        rep.sessions[0].detail.contains("test tally"),
        "{:?}",
        rep.sessions[0]
    );
}

#[test]
fn a_session_over_the_tool_call_cap_is_stopped() {
    let env = Env::new(&[("a", &[], None)]);
    let tool = "tool Read {\"file_path\":\"src/a/x.rs\"}\n";
    let (rep, log) = env.run_with(&format!("init\n{}hang\n", tool.repeat(4)), |o| {
        o.caps = SessionCaps {
            tokens: u64::MAX,
            tool_calls: 2,
        };
    });
    assert_eq!(outcomes(&rep), ["TOOL_CAP"], "{log}");
    assert!(
        rep.sessions[0].detail.starts_with("tool-call cap:"),
        "{:?}",
        rep.sessions[0]
    );
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(t.reason.unwrap_or_default().starts_with("TOOL_CAP"));
}

#[test]
fn a_session_over_the_token_cap_is_stopped() {
    let env = Env::new(&[("a", &[], None)]);
    // Each fake tool call is 10 tokens in and 5 out: 35 cost-weighted.
    let tool = "tool Read {\"file_path\":\"src/a/x.rs\"}\n";
    let (rep, log) = env.run_with(&format!("init\n{}hang\n", tool.repeat(3)), |o| {
        o.caps = SessionCaps {
            tokens: 50,
            tool_calls: u64::MAX,
        };
    });
    assert_eq!(outcomes(&rep), ["TOKEN_CAP"], "{log}");
    assert!(
        rep.sessions[0].detail.starts_with("token cap:"),
        "{:?}",
        rep.sessions[0]
    );
}

// ---- C2: relaunch on launch failure

#[test]
fn a_session_that_dies_before_output_is_relaunched() {
    let env = Env::new(&[("a", &[], None)]);
    let first = env.path("first");
    let (rep, log) = env.run(&format!("init\nfirst {first} exit 1\n{FINISH}"));
    assert_eq!(outcomes(&rep), [LAUNCH_FAILED, "done"], "{log}");
    assert!(log.contains("relaunching"), "{log}");
}

#[test]
fn relaunches_stop_after_two() {
    let env = Env::new(&[("a", &[], None)]);
    let count = env.path("count");
    let (rep, log) = env.run(&format!("init\ncount {count}\nexit 1\n"));
    assert_eq!(
        outcomes(&rep),
        [LAUNCH_FAILED, LAUNCH_FAILED, "CLI_ERROR"],
        "{log}"
    );
    assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 3);
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(t.reason.unwrap_or_default().starts_with("CLI_ERROR"));
}

#[test]
fn a_session_that_spoke_is_not_relaunched() {
    let env = Env::new(&[("a", &[], None)]);
    let (rep, log) = env.run("init\ntext starting\nexit 1\n");
    assert_eq!(outcomes(&rep), ["CLI_ERROR"], "{log}");
}

// ---- C3: wind-down and the plan window

#[test]
fn a_full_plan_window_winds_down_once_and_holds_admission() {
    let env = Env::new(&[("a", &[], None), ("b", &[], None)]);
    // Far enough ahead that a's session reports it before it passes on a loaded machine.
    let reset = jiff::Timestamp::now().as_second() + 12;
    let first = env.path("first");
    // Only a's session reports the window; it stays live for many ticks after.
    let (rep, log) = env.run(&format!(
        "init\nfirst {first} raw {}\nsleep 800\n{FINISH}",
        rate_limit_line(0.96, reset)
    ));
    assert_eq!(outcomes(&rep), ["done", "done"], "{log}");
    let started = env.started();
    let (a_sid, _, _) = started.iter().find(|s| s.1 == "a").unwrap();
    let (b_sid, _, b_at) = started.iter().find(|s| s.1 == "b").unwrap();
    let to_a = env.messages_to(a_sid);
    assert_eq!(to_a.len(), 1, "one wind-down message: {to_a:?}\n{log}");
    assert_eq!(to_a[0].0, RUN_SENDER);
    assert!(
        to_a[0].1.contains("96% used") && to_a[0].1.contains("handoff"),
        "{}",
        to_a[0].1
    );
    assert!(
        log.contains("plan window 96% used: no new sessions until"),
        "{log}"
    );
    let b_at: jiff::Timestamp = b_at.parse().unwrap();
    assert!(
        b_at.as_second() >= reset,
        "b started at {b_at}, before the window reset at {reset}\n{log}"
    );
    assert!(env.messages_to(b_sid).is_empty(), "{log}");
}

#[test]
fn a_plan_window_below_95_percent_admits() {
    let env = Env::new(&[("a", &[], None)]);
    let reset = jiff::Timestamp::now().as_second() + 3600;
    let (rep, log) = env.run(&format!(
        "init\nraw {}\nsleep 300\n{FINISH}",
        rate_limit_line(0.90, reset)
    ));
    assert_eq!(outcomes(&rep), ["done"], "{log}");
    assert!(!log.contains("no new sessions"), "{log}");
    let (sid, _, _) = &env.started()[0];
    assert!(env.messages_to(sid).is_empty(), "{log}");
}

// ---- C4: longest remaining chain first

#[test]
fn ready_tasks_start_setup_first_then_longest_chain() {
    let env = Env::new(&[
        ("a", &[], Some((5.0, 10.0))),
        ("b", &[], Some((5.0, 10.0))),
        ("c", &["b"], Some((30.0, 60.0))),
        ("setup-env", &[], Some((1.0, 2.0))),
    ]);
    let (rep, log) = env.run(FINISH);
    assert_eq!(outcomes(&rep), ["done"; 4], "{log}");
    let keys: Vec<String> = env.started().into_iter().map(|s| s.1).collect();
    assert_eq!(keys[..2], ["setup-env", "b"], "{keys:?}\n{log}");
}

fn chain(id: &str, deps: &[&str], minutes: Option<f64>, ready: bool) -> ChainTask {
    ChainTask {
        id: id.into(),
        key: id.into(),
        depends_on: deps.iter().map(|d| (*d).to_owned()).collect(),
        minutes,
        open: true,
        ready,
    }
}

#[test]
fn order_ready_weighs_remaining_chains() {
    let tasks = [
        chain("a", &[], Some(5.0), true),
        chain("b", &[], Some(5.0), true),
        chain("c", &["b"], Some(30.0), false),
        chain("setupDb", &[], Some(1.0), true),
        // Equal weights keep board order.
        chain("d", &[], Some(5.0), true),
    ];
    assert_eq!(admit::order_ready(&tasks), ["setupDb", "b", "a", "d"]);
    let w = admit::chain_weights(&tasks);
    assert_eq!(w[1], 35.0);
    // A closed dependent no longer weighs; no estimate weighs the default.
    let mut done = tasks.clone();
    done[2].open = false;
    assert_eq!(admit::order_ready(&done), ["setupDb", "a", "b", "d"]);
    let unknown = [
        chain("x", &[], None, true),
        chain("y", &[], Some(20.0), true),
    ];
    assert_eq!(admit::order_ready(&unknown), ["y", "x"]);
    assert_eq!(
        admit::chain_weights(&unknown)[0],
        admit::DEFAULT_TASK_MINUTES
    );
    // A cycle does not loop.
    let cyc = [
        chain("p", &["q"], Some(1.0), true),
        chain("q", &["p"], Some(1.0), true),
    ];
    assert_eq!(admit::order_ready(&cyc).len(), 2);
    assert!(admit::is_setup("Setup") && admit::is_setup("setup-x") && !admit::is_setup("set"));
}
