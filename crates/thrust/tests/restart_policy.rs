//! The restart policy on the fake `claude` (no model): a session whose context reaches the knee
//! is wound down with reason `context_knee` and its task restarts in place from the handoff;
//! without a knee or without `THRUST_CONTINUATION` nothing restarts early; a task restarted twice
//! with half its criteria unmet is escalated to the planner (a recommendation only).

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{Machine, RESTARTED, RUN_SENDER, RunOptions, run};
use thrust_board::service::reeval::regulate::set_knee_tokens;
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::continuation::reason;
use thrust_core::plan::{Criterion, PlanFile};
use thrust_core::reeval::path::{ESCALATE_UNMET, Path as Way};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite::params;
use thrust_store::{EventType, OpenMode, Store};

const GIB: u64 = 1 << 30;

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new(criteria: bool) -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let mut task = task_planned("a", "src/**");
        if criteria {
            task.criteria = Some(
                ["c1", "c2"]
                    .iter()
                    .map(|id| Criterion {
                        id: (*id).into(),
                        text: format!("{id} holds"),
                        test: Some(format!("cargo test {id}")),
                        manual: None,
                    })
                    .collect(),
            );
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

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn task(&self) -> Task {
        self.svc()
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    fn knee(&self, tokens: Option<u64>) {
        self.store
            .write(|tx| Ok(set_knee_tokens(tx, tokens)?))
            .unwrap();
    }

    /// An in-process run of `script` with the regulation tick every 200 ms.
    fn run(&self, script: &str, continuation: bool) -> Vec<String> {
        let path = self.path("script.txt");
        std::fs::write(&path, script).unwrap();
        let session = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), path.into())],
        };
        let mut o = RunOptions::new(self.board.clone(), session, self.repo.root.clone());
        o.workers = Workers::Fixed(1);
        // The host's free disk is nobody's business here.
        o.disk = thrust_board::proc::DiskGuard::off();
        let free = Arc::new(AtomicU64::new(12 * GIB));
        o.machine = Machine {
            memory: Arc::new(move || {
                Some(MemInfo {
                    available: free.load(std::sync::atomic::Ordering::SeqCst),
                    total: 16 * GIB,
                })
            }),
            cpus: 8,
        };
        o.unblock_every = Duration::from_millis(200);
        o.continuation = continuation;
        let mut lines = Vec::new();
        let mut log = |l: &str| lines.push(l.to_owned());
        run(&self.store, self.repo.id().fold_case, o, &mut log).unwrap();
        lines
    }

    fn outcomes(&self) -> Vec<String> {
        self.store
            .read(|c| {
                let mut st =
                    c.prepare("SELECT outcome FROM run_sessions ORDER BY started_at, rowid")?;
                let rows = st
                    .query_map([], |r| r.get::<_, Option<String>>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect()
    }

    fn restarts(&self) -> Vec<Value> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT data_json FROM events WHERE type = 'session.restart' ORDER BY seq",
                )?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(|s| serde_json::from_str(&s).unwrap())
            .collect()
    }

    fn runner_messages(&self) -> Vec<String> {
        self.store
            .read(|c| {
                let mut st = c.prepare("SELECT body FROM messages WHERE from_session = ?1")?;
                let rows = st
                    .query_map([RUN_SENDER], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// The first session reaches 60k tokens of context, commits, leaves a file behind and idles
/// until the runner acts, then ends without `task done`; the next one records its prompt and
/// finishes the task.
fn long_then_short(env: &Env) -> String {
    let m = |n: &str| slash(&env.path(n));
    format!(
        "init\nfirst {} ctx 60000\nfirst {} commit src\nfirst {} stdin src/leftover.txt\n\
         first {} sleep 2500\nfirst {} result\nstdin {}\nedit src/leftover.txt resolved\n\
         commit src\ndone\nresult\n",
        m("m1"),
        m("m2"),
        m("m3"),
        m("m4"),
        m("m5"),
        m("prompt2.txt"),
    )
}

#[test]
fn the_knee_winds_the_session_down_and_restarts_it_from_its_handoff() {
    let env = Env::new(false);
    env.knee(Some(50_000));
    let log = env.run(&long_then_short(&env), true).join("\n");
    assert_eq!(env.outcomes(), [RESTARTED, "done"], "{log}");
    assert_eq!(env.task().status, TaskStatus::Done, "{log}");
    let ev = env.restarts();
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["source"], "knee");
    assert_eq!(ev[0]["reason"], reason::CONTEXT_KNEE);
    assert_eq!(ev[0]["path"], json!({"kind": "restart"}));
    assert_eq!(ev[0]["contextTokens"], 60_000);
    assert_eq!(ev[0]["kneeTokens"], 50_000);
    // The runner's own wind-down message, with the reason.
    let msgs = env.runner_messages();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(msgs[0].contains(reason::CONTEXT_KNEE), "{}", msgs[0]);
    assert!(msgs[0].contains("handoff.md"), "{}", msgs[0]);
    // The second session starts from the first one's checkpoint.
    let prompt = std::fs::read_to_string(env.path("prompt2.txt")).unwrap();
    assert!(prompt.contains("Previous attempt"), "{prompt}");
    assert!(prompt.contains(RESTARTED), "{prompt}");
}

#[test]
fn no_knee_never_restarts_early() {
    let env = Env::new(false);
    let log = env.run(&long_then_short(&env), true).join("\n");
    // The first session is a plain not-done session; nothing was decided or wound down.
    assert_eq!(env.outcomes(), ["NOT_DONE", "done"], "{log}");
    assert!(env.restarts().is_empty());
    assert!(env.runner_messages().is_empty());
}

#[test]
fn without_the_flag_a_knee_changes_nothing() {
    let env = Env::new(false);
    env.knee(Some(50_000));
    let log = env.run(&long_then_short(&env), false).join("\n");
    assert_eq!(env.outcomes(), ["NOT_DONE", "done"], "{log}");
    assert!(env.restarts().is_empty());
}

#[test]
fn twice_restarted_with_half_unmet_escalates_to_the_planner() {
    let env = Env::new(true);
    let svc = env.svc();
    let a = env.task();
    let (_, wt) = svc.start_task(&a.id, "s3", None, &env.repo.root).unwrap();
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', ?1, 0, '2026-01-01T00:00:00.000Z', 1)",
                [&env.board],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                   ctx_series_json)
                 VALUES ('s3', 'r1', ?1, 0, ?2, ?3, '[1000,90000]')",
                params![
                    a.id,
                    wt.path.display().to_string(),
                    clock::iso(jiff::Timestamp::now())
                ],
            )?;
            for s in ["s1", "s2"] {
                tx.append_event(
                    &env.board,
                    EventType::SessionRestart,
                    Some(&a.id),
                    Some(s),
                    json!({"source": "knee", "path": {"kind": "restart"}}),
                )?;
            }
            Ok(())
        })
        .unwrap();
    // One criterion shown met: one of two unmet is half.
    svc.record_evidence(&a.id, "s3", "test", true, json!({"cmd": "cargo test c2"}))
        .unwrap();

    // Off, or with no knee: nothing.
    assert!(svc.restart_tick(&env.board, false).unwrap().is_empty());
    assert!(svc.restart_tick(&env.board, true).unwrap().is_empty());

    env.knee(Some(80_000));
    let out = svc.restart_tick(&env.board, true).unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].decision.reason, ESCALATE_UNMET);
    assert_eq!(
        out[0].decision.path,
        Way::Escalate {
            unmet: vec!["c1".into()]
        }
    );
    assert!(
        !out[0].wound_down,
        "a recommendation: the session keeps going"
    );
    let inbox = svc.inbox("planner", &env.board).unwrap();
    assert!(
        inbox
            .iter()
            .any(|m| m.body.contains("c1") && m.body.contains("recommendation")),
        "{inbox:?}"
    );
    assert_eq!(
        env.task().status,
        TaskStatus::Running,
        "the board is not changed"
    );
    assert!(env.runner_messages().is_empty());
    // Decided once.
    assert!(svc.restart_tick(&env.board, true).unwrap().is_empty());
}
